//! What a handle answers as its caller moves it about: calls made through
//! it from inside its own callbacks, and its isolation changed between
//! reads and inside them.
//!
//! A read lends its callback each value in place, and a caller that layers
//! one query on another reads again from inside the callback: a scan for
//! each key of a scan, a point read for each value, a snapshot taken half
//! way. Every such call here is held to the same call made outside any
//! callback, through a second handle that has never been inside one, and
//! the call it was made inside is held to the same: over stores with
//! nothing sealed, with everything sealed, with unsealed writes and deletes
//! over sealed keys, with several seals and partitions, with and without
//! the scan's block cache, through a handle under each isolation and
//! through the writer's own.

mod common;
use common::{kv, vf};
use supdb::{Db, Isolation, Options, Reader};

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// One call of a handle and what it answered, for comparing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    Scan(usize, Rows),
    Page(usize, Option<Vec<u8>>, Rows),
    Read(u64, Vec<Vec<u8>>),
    Count(u64),
}

/// A call to make: each a read a caller makes through a handle.
#[derive(Clone, Debug)]
enum Call {
    Scan(Vec<u8>, usize),
    Page(Vec<u8>, usize),
    Cursor(Vec<u8>, usize),
    Read(Vec<u8>),
    Count(Vec<u8>),
}

impl Call {
    /// The call made, with `inside` run at the callback invocations `at`
    /// names (every one where `at` is `None`), counted from zero. A cursor
    /// has no callback: `inside` runs between two of its values, while it
    /// stands.
    fn run(&self, r: &Reader, at: Option<&[usize]>, inside: &mut dyn FnMut()) -> Answer {
        let mut n = 0usize;
        let mut step = |inside: &mut dyn FnMut()| {
            if at.is_none_or(|at| at.contains(&n)) {
                inside();
            }
            n += 1;
        };
        match self {
            Call::Scan(from, limit) => {
                let mut rows = Rows::new();
                let keys = r
                    .scan(
                        from,
                        *limit,
                        kv(&mut |k, v| {
                            // Copied first: what the callback is lent is
                            // read before anything is called from inside it
                            // and again after.
                            let (k0, v0) = (k.to_vec(), v.to_vec());
                            step(inside);
                            assert!(k == k0 && v == v0, "the bytes lent moved under a call");
                            rows.push((k0, v0));
                        }),
                    )
                    .expect("scan");
                Answer::Scan(keys, rows)
            }
            Call::Page(from, limit) => {
                let mut rows = Rows::new();
                let page = r
                    .scan_page(
                        from,
                        *limit,
                        kv(&mut |k, v| {
                            let (k0, v0) = (k.to_vec(), v.to_vec());
                            step(inside);
                            assert!(k == k0 && v == v0, "the bytes lent moved under a call");
                            rows.push((k0, v0));
                        }),
                    )
                    .expect("scan_page");
                Answer::Page(page.keys, page.next, rows)
            }
            Call::Cursor(from, limit) => {
                let mut rows = Rows::new();
                let mut keys = 0usize;
                let mut c = r.cursor(from, *limit);
                while let Some((k, v)) = c.next_value().expect("cursor") {
                    if rows.last().is_none_or(|(last, _)| last != k) {
                        keys += 1;
                    }
                    rows.push((k.to_vec(), v.to_vec()));
                    step(inside);
                }
                Answer::Scan(keys, rows)
            }
            Call::Read(key) => {
                let mut values = Vec::new();
                let n = r
                    .read_all(
                        key,
                        vf(&mut |v| {
                            let v0 = v.to_vec();
                            step(inside);
                            assert!(v == v0, "the bytes lent moved under a call");
                            values.push(v0);
                        }),
                    )
                    .expect("read_all");
                Answer::Read(n, values)
            }
            Call::Count(key) => Answer::Count(r.count(key).expect("count")),
        }
    }

    /// The call made with nothing inside it.
    fn plain(&self, r: &Reader) -> Answer {
        self.run(r, Some(&[]), &mut || {})
    }

    /// What a cursor answers is a scan's answer.
    fn expect(&self, model: &Reader) -> Answer {
        match self {
            Call::Cursor(from, limit) => Call::Scan(from.clone(), *limit).plain(model),
            c => c.plain(model),
        }
    }
}

