//! A store whose open serves the log it finds where its records lie
//! (`Options::found_log_bytes`), held to a model and to the same store
//! opened with every record laid in its live table.
//!
//! The open walks the logs once, notes where each record lies, and stands
//! the notes in its first state as a frozen table, sealed when the live
//! table that would hold those records would be. So what is tested here is a
//! store with that table standing, with this life's writes over it, with its
//! seal handed over and held, between its phases, and past its landing; and
//! a crash at each of them, opened again both ways.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use supdb::{Db, Isolation, Options, Reader, SyncPolicy, Upkeep, ZPages};

mod common;
use common::{kv, laid, scratch, vf, wait_for};

/// `o`, the log an open finds served where it lies whatever its size.
fn served(o: &Options) -> Options {
    Options {
        found_log_bytes: 0,
        ..o.clone()
    }
}

/// The store's options: seals no write of a test reaches by itself,
/// partitions small enough that a flush leaves several, and memory stated,
/// since a store that reads its machine short of it waits for a held landing
/// before it freezes a second table.
fn base() -> Options {
    Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        seal_bytes: 1 << 30,
        partition_bytes: Some(16 << 10),
        memory_budget: Some(1 << 30),
        ..common::options()
    }
}

/// The ways a scan is answered, each with a sync policy of its own: through
/// the block cache, through the merge of the store's sources, through form
/// files with the cache and without it.
fn arms() -> [(&'static str, Options); 5] {
    let form = |o: Options| {
        common::with_stride(Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            ..o
        })
    };
    [
        ("cache", base()),
        (
            "always",
            Options {
                sync: SyncPolicy::Always,
                ..base()
            },
        ),
        (
            "merge",
            Options {
                sync: SyncPolicy::Explicit,
                scan_block_cache: false,
                ..base()
            },
        ),
        ("forms", form(base())),
        (
            "bare-forms",
            form(Options {
                scan_block_cache: false,
                ..base()
            }),
        ),
    ]
}

/// What the store must answer, kept beside it: every key ever written with
/// its live values in append order, none where a delete took them.
#[derive(Clone, Default)]
struct Model(BTreeMap<Vec<u8>, Vec<Vec<u8>>>);

impl Model {
    fn append(&mut self, db: &mut Db, k: &[u8], v: &[u8]) {
        db.append(k, v);
        self.0.entry(k.to_vec()).or_default().push(v.to_vec());
    }
    fn put(&mut self, db: &mut Db, k: &[u8], v: &[u8]) {
        db.put(k, v);
        self.0.insert(k.to_vec(), vec![v.to_vec()]);
    }
    fn delete(&mut self, db: &mut Db, k: &[u8]) {
        db.delete(k);
        self.0.insert(k.to_vec(), Vec::new());
    }

    /// Every way a caller reads the store, held to the model: each key ever
    /// written and one just above it, by its values and its count; scans
    /// from everywhere at limits short and long; the whole store in pages,
    /// by a cursor, under a range and a prefix; and scans and reads made
    /// inside a scan's callback.
    fn check(&self, r: &Reader, state: &str) {
        let show = |k: &[u8]| String::from_utf8_lossy(&k[..k.len().min(40)]).into_owned();
        for (k, want) in &self.0 {
            let mut got = Vec::new();
            let n = r
                .read_all(k, vf(&mut |v| got.push(v.to_vec())))
                .unwrap_or_else(|e| panic!("{state}: read of {}: {e}", show(k)));
            assert!(
                &got == want && n as usize == want.len(),
                "{state}: read of {}: {} values where the model has {}",
                show(k),
                got.len(),
                want.len()
            );
            assert_eq!(
                r.count(k).unwrap() as usize,
                want.len(),
                "{state}: count of {}",
                show(k)
            );
            let above = [k.as_slice(), b"\x00"].concat();
            if !self.0.contains_key(&above) {
                assert_eq!(r.count(&above).unwrap(), 0, "{state}: above {}", show(k));
            }
        }
        let live: Vec<(&[u8], &[Vec<u8>])> = self
            .0
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.as_slice(), v.as_slice()))
            .collect();
        let from_on = |from: &[u8], limit: usize| -> Vec<(&[u8], &[u8])> {
            let i = live.partition_point(|(k, _)| *k < from);
            let to = live.len().min(i.saturating_add(limit));
            live[i..to]
                .iter()
                .flat_map(|(k, vs)| vs.iter().map(|v| (*k, v.as_slice())))
                .collect()
        };
        let scan = |from: &[u8], limit: usize| {
            let want = from_on(from, limit);
            let mut at = 0;
            let mut bad = None;
            let n = r
                .scan(
                    from,
                    limit,
                    kv(&mut |k, v| {
                        if want.get(at) != Some(&(k, v)) && bad.is_none() {
                            bad = Some((at, show(k)));
                        }
                        at += 1;
                    }),
                )
                .unwrap();
            let i = live.partition_point(|(k, _)| *k < from);
            assert!(
                bad.is_none() && at == want.len() && n == limit.min(live.len() - i),
                "{state}: scan from {} limit {limit}: {n} keys and {at} values of {}, {bad:?}",
                show(from),
                want.len()
            );
        };
        // Starts at keys, between them, below them all and past the end.
        let step = self.0.len().div_ceil(48).max(1);
        let mut starts: Vec<Vec<u8>> = self.0.keys().step_by(step).cloned().collect();
        starts.extend(self.0.keys().step_by(step).map(|k| [k, &b"+"[..]].concat()));
        starts.extend([Vec::new(), b"k".to_vec(), b"zzzz".to_vec()]);
        for from in &starts {
            for limit in [1, 2, 7, 40] {
                scan(from, limit);
            }
        }
        for limit in [300, usize::MAX] {
            for from in starts.iter().step_by(9) {
                scan(from, limit);
            }
        }
        // The whole store a page at a time, and by a cursor.
        let whole = from_on(b"", usize::MAX);
        for page in [3usize, 50] {
            let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            let mut from = Vec::new();
            loop {
                let p = r
                    .scan_page(
                        &from,
                        page,
                        kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
                    )
                    .unwrap();
                match p.next {
                    Some(next) => from = next,
                    None => break,
                }
            }
            assert!(
                got.iter()
                    .map(|(k, v)| (k.as_slice(), v.as_slice()))
                    .eq(whole.iter().copied()),
                "{state}: the pages of {page}"
            );
        }
        let mut c = r.cursor(b"", usize::MAX);
        let mut at = 0;
        while let Some(kv) = c.next_value().unwrap() {
            assert!(
                whole.get(at) == Some(&kv),
                "{state}: the cursor's value {at}"
            );
            at += 1;
        }
        assert_eq!(at, whole.len(), "{state}: the cursor's values");
        drop(c);
        // Under a range and a prefix.
        if let (Some(lo), Some(hi)) = (live.get(live.len() / 3), live.get(live.len() / 2)) {
            let mut got = Vec::new();
            r.scan_range(
                lo.0,
                hi.0,
                20,
                kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
            )
            .unwrap();
            let want: Vec<(Vec<u8>, Vec<u8>)> = from_on(lo.0, 20)
                .into_iter()
                .filter(|(k, _)| *k < hi.0)
                .map(|(k, v)| (k.to_vec(), v.to_vec()))
                .collect();
            assert!(got == want, "{state}: a range of twenty keys");
            let prefix = &lo.0[..lo.0.len().min(4)];
            let mut n = 0;
            r.scan_prefix(
                prefix,
                usize::MAX,
                kv(&mut |k, _| {
                    assert!(k.starts_with(prefix));
                    n += 1;
                }),
            )
            .unwrap();
            let want = whole.iter().filter(|(k, _)| k.starts_with(prefix)).count();
            assert_eq!(n, want, "{state}: the values under a prefix");
        }
        // Inside a callback: a scan of a few keys from the one handed over,
        // and a read of it.
        let mut inside = 0;
        r.scan(
            b"",
            12,
            kv(&mut |k, _| {
                let want = from_on(k, 3);
                let mut got = Vec::new();
                r.scan(k, 3, kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))))
                    .unwrap();
                assert!(
                    got.iter()
                        .map(|(k, v)| (k.as_slice(), v.as_slice()))
                        .eq(want),
                    "{state}: a scan inside a scan's callback"
                );
                assert_eq!(r.count(k).unwrap() as usize, self.0[k].len());
                inside += 1;
            }),
        )
        .unwrap();
        assert!(live.is_empty() || inside > 0);
    }

    /// `check` through the writer and through a handle.
    fn check_both(&self, db: &Db, state: &str) {
        self.check(db, &format!("{state}, the writer"));
        self.check(&db.reader().unwrap(), &format!("{state}, a handle"));
    }
}