/// Two answers held equal, with the first difference said and not both
/// answers whole.
#[track_caller]
fn same(got: &Answer, want: &Answer, what: &str) {
    if got == want {
        return;
    }
    let rows = |a: &Answer| match a {
        Answer::Scan(n, rows) | Answer::Page(n, _, rows) => (*n as u64, rows.clone()),
        Answer::Read(n, values) => (*n, values.iter().map(|v| (Vec::new(), v.clone())).collect()),
        Answer::Count(n) => (*n, Vec::new()),
    };
    let ((gn, g), (wn, w)) = (rows(got), rows(want));
    let at = g
        .iter()
        .zip(&w)
        .position(|(a, b)| a != b)
        .unwrap_or(g.len().min(w.len()));
    let show = |r: Option<&(Vec<u8>, Vec<u8>)>| {
        r.map(|(k, v)| {
            let v = &v[..v.len().min(24)];
            format!(
                "{} = {}",
                String::from_utf8_lossy(k),
                String::from_utf8_lossy(v).escape_debug()
            )
        })
    };
    panic!(
        "{what}: answered {gn} with {} values where {wn} with {} were due; the first difference \
         at value {at}: {:?} for {:?}",
        g.len(),
        w.len(),
        show(g.get(at)),
        show(w.get(at)),
    );
}

fn key(i: usize) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

/// A store's shape: what is written, and what is sealed of it.
struct Shape {
    name: &'static str,
    keys: usize,
    /// Seals made, each after a round of appends to every key.
    seals: usize,
    /// A round of appends over the seals, committed and not sealed.
    unsealed: bool,
    /// Deletes and puts over some keys, committed, after everything else.
    deletes: bool,
    /// Appends staged and not committed, which a handle under `Dirty` and
    /// the writer's own read.
    staged: bool,
    cache: bool,
    /// Seals and partitions of a few tens of kilobytes, so that the keys
    /// lie in several partitions with pieces over them.
    small: bool,
}

const SHAPES: &[Shape] = &[
    Shape {
        name: "unsealed",
        keys: 300,
        seals: 0,
        unsealed: true,
        deletes: false,
        staged: false,
        cache: true,
        small: false,
    },
    Shape {
        name: "sealed",
        keys: 300,
        seals: 1,
        unsealed: false,
        deletes: false,
        staged: false,
        cache: true,
        small: false,
    },
    Shape {
        name: "unsealed over sealed",
        keys: 300,
        seals: 1,
        unsealed: true,
        deletes: false,
        staged: false,
        cache: true,
        small: false,
    },
    Shape {
        name: "deletes over sealed",
        keys: 300,
        seals: 1,
        unsealed: true,
        deletes: true,
        staged: false,
        cache: true,
        small: false,
    },
    Shape {
        name: "three seals",
        keys: 300,
        seals: 3,
        unsealed: true,
        deletes: true,
        staged: false,
        cache: true,
        small: false,
    },
    Shape {
        name: "staged over sealed",
        keys: 300,
        seals: 1,
        unsealed: true,
        deletes: true,
        staged: true,
        cache: true,
        small: false,
    },
    Shape {
        name: "no block cache",
        keys: 300,
        seals: 1,
        unsealed: true,
        deletes: true,
        staged: true,
        cache: false,
        small: false,
    },
    Shape {
        name: "partitions and pieces",
        keys: 2500,
        seals: 4,
        unsealed: true,
        deletes: true,
        staged: true,
        cache: true,
        small: true,
    },
    Shape {
        name: "unsealed, no block cache",
        keys: 300,
        seals: 0,
        unsealed: true,
        deletes: true,
        staged: false,
        cache: false,
        small: false,
    },
];

/// The shapes.
fn shapes() -> impl Iterator<Item = &'static Shape> {
    SHAPES.iter()
}

impl Shape {
    fn build(&self, tag: &str) -> Db {
        let dir = common::scratch(&format!(
            "handle-{tag}-{}",
            self.name.replace([' ', ','], "-")
        ));
        let mut opts = Options {
            scan_block_cache: self.cache,
            ..common::options()
        };
        if self.small {
            opts = Options {
                seal_bytes: 48 << 10,
                partition_bytes: Some(48 << 10),
                l0_trigger: 2,
                ..opts
            };
        }
        let mut db = Db::create(&dir, opts).expect("create");
        let mut round = 0usize;
        let mut append = |db: &mut Db| {
            for i in 0..self.keys {
                // Values of several lengths, some long enough to lie in a
                // block and not in the key's record.
                let len = 3 + (i * 7 + round * 13) % 40 + if i % 31 == 0 { 600 } else { 0 };
                let v: Vec<u8> = (0..len).map(|j| (i + round * 5 + j) as u8).collect();
                db.append(&key(i), &v);
            }
            round += 1;
        };
        for _ in 0..self.seals {
            append(&mut db);
            db.commit().expect("commit");
            db.flush().expect("flush");
        }
        if self.unsealed {
            append(&mut db);
            db.commit().expect("commit");
        }
        if self.deletes {
            for i in (0..self.keys).step_by(7) {
                db.delete(&key(i));
            }
            for i in (3..self.keys).step_by(11) {
                db.put(&key(i), b"put over");
            }
            db.commit().expect("commit");
        }
        if self.staged {
            for i in (1..self.keys).step_by(5) {
                db.append(&key(i), b"staged");
            }
            db.append(b"k99999-staged-alone", b"staged");
        }
        db
    }
}