fn key(i: u32) -> Vec<u8> {
    format!("k{:05}", i).into_bytes()
}

/// The keys of `0..n` in an order no key order is.
fn mixed(n: u32) -> impl Iterator<Item = u32> {
    (0..n).map(move |i| (i * 7919 + 13) % n)
}

/// A store with partitions, a piece above them, and then a log of more
/// commits, of every kind of record over each: values added to and put over
/// keys that lie in the partitions, in the piece and nowhere; deletes of
/// such keys, with values after some; keys and values of no bytes, a key
/// near the longest a page holds and values longer than a page and than
/// several; and a key of hundreds of values.
fn layered(db: &mut Db, m: &mut Model) {
    const N: u32 = 1_000;
    for i in mixed(N).filter(|i| i % 4 == 0) {
        m.append(db, &key(i), format!("partition {i}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for i in mixed(N).filter(|i| i % 4 == 1 || i % 16 == 0) {
        m.append(db, &key(i), format!("piece {i}").as_bytes());
        if i % 5 == 0 {
            m.append(db, &key(i), format!("piece {i} again").as_bytes());
        }
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    // The greatest key, in the log alone and then deleted in it: a delete is
    // what the store's greatest key is after the open.
    m.append(db, b"zebra", b"in the log alone");
    db.commit().unwrap();
    for (n, i) in mixed(N).enumerate() {
        let k = key(i);
        match i % 10 {
            0..=3 => m.append(db, &k, format!("log {i}").as_bytes()),
            4 => {
                for j in 0..i % 7 {
                    m.append(db, &k, format!("log {i} the {j}th").as_bytes());
                }
            }
            5 => m.put(db, &k, format!("put {i}").as_bytes()),
            6 => m.delete(db, &k),
            7 => {
                m.delete(db, &k);
                m.append(db, &k, format!("after a delete {i}").as_bytes());
                m.append(db, &k, b"");
            }
            _ => {}
        }
        if n % 3 == 0 {
            m.append(db, b"hot", format!("{n}").as_bytes());
        }
        if n % 40 == 0 {
            db.commit().unwrap();
        }
    }
    m.append(db, b"", b"the key of no bytes");
    m.append(db, &[b'q'; 4_000], &[b'v'; 5_000]);
    m.append(db, b"long", &[b'w'; 30_000]);
    m.append(db, b"long", b"");
    m.delete(db, b"never written");
    m.delete(db, b"zebra");
    db.commit().unwrap();
    db.sync().unwrap();
}

/// The store's files copied as they stand: what a process's death leaves.
/// Taken of a store that has crashed (`Db::crash`), whose threads have
/// ended, or of one whose seal a hold keeps from its files.
fn copied(from: &Path, name: &str) -> PathBuf {
    let to = scratch(name);
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
    to
}

/// The files of the store at `d` whose names begin so.
fn names(d: &Path, begin: &str) -> usize {
    std::fs::read_dir(d)
        .unwrap()
        .filter(|e| {
            let n = e.as_ref().unwrap().file_name();
            n.to_string_lossy().starts_with(begin)
        })
        .count()
}

fn logs(d: &Path) -> usize {
    names(d, "wal-")
}

/// The commits of a second life over what the first left: values added to
/// keys whose others lie in the log it found and below it, puts and deletes
/// over them, a batch dropped, and keys of its own.
fn second_life(db: &mut Db, m: &mut Model, tag: &str) {
    for i in (0..1_000).step_by(17) {
        m.append(db, &key(i), format!("{tag} {i}").as_bytes());
    }
    db.commit().unwrap();
    for i in (3..1_000).step_by(23) {
        m.delete(db, &key(i));
    }
    for i in (5..1_000).step_by(29) {
        m.put(db, &key(i), format!("{tag} put {i}").as_bytes());
    }
    m.append(db, format!("{tag} own").as_bytes(), tag.as_bytes());
    db.commit().unwrap();
    // Dropped whole, out of the table over the one the open found.
    db.append(&key(1), b"never committed");
    db.delete(&key(2));
    db.put(b"never committed", b"v");
    db.rollback().unwrap();
    m.0.entry(b"never committed".to_vec()).or_default();
    // Above every key and below: the greatest key the log held was deleted
    // in it, and is written again.
    m.put(db, b"zebra", format!("{tag}, after its delete").as_bytes());
    m.append(db, b"zebra", b"and once more");
    m.append(db, b"zz", tag.as_bytes());
    db.commit().unwrap();
    db.sync().unwrap();
}

/// The store after such an open answers every read as the model does and as
/// the same store with the records laid in its live table: as the table
/// stands, under a second life's writes, past the seal's landing, and
/// through a second crash; under each way a scan is answered.
#[test]
fn a_log_served_where_it_lies_answers_as_one_laid_in_the_table() {
    for (arm, o) in arms() {
        let made = scratch(&format!("found-{arm}"));
        let mut m = Model::default();
        let mut db = Db::create(&made, o.clone()).unwrap();
        layered(&mut db, &mut m);
        db.crash();
        let old = copied(&made, &format!("found-{arm}-laid"));
        // As it was: the records in the live table, and none sealed.
        let twin = Db::open(&old, laid(o.clone())).unwrap();
        assert_eq!(twin.seal_waits().found_logs, 0, "{arm}: laid");
        assert_eq!(twin.frozen_tables(), 0, "{arm}: laid");
        m.check_both(&twin, &format!("{arm}: laid"));

        let mut db = Db::open(&made, served(&o)).unwrap();
        assert_eq!(db.seal_waits().found_logs, 1, "{arm}: served");
        assert_eq!(db.frozen_tables(), 1, "{arm}: the table the notes are");
        assert_eq!(db.unsealed_keys(), twin.unsealed_keys(), "{arm}");
        drop(twin);
        // A handle with a snapshot of the store as the open left it.
        let then = db.reader().unwrap();
        then.snapshot();
        let at_open = m.clone();
        m.check_both(&db, &format!("{arm}: standing"));
        assert!(db.seal_waits().windowed_scans > 0, "{arm}: windows");
        second_life(&mut db, &mut m, "second");
        m.check_both(&db, &format!("{arm}: written over"));
        at_open.check(&then, &format!("{arm}: the snapshot under writes"));

        // A crash here leaves both lives' logs.
        let mid = copied(&made, &format!("found-{arm}-mid"));
        for (how, o) in [("served", served(&o)), ("laid", laid(o.clone()))] {
            let d = copied(&mid, &format!("found-{arm}-mid-{how}"));
            let db = Db::open(&d, o).unwrap();
            m.check_both(&db, &format!("{arm}: crashed as it stood, {how}"));
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }

        // A seal takes both tables, the log's first: held, both stand
        // frozen, and the store reads through the two.
        db.settle().unwrap();
        assert_eq!(db.frozen_tables(), 1, "{arm}: nothing sealed it yet");
        db.hold_seal_landing(true);
        db.seal().unwrap();
        assert_eq!(db.frozen_tables(), 2, "{arm}: its seal and this life's");
        m.check_both(&db, &format!("{arm}: both handed over"));
        db.hold_seal_landing(false);
        db.settle().unwrap();
        assert_eq!(db.frozen_tables(), 0, "{arm}: the seals landed");
        m.check_both(&db, &format!("{arm}: landed"));
        at_open.check(&then, &format!("{arm}: the snapshot past the landing"));
        drop(then);
        second_life(&mut db, &mut m, "third");
        db.flush().unwrap();
        m.check_both(&db, &format!("{arm}: flushed"));
        db.close().unwrap();
        let db = Db::open(&made, served(&o)).unwrap();
        assert_eq!(db.seal_waits().found_logs, 0, "{arm}: nothing to serve");
        m.check_both(&db, &format!("{arm}: closed and opened"));
        drop(db);
        for d in [&made, &old, &mid] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// A crash at each place the found log's seal can be in, and commits
/// acknowledged after it: before anything hands it over, before the seal
/// writes, between its phases, its segments in place and named by no durable
/// slot, and past its landing. Opened again both ways, with the log served
/// and laid.
#[test]
fn a_crash_around_a_found_logs_seal_loses_nothing() {
    for (policy, sync) in [
        ("always", SyncPolicy::Always),
        ("every", SyncPolicy::EveryN(u32::MAX)),
    ] {
        let o = Options { sync, ..base() };
        for at in ["standing", "before", "between", "after"] {
            let name = format!("found-crash-{policy}-{at}");
            let d = scratch(&name);
            let mut m = Model::default();
            let mut db = Db::create(&d, o.clone()).unwrap();
            layered(&mut db, &mut m);
            db.crash();
            let mut db = Db::open(&d, served(&o)).unwrap();
            assert_eq!(db.seal_waits().found_logs, 1, "{name}: served");
            second_life(&mut db, &mut m, "second");
            db.hold_seal_landing(true);
            if at == "between" {
                db.hold_seal_durable(true);
            }
            if at != "standing" {
                db.seal().unwrap();
                assert_eq!(db.frozen_tables(), 2, "{name}: both tables handed over");
            }
            if at == "between" || at == "after" {
                // The found log's seal lands first, and the one behind it
                // waits for that one to be durable.
                let left = usize::from(at == "between");
                db.hold_seal_landing(false);
                wait_for(&format!("{name}: the seal's segments readable"), || {
                    db.frozen_tables() == left
                });
            }
            if at == "after" {
                db.settle().unwrap();
            }
            for i in 0..20 {
                m.append(&mut db, &key(i * 31), b"beside the seal");
                db.commit().unwrap();
            }
            db.sync().unwrap();
            db.crash();
            for (how, o) in [("served", served(&o)), ("laid", laid(o.clone()))] {
                let c = copied(&d, &format!("{name}-{how}"));
                let mut db = Db::open(&c, o).unwrap();
                m.check_both(&db, &format!("{name}, {how}"));
                db.settle().unwrap();
                m.check_both(&db, &format!("{name}, {how}, settled"));
                let mut m = m.clone();
                second_life(&mut db, &mut m, "last");
                db.flush().unwrap();
                m.check_both(&db, &format!("{name}, {how}, flushed"));
                drop(db);
                let _ = std::fs::remove_dir_all(&c);
            }
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Lives that each end in a crash with the log they found not sealed: every
/// one of them serves the records of all those before it, and holds every
/// commit. Each goes on in the last file it finds; behind a write the crash
/// cut short it begins one of its own, up to a bound of files, and past that
/// cuts the piece off the file whose records it is serving.
#[test]
fn lives_that_crash_before_the_found_logs_seal_keep_every_commit() {
    for torn in [false, true] {
        let d = scratch("found-lives");
        let o = base();
        let mut m = Model::default();
        let mut db = Db::create(&d, o.clone()).unwrap();
        layered(&mut db, &mut m);
        db.crash();
        let first = logs(&d);
        let mut most = 0;
        for life in 0..14 {
            if torn {
                use std::io::Write;
                let last = std::fs::read_dir(&d)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("wal-"))
                    .max()
                    .unwrap();
                let mut f = std::fs::OpenOptions::new().append(true).open(last).unwrap();
                f.write_all(&vec![0x5a; 700 * (life as usize + 1)]).unwrap();
            }
            let mut db = Db::open(&d, served(&o)).unwrap();
            let state = format!("torn: {torn}, life {life}");
            assert_eq!(db.seal_waits().found_logs, 1, "{state}: served");
            for i in (life..1_000).step_by(97) {
                m.append(&mut db, &key(i), format!("life {life}").as_bytes());
            }
            m.delete(&mut db, &key(life * 7));
            db.commit().unwrap();
            db.sync().unwrap();
            most = most.max(logs(&d));
            if life % 5 == 4 {
                m.check_both(&db, &state);
            }
            db.crash();
        }
        assert!(
            if torn {
                (6..=9).contains(&most)
            } else {
                most == first
            },
            "torn: {torn}: {most} log files stood at once, {first} before the lives"
        );
        let mut db = Db::open(&d, served(&o)).unwrap();
        m.check_both(&db, "the last life");
        db.settle().unwrap();
        m.check_both(&db, "the last life, settled");
        db.flush().unwrap();
        m.check_both(&db, "the last life, flushed");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Lives that each write a little and end without a close write no more to
/// the store's files than what they commit: the log a life finds is sealed
/// when the live table that would hold its records would be, which a store
/// grown past its first tables comes to only every so many lives, and not at
/// every open.
#[test]
fn lives_that_end_without_a_close_seal_as_the_store_grows() {
    // The segment files the lives made, their bytes, and the logs served.
    let written = |o: &Options, tag: &str| -> (usize, u64, u64) {
        let d = scratch(&format!("found-little-{tag}"));
        let mut db = Db::create(&d, o.clone()).unwrap();
        let v = [b'v'; 1_000];
        for i in mixed(4_000) {
            db.append(&key(i), &v);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.close().unwrap();
        let segments = || {
            std::fs::read_dir(&d)
                .unwrap()
                .map(|e| e.unwrap())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".sup"))
                .map(|e| (e.file_name(), e.metadata().unwrap().len()))
        };
        let before: BTreeMap<_, _> = segments().collect();
        let (mut made, mut found) = (BTreeMap::new(), 0);
        for life in 0..21u32 {
            let mut db = Db::open(&d, o.clone()).unwrap();
            found += db.seal_waits().found_logs;
            for i in 0..50 {
                db.append(&key((i * 79 + life) % 4_000), &v);
            }
            db.commit().unwrap();
            db.settle().unwrap();
            made.extend(segments().filter(|(n, _)| !before.contains_key(n)));
            db.crash();
        }
        let _ = std::fs::remove_dir_all(&d);
        (made.len(), made.values().sum(), found)
    };
    // A table of six lives' records.
    let o = common::files(Options {
        seal_bytes: 330_000,
        seal_max_pct: 0,
        ..base()
    });
    let laid = written(&laid(o.clone()), "laid");
    let served = written(&served(&o), "served");
    assert_eq!(laid.2, 0, "laid");
    assert!(served.2 > 15, "{served:?}: premise: logs were served");
    assert!(laid.0 > 0, "{laid:?}: premise: the lives came to a seal");
    assert!(
        served.0 <= laid.0 + laid.0 / 4 && served.1 <= laid.1 + laid.1 / 4,
        "served {served:?} against laid {laid:?}"
    );
}

/// Runs of ordered ingest over a log served where it lies: the open's table
/// and a run's stand frozen side by side, the run's in key order and the
/// log's not, and then a run is the live table over both; and a crash of
/// that store.
#[test]
fn a_run_over_a_found_log_stands_beside_it() {
    for (arm, o) in arms() {
        let o = Options {
            direct_puts: true,
            direct_ingest: true,
            ..o
        };
        let d = scratch(&format!("found-run-{arm}"));
        let mut m = Model::default();
        let mut db = Db::create(&d, laid(o.clone())).unwrap();
        layered(&mut db, &mut m);
        db.crash();
        let mut db = Db::open(&d, served(&o)).unwrap();
        assert_eq!(db.seal_waits().found_logs, 1, "{arm}: served");
        // Above every key the store holds, in key order. They are a table's
        // like any other while the log's stands unsealed: no run opens over
        // it. A seal takes both, held so that what comes after stands over
        // them, and the next ones are a run.
        let up = |i: u32| format!("~{i:06}").into_bytes();
        for i in 0..100 {
            m.put(&mut db, &up(i), format!("ordered {i}").as_bytes());
        }
        db.commit().unwrap();
        assert!(!db.live_ordered(), "{arm}: no run over the log's table");
        m.check_both(&db, &format!("{arm}: keys in order over it"));
        db.hold_seal_landing(true);
        db.seal().unwrap();
        assert_eq!(
            db.frozen_tables(),
            2,
            "{arm}: the log's table and this life's"
        );
        for i in 100..600 {
            m.put(&mut db, &up(i), format!("ordered {i}").as_bytes());
            if i % 50 == 49 {
                db.commit().unwrap();
            }
        }
        assert!(db.live_ordered(), "{arm}: premise: a run");
        m.check_both(&db, &format!("{arm}: a run over it"));
        db.seal().unwrap();
        assert_eq!(
            db.frozen_tables(),
            3,
            "{arm}: the log's table, a table's and the run's"
        );
        m.check_both(&db, &format!("{arm}: a run closed over it"));
        for i in 600..900 {
            m.put(&mut db, &up(i), format!("ordered {i}").as_bytes());
        }
        db.commit().unwrap();
        db.sync().unwrap();
        m.check_both(&db, &format!("{arm}: a run over both"));
        db.crash();
        for (how, o) in [("served", served(&o)), ("laid", laid(o.clone()))] {
            let c = copied(&d, &format!("found-run-{arm}-{how}"));
            let mut db = Db::open(&c, o).unwrap();
            m.check_both(&db, &format!("{arm}: crashed with runs over it, {how}"));
            db.flush().unwrap();
            m.check_both(
                &db,
                &format!("{arm}: crashed with runs over it, {how}, flushed"),
            );
            drop(db);
            let _ = std::fs::remove_dir_all(&c);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The bound: a log of fewer bytes is laid in the live table, and one past
/// it is served where it lies; a log
/// longer than the bound whose records a slot covers but for a few is laid,
/// by what is left of it.
#[test]
fn a_log_is_served_from_the_bound_on() {
    let bound = Options::default().found_log_bytes;
    assert_eq!(bound, 256 << 10, "the engine's own");
    let o = Options {
        found_log_bytes: bound,
        ..base()
    };
    let value = [b'x'; 100];
    let write = |db: &mut Db, m: &mut Model, bytes: usize, from: u32| {
        for i in 0..(bytes / 106) as u32 {
            m.append(db, &key(from + i * 7 % 5_003), &value);
            if i % 100 == 0 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.sync().unwrap();
    };
    for (what, bytes, bounded, found) in [
        ("short of it", bound / 2, bound, 0),
        ("past it", bound * 3 / 2, bound, 1),
        ("past it, with none", bound * 3 / 2, usize::MAX, 0),
    ] {
        let d = scratch("found-bound");
        let mut m = Model::default();
        let mut db = Db::create(&d, o.clone()).unwrap();
        write(&mut db, &mut m, bytes, 0);
        db.crash();
        let db = Db::open(
            &d,
            Options {
                found_log_bytes: bounded,
                ..o.clone()
            },
        )
        .unwrap();
        assert_eq!(db.seal_waits().found_logs, found, "{what}");
        assert_eq!(db.frozen_tables() as u64, found, "{what}");
        m.check_both(&db, what);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    // The file past the bound, and what no slot covers of it short of it.
    let d = scratch("found-bound-covered");
    let mut m = Model::default();
    let mut db = Db::create(&d, o.clone()).unwrap();
    write(&mut db, &mut m, bound * 3 / 2, 0);
    db.seal().unwrap();
    db.settle().unwrap();
    write(&mut db, &mut m, bound / 4, 100);
    let log = db.wal_durable().0;
    db.crash();
    assert!(
        std::fs::metadata(&log).unwrap().len() > bound as u64,
        "premise: the log's file is past the bound"
    );
    let db = Db::open(&d, o).unwrap();
    assert_eq!(db.seal_waits().found_logs, 0, "covered but for a few");
    m.check_both(&db, "covered but for a few");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store dropped as soon as it is open, which leaves the log as it found
/// it and writes nothing, one closed, and one whose found log's seal fails:
/// the records are the store's at the next open, and the failure is the
/// writer's to hear.
#[test]
fn a_store_left_right_after_its_open_keeps_the_log_it_found() {
    let made = scratch("found-left");
    let o = base();
    let mut m = Model::default();
    let mut db = Db::create(&made, o.clone()).unwrap();
    layered(&mut db, &mut m);
    db.crash();
    for (how, next) in [
        ("dropped", served(&o)),
        ("dropped", laid(o.clone())),
        ("closed", served(&o)),
        ("crashed", served(&o)),
        ("failed", served(&o)),
        ("failed", laid(o.clone())),
    ] {
        let d = copied(&made, &format!("found-left-{how}"));
        let mut db = Db::open(&d, served(&o)).unwrap();
        assert_eq!(db.seal_waits().found_logs, 1, "{how}: served");
        if how == "failed" {
            db.fail_next_seal_sync();
        }
        match how {
            "dropped" => {
                drop(db);
                let db = Db::open(&d, served(&o)).unwrap();
                assert_eq!(db.seal_waits().found_logs, 1, "the log is as it was");
                drop(db);
            }
            "closed" => db.close().unwrap(),
            "crashed" => db.crash(),
            _ => {
                let e = db.flush().expect_err("the flush past a seal that failed");
                assert!(e.to_string().contains("a test failed"), "{e}");
                drop(db);
            }
        }
        let db = Db::open(&d, next).unwrap();
        m.check_both(&db, how);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    let _ = std::fs::remove_dir_all(&made);
}

/// A log over several files, the last cut back at places a write in flight
/// at a machine's crash can stop: the open serves what is whole of it, and
/// holds what the same cut holds with its records laid. And a file cut
/// short that is not the last is to either the log's end where no sync had
/// reached it, and a record lost where one had. So is the last one, cut in the
/// page where that sync says what it covered.
#[test]
fn a_cut_log_served_where_it_lies_holds_what_one_laid_holds() {
    let o = Options {
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base()
    };
    // A killed store, how many records it holds, and its log's files.
    let write = |name: &str, synced: bool| -> (PathBuf, usize, Vec<String>) {
        let made = scratch(name);
        let mut db = Db::create(&made, o.clone()).unwrap();
        // Held, so that no landing retires a file the rotations close.
        db.hold_seal_landing(true);
        // Two files closed, and several pages of commits in the one behind.
        let (mut n, mut behind) = (0u32, 0);
        while behind < 25 {
            db.append(&key(n * 7919 % 10_007), format!("value {n}").as_bytes());
            n += 1;
            if n.is_multiple_of(20) {
                db.commit().unwrap();
                behind += u32::from(db.seal_waits().wal_rotations >= 2);
            }
        }
        if synced {
            db.sync().unwrap();
        }
        db.crash();
        let mut files: Vec<String> = std::fs::read_dir(&made)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("wal-"))
            .collect();
        files.sort();
        assert_eq!(files.len(), 3, "premise: a log of three files: {files:?}");
        (made, n as usize, files)
    };
    let served_some = std::cell::Cell::new(0);
    let whole = |d: &Path, o: Options| -> supdb::Result<BTreeSet<(Vec<u8>, Vec<u8>)>> {
        let db = Db::open(d, o)?;
        served_some.set(served_some.get() + db.seal_waits().found_logs);
        let mut all = BTreeSet::new();
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| {
                all.insert((k.to_vec(), v.to_vec()));
            }),
        )?;
        let mut by_read = 0;
        for (k, v) in &all {
            db.read_all(k, vf(&mut |x| by_read += usize::from(x == v.as_slice())))?;
        }
        assert_eq!(by_read, all.len(), "the reads beside the scan");
        Ok(all)
    };
    // What each open finds in a copy of `made` whose file `name` is cut
    // there, or the words it refuses the copy in.
    let cut = |made: &Path, name: &str, at: u64| {
        [served(&o), laid(o.clone())].map(|o| {
            let d = copied(made, "found-cut-copy");
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(d.join(name))
                .unwrap();
            f.set_len(at).unwrap();
            let got = whole(&d, o).map_err(|e| e.to_string());
            let _ = std::fs::remove_dir_all(&d);
            got
        })
    };
    let len = |made: &Path, name: &str| std::fs::metadata(made.join(name)).unwrap().len();
    let mut refused = 0;
    for synced in [true, false] {
        let (made, n, files) = write("found-cut", synced);
        let end = len(&made, &files[2]);
        let mut held = BTreeSet::new();
        for at in [0, 7, 24, 4_096, end / 2, end - 1, end] {
            let got = cut(&made, &files[2], at);
            if synced && at < end && at / 4_096 == (end - 1) / 4_096 {
                for e in got.map(|g| g.expect_err("a synced commit cut")) {
                    assert!(e.contains("a durable commit is missing"), "{at}: {e}");
                }
                refused += 1;
                continue;
            }
            let got = got.map(|g| g.unwrap_or_else(|e| panic!("the last file cut at {at}: {e}")));
            let lens = [got[0].len(), got[1].len()];
            assert!(got[0] == got[1], "the last file cut at {at}: {lens:?}");
            held.insert(lens[0]);
        }
        assert!(
            held.len() > 3,
            "premise: the cuts lose more and less: {held:?}"
        );
        assert_eq!(held.last(), Some(&n), "the whole log");
        // A record gone from the middle of the log. The files behind the
        // cut are each marked as begun over one no sync had reached until
        // a sync reaches them all.
        let got = cut(&made, &files[1], len(&made, &files[1]) / 2);
        assert!(got[0] == got[1], "the middle file cut, synced: {synced}");
        match &got[0] {
            Err(e) => assert!(synced && e.contains("a durable record is missing"), "{e}"),
            Ok(all) => assert!(
                !synced && !all.is_empty() && all.len() < *held.first().unwrap(),
                "the log ends where it was cut: {} records of {n}",
                all.len()
            ),
        }
        let _ = std::fs::remove_dir_all(&made);
    }
    // Each copy that opened, but where the log was laid.
    assert_eq!(
        refused, 1,
        "premise: a cut in the last page of a synced log"
    );
    assert_eq!(served_some.get(), 6 + 7 + 1, "premise: the logs served");
}

/// The log file a life goes on in holds the records its open serves. Once a
/// seal has covered it it is removed, and is never one of the spares that the
/// log's rotations write over from their start: a handle that still reads the
/// store as the open left it reads those records where they lie.
#[test]
fn the_file_a_found_log_lies_in_is_never_written_over() {
    let made = scratch("found-pinned");
    let o = Options {
        recycle_wal: true,
        ..common::files(base())
    };
    let mut m = Model::default();
    let mut db = Db::create(&made, o.clone()).unwrap();
    layered(&mut db, &mut m);
    db.crash();
    let mut db = Db::open(&made, sealing_often(served(&o))).unwrap();
    assert_eq!(db.seal_waits().found_logs, 1, "premise: served");
    let then = db.reader().unwrap();
    then.snapshot();
    let at_open = m.clone();
    write_over_spares(&mut db, &mut m, &made);
    at_open.check(&then, "the store as the open left it");
    drop(then);
    m.check_both(&db, "past the rotations");
    drop(db);
    let _ = std::fs::remove_dir_all(&made);
}

/// A handle outlives its store, and the table of the log that store found
/// goes with it, which reads its records in the log's file: one its writer had
/// synced, so that no open begins another behind it. The store is
/// closed, or killed and its log covered by a life between, and the life
/// after serves nothing out of the file. It goes on in it where it asks the
/// device what the file holds, and in doubt of the device, where no page says
/// more than the slot covers, behind it. That life removes the file as well, in
/// place of writing the log's next one over it. The kernel has taken the pages
/// the handle read: with them in memory an open that asks puts a copy in the
/// file's place, and goes on in that (`vault::from_device`).
#[cfg(target_os = "linux")]
#[test]
fn a_handle_kept_past_its_store_reads_on_as_later_lives_write() {
    for (between, open_in_doubt) in [(false, false), (true, false), (false, true), (true, true)] {
        let tag = format!("a life between: {between}, in doubt: {open_in_doubt}");
        let d = scratch("found-outlived");
        let o = Options {
            recycle_wal: true,
            ..common::files(base())
        };
        let mut m = Model::default();
        let mut db = Db::create(&d, o.clone()).unwrap();
        layered(&mut db, &mut m);
        db.sync().unwrap();
        db.crash();
        let db = Db::open(&d, served(&o)).unwrap();
        assert_eq!(db.seal_waits().found_logs, 1, "premise: served, {tag}");
        let then = db.reader().unwrap();
        then.snapshot();
        let at_open = m.clone();
        if between {
            db.crash();
            Db::open(&d, laid(o.clone())).unwrap().close().unwrap();
        } else {
            db.close().unwrap();
        }
        let file = the_log(&d);
        at_open.check(&then, &format!("past its store, {tag}"));
        let_go(&d);
        let later = Options {
            open_in_doubt,
            ..sealing_often(laid(o.clone()))
        };
        let mut db = Db::open(&d, later).unwrap();
        if !between && !open_in_doubt {
            assert_eq!(the_log(&d), file, "premise: the file the handle reads");
        }
        assert_eq!(db.seal_waits().found_logs, 0, "premise: covered, {tag}");
        write_over_spares(&mut db, &mut m, &d);
        at_open.check(&then, &format!("past a later life's rotations, {tag}"));
        drop(then);
        m.check_both(&db, &tag);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `o` with a seal, and a rotation of the log, due every few commits.
fn sealing_often(o: Options) -> Options {
    Options {
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..o
    }
}

/// Commits over the keys `layered` writes, past several rotations of the log
/// at `d`, each into a file retired before it.
fn write_over_spares(db: &mut Db, m: &mut Model, d: &Path) {
    let mut spares = 0;
    for i in 0..4_000u32 {
        m.append(db, &key(i * 7 % 1_000), &[b'0' + (i % 10) as u8; 90]);
        if i % 50 == 49 {
            db.commit().unwrap();
        }
        if i % 500 == 499 {
            db.settle().unwrap();
            spares += names(d, "spare-");
        }
    }
    assert!(
        spares > 2 && db.seal_waits().wal_rotations > 4,
        "premise: spares made, {spares}, and rotated into, {}",
        db.seal_waits().wal_rotations
    );
}

/// The one log file of the store at `d`: its name and its inode.
#[cfg(target_os = "linux")]
#[track_caller]
fn the_log(d: &Path) -> (std::ffi::OsString, u64) {
    let entries = std::fs::read_dir(d).unwrap().map(|e| e.unwrap());
    let mut logs = entries.filter(|e| e.file_name().to_string_lossy().starts_with("wal-"));
    let one = logs.next().expect("a log file");
    let more = logs.next().map(|e| e.file_name());
    assert_eq!(more, None, "premise: one log file, beside {one:?}");
    (one.file_name(), std::os::unix::fs::DirEntryExt::ino(&one))
}

/// This process's mappings of the log files at `d`, those since removed among
/// them, each as `/proc/self/maps` has it.
#[cfg(target_os = "linux")]
fn log_maps(d: &Path) -> Vec<String> {
    let under = std::fs::canonicalize(d).unwrap().join("wal-");
    let under = under.to_string_lossy();
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let ours = |l: &&str| common::maps_path(l).is_some_and(|p| p.starts_with(&*under));
    maps.lines().filter(ours).map(str::to_owned).collect()
}

/// What a process holds of the log its open found goes with the flush that has
/// the records in a segment: the mappings they are read through, and the pages
/// of them that are the process's own until a sync has asked the device for them.
#[cfg(target_os = "linux")]
#[test]
fn a_flush_lets_go_of_the_log_the_open_found() {
    for sync in [SyncPolicy::EveryN(u32::MAX), SyncPolicy::Explicit] {
        for &open_in_doubt in common::doubts() {
            let tag = &format!("{sync:?}, in doubt {open_in_doubt}");
            let d = scratch("found-flushed");
            let o = common::files(Options {
                sync,
                open_in_doubt,
                direct_ingest: false,
                wal_hold_bytes: 1 << 10,
                ..base()
            });
            let mut m = Model::default();
            let mut db = Db::create(&d, o.clone()).unwrap();
            // A sync amid them, behind which the pages are the file's to the open.
            for (n, i) in mixed(2_000).enumerate() {
                m.append(&mut db, &key(i), &[b'f'; 100]);
                if n == 1_000 {
                    db.sync().unwrap();
                }
            }
            db.commit().unwrap();
            db.crash();
            let mut db = Db::open(&d, served(&o)).unwrap();
            let c = db.seal_waits();
            let stood = (c.found_logs, c.doubted);
            assert_eq!(stood, (1, open_in_doubt.into()), "premise: {tag}");
            assert!(!log_maps(&d).is_empty(), "premise: mapped, {tag}");
            db.flush().unwrap();
            db.settle().unwrap();
            m.check_both(&db, tag);
            assert_eq!(log_maps(&d), Vec::<String>::new(), "{tag}");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The pages of the log files at `d` that this process has mapped, taken from
/// it as the kernel takes them where memory is short.
#[cfg(target_os = "linux")]
fn let_go(d: &Path) {
    let mut some = 0;
    for l in log_maps(d) {
        let (a, b) = l.split(' ').next().unwrap().split_once('-').unwrap();
        let [a, b] = [a, b].map(|x| usize::from_str_radix(x, 16).unwrap());
        // SAFETY: a mapping of a file, shared, whose pages the file has.
        let r = unsafe { libc::madvise(a as *mut libc::c_void, b - a, libc::MADV_DONTNEED) };
        assert_eq!(r, 0, "{l}: {}", std::io::Error::last_os_error());
        some += 1;
    }
    assert!(some > 0, "premise: a log file mapped");
}

/// The files a rotation by size closes hold commits of the live table, which
/// the seal of the found log's table neither holds nor covers: handed over
/// alone, where a commit finds a seal due that the found log is most of, it
/// retires none of them, and a crash past its landing loses no commit. The
/// found file goes with the seal where this life's commits begin in the next,
/// behind an end the crash tore, and stays where they go on in it, behind what
/// a sync had covered.
#[test]
fn the_found_logs_seal_alone_retires_no_file_of_this_lifes() {
    for torn in [false, true] {
        let d = scratch(&format!("found-alone-{torn}"));
        let o = common::files(Options {
            direct_ingest: false,
            ..base()
        });
        let mut m = Model::default();
        let mut db = Db::create(&d, o.clone()).unwrap();
        for i in mixed(4_000) {
            m.append(&mut db, &key(i), &[b's'; 100]);
        }
        db.flush().unwrap();
        for i in mixed(500) {
            m.append(&mut db, &key(i), &[b'f'; 100]);
        }
        db.commit().unwrap();
        db.sync().unwrap();
        db.crash();
        if torn {
            let entries = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().path());
            let is_log = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().starts_with("wal-");
            let last = entries.filter(is_log).max().unwrap();
            let mut f = std::fs::OpenOptions::new().append(true).open(last).unwrap();
            std::io::Write::write_all(&mut f, &[0x5a; 100]).unwrap();
        }
        // A quarter of what is sealed stands unsealed before a seal is due,
        // and a file of the log is closed at a small part of that.
        let small = Options {
            seal_bytes: 8 << 10,
            seal_max_pct: 0,
            l0_trigger: 1,
            ..served(&o)
        };
        let mut db = Db::open(&d, small).unwrap();
        assert_eq!(db.seal_waits().found_logs, 1, "premise: served");
        db.hold_seal_landing(true);
        let mut n = 0;
        while !db.in_flight().0 {
            m.append(&mut db, &key(10_000 + n), &[b'l'; 100]);
            db.commit().unwrap();
            n += 1;
            assert!(n < 2_000, "no seal due");
        }
        let stood = logs(&d);
        assert!(stood > 4, "premise: files closed by size, {stood} in all");
        db.hold_seal_landing(false);
        db.settle().unwrap();
        assert_eq!(db.frozen_tables(), 0, "premise: landed");
        assert!(
            db.unsealed_keys() >= n as usize,
            "premise: this life's own table goes on, {} keys of {n}",
            db.unsealed_keys()
        );
        m.check_both(&db, "past the found log's landing");
        db.crash();
        for (how, o) in [("served", served(&o)), ("laid", laid(o.clone()))] {
            let c = copied(&d, &format!("found-alone-{torn}-{how}"));
            let db = Db::open(&c, o).unwrap();
            m.check_both(&db, &format!("after the crash, {how}, torn {torn}"));
            drop(db);
            let _ = std::fs::remove_dir_all(&c);
        }
        let left = logs(&d);
        assert_eq!(left, stood - usize::from(torn), "of {stood}, torn {torn}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Keys of many records each, in no order, among them deletes with values
/// after: a cursor and a walk in pages come to each key once, whatever of
/// its records a window or a page ends at (`Model::check`).
#[test]
fn a_found_log_of_many_records_a_key_is_walked_a_key_at_a_time() {
    let d = scratch("found-many");
    let mut m = Model::default();
    let mut db = Db::create(&d, base()).unwrap();
    for i in mixed(12_000) {
        let k = key(i % 60);
        if i % 97 == 0 {
            m.delete(&mut db, &k);
        }
        m.append(&mut db, &k, format!("the {i}th").as_bytes());
        if i % 50 == 0 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.crash();
    let mut db = Db::open(&d, served(&base())).unwrap();
    assert_eq!(db.seal_waits().found_logs, 1, "premise: served");
    m.check_both(&db, "as found");
    for i in (0..60).step_by(7) {
        m.delete(&mut db, &key(i));
        m.append(&mut db, &key(i + 1), b"of this life");
    }
    db.commit().unwrap();
    m.check_both(&db, "under this life's writes");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store whose segment work is its writer's own
/// (`Options::publish_in_background`) serves the log it finds as well: its
/// open hands no seal over, and the next one, made and landed in the writer's
/// call, takes the found log's table first.
#[test]
fn a_store_that_seals_in_its_writers_calls_serves_the_log_it_finds() {
    let o = Options {
        publish_in_background: false,
        ..base()
    };
    let d = scratch("found-inline");
    let mut m = Model::default();
    let mut db = Db::create(&d, o.clone()).unwrap();
    layered(&mut db, &mut m);
    db.crash();
    for life in ["one", "two", "three"] {
        let mut db = Db::open(&d, served(&o)).unwrap();
        assert_eq!(db.seal_waits().found_logs, 1, "life {life}: served");
        assert_eq!(db.frozen_tables(), 1, "life {life}: not sealed");
        m.check_both(&db, &format!("life {life}"));
        second_life(&mut db, &mut m, life);
        if life == "two" {
            db.seal().unwrap();
            db.settle().unwrap();
            assert_eq!(db.frozen_tables(), 0, "life {life}: both landed");
            m.check_both(&db, &format!("life {life}, sealed"));
            second_life(&mut db, &mut m, "two again");
        }
        db.crash();
    }
    let mut db = Db::open(&d, laid(o)).unwrap();
    m.check_both(&db, "laid");
    db.flush().unwrap();
    m.check_both(&db, "flushed");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A batch whose put overwrote in place (`Options::put_in_place`) is dropped
/// over the found log's table, and past that table's landing: the live table
/// is made again from the log, from where this life's own records begin in
/// it. From any place before, the values the found log holds would be made
/// again in it and stand twice, and past the next seal for good.
#[test]
fn a_batch_dropped_in_place_over_a_found_log_leaves_each_value_once() {
    let o = Options {
        sync: SyncPolicy::Explicit,
        put_in_place: true,
        scan_block_cache: false,
        upkeep: Upkeep::Inline,
        direct_ingest: false,
        ..base()
    };
    for (how, next) in [("served", served(&o)), ("laid", laid(o.clone()))] {
        for landed in [false, true] {
            let state = format!("{how}, landed: {landed}");
            let d = scratch("found-in-place");
            let mut m = Model::default();
            let mut db = Db::create(&d, o.clone()).unwrap();
            for i in 0..50 {
                m.append(&mut db, b"counter", format!("n{i}").as_bytes());
                m.append(&mut db, &key(i), b"value");
                db.commit().unwrap();
            }
            db.sync().unwrap();
            db.crash();
            let mut db = Db::open(&d, next.clone()).unwrap();
            let found = db.seal_waits().found_logs;
            assert_eq!(found, u64::from(how == "served"), "{state}: premise");
            if landed {
                m.append(&mut db, b"counter", b"before the landing");
                db.commit().unwrap();
                db.seal().unwrap();
                db.settle().unwrap();
                assert_eq!(db.unsealed_keys(), 0, "{state}: premise: landed");
            }
            m.put(&mut db, &key(7), b"first");
            db.commit().unwrap();
            let at = db.puts_in_place();
            db.put(&key(7), b"never");
            assert_eq!(db.puts_in_place(), at + 1, "{state}: premise: in place");
            db.rollback().unwrap();
            m.check_both(&db, &format!("{state}: dropped"));
            db.flush().unwrap();
            db.close().unwrap();
            let db = Db::open(&d, laid(o.clone())).unwrap();
            m.check_both(&db, &format!("{state}: sealed and opened again"));
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A short scan of a store over a found log takes its window from the notes
/// and leaves the table's whole order untaken, and so does the commit behind
/// it, which files nothing for a scan that filed nothing: the next short scan
/// takes a window again.
#[test]
fn a_commit_behind_a_window_takes_no_order_of_the_found_table() {
    let d = scratch("found-window-commit");
    let mut m = Model::default();
    let mut db = Db::create(&d, base()).unwrap();
    layered(&mut db, &mut m);
    db.crash();
    let mut db = Db::open(&d, served(&base())).unwrap();
    let h = db.reader().unwrap();
    for i in 0..4u32 {
        let had = db.seal_waits().windowed_scans;
        for r in [&*db, &h] {
            let mut n = 0;
            r.scan(&key(i * 200), 10, kv(&mut |_, _| n += 1)).unwrap();
            assert!(n >= 10, "ten keys and their values");
        }
        let took = db.seal_waits().windowed_scans - had;
        assert_eq!(took, 2, "commit {i}: the writer's scan and a handle's");
        m.put(&mut db, &key(i * 200 + 3), b"between scans");
        db.commit().unwrap();
    }
    m.check_both(&db, "after them");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the windows of a found table go through is bounded by what taking its
/// order once does, the entries of the tables frozen over it counted, which
/// each window goes through whole.
#[test]
fn windows_over_a_second_frozen_table_are_as_few_as_its_entries_make_them() {
    const N: u32 = 4_000;
    let d = scratch("found-window-bound");
    let mut db = Db::create(&d, base()).unwrap();
    for i in mixed(N) {
        db.append(&key(i), b"log");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    db.crash();
    let mut db = Db::open(&d, served(&base())).unwrap();
    db.hold_seal_landing(true);
    for i in mixed(N) {
        db.append(&key(i), b"life");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 2, "premise: a table over the found one");
    for i in 0..300u32 {
        let mut n = 0;
        db.reader()
            .unwrap()
            .scan(&key(i * 9), 10, kv(&mut |_, _| n += 1))
            .unwrap();
        assert_eq!(n, 20, "ten keys, a value from each table");
    }
    let windows = db.seal_waits().windowed_scans;
    assert!(
        (1..=9).contains(&windows),
        "{windows} windows, each through the second table's {N} entries, where the found table \
         has as many records and its order is taken past eight times those"
    );
    db.hold_seal_landing(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A window is taken from the tables as they stand, and read through a view
/// that may move under the scan, as every view of a table that handles write
/// does. Here most of the first keys hold nothing, and the callback deletes
/// the last five the window was to answer from; the scan goes on past the
/// window's end for the keys it is short of, and hands over none whose delete
/// in the found log the window had no room to say. A `Dirty` handle's scan is
/// of the moment it began in: the deletes come after, and it answers the five.
#[test]
fn a_scan_whose_keys_are_deleted_under_it_goes_on_past_its_window() {
    let made = scratch("found-window-end");
    let mut db = Db::create(&made, base()).unwrap();
    for i in 0..2_000 {
        db.append(&key(i), b"below");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for i in 0..2_000 {
        if i < 38 && i % 19 < 14 || (38..46).contains(&i) {
            db.delete(&key(i));
        } else {
            db.put(&key(i), b"log");
        }
    }
    db.commit().unwrap();
    db.sync().unwrap();
    db.crash();
    let merged = Options {
        scan_block_cache: false,
        ..base()
    };
    // A store whose live table its handles write.
    let shared = Options {
        sync: SyncPolicy::Explicit,
        held_frames: false,
        share_on_write: true,
        shared_writers: true,
        upkeep: Upkeep::Inline,
        direct_ingest: false,
        ..merged.clone()
    };
    for (what, o, own) in [
        ("a dirty handle's", &merged, false),
        ("a handle's beside another's deletes", &shared, false),
        ("the writer's beside a handle's deletes", &shared, true),
    ] {
        for (how, next) in [("served", served(o)), ("laid", laid(o.clone()))] {
            let d = copied(&made, "found-window-end-copy");
            let mut db = Db::open(&d, next).unwrap();
            let (r, w) = (db.reader().unwrap(), db.reader().unwrap());
            for i in 33..38 {
                match o.shared_writers {
                    true => assert!(w.append(&key(i), b"life").unwrap()),
                    false => db.append(&key(i), b"life"),
                }
            }
            db.commit().unwrap();
            if !o.shared_writers {
                r.set_isolation(Isolation::Dirty);
            }
            let mut got: Vec<Vec<u8>> = Vec::new();
            let mut each = |db: Option<&mut Db>, k: &[u8]| {
                if got.is_empty() {
                    match db {
                        Some(db) => (33..38).for_each(|i| db.delete(&key(i))),
                        None => (33..38).for_each(|i| assert!(w.delete(&key(i)).unwrap())),
                    }
                }
                got.push(k.to_vec());
            };
            let n = match (own, o.shared_writers) {
                (true, _) => db.scan(b"", 10, kv(&mut |k, _| each(None, k))),
                (_, true) => r.scan(b"", 10, kv(&mut |k, _| each(None, k))),
                _ => r.scan(b"", 10, kv(&mut |k, _| each(Some(&mut db), k))),
            };
            assert_eq!(n.unwrap(), 10, "{what} scan, {how}");
            let want: Vec<Vec<u8>> = match o.shared_writers {
                true => (14..19).chain(46..51).map(key).collect(),
                // Each of the five once for the log's value and once for this
                // life's.
                false => (14..19)
                    .chain((33..38).flat_map(|i| [i, i]))
                    .map(key)
                    .collect(),
            };
            assert_eq!(got, want, "{what} scan, {how}");
            assert_eq!(
                db.seal_waits().windowed_scans,
                u64::from(how == "served"),
                "{what} scan, {how}: premise: a window"
            );
            drop((r, w));
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    let _ = std::fs::remove_dir_all(&made);
}

/// Handles on threads of their own read and scan a store from its open on,
/// while the writer commits over the found log, its seal lands and its
/// segments are merged: every answer over the keys nobody writes again is
/// the model's.
#[test]
fn handles_read_a_found_log_through_its_seals_landing() {
    let d = scratch("found-threads");
    let o = base();
    let mut m = Model::default();
    let mut db = Db::create(&d, o.clone()).unwrap();
    layered(&mut db, &mut m);
    db.crash();
    let mut db = Db::open(&d, served(&o)).unwrap();
    assert_eq!(db.seal_waits().found_logs, 1, "premise: served");
    let still: Vec<(Vec<u8>, Vec<Vec<u8>>)> =
        m.0.iter()
            .filter(|(k, _)| k.starts_with(b"k"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let passes = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for t in 0..3usize {
            let r = db.reader().unwrap();
            let (still, stop, passes) = (&still, &stop, &passes);
            s.spawn(move || {
                let live: Vec<_> = still.iter().filter(|(_, v)| !v.is_empty()).collect();
                let mut at = t * 331;
                while !stop.load(std::sync::atomic::Ordering::Acquire) {
                    at = (at * 31 + 7) % still.len();
                    let (k, want) = &still[at];
                    let mut got = Vec::new();
                    r.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
                    assert!(&got == want, "a read beside the landing");
                    let i = live.partition_point(|(x, _)| x < k);
                    let limit = [1, 5, 30, 400][at % 4];
                    // The keys nobody writes again end at the last of them.
                    let want: Vec<_> = live[i..]
                        .iter()
                        .take(limit)
                        .flat_map(|(k, vs)| vs.iter().map(move |v| (k, v)))
                        .collect();
                    let mut n = 0;
                    r.scan(
                        k,
                        limit,
                        kv(&mut |k, v| {
                            if k.starts_with(b"k") {
                                assert!(
                                    want.get(n).is_some_and(|w| w.0 == k && w.1 == v),
                                    "a scan beside the landing"
                                );
                                n += 1;
                            }
                        }),
                    )
                    .unwrap();
                    assert_eq!(n, want.len(), "a scan beside the landing");
                    passes.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                }
            });
        }
        let mut step = |what: &str, f: &mut dyn FnMut(&mut Db)| {
            let base = passes.load(std::sync::atomic::Ordering::Acquire);
            f(&mut db);
            wait_for(what, || {
                passes.load(std::sync::atomic::Ordering::Acquire) > base + 60
            });
        };
        step("reads of the table as it stands", &mut |_| {});
        step("reads beside commits", &mut |db| {
            for i in 0..500u32 {
                db.append(format!("own {i}").as_bytes(), b"v");
                db.commit().unwrap();
            }
        });
        step("reads beside the landing", &mut |db| {
            db.seal().unwrap();
            db.settle().unwrap();
            assert_eq!(db.frozen_tables(), 0, "the log's table landed");
        });
        step("reads beside a flush", &mut |db| db.flush().unwrap());
        stop.store(true, std::sync::atomic::Ordering::Release);
    });
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The switch's count (`common::found_log_bytes`): a store built on
/// `common::options` serves the log it finds exactly where the switch says,
/// so that the `found` group's green over the tests is read after a count
/// that their opens did. The group asks for this test by name
/// (`scripts/check.sh found`).
#[test]
fn the_stores_here_serve_the_log_they_find_under_the_switch() {
    common::serves_the_log_it_finds_under_the_switch("found-switch", &common::options());
}