/// The calls made inside and outside: scans from the start, from a key,
/// from past the end, of a few keys and of every key; a page; a cursor; a
/// point read of a key with several values, of a deleted one, of one that
/// is not there; a count.
fn calls(keys: usize) -> Vec<Call> {
    vec![
        Call::Scan(b"".to_vec(), 9),
        Call::Scan(key(keys / 2), 5),
        Call::Scan(b"".to_vec(), usize::MAX),
        Call::Scan(key(keys - 2), 7),
        Call::Scan(b"z".to_vec(), 3),
        Call::Page(key(70), 66),
        Call::Cursor(key(3), 40),
        // Of several pages where the store has the keys for them: between
        // two of them it rests.
        Call::Cursor(b"".to_vec(), usize::MAX),
        Call::Read(key(1)),
        Call::Read(key(7)),
        Call::Read(key(31)),
        Call::Read(b"absent".to_vec()),
        Call::Count(key(6)),
    ]
}

/// The handles a store is read through: a reader under each isolation, and
/// the writer's own.
fn handles(db: &Db) -> Vec<(&'static str, Reader)> {
    let make = |isolation| {
        let r = db.reader().expect("a handle");
        r.set_isolation(isolation);
        r
    };
    vec![
        ("latest", make(Isolation::Latest)),
        ("snapshot", make(Isolation::Snapshot)),
        ("dirty", make(Isolation::Dirty)),
    ]
}

/// The invocations of a callback a call is nested at: the first, a few
/// early ones, the middle and the last.
fn places(outer: &Answer) -> Vec<usize> {
    let n = match outer {
        Answer::Scan(_, rows) | Answer::Page(_, _, rows) => rows.len(),
        Answer::Read(_, values) => values.len(),
        Answer::Count(_) => 0,
    };
    let mut at: Vec<usize> = [0, 1, 2, 5, n / 2, n.saturating_sub(1)]
        .into_iter()
        .filter(|&i| i < n)
        .collect();
    at.sort_unstable();
    at.dedup();
    at
}

/// Every call made from inside every call's callback, through one handle,
/// answers what the same call answers outside, and so does the call it was
/// made inside.
///
/// A scan from inside a scan's callback stopped the process: the scan
/// holds its handle's table of the partition it walks and its snapshot of
/// the unsealed keys for the length of the walk, and the scan inside asked
/// for the same table ("RefCell already borrowed").
#[test]
fn a_call_inside_a_callback_answers_as_it_does_outside() {
    for shape in shapes() {
        let db = shape.build("calls");
        let calls = calls(shape.keys);
        let models = handles(&db);
        let mut readers = handles(&db);
        // The writer's own handle beside the three, held to a reader under
        // `Dirty`, which reads what it reads.
        let writers: &Reader = &db;
        let mut all: Vec<(&str, &Reader, &Reader)> = Vec::new();
        for ((name, r), (_, model)) in readers.iter_mut().zip(&models) {
            all.push((name, r, model));
        }
        all.push(("the writer's", writers, &models[2].1));
        for (name, r, model) in all {
            for outer in &calls {
                let want_outer = outer.expect(model);
                let at = places(&want_outer);
                for inner in &calls {
                    let want_inner = inner.expect(model);
                    let what = format!("{}, {name}: {inner:?} inside {outer:?}", shape.name);
                    let mut made = 0usize;
                    let got = outer.run(r, Some(&at), &mut || {
                        made += 1;
                        same(
                            &inner.plain(r),
                            &want_inner,
                            &format!("{what}: the call inside"),
                        );
                    });
                    same(&got, &want_outer, &format!("{what}: the call outside"));
                    assert_eq!(made, at.len(), "{what}: the calls made inside");
                    // And after it, the handle answers as before.
                    same(
                        &inner.plain(r),
                        &want_inner,
                        &format!("{what}: the call after"),
                    );
                }
            }
            // Three deep: a call inside a call inside a call, at their
            // first invocations.
            for (a, b, c) in [
                (0, 1, 2),
                (2, 0, 7),
                (5, 6, 0),
                (7, 2, 5),
                (6, 5, 1),
                (0, 0, 0),
            ] {
                let (a, b, c) = (&calls[a], &calls[b], &calls[c]);
                let what = format!("{}, {name}: {c:?} inside {b:?} inside {a:?}", shape.name);
                let (want_a, want_b, want_c) = (a.expect(model), b.expect(model), c.expect(model));
                let got = a.run(r, Some(&[0, 1]), &mut || {
                    let got = b.run(r, Some(&[0, 3]), &mut || {
                        same(&c.plain(r), &want_c, &format!("{what}: the innermost"));
                    });
                    same(&got, &want_b, &format!("{what}: the middle"));
                });
                same(&got, &want_a, &format!("{what}: the outermost"));
            }
        }
    }
}

/// What a store holds, read through a handle made for the reading and
/// under `isolation`, outside any callback: every key and value, in order.
fn whole(db: &Db, isolation: Isolation) -> Answer {
    let r = db.reader().expect("a handle");
    r.set_isolation(isolation);
    Call::Scan(b"".to_vec(), usize::MAX).plain(&r)
}

/// A round of writes over a store, committed: appends to some keys, a
/// delete of others, new keys, each saying which round wrote it.
fn write_round(db: &mut Db, keys: usize, round: usize, seal: bool) {
    for i in (round % 3..keys).step_by(3) {
        db.append(&key(i), format!("round {round}").as_bytes());
    }
    for i in (round % 13..keys).step_by(13) {
        db.delete(&key(i));
    }
    db.append(format!("k{:05}-new-{round}", 17 * round).as_bytes(), b"new");
    db.commit().expect("commit");
    if seal {
        db.flush().expect("flush");
    }
}

/// A handle that has read under `Dirty` and is set back under a commit
/// reads no staged write: not under `Latest`, not under a snapshot, by a
/// scan or by a point read, and reads the staged writes again under
/// `Dirty`.
///
/// A scan under `Dirty` reads the log to its end and builds the handle's
/// snapshot and its block cache's forms from what it read. Set back to
/// `Latest`, the handle read the log only as far as the last commit, found
/// nothing new there, and scanned the forms it had: the writer's staged
/// values, answered as committed, in every store with a sealed partition
/// and the block cache on.
#[test]
fn a_handle_set_back_from_dirty_reads_no_staged_write() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    for shape in shapes().filter(|s| !s.staged) {
        for seal in [false, true] {
            let mut db = shape.build("dirty");
            let what = format!("{}, sealing {seal}", shape.name);
            write_round(&mut db, shape.keys, 1, seal);
            let r = db.reader().expect("a handle");
            let committed = whole(&db, Isolation::Latest);
            same(
                &all.plain(&r),
                &committed,
                &format!("{what}: before anything is staged"),
            );
            // Staged: an append to a key, a new key, a delete, a put.
            db.append(&key(2), b"staged");
            db.append(b"k00002-staged-alone", b"staged");
            db.delete(&key(4));
            db.put(&key(5), b"staged put");
            let dirty = whole(&db, Isolation::Dirty);
            assert_ne!(dirty, committed, "{what}: nothing is staged");
            let points = [key(2), b"k00002-staged-alone".to_vec(), key(4), key(5)];
            let point = |isolation| -> Vec<Answer> {
                let model = db.reader().expect("a handle");
                model.set_isolation(isolation);
                points
                    .iter()
                    .map(|k| Call::Read(k.clone()).plain(&model))
                    .collect()
            };
            let read = |r: &Reader| -> Vec<Answer> {
                points
                    .iter()
                    .map(|k| Call::Read(k.clone()).plain(r))
                    .collect()
            };
            for round in 0..2 {
                let what = format!("{what}, round {round}");
                r.set_isolation(Isolation::Dirty);
                same(&all.plain(&r), &dirty, &format!("{what}: under dirty"));
                assert_eq!(
                    read(&r),
                    point(Isolation::Dirty),
                    "{what}: points under dirty"
                );
                r.set_isolation(Isolation::Latest);
                same(
                    &all.plain(&r),
                    &committed,
                    &format!("{what}: latest after dirty"),
                );
                assert_eq!(
                    read(&r),
                    point(Isolation::Latest),
                    "{what}: points under latest"
                );
                r.set_isolation(Isolation::Dirty);
                same(&all.plain(&r), &dirty, &format!("{what}: dirty again"));
                r.set_isolation(Isolation::Snapshot);
                same(
                    &all.plain(&r),
                    &committed,
                    &format!("{what}: a snapshot after dirty"),
                );
                assert_eq!(
                    read(&r),
                    point(Isolation::Latest),
                    "{what}: points under a snapshot"
                );
                r.release();
            }
            // And once the writer commits, what was staged is read.
            db.commit().expect("commit");
            same(&all.plain(&r), &dirty, &format!("{what}: committed"));
        }
    }
}
