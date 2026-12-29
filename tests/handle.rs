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
//! the scan's block cache, under a cipher where the library has one,
//! through a handle under each isolation and through the writer's own.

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
    /// Under a cipher, where the library is built with one.
    cipher: bool,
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
        cipher: false,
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
        cipher: false,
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
        cipher: false,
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
        cipher: false,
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
        cipher: false,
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
        cipher: false,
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
        cipher: false,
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
        cipher: false,
    },
    Shape {
        name: "under a cipher",
        keys: 300,
        seals: 2,
        unsealed: true,
        deletes: true,
        staged: true,
        cache: true,
        small: false,
        cipher: true,
    },
    Shape {
        name: "under a cipher, partitions and pieces",
        keys: 2500,
        seals: 4,
        unsealed: true,
        deletes: true,
        staged: false,
        cache: true,
        small: true,
        cipher: true,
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
        cipher: false,
    },
];

/// The shapes the library as built can make: those under a cipher only
/// where it has one, which is on Linux.
fn shapes() -> impl Iterator<Item = &'static Shape> {
    SHAPES
        .iter()
        .filter(|s| !s.cipher || cfg!(all(feature = "cipher", target_os = "linux")))
}

#[cfg(all(feature = "cipher", target_os = "linux"))]
fn under_a_cipher(o: Options) -> Options {
    let cipher = supdb::StoreCipher::new(common::Gcm::new(&[7; 32]), common::Gcm::new)
        .key_id(7)
        // A cache smaller than the store, so that what a read is lent is
        // given back under the reads after it.
        .cache_bytes(64 << 10);
    Options {
        encryption: supdb::Encryption::Cipher(cipher),
        ..o
    }
}

#[cfg(not(all(feature = "cipher", target_os = "linux")))]
fn under_a_cipher(o: Options) -> Options {
    o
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
        if self.cipher {
            opts = under_a_cipher(opts);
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

/// A handle made, and the state of the block a key is in asked, inside every
/// callback of the store's own reads: the handle reads what the store holds,
/// and the state is answered, or is none where the walk the callback is of
/// has the block's table in hand. The read goes on as it would have.
#[test]
fn a_handle_is_made_and_a_block_is_asked_after_inside_the_stores_callbacks() {
    for shape in shapes() {
        let db = shape.build("made-inside");
        let all = Call::Scan(b"".to_vec(), usize::MAX);
        let holds = all.plain(&db.reader().expect("a handle"));
        // The store's own reads see what is staged.
        let model = db.reader().expect("a handle");
        model.set_isolation(Isolation::Dirty);
        let own = all.plain(&model);
        for outer in &calls(shape.keys) {
            let what = format!("{}, inside {outer:?}", shape.name);
            let want = outer.expect(&model);
            let (at, mut made) = (places(&want), 0);
            let got = outer.run(&db, Some(&at), &mut || {
                made += 1;
                let r = db.reader().expect("a handle");
                same(&all.plain(&r), &holds, &what);
                for i in [0, shape.keys / 2, shape.keys - 1] {
                    let _ = db.block_state(&key(i));
                }
            });
            assert_eq!(made, at.len(), "{what}: the premise");
            same(&got, &want, &what);
            same(&all.plain(&db), &own, &what);
        }
        // Between two values of a cursor, which holds nothing of the files.
        let r = db.reader().expect("a handle");
        let mut c = r.cursor(b"", usize::MAX);
        while c.next_value().expect("cursor").is_some() {
            let _ = r.block_state(&key(0));
        }
        // Nor does a handle under a snapshot, between two of its reads.
        drop(c);
        r.snapshot();
        let _ = r.block_state(&key(shape.keys / 2));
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

/// On a `Db`, whose reads are the writer's own, a snapshot, an isolation and
/// a release do nothing: it goes on reading all it wrote.
#[test]
fn a_dbs_own_reads_take_no_isolation() {
    let d = common::scratch("db-isolation");
    let mut db = Db::create(&d, common::options()).unwrap();
    let read = |db: &Db| {
        let mut got = Vec::new();
        db.read_all(b"k", common::vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        got
    };
    db.put(b"k", b"1");
    db.commit().unwrap();
    db.snapshot();
    db.put(b"k", b"2");
    assert_eq!(read(&db), [b"2"], "staged, under a snapshot");
    db.commit().unwrap();
    db.set_isolation(Isolation::Latest);
    db.put(b"k", b"3");
    assert_eq!(read(&db), [b"3"], "staged, under Latest");
    db.release();
    assert_eq!(read(&db), [b"3"]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// An isolation set to the one a handle has moves nothing, but for
/// `Snapshot`, which is taken again; and `snapshot` keeps the one held. Each
/// is asked inside a read's callback, after a commit the read began before,
/// and outside any.
#[test]
fn an_isolation_set_again_changes_nothing_but_a_snapshot() {
    let d = common::scratch("handle-isolation-again");
    let mut db = Db::create(&d, common::options()).unwrap();
    let r = db.reader().unwrap();
    let read = |r: &Reader| {
        let mut got = Vec::new();
        r.read_all(b"k", vf(&mut |v| got.push(v.to_vec()))).unwrap();
        got
    };
    let mut n = 0u32;
    let mut put = |db: &mut Db| {
        n += 1;
        db.put(b"k", n.to_string().as_bytes());
        db.commit().unwrap();
        vec![n.to_string().into_bytes()]
    };
    use Isolation::{Dirty, Latest, Snapshot};
    for (had, set, moves) in [
        (Latest, Some(Latest), false),
        (Dirty, Some(Dirty), false),
        (Latest, Some(Dirty), true),
        (Dirty, Some(Latest), true),
        (Snapshot, Some(Snapshot), true),
        (Snapshot, None, false),
    ] {
        let ask = |r: &Reader| match set {
            Some(to) => r.set_isolation(to),
            None => r.snapshot(),
        };
        let what = format!("{had:?}, then {set:?}");
        let before = put(&mut db);
        r.set_isolation(had);
        let (mut inside, mut after) = (Vec::new(), Vec::new());
        r.read_all(
            b"k",
            vf(&mut |_| {
                after = put(&mut db);
                ask(&r);
                inside = read(&r);
            }),
        )
        .unwrap();
        let want = if moves { &after } else { &before };
        assert_eq!(&inside, want, "{what}: inside the read");
        // Outside, a snapshot kept is still of its taking, and any other
        // read is of the store as it is.
        let last = put(&mut db);
        ask(&r);
        let want = if set.is_none() { &before } else { &last };
        assert_eq!(&read(&r), want, "{what}: outside any");
        r.release();
    }
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A scan begun under `Dirty` over a staged write, and from its callback
/// the handle set back to `Latest` and the store scanned again: the scan
/// inside reads the log short of where the one it is in read it, and
/// answers the last commit, the one it is in what it began under, and the
/// handle after both the last commit.
#[test]
fn a_scan_set_back_to_latest_inside_a_dirty_scan_reads_the_commit() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    for shape in shapes().filter(|s| !s.staged) {
        for seal in [false, true] {
            let mut db = shape.build("behind");
            let what = format!("{}, sealing {seal}", shape.name);
            write_round(&mut db, shape.keys, 1, seal);
            let committed = whole(&db, Isolation::Latest);
            db.append(&key(2), b"staged");
            db.append(b"k00002-staged-alone", b"staged");
            let dirty = whole(&db, Isolation::Dirty);
            // The premise: the scan the callback is in reads a write the
            // last commit does not hold.
            assert_ne!(dirty, committed, "{what}: nothing is staged");
            let r = db.reader().expect("a handle");
            r.set_isolation(Isolation::Dirty);
            let at = places(&dirty);
            let at = [at[at.len() / 2]];
            let mut inside = None;
            let got = all.run(&r, Some(&at), &mut || {
                r.set_isolation(Isolation::Latest);
                inside = Some(all.plain(&r));
            });
            same(
                &inside.expect("the callback ran"),
                &committed,
                &format!("{what}: the scan inside, set back to latest"),
            );
            same(&got, &dirty, &format!("{what}: the scan it was in"));
            same(&all.plain(&r), &committed, &format!("{what}: after both"));
        }
    }
}

/// A read under `Dirty` that a put of its key lands inside answers one
/// version of the key: what it held as the read came to it, or the put's
/// value alone, never values the put replaced beside the one that replaced
/// them. The put is made from the read's own callback at the first value,
/// which is the partition's, over a key with nothing in the live table, one
/// append there, and more than a point read keeps on its frame; by point
/// read and by scan, through the block cache, over a partition alone and
/// under a piece, with a tombstone in the store and without.
#[test]
fn a_dirty_read_a_put_lands_inside_answers_one_version() {
    let k = |i: usize| format!("k{i:05}").into_bytes();
    for (cache, piece, deleted, appends) in [false, true]
        .into_iter()
        .flat_map(|c| [false, true].map(|p| (c, p)))
        .flat_map(|(c, p)| [false, true].map(|d| (c, p, d)))
        .flat_map(|(c, p, d)| [0usize, 1, 9].map(|a| (c, p, d, a)))
    {
        // A point read, a scan from the key, and a scan that comes to the key
        // after the put, and before it to another key written since: with the
        // handle's snapshot taken by the scan, and taken before the last
        // writes; and that scan with the put made inside the walk of the
        // key's own block, which a long value keeps in no form.
        for by in [
            "read",
            "scan",
            "scan to it",
            "kept, scan to it",
            "kept, wide, scan to it",
        ] {
            let wide = by == "kept, wide, scan to it";
            let what = format!(
                "{by}, cache {cache}, piece {piece}, a delete {deleted}, {appends} appends"
            );
            let opts = Options {
                scan_block_cache: cache,
                zpages: supdb::ZPages::Off,
                ..common::options()
            };
            let dir = common::scratch("one-version");
            let mut db = Db::create(&dir, opts).unwrap();
            for i in 0..1000 {
                db.append(&k(i), b"p");
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            if piece {
                // A piece over the partition's range, of another key's.
                db.append(&k(950), b"q");
                db.commit().unwrap();
                db.seal().unwrap();
                db.settle().unwrap();
                assert_eq!(db.levels(), (1, 1), "{what}");
            }
            if deleted {
                db.delete(&k(0));
            }
            let r = db.reader().unwrap();
            r.set_isolation(Isolation::Dirty);
            // Past the first of the scan's blocks, so that its block is
            // built after the callback has run.
            let key = k(900);
            if wide {
                db.append(&k(898), &vec![b'w'; 300 << 10]);
            }
            for i in 0..appends {
                db.append(&key, format!("a{i}").as_bytes());
                if by.starts_with("kept") && i == 0 {
                    db.commit().unwrap();
                    r.scan(&k(0), 10, kv(&mut |_, _| ())).unwrap();
                }
            }
            let to_it = by.ends_with("scan to it");
            db.append(&k(if to_it { 750 } else { 1 }), b"beside");
            // Left staged under the kept snapshot, which a commit's state
            // would replace; a `Dirty` read takes them all the same.
            if !by.starts_with("kept") {
                db.commit().unwrap();
            }
            let old: Vec<Vec<u8>> = std::iter::once(b"p".to_vec())
                .chain((0..appends).map(|i| format!("a{i}").into_bytes()))
                .collect();
            let mut got: Vec<Vec<u8>> = Vec::new();
            let mut wrote = false;
            let mut on = |of: &[u8], v: &[u8]| {
                if of == key {
                    got.push(v.to_vec());
                }
                if (!to_it || of == k(if wide { 897 } else { 800 }))
                    && !std::mem::replace(&mut wrote, true)
                {
                    db.put(&key, b"new");
                }
            };
            if by == "read" {
                r.read_all(&key, vf(&mut |v| on(&key, v))).unwrap();
            } else {
                let from = if to_it { k(700) } else { key.clone() };
                r.scan(&from, 250, kv(&mut on)).unwrap();
                assert_eq!(
                    r.block_cache_bytes() > 0,
                    cache && (to_it || appends > 0 || piece),
                    "{what}: the path"
                );
                let held = usize::from(wide && cache);
                assert_eq!(r.block_cache_wide(), held, "{what}: a wide block");
            }
            assert!(
                got == old || got == [b"new".to_vec()],
                "{what}: {:?}",
                got.iter()
                    .map(|v| String::from_utf8_lossy(v))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                Call::Read(key.clone()).plain(&r),
                Answer::Read(1, vec![b"new".to_vec()]),
                "{what}: the read after it"
            );
            drop(r);
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// What counts a handle's block cache answers from inside a scan's callback,
/// which holds the table of the partition it walks: over the blocks of the
/// other partitions, and of them all once the scan is done.
#[test]
fn the_block_caches_counts_are_answered_inside_a_scan() {
    let mut db = Db::create(
        common::scratch("counts-inside"),
        Options {
            zpages: supdb::ZPages::Off,
            partition_bytes: Some(64 << 10),
            seal_bytes: 1 << 30,
            ..common::options()
        },
    )
    .unwrap();
    let k = |i: usize| format!("k{i:05}").into_bytes();
    for i in 0..4000 {
        db.append(&k(i), &[b'p'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 1 && db.levels().1 == 0, "partitions");
    for i in 0..4000 {
        db.append(&k(i), b"q");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(b"", usize::MAX, kv(&mut |_, _| ())).unwrap();
    let counts = |r: &supdb::Reader| {
        let (clean, sparse, copies, wide) = r.block_cache_kinds();
        let (blocks, bytes) = r.block_cache_size();
        assert_eq!(blocks, clean + sparse + copies + wide);
        assert_eq!(r.block_cache_wide(), wide);
        assert!(r.block_cache_largest() <= bytes);
        assert!(r.block_cache_packed().1 <= copies && r.block_cache_identity().0 <= copies);
        let walked = r.forms_by_partition();
        let walked = walked.iter().filter(|l| l.contains("walked")).count();
        (blocks, bytes, walked)
    };
    let all = counts(&r);
    assert!(all.0 > 0 && all.1 == r.block_cache_bytes() && all.2 == 0);
    let mut inside = None;
    r.scan(b"", 1, kv(&mut |_, _| inside = Some(counts(&r))))
        .unwrap();
    let inside = inside.unwrap();
    assert!(
        inside.0 > 0 && inside.0 < all.0 && inside.2 == 1,
        "{inside:?} inside, {all:?} after"
    );
}

/// A handle claimed inside a callback of a scan of the writer's, which holds
/// the snapshot and the tables the claim would bring current for it: the
/// claim answers, the scan goes on, the handle reads what the writer does,
/// and the next commit publishes for it.
#[test]
fn a_handle_is_claimed_inside_a_scan_of_the_writers() {
    let mut db = Db::create(
        common::scratch("claim-inside"),
        Options {
            upkeep: supdb::Upkeep::Inline,
            ..common::options()
        },
    )
    .unwrap();
    let k = |i: u32| format!("k{i:05}").into_bytes();
    for i in 0..1000 {
        db.put(&k(i), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.put(&k(500), b"new");
    db.commit().unwrap();
    let rows = |r: &Reader| {
        let mut rows = Rows::new();
        r.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| rows.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        rows
    };
    let want = rows(&db);
    let (mut h, mut n) = (None, 0);
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |_, _| {
            n += 1;
            if n == 1 {
                h = Some(db.reader().unwrap());
            }
        }),
    )
    .unwrap();
    assert_eq!(n, want.len(), "the scan the claim was in");
    let h = h.unwrap();
    assert!(rows(&h) == want, "the handle's scan");
    let at = db.forms_position();
    db.put(&k(501), b"new");
    db.commit().unwrap();
    assert_ne!(db.forms_position(), at, "the commit published nothing");
    assert!(rows(&h) == rows(&db), "after the commit");
}

/// Where a key's block stands, asked inside a scan's callback: `None` for
/// the partition the scan walks, and an answer once it is done.
#[test]
fn a_blocks_state_is_asked_inside_a_scan() {
    let mut db = Db::create(common::scratch("state-inside"), common::options()).unwrap();
    db.put(b"a", b"old");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.put(b"a", b"new");
    db.commit().unwrap();
    let mut inside = Vec::new();
    db.scan(b"", 1, kv(&mut |k, _| inside.push(db.block_state(k))))
        .unwrap();
    assert_eq!(inside, [None]);
    assert!(db.block_state(b"a").is_some(), "the premise: a table");
}

/// A handle's census of its memory taken from inside a scan's callback,
/// which holds the handle's snapshot for its walk: it answers, and the
/// scan goes on as it began.
#[test]
fn a_census_inside_a_scan_answers() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    for shape in shapes().filter(|s| !s.staged) {
        let mut db = shape.build("census");
        write_round(&mut db, shape.keys, 1, false);
        let r = db.reader().expect("a handle");
        let want = all.plain(&r);
        let at = places(&want);
        let at = [at[at.len() / 2]];
        let mut census = None;
        let got = all.run(&r, Some(&at), &mut || {
            census = Some(r.memory_census());
        });
        assert!(
            !census.expect("the callback ran").is_empty(),
            "{}: a census of nothing",
            shape.name
        );
        same(
            &got,
            &want,
            &format!("{}: the scan the census was in", shape.name),
        );
    }
}

/// A callback that moves its handle's isolation -- a snapshot taken, one
/// released, the isolation set -- while the writer commits and seals
/// between: each read made after a move, inside the callback, answers as a
/// read through a handle that made the same move outside any callback, and
/// the read the callback belongs to answers as it would have with no
/// callback at all, the store as it stood when the read began.
#[test]
fn a_callback_that_moves_its_handle_leaves_the_read_it_is_in_right() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    let some = Call::Scan(key(100), 30);
    for shape in shapes().filter(|s| !s.staged) {
        for seal in [false, true] {
            for outer in [
                all.clone(),
                Call::Page(key(40), 120),
                Call::Read(key(1)),
                Call::Cursor(b"".to_vec(), usize::MAX),
            ] {
                for begun_under in [Isolation::Latest, Isolation::Snapshot, Isolation::Dirty] {
                    let mut db = shape.build("moves");
                    let what = format!(
                        "{}, sealing {seal}, {outer:?} begun under {begun_under:?}",
                        shape.name
                    );
                    let r = db.reader().expect("a handle");
                    r.set_isolation(begun_under);
                    let want_outer = outer.expect(&r);
                    // What the handle reads before the callback.
                    let held = all.plain(&r);
                    let at = places(&want_outer);
                    let at = [at[at.len() / 2]];
                    let mut round = 0;
                    let mut after = None;
                    let got = outer.run(&r, Some(&at), &mut || {
                        // The store moves on under the read.
                        round += 1;
                        write_round(&mut db, shape.keys, round, seal);
                        // A snapshot taken here is of the store as it is
                        // here, and under a snapshot held already it is a
                        // call that does nothing.
                        let now = match begun_under {
                            Isolation::Snapshot => held.clone(),
                            _ => whole(&db, Isolation::Latest),
                        };
                        r.snapshot();
                        assert_eq!(r.isolation(), Isolation::Snapshot);
                        same(
                            &all.plain(&r),
                            &now,
                            &format!("{what}: under a snapshot taken inside"),
                        );
                        round += 1;
                        write_round(&mut db, shape.keys, round, seal);
                        same(
                            &all.plain(&r),
                            &now,
                            &format!("{what}: the snapshot, the store moved on"),
                        );
                        assert_eq!(some.plain(&r), some.plain(&r));
                        // Released, a read sees the last commit.
                        r.release();
                        assert_eq!(r.isolation(), Isolation::Latest);
                        let now = whole(&db, Isolation::Latest);
                        same(&all.plain(&r), &now, &format!("{what}: released inside"));
                        // Under `Dirty`, what the writer has staged too.
                        db.append(&key(2), b"staged inside");
                        r.set_isolation(Isolation::Dirty);
                        let dirty = whole(&db, Isolation::Dirty);
                        assert_ne!(dirty, now, "{what}: the staged write is read by nobody");
                        same(&all.plain(&r), &dirty, &format!("{what}: dirty inside"));
                        // And no more of it than stood at the call.
                        db.append(&key(3), b"staged after the call");
                        same(
                            &all.plain(&r),
                            &dirty,
                            &format!("{what}: dirty inside, more staged"),
                        );
                        r.set_isolation(Isolation::Latest);
                        same(
                            &all.plain(&r),
                            &now,
                            &format!("{what}: latest again inside"),
                        );
                        db.commit().expect("commit");
                        // And a snapshot left held when the callback ends.
                        r.snapshot();
                        after = Some(whole(&db, Isolation::Latest));
                        same(
                            &all.plain(&r),
                            after.as_ref().unwrap(),
                            &format!("{what}: a snapshot left held"),
                        );
                        round += 1;
                        write_round(&mut db, shape.keys, round, seal);
                    });
                    // Under `Dirty` too, whose reads see what was written
                    // before they began.
                    same(
                        &got,
                        &want_outer,
                        &format!("{what}: the read the callback was in"),
                    );
                    // The snapshot the callback left held is the handle's.
                    let after = after.expect("the callback ran");
                    assert_eq!(r.isolation(), Isolation::Snapshot, "{what}");
                    same(
                        &all.plain(&r),
                        &after,
                        &format!("{what}: the snapshot left held"),
                    );
                    write_round(&mut db, shape.keys, round + 1, seal);
                    same(
                        &all.plain(&r),
                        &after,
                        &format!("{what}: the snapshot left held, later"),
                    );
                    r.release();
                    same(
                        &all.plain(&r),
                        &whole(&db, Isolation::Latest),
                        &format!("{what}: released"),
                    );
                }
            }
        }
    }
}

/// The last cursor that stands dropped inside a read begun beside it, on a
/// handle moved while the cursor stood: the read ends the handle's
/// operations, and the handle is what its caller last asked for, by that
/// move or by one made in the callback, as is every read after it, and
/// every cursor made and move after those. With the callback's panic
/// caught past the read as with its return.
#[test]
fn a_cursor_dropped_inside_a_read_begun_beside_it_leaves_the_handle_as_asked() {
    type Move = (&'static str, fn(&Reader));
    let none: Move = ("nothing", |_| ());
    let snap: Move = ("a snapshot", |r| r.snapshot());
    let release: Move = ("a release", |r| r.release());
    let latest: Move = ("latest", |r| r.set_isolation(Isolation::Latest));
    let dirty: Move = ("dirty", |r| r.set_isolation(Isolation::Dirty));
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    // Every combination over one shape of store, the shapes in turn.
    let shapes: Vec<&Shape> = shapes().filter(|s| !s.staged).collect();
    let mut turn = shapes.iter().cycle();
    for begun in [Isolation::Latest, Isolation::Snapshot, Isolation::Dirty] {
        for before in [none, snap, release, latest, dirty] {
            for inside in [none, snap, release, latest, dirty] {
                for panics in [false, true] {
                    let shape = turn.next().expect("a shape");
                    let what = format!(
                        "{}, begun under {begun:?}, {} before and {} inside, panics {panics}",
                        shape.name, before.0, inside.0
                    );
                    let mut db = shape.build("last-cursor");
                    let r = db.reader().expect("a handle");
                    r.set_isolation(begun);
                    // The same moves outside any operation.
                    let model = db.reader().expect("a handle");
                    model.set_isolation(begun);
                    let mut c = Some(r.cursor(b"", usize::MAX));
                    c.as_mut().unwrap().next_value().expect("cursor");
                    write_round(&mut db, shape.keys, 1, false);
                    (before.1)(&r);
                    (before.1)(&model);
                    write_round(&mut db, shape.keys, 2, true);
                    let mut called = false;
                    let read = std::panic::AssertUnwindSafe(|| {
                        r.scan(
                            b"",
                            1,
                            kv(&mut |_, _| {
                                if std::mem::replace(&mut called, true) {
                                    return;
                                }
                                drop(c.take());
                                (inside.1)(&r);
                                (inside.1)(&model);
                                assert!(!panics, "the callback's own");
                            }),
                        )
                        .expect("scan");
                    });
                    let ended = std::panic::catch_unwind(read);
                    assert!(called, "{what}: the premise");
                    assert_eq!(ended.is_err(), panics, "{what}");
                    assert_eq!(r.isolation(), model.isolation(), "{what}");
                    for round in 3..6 {
                        same(&all.plain(&r), &all.plain(&model), &what);
                        write_round(&mut db, shape.keys, round, true);
                    }
                    // Two cursors, a move, one of them gone, and one
                    // more made: what the handle reads under is its
                    // own, and nothing of the read above.
                    let a = r.cursor(b"", usize::MAX);
                    let b = r.cursor(b"", usize::MAX);
                    r.snapshot();
                    model.snapshot();
                    drop(b);
                    let made = Call::Cursor(b"".to_vec(), usize::MAX);
                    same(&made.plain(&r), &made.plain(&model), &what);
                    drop(a);
                    same(&all.plain(&r), &all.plain(&model), &what);
                    r.release();
                    same(&all.plain(&r), &whole(&db, Isolation::Latest), &what);
                }
            }
        }
    }
}

/// A handle walked at random (`a_handle_walked_at_random_reads_as_asked`)
/// and what it is to answer: a second handle, moved as it is and never
/// inside an operation, and what the walked handle's reads see while any
/// operation of its own is in progress.
struct Walk<'a> {
    r: &'a Reader,
    model: &'a Reader,
    db: std::cell::RefCell<Db>,
    /// The cursors that stand, each with what it is to hand over and how
    /// much of that it has.
    cursors: std::cell::RefCell<Vec<(supdb::Cursor<'a>, Rows, usize)>>,
    /// The calls in progress.
    calls: std::cell::Cell<usize>,
    /// What a read begun now sees where an operation is in progress: the
    /// store as the first of them began, or as the last move since took it.
    seen: std::cell::RefCell<Rows>,
    rng: std::cell::Cell<u64>,
    left: std::cell::Cell<u32>,
    round: std::cell::Cell<usize>,
    keys: usize,
    /// The reads that ended the handle's operations with a cursor they
    /// began beside gone.
    outlived: std::cell::Cell<u32>,
    what: String,
}

impl Walk<'_> {
    fn draw(&self, n: usize) -> usize {
        let mut x = self.rng.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng.set(x);
        (x >> 11) as usize % n
    }

    fn rows(r: &Reader) -> Rows {
        let mut rows = Rows::new();
        r.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| rows.push((k.to_vec(), v.to_vec()))),
        )
        .expect("scan");
        rows
    }

    /// What an operation begun now is to read.
    fn begins(&self) -> Rows {
        if self.calls.get() == 0 && self.cursors.borrow().is_empty() {
            *self.seen.borrow_mut() = Self::rows(self.model);
        }
        self.seen.borrow().clone()
    }

    fn moved(&self, set: Option<Isolation>, taken: impl Fn(&Reader)) {
        let was = self.model.isolation();
        taken(self.r);
        taken(self.model);
        assert_eq!(self.r.isolation(), self.model.isolation(), "{}", self.what);
        // A snapshot set over a snapshot is a new one.
        if self.model.isolation() != was || set == Some(Isolation::Snapshot) {
            *self.seen.borrow_mut() = Self::rows(self.model);
        }
    }

    /// A read with more of the walk inside its callback, and now and then a
    /// panic out of it.
    fn read(&self, deep: usize) {
        let want = self.begins();
        let beside = !self.cursors.borrow().is_empty() && self.calls.get() == 0;
        let at = self.draw(12);
        let panics = self.draw(5) == 0;
        let one =
            (self.draw(3) == 0 && !want.is_empty()).then(|| want[self.draw(want.len())].0.clone());
        self.calls.set(self.calls.get() + 1);
        let mut got = Rows::new();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut n = 0;
            let mut each = |k: &[u8], v: &[u8]| {
                got.push((k.to_vec(), v.to_vec()));
                n += 1;
                if n == at + 1 {
                    self.walk(deep + 1);
                    if panics {
                        // Past the hook: a caught panic of the walk's own.
                        std::panic::resume_unwind(Box::new("the walk's own"));
                    }
                }
            };
            match &one {
                Some(k) => {
                    self.r.read_all(k, vf(&mut |v| each(k, v))).expect("read");
                }
                None => {
                    self.r.scan(b"", usize::MAX, kv(&mut each)).expect("scan");
                }
            }
        }));
        self.calls.set(self.calls.get() - 1);
        if beside && self.cursors.borrow().is_empty() {
            self.outlived.set(self.outlived.get() + 1);
        }
        match ran {
            Ok(()) => {
                let want: Rows = match &one {
                    Some(key) => want.into_iter().filter(|(k, _)| k == key).collect(),
                    None => want,
                };
                assert!(got == want, "{}: a read answered another store", self.what);
            }
            Err(p) if p.is::<&str>() && panics => {}
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    fn walk(&self, deep: usize) {
        for _ in 0..2 + self.draw(8) {
            if self.left.get() == 0 {
                return;
            }
            self.left.set(self.left.get() - 1);
            match self.draw(16) {
                0..=2 => {
                    let want = self.begins();
                    let c = self.r.cursor(b"", usize::MAX);
                    self.cursors.borrow_mut().push((c, want, 0));
                }
                3 | 4 => {
                    let mut cursors = self.cursors.borrow_mut();
                    if cursors.is_empty() {
                        continue;
                    }
                    let i = self.draw(cursors.len());
                    let steps = [1, 7, usize::MAX][self.draw(3)];
                    let (c, want, at) = &mut cursors[i];
                    for _ in 0..steps {
                        let got = c.next_value().expect("cursor");
                        let row = want.get(*at).map(|(k, v)| (&k[..], &v[..]));
                        assert_eq!(got, row, "{}: a cursor's row {at}", self.what);
                        *at += 1;
                        if row.is_none() {
                            cursors.remove(i);
                            break;
                        }
                    }
                }
                5..=7 => {
                    let mut cursors = self.cursors.borrow_mut();
                    if !cursors.is_empty() {
                        let i = self.draw(cursors.len());
                        cursors.remove(i);
                    }
                }
                8 => self.moved(None, |r| r.snapshot()),
                9 => self.moved(None, |r| r.release()),
                10 => {
                    let to =
                        [Isolation::Latest, Isolation::Snapshot, Isolation::Dirty][self.draw(3)];
                    self.moved(Some(to), |r| r.set_isolation(to));
                }
                11 => {
                    let round = self.round.get() + 1;
                    self.round.set(round);
                    let mut db = self.db.borrow_mut();
                    write_round(&mut db, self.keys, round, self.draw(2) == 0);
                    if self.draw(3) == 0 {
                        db.append(&key(round), b"staged");
                    }
                }
                _ if deep < 4 => self.read(deep),
                _ => {}
            }
        }
    }
}

/// A handle's calls in any order and any nesting: reads and scans inside
/// each other's callbacks, cursors made, stepped and dropped anywhere among
/// them, the isolation moved, panics caught out of a callback, and the
/// writer committing and sealing between. Every read and every cursor
/// answers the store its handle was asked for (`Walk`). A few walks here,
/// and more where `SUPDB_HANDLE_WALKS` says how many.
#[test]
fn a_handle_walked_at_random_reads_as_asked() {
    let walks: u64 = std::env::var("SUPDB_HANDLE_WALKS")
        .map(|n| n.parse().expect("SUPDB_HANDLE_WALKS is a number"))
        .unwrap_or(48);
    let shapes: Vec<&Shape> = shapes().filter(|s| !s.staged).collect();
    let mut outlived = 0;
    for seed in 0..walks {
        let shape = shapes[seed as usize % shapes.len()];
        let db = shape.build("walk");
        let (r, model) = (db.reader().expect("a handle"), db.reader().expect("two"));
        let w = Walk {
            r: &r,
            model: &model,
            db: std::cell::RefCell::new(db),
            cursors: Default::default(),
            calls: Default::default(),
            seen: Default::default(),
            rng: std::cell::Cell::new((seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
            left: std::cell::Cell::new(120),
            round: Default::default(),
            keys: shape.keys,
            outlived: Default::default(),
            what: format!("walk {seed}, {}", shape.name),
        };
        while w.left.get() > 0 {
            w.walk(0);
        }
        w.cursors.borrow_mut().clear();
        assert!(
            Walk::rows(&r) == Walk::rows(&model),
            "{}: at the end",
            w.what
        );
        outlived += w.outlived.get();
    }
    assert!(
        outlived > 0,
        "premise: a read outlived the cursors beside it"
    );
}

/// Cursors made, read and ended in any order with the calls begun while
/// they stood: each hands over the store as it was at its making, whatever
/// its handle has been moved to since, and the calls around it answer as
/// they would with no cursor there.
///
/// A cursor is an operation of its handle's that ends when its caller lets
/// it: one made inside a scan's callback and kept past it, one dropped
/// inside a read begun while it stood, one made under a snapshot taken
/// inside a callback, each beside a cursor that stands through all of it.
#[test]
fn cursors_made_and_ended_inside_calls_read_what_they_took() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    let rows = |a: &Answer| match a {
        Answer::Scan(_, rows) => rows.clone(),
        _ => unreachable!(),
    };
    let next = |c: &mut supdb::Cursor<'_>| {
        c.next_value()
            .expect("cursor")
            .map(|(k, v)| (k.to_vec(), v.to_vec()))
    };
    let rest = |c: &mut supdb::Cursor<'_>| {
        let mut got = Rows::new();
        while let Some(row) = next(c) {
            got.push(row);
        }
        got
    };
    for shape in shapes().filter(|s| !s.staged) {
        let what = shape.name;
        let mut db = shape.build("cursors");
        let r = db.reader().expect("a handle");
        let first = whole(&db, Isolation::Latest);
        let from = |k: &[u8]| -> Rows {
            rows(&first)
                .into_iter()
                .filter(|(key, _)| key.as_slice() >= k)
                .collect()
        };
        // One that stands through everything below, read a little first.
        let mut standing = r.cursor(b"", usize::MAX);
        let mut stood: Rows = (0..3)
            .map(|_| next(&mut standing).expect("a value"))
            .collect();
        // One to drop inside a call, one made inside a scan's callback and
        // kept past it, one made under a snapshot taken there.
        let mut dropped = Some(r.cursor(&key(5), usize::MAX));
        next(dropped.as_mut().unwrap());
        // And one read to its end inside a call, which ends it there.
        let mut ended = r.cursor(&key(5), 3);
        let mut kept: Option<supdb::Cursor<'_>> = None;
        let mut kept_first = None;
        let mut snapped: Option<supdb::Cursor<'_>> = None;
        let mut second = None;
        let mut last: Option<supdb::Cursor<'_>> = None;
        let got = all.run(&r, Some(&[4, 6]), &mut || {
            if second.is_some() {
                // The callback again, the handle under the snapshot it
                // took: a cursor made and nothing else, so that the scan
                // goes on from the cursor's making.
                last = Some(r.cursor(b"", usize::MAX));
                return;
            }
            kept = Some(r.cursor(&key(9), usize::MAX));
            kept_first = next(kept.as_mut().unwrap());
            // The store moves on, sealed and unsealed, and the handle
            // with it.
            write_round(&mut db, shape.keys, 1, true);
            write_round(&mut db, shape.keys, 2, false);
            r.snapshot();
            let now = whole(&db, Isolation::Latest);
            assert_ne!(now, first, "{what}: the store did not move");
            snapped = Some(r.cursor(b"", usize::MAX));
            stood.push(next(&mut standing).expect("a value"));
            // A cursor ended inside a scan begun while it stood: the scan
            // goes on under what it began under.
            let inside = all.run(&r, Some(&[7]), &mut || {
                dropped.take();
                assert!(
                    !rest(&mut ended).is_empty(),
                    "{what}: a cursor of three keys"
                );
                stood.push(next(&mut standing).expect("a value"));
            });
            same(
                &inside,
                &now,
                &format!("{what}: the scan a cursor was dropped in"),
            );
            same(&all.plain(&r), &now, &format!("{what}: after the drop"));
            second = Some(now);
        });
        same(
            &got,
            &first,
            &format!("{what}: the scan the cursors were made in"),
        );
        let second = second.expect("the callback ran");
        // The store moves on again, and each cursor reads what it took.
        write_round(&mut db, shape.keys, 3, false);
        let mut kept = kept.expect("made inside");
        let mut snapped = snapped.expect("made inside");
        let mut of_kept: Rows = kept_first.into_iter().collect();
        let mut of_snapped = Rows::new();
        // A value of each in turn, across their pages.
        loop {
            let (a, b, c) = (next(&mut standing), next(&mut kept), next(&mut snapped));
            if a.is_none() && b.is_none() && c.is_none() {
                break;
            }
            stood.extend(a);
            of_kept.extend(b);
            of_snapped.extend(c);
        }
        assert!(rest(&mut standing).is_empty());
        assert!(
            stood == rows(&first),
            "{what}: the cursor that stood throughout"
        );
        assert!(
            of_kept == from(&key(9)),
            "{what}: the cursor made in a callback"
        );
        assert!(
            of_snapped == rows(&second),
            "{what}: the cursor made under a snapshot"
        );
        let mut last = last.expect("made inside");
        assert!(
            rest(&mut last) == rows(&second),
            "{what}: the cursor made last"
        );
        drop((standing, kept, snapped, last, ended));
        // The snapshot the callback took is the handle's.
        assert_eq!(r.isolation(), Isolation::Snapshot);
        same(
            &all.plain(&r),
            &second,
            &format!("{what}: the snapshot taken inside"),
        );
        r.release();
        same(
            &all.plain(&r),
            &whole(&db, Isolation::Latest),
            &format!("{what}: released"),
        );
    }
}

/// In a store under a cipher, a read made while a cursor of its handle
/// rests between two pages holds what it is lent.
///
/// A cursor copies each page and between two pages holds nothing of the
/// store's files, which its handle's slot says, so that the cache may give
/// back what the page was read from. A read begun while the cursor stood
/// was taken for a read inside a read, which holds what the outer one
/// does, and said nothing: it read the store's files with the slot saying
/// it held none of them, which a build with debug assertions stops at
/// ("read with nothing pinned") and any other leaves to the evictor.
#[cfg(all(feature = "cipher", target_os = "linux"))]
#[test]
fn a_read_while_a_cursor_rests_under_a_cipher_holds_what_it_reads() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    for shape in shapes().filter(|s| s.cipher && s.keys > 1024) {
        let db = shape.build("rest");
        for (name, r) in handles(&db) {
            let what = format!("{}, {name}", shape.name);
            let model = &handles(&db)
                .into_iter()
                .find(|(n, _)| *n == name)
                .expect("the same isolation")
                .1;
            let want = all.plain(model);
            let Answer::Scan(_, rows) = &want else {
                unreachable!()
            };
            assert!(rows.len() > 1024, "{what}: {} values, one page", rows.len());
            // Every call between two values of a cursor of several pages,
            // a cursor inside the cursor among them, at a few places and
            // across a page's end.
            for inner in calls(shape.keys) {
                let want_inner = inner.expect(model);
                let got = Call::Cursor(b"".to_vec(), usize::MAX).run(
                    &r,
                    Some(&[0, 1, 500, 1023, 1024, 1025, rows.len() - 1]),
                    &mut || {
                        same(
                            &inner.plain(&r),
                            &want_inner,
                            &format!("{what}: {inner:?} inside"),
                        );
                    },
                );
                same(
                    &got,
                    &want,
                    &format!("{what}: the cursor, {inner:?} inside"),
                );
            }
        }
    }
}

/// The options of a store whose handles write (`Options::shared_writers`).
fn shared() -> Options {
    Options {
        sync: supdb::SyncPolicy::Explicit,
        held_frames: false,
        scan_block_cache: false,
        upkeep: supdb::Upkeep::Inline,
        direct_ingest: false,
        shared_writers: true,
        ..common::options()
    }
}

/// A handle that writes, called from inside its own callbacks: a write
/// from inside a read's callback lands and is read by the reads after it,
/// inside the callback and out; and a read-modify-write's closure is
/// served its reads, the key's own among them, and its writes land.
#[test]
fn a_handle_that_writes_is_called_from_inside_its_callbacks() {
    let dir = common::scratch("handle-writes");
    let mut db = Db::create(&dir, shared()).expect("create");
    for i in 0..300 {
        db.put(&key(i), format!("first {i}").as_bytes());
    }
    db.commit().expect("commit");
    let w = db.writer().expect("a handle that writes");
    let other = db.writer().expect("another");
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    let value = |r: &Reader, i: usize| match Call::Read(key(i)).plain(r) {
        Answer::Read(_, values) => values,
        _ => unreachable!(),
    };
    let mut step = 0usize;
    for outer in [
        Call::Scan(b"".to_vec(), 40),
        Call::Page(key(10), 20),
        Call::Read(key(7)),
        Call::Cursor(b"".to_vec(), 60),
    ] {
        outer.run(&w, Some(&[0, 3]), &mut || {
            step += 1;
            let i = 200 + step;
            assert!(w.put(&key(i), b"put inside").expect("put"), "{outer:?}");
            assert_eq!(
                value(&w, i),
                [b"put inside".to_vec()],
                "{outer:?}: a put read inside"
            );
            assert!(w.append(&key(i), b"appended inside").expect("append"));
            assert!(w.delete(&key(i + 50)).expect("delete"));
            assert!(
                value(&w, i + 50).is_empty(),
                "{outer:?}: a delete read inside"
            );
            let mut given = Vec::new();
            let put = w.rmw(&key(i + 20), b"rmw inside", |v| given.push(v.to_vec()));
            assert!(put.expect("rmw"), "{outer:?}");
            assert_eq!(given, [format!("first {}", i + 20).into_bytes()]);
            // What the handle scans from inside is what another handle
            // scans now.
            same(
                &all.plain(&w),
                &all.plain(&other),
                &format!("{outer:?}: a scan inside"),
            );
        });
        same(
            &all.plain(&w),
            &all.plain(&other),
            &format!("{outer:?}: after"),
        );
    }
    // Inside a read-modify-write's closure.
    let before = all.plain(&other);
    let mut ran = 0;
    let put = w.rmw(&key(3), b"modified", |v| {
        ran += 1;
        assert_eq!(v, b"first 3");
        // The put is made: the key's own read, a scan, a count and a cursor
        // see it.
        assert_eq!(value(&w, 3), [b"modified".to_vec()]);
        let now = all.plain(&other);
        assert_ne!(format!("{now:?}"), format!("{before:?}"));
        same(&all.plain(&w), &now, "a scan inside a read-modify-write");
        assert_eq!(Call::Count(key(3)).plain(&w), Answer::Count(1));
        same(
            &Call::Cursor(key(1), 9).plain(&w),
            &Call::Scan(key(1), 9).plain(&w),
            "a cursor inside a read-modify-write",
        );
        // And its writes land, of any key and through any handle.
        assert!(w.put(&key(280), b"inside").expect("put"));
        assert!(w.append(&key(3), b"appended").expect("append"));
        assert!(w.rmw(&key(281), b"inside", |_| {}).expect("rmw"));
        assert!(other.append(&key(3), b"other's").expect("append"));
        assert_eq!(value(&w, 3).len(), 3);
    });
    assert!(put.expect("rmw") && ran == 1);
    for r in [&w, &other] {
        let want: [&[u8]; 3] = [b"modified", b"appended", b"other's"];
        assert_eq!(value(r, 3), want);
        assert_eq!(value(r, 280), [b"inside"]);
        assert_eq!(value(r, 281), [b"inside"]);
    }
}

/// A read under `Dirty` of a run of ordered ingest is of the run as far as
/// it had come when the read began: keys its callback appends, and has
/// committed, are the next read's.
#[test]
fn a_dirty_read_of_a_run_ends_where_the_run_stood() {
    for outer in [
        Call::Scan(b"".to_vec(), usize::MAX),
        Call::Cursor(b"".to_vec(), usize::MAX),
    ] {
        for commits in [false, true] {
            let what = format!("{outer:?}, committing {commits}");
            let mut db = Db::create(
                common::scratch("dirty-run"),
                Options {
                    direct_ingest: true,
                    ..Options::default()
                },
            )
            .expect("create");
            for i in 0..3_000 {
                db.append(&key(i), b"committed");
            }
            db.commit().expect("commit");
            for i in 3_000..3_010 {
                db.append(&key(i), b"staged");
            }
            let r = db.reader().expect("a handle");
            r.set_isolation(Isolation::Dirty);
            let want = outer.expect(&r);
            // At the first value, pages short of the run's end.
            let got = outer.run(&r, Some(&[0]), &mut || {
                for i in 3_010..3_200 {
                    db.append(&key(i), b"after");
                }
                if commits {
                    db.commit().expect("commit");
                }
            });
            same(&got, &want, &what);
            let after = whole(&db, Isolation::Dirty);
            assert_ne!(after, want, "{what}: the premise, the run went on");
        }
    }
}

/// Where a read under `Dirty` leaves the handle with the writer's work
/// past the commit the handle reads at next: a snapshot taken inside its
/// callback and a commit after it; the handle set back to `Latest` inside
/// it over writes staged there and not committed; and writes staged inside
/// it, with the handle set back to `Latest`, or a snapshot taken, after
/// the read.
#[derive(Clone, Copy, Debug)]
enum Past {
    Snapshot,
    Staged,
    StagedThenLatest,
    StagedThenSnapshot,
}

/// A read begun under `Dirty` that walks on after its callback has the
/// writer write: what the read builds of the block cache after the
/// callback it builds of the store as it stands then, the writes past the
/// commit the handle reads at next among them, and the handle that reads
/// at that commit after the read, moved inside the callback or after the
/// read, reads none of them.
///
/// The read had read the log once, at its start, and the block cache's
/// forms are current to that position: a block the walk built after the
/// callback held every write the writer had made by then, at a position
/// the forms never named. Handed the snapshot taken inside, the next read
/// found the log where the forms said they were, filed nothing, and walked
/// the block: under a cipher with partitions and pieces, a snapshot that
/// answered a write made after it, the scan of every key having shed the
/// blocks the page walked again after its callback.
#[test]
fn a_dirty_read_walked_on_past_the_writers_work_leaves_the_move_right() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    let mut built_past = 0u64;
    for shape in shapes().filter(|s| !s.staged) {
        for outer in [
            all.clone(),
            Call::Page(key(40), 120),
            Call::Read(key(1)),
            Call::Cursor(b"".to_vec(), usize::MAX),
        ] {
            for past in [
                Past::Snapshot,
                Past::Staged,
                Past::StagedThenLatest,
                Past::StagedThenSnapshot,
            ] {
                let mut db = shape.build("walked-on");
                let what = format!("{}, {outer:?}, {past:?}", shape.name);
                let r = db.reader().expect("a handle");
                r.set_isolation(Isolation::Dirty);
                let mut want = None;
                let mut built = 0;
                // At the read's first value, before its walk has come to
                // the blocks after the first.
                let _ = outer.run(&r, Some(&[0]), &mut || {
                    match past {
                        Past::Snapshot => {
                            r.snapshot();
                            want = Some(whole(&db, Isolation::Latest));
                            for i in 0..shape.keys {
                                db.append(&key(i), b"past the snapshot");
                            }
                            db.commit().expect("commit");
                        }
                        Past::Staged | Past::StagedThenLatest | Past::StagedThenSnapshot => {
                            want = Some(whole(&db, Isolation::Latest));
                            for i in 0..shape.keys {
                                db.append(&key(i), b"staged");
                            }
                            if let Past::Staged = past {
                                r.set_isolation(Isolation::Latest);
                            }
                        }
                    }
                    built = db.blocks_built().0;
                });
                match past {
                    Past::StagedThenLatest => r.set_isolation(Isolation::Latest),
                    Past::StagedThenSnapshot => r.snapshot(),
                    Past::Snapshot | Past::Staged => {}
                }
                built_past += db.blocks_built().0 - built;
                let want = want.expect("the callback ran");
                same(&all.plain(&r), &want, &format!("{what}: under the move"));
                same(&all.plain(&r), &want, &format!("{what}: and again"));
                if !matches!(past, Past::Snapshot) {
                    r.release();
                    db.commit().expect("commit");
                    same(
                        &all.plain(&r),
                        &whole(&db, Isolation::Latest),
                        &format!("{what}: the staged writes committed"),
                    );
                }
            }
        }
    }
    // The premise: walks went on building blocks after their callbacks.
    assert!(built_past > 0, "no read built a block after its callback");
}

/// What a store holds, key by key, one value a key.
type Kept = std::collections::BTreeMap<Vec<u8>, Vec<u8>>;

/// The scan of `limit` keys from `from` through `r`, held to `want`.
fn scan_is(r: &Reader, want: &Kept, from: &[u8], limit: usize, what: &str) {
    let mut got = Rows::new();
    let n = r
        .scan(
            from,
            limit,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .expect("scan");
    let want: Rows = want
        .range(from.to_vec()..)
        .take(limit)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let at = got.iter().zip(&want).position(|(g, w)| g != w);
    let at = at.unwrap_or(got.len().min(want.len()));
    assert!(
        n == want.len() && got == want,
        "{what}: {n} keys from {from:?}, {limit} at most, for {}: at {at} {:?}, for {:?}",
        want.len(),
        got.get(at),
        want.get(at)
    );
}

/// A handle made from inside a scan of the writer's own reads the store,
/// and the scan it was made inside goes on as if it had not been.
///
/// A claim publishes the writer's forms for the handle to adopt, and first
/// brings the writer's snapshot of the unsealed keys to its last commit:
/// the snapshot the scan it was made inside walked by, which stopped the
/// process ("RefCell already borrowed") in every store with a partition and
/// the block cache.
#[test]
fn a_handle_made_inside_the_writers_scan_reads_the_store() {
    let all = Call::Scan(b"".to_vec(), usize::MAX);
    for shape in shapes() {
        let mut db = shape.build("claimed-inside");
        for round in 0..2 {
            let what = format!("{}, round {round}", shape.name);
            let committed = whole(&db, Isolation::Latest);
            let staged = whole(&db, Isolation::Dirty);
            for outer in calls(shape.keys) {
                let want = outer.expect(&db);
                let mut made = Vec::new();
                let got = outer.run(&db, Some(&[0, 3]), &mut || {
                    let r = db.reader().expect("a handle");
                    same(&all.plain(&r), &committed, &format!("{what}: made inside"));
                    made.push(r);
                });
                same(&got, &want, &format!("{what}: {outer:?} made in"));
                for r in &made {
                    same(&all.plain(r), &committed, &format!("{what}: kept past it"));
                }
            }
            same(
                &all.plain(&db),
                &staged,
                &format!("{what}: the writer after"),
            );
            // And after a commit, whose publish the claims put off.
            write_round(&mut db, shape.keys, round, false);
        }
    }
}

/// A store of handles that scan by merging its sources, over which many
/// handles ask one order of the live table's keys: a commit's keys are
/// sorted once, by the first scan past it, whatever number of handles scan
/// after it, and the store holds one copy of the order and of the keys.
///
/// Every handle sorted them for itself and kept a copy of its own: at a
/// hundred thousand unsealed keys and sixty-four handles, two hundred
/// megabytes of copies of one order.
#[test]
fn a_commits_keys_are_sorted_once_for_every_handle() {
    let dir = common::scratch("handle-one-order");
    let mut db = Db::create(
        &dir,
        Options {
            scan_block_cache: false,
            ..common::options()
        },
    )
    .expect("create");
    let mut model = Kept::new();
    let put = |db: &mut Db, model: &mut Kept, i: usize| {
        let k = key(i * 7_919 % 100_003);
        db.put(&k, b"v");
        model.insert(k, b"v".to_vec());
    };
    for i in 0..20_000 {
        put(&mut db, &mut model, i);
    }
    db.commit().expect("commit");
    let handles: Vec<Reader> = (0..16).map(|_| db.reader().expect("a handle")).collect();
    let held = |db: &Db, handles: &[Reader]| -> u64 {
        let mut bytes = 0;
        for r in handles.iter().chain([&**db]) {
            // What the handle holds and the table does not: the runs and
            // the keys are counted for the first that is asked of them.
            let census: std::collections::BTreeMap<String, u64> =
                r.memory_census().into_iter().collect();
            let of = |name: &str| census.get(name).copied().unwrap_or(0);
            bytes = bytes.max(of("snap_fs_cap") + of("snap_tables_cap"));
        }
        bytes
    };
    for r in &handles {
        scan_is(r, &model, &key(500), 20, "the first scan of a handle");
    }
    assert_eq!(db.snapshot_builds(), 1, "one sort for sixteen handles");
    let one = held(&db, &handles);
    for round in 1..=60 {
        for i in 0..50 {
            put(&mut db, &mut model, 20_000 + round * 50 + i);
        }
        db.commit().expect("commit");
        for (n, r) in handles.iter().enumerate() {
            let from = key((round * 1_013 + n * 6_007) % 100_003);
            scan_is(r, &model, &from, 20, "a scan past a commit");
        }
        assert_eq!(
            (db.snapshot_builds(), db.snapshot_extends()),
            (1, round as u64),
            "a commit's keys filed once for sixteen handles"
        );
    }
    let now = held(&db, &handles);
    assert!(
        now < one * 2,
        "a handle holds {now} bytes of order after sixty commits, {one} at the first"
    );
    for r in &handles {
        scan_is(r, &model, b"", usize::MAX, "every key");
    }
    drop(handles);
    db.close().expect("close");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Handles each at a commit of its own, or reading what is staged, scan by
/// the one order the live table has: each scan answers its own commit's
/// keys, however far past it the order was filed for another handle, by a
/// few keys or by thousands, and whatever batches were dropped since; over
/// a hashed table and over the table of an ordered run, whose entries a
/// scan may not be handed past its commit.
#[test]
fn handles_at_commits_of_their_own_scan_by_one_order() {
    for (name, ordered, seal_bytes) in [
        ("hashed", false, 256 << 20),
        ("hashed, sealing", false, 200 << 10),
        ("an ordered run", true, 256 << 20),
        ("ordered runs, sealing", true, 200 << 10),
    ] {
        let dir = common::scratch("handle-own-commits");
        let mut db = Db::create(
            &dir,
            Options {
                scan_block_cache: false,
                seal_bytes,
                ..common::options()
            },
        )
        .expect("create");
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rng = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) as usize % n
        };
        let mut committed = std::sync::Arc::new(Kept::new());
        // Each handle with the commit it is held at, where it is.
        type Held = Option<std::sync::Arc<Kept>>;
        let mut handles: Vec<(Reader, Held)> = (0..6)
            .map(|_| (db.reader().expect("a handle"), None))
            .collect();
        let dirty = db.reader().expect("a handle");
        dirty.set_isolation(Isolation::Dirty);
        let (mut next, mut far, mut runs) = (0usize, 0usize, 0usize);
        for round in 0..60 {
            let what = format!("{name}, round {round}");
            let mut staged = Kept::clone(&committed);
            for part in 0..2 {
                for _ in 0..[1, 9, 300, 3_000][rng(4)] {
                    let k = if ordered {
                        next += 1 + rng(3);
                        format!("k{next:09}").into_bytes()
                    } else {
                        format!("k{:09}", rng(400_000)).into_bytes()
                    };
                    let v = format!("{round}-{part}").into_bytes();
                    if ordered {
                        // A run takes appends of keys past its last.
                        db.append(&k, &v);
                        staged.insert(k, v);
                    } else if rng(9) == 0 {
                        db.delete(&k);
                        staged.remove(&k);
                    } else {
                        db.put(&k, &v);
                        staged.insert(k, v);
                    }
                }
                runs += db.run_synced_bytes().is_some() as usize;
                // Staged, with the last commit beside it.
                let from = format!("k{:09}", rng(next.max(400_000))).into_bytes();
                scan_is(&dirty, &staged, &from, 30, &format!("{what}: under dirty"));
                scan_is(&db, &staged, &from, 30, &format!("{what}: the writer's"));
                for (r, at) in &handles[rng(6)..] {
                    let want = at.as_ref().unwrap_or(&committed);
                    scan_is(r, want, &from, 30, &format!("{what}: beside the staged"));
                }
            }
            if rng(6) == 0 {
                db.rollback().expect("rollback");
            } else {
                db.commit().expect("commit");
                committed = std::sync::Arc::new(staged);
            }
            for (r, at) in handles.iter_mut() {
                match rng(12) {
                    0 | 1 => {
                        // A new one, where it holds one already.
                        r.set_isolation(Isolation::Snapshot);
                        *at = Some(committed.clone());
                    }
                    2 => {
                        r.release();
                        *at = None;
                    }
                    _ => {}
                }
                let want = at.as_ref().unwrap_or(&committed);
                far = far.max(committed.len().saturating_sub(want.len()));
                let (from, limit) = match rng(8) {
                    0 => (Vec::new(), usize::MAX),
                    n => (format!("k{:09}", rng(400_000)).into_bytes(), n * n * 9),
                };
                scan_is(r, want, &from, limit, &format!("{what}: a handle's"));
            }
        }
        // The premises: handles far enough behind that what the order holds
        // past them is cut, and the table of the kind the case names.
        assert!(far > 4_096, "{name}: the furthest behind was {far} keys");
        assert_eq!(runs > 30, ordered, "{name}: a run open at {runs} of 120");
        drop((handles, dirty));
        db.close().expect("close");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The order the scans of a store with no partition yet filed on its live
/// table is what the block cache's snapshot begins from once there is one:
/// nothing is sorted again at the first partition, for the writer or for a
/// handle, and each reads every key.
#[test]
fn the_first_partition_takes_up_the_order_the_merges_filed() {
    let dir = common::scratch("handle-first-partition");
    let mut db = Db::create(
        &dir,
        Options {
            l0_trigger: 1,
            ..common::options()
        },
    )
    .expect("create");
    let mut model = Kept::new();
    let put = |db: &mut Db, model: &mut Kept, i: usize, v: &[u8]| {
        db.put(&key(i), v);
        model.insert(key(i), v.to_vec());
    };
    let r = db.reader().expect("a handle");
    for i in 0..3_000 {
        put(&mut db, &mut model, i * 7 % 3_000, b"sealed");
    }
    db.commit().expect("commit");
    db.hold_seal_landing(true);
    db.seal().expect("seal");
    for i in 0..2_000 {
        put(&mut db, &mut model, i * 11 % 6_000, b"live");
    }
    db.commit().expect("commit");
    assert_eq!(db.levels(), (0, 0), "nothing has landed");
    let from = [Vec::new(), key(1_500), key(5_990)];
    for from in &from {
        scan_is(&db, &model, from, 300, "the writer over two tables");
        scan_is(&r, &model, from, 300, "a handle over two tables");
    }
    for i in 0..20 {
        put(&mut db, &mut model, 6_000 + i, b"live, later");
    }
    db.commit().expect("commit");
    scan_is(&r, &model, b"", usize::MAX, "a handle past a commit");
    let builds = db.snapshot_builds();
    db.hold_seal_landing(false);
    db.settle().expect("settle");
    assert!(db.levels().0 > 0, "a partition");
    for (name, reader) in [("the writer", &*db), ("a handle", &r)] {
        for from in &from {
            scan_is(reader, &model, from, 300, &format!("{name}, partitioned"));
        }
        scan_is(reader, &model, b"", usize::MAX, name);
    }
    assert!(db.blocks_built().0 > 0, "the scans were the block cache's");
    assert_eq!(db.snapshot_builds(), builds, "nothing was sorted again");
    drop(r);
    db.close().expect("close");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A handle at an older commit does not begin its blocks' snapshot from an
/// order that a merge has filed past that commit: published as the older
/// commit's, it would have the keys past it filed a second time by the next
/// scan, which would hand each over twice. The merge is a handle's whose tables
/// the cache's budget refuses, over the live table of a partitioned store.
#[test]
fn a_handle_at_an_older_commit_takes_no_order_that_goes_past_it() {
    let dir = common::scratch("handle-order-past");
    let opts = |budget: usize| Options {
        scan_cache_bytes: budget,
        // Nobody makes a snapshot but whoever scans.
        scan_cache_ahead: false,
        commit_forms: false,
        upkeep: supdb::Upkeep::Inline,
        l0_trigger: 100,
        ..common::options()
    };
    let mut model = Kept::new();
    let put = |db: &mut Db, model: &mut Kept, i: usize, v: &[u8]| {
        db.put(&key(i), v);
        model.insert(key(i), v.to_vec());
    };
    // Every third key in partitions; what one handle's tables take.
    let mut db = Db::create(&dir, opts(1 << 30)).expect("create");
    for i in (0..9_000).step_by(3) {
        put(&mut db, &mut model, i, b"sealed");
    }
    db.commit().expect("commit");
    db.flush().expect("flush");
    db.settle().expect("settle");
    assert!(db.levels().0 > 0, "a partition");
    scan_is(&db, &model, b"", usize::MAX, "the writer");
    let tables = db.tables_held().0 as usize;
    db.close().expect("close");

    // The budget has room for one handle's beside none: `at` and `other` are
    // claimed before any stand, and `merges` once `other`'s do.
    let mut db = Db::open(&dir, opts(tables + tables / 2)).expect("open");
    let at = db.reader().expect("a handle");
    let other = db.reader().expect("a handle");
    scan_is(&other, &model, b"", usize::MAX, "by blocks");
    let refused = db.tables_held().1;
    let merges = db.reader().expect("a handle");
    assert_eq!(db.tables_held().1, refused + 1, "a handle without tables");
    // A state nobody has scanned, so that no snapshot of it stands.
    put(&mut db, &mut model, 1, b"sealed later");
    db.commit().expect("commit");
    db.flush().expect("flush");
    for i in 0..500 {
        put(&mut db, &mut model, i * 3 + 1, b"live");
    }
    db.commit().expect("commit");
    at.set_isolation(Isolation::Snapshot);
    let then = model.clone();
    for i in 0..500 {
        put(&mut db, &mut model, i * 3 + 2, b"live, later");
    }
    db.commit().expect("commit");
    let merged = db.forms_off_counts()[2];
    scan_is(&merges, &model, b"", usize::MAX, "by a merge");
    assert!(db.forms_off_counts()[2] > merged, "not by blocks");
    let blocks = db.blocks_built().0;
    for from in [Vec::new(), key(301)] {
        for limit in [100, 1_000, usize::MAX] {
            scan_is(&at, &then, &from, limit, "at the older commit");
        }
    }
    assert!(db.blocks_built().0 > blocks, "by blocks");
    // Which begins from the snapshot the older commit's scan left.
    scan_is(&other, &model, b"", usize::MAX, "at the newer commit");
    drop((at, other, merges));
    db.close().expect("close");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The order a merge walked is let go of with the table it is of, whose keys it
/// has in memory: by the writer as the table is frozen, whichever way that goes
/// (`Options::freeze_settles`), and by a handle at its next scan, by blocks too,
/// which wants no order.
#[test]
fn an_order_goes_with_the_table_it_is_of() {
    for settles in [false, true] {
        let dir = common::scratch("handle-order-goes");
        let opts = Options {
            freeze_settles: settles,
            l0_trigger: 1,
            upkeep: supdb::Upkeep::Inline,
            ..common::options()
        };
        let mut db = Db::create(&dir, opts).expect("create");
        let mut model = Kept::new();
        for i in 0..3_000 {
            db.put(&key(i), b"value");
            model.insert(key(i), b"value".to_vec());
        }
        db.commit().expect("commit");
        let r = db.reader().expect("a handle");
        // Orders and snapshots, and their bytes; what is none is not named.
        let held = |r: &Reader| {
            let census: std::collections::BTreeMap<String, u64> =
                r.memory_census().into_iter().collect();
            ["snap_fs_n", "snap_fs_used"].map(|k| census.get(k).copied().unwrap_or(0))
        };
        scan_is(&db, &model, b"", usize::MAX, "the writer, by a merge");
        scan_is(&r, &model, b"", usize::MAX, "a handle, by a merge");
        for r in [&*db, &r] {
            let [n, bytes] = held(r);
            assert!(n == 1 && bytes > 3_000 * 8, "an order: {n}, {bytes} bytes");
        }
        db.flush().expect("flush");
        assert_eq!(held(&db), [0, 0], "the writer's, its table landed");
        db.settle().expect("settle");
        assert!(db.levels().0 > 0, "a partition");
        db.put(&key(7), b"written over");
        model.insert(key(7), b"written over".to_vec());
        db.commit().expect("commit");
        scan_is(&r, &model, b"", usize::MAX, "a handle, by blocks");
        assert!(r.block_cache_bytes() > 0, "by blocks");
        let [n, bytes] = held(&r);
        assert!(n <= 1 && bytes < 1_000, "its blocks' alone: {n}, {bytes}");
        drop(r);
        db.close().expect("close");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A rollback takes the order that the writer's scan of the batch made with it,
/// which holds the table the batch was in: a writer that scans no more would
/// keep both. A scan reads what is staged after it, as many other keys, which
/// have the entries that the first had. For a run and for a hashed table.
#[test]
fn a_scan_after_a_rollback_reads_what_was_staged_since() {
    for run in [true, false] {
        let dir = common::scratch("handle-order-rollback");
        let mut db = Db::create(&dir, common::options()).expect("create");
        let mut model = Kept::new();
        let put = |db: &mut Db, model: &mut Kept, keys: std::ops::Range<usize>, v: &[u8]| {
            for n in 0..keys.len() {
                let k = key(keys.start + if run { n } else { n * 7 % keys.len() });
                if run {
                    // A run takes appends of keys past its last.
                    db.append(&k, v);
                } else {
                    db.put(&k, v);
                }
                model.insert(k, v.to_vec());
            }
        };
        let orders = |db: &Db| {
            let census = db.memory_census();
            census.iter().find(|c| c.0 == "snap_fs_n").map(|c| c.1)
        };
        // Before the first commit: a run has no file yet.
        put(&mut db, &mut model, 0..1_000, b"staged");
        scan_is(&db, &model, b"", usize::MAX, "the first batch");
        assert_eq!(orders(&db), Some(1), "a run {run}: the first scan's");
        db.rollback().expect("rollback");
        assert_eq!(orders(&db), None, "a run {run}: the first batch's");
        put(&mut db, &mut model, 0..1_000, b"committed");
        db.commit().expect("commit");
        assert_eq!(db.run_synced_bytes().is_some(), run, "the table's kind");
        let committed = model.clone();
        for (round, keys) in [1_000..1_100, 1_050..1_150, 2_000..2_100]
            .into_iter()
            .enumerate()
        {
            let what = |s: &str| format!("a run {run}, round {round}: {s}");
            model = committed.clone();
            put(&mut db, &mut model, keys, what("staged").as_bytes());
            scan_is(&db, &model, b"", usize::MAX, &what("the batch"));
            assert!(orders(&db).is_some(), "{}", what("the scan's order"));
            db.rollback().expect("rollback");
            assert_eq!(orders(&db), None, "{}", what("the order of what went"));
            if round == 1 {
                scan_is(&db, &committed, b"", usize::MAX, &what("rolled back"));
            }
        }
        db.close().expect("close");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The handles' memos of decoded groups share a room the store's memory limit
/// sets: one handle's may take all of it, and what many handles' hold between
/// them stays inside it as they read, whatever the first of them held; one
/// that most have left has the more again; and each answers as the store does
/// whatever its share is.
#[test]
fn the_memos_of_many_handles_stay_inside_a_share_of_the_memory_limit() {
    const KEYS: u32 = 60_000;
    const LIMIT: u64 = 64 << 20;
    let room = LIMIT / 64;
    let d = common::scratch("handle-memo-room");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_room(LIMIT, 0, 0);
    let opts = Options {
        zpages_inject: Some(inject),
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        zpages_stride: supdb::ZStride::Off,
        ..Options::default()
    };
    let key = |i: u32| format!("key-{i:012}").into_bytes();
    let value = |i: u32| format!("{i:>0100}").into_bytes();
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..KEYS {
        db.append(&key(i), &value(i));
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    // A key of every group there is, in no order, and each twice running: a
    // group enters a memo at its second touch.
    let reads = |r: &Reader, at: u32| {
        for n in 0..KEYS / 10 {
            let i = n * 7919 % (KEYS / 10) * 10 + at % 10;
            for _ in 0..2 {
                let mut got = Vec::new();
                r.read_all(&key(i), vf(&mut |v| got.push(v.to_vec())))
                    .unwrap();
                assert_eq!(got, [value(i)], "key {i}");
            }
        }
    };
    let held = |r: &Reader| {
        let census = r.memory_census();
        let of = |name: &str| census.iter().find(|(n, _)| n == name).map_or(0, |c| c.1);
        (of("memo_used"), of("memo_cap"))
    };
    let first = db.reader().unwrap();
    assert_eq!(held(&first), (0, 0), "a handle that has read nothing");
    reads(&first, 0);
    let alone = held(&first);
    assert!(
        alone.0 > room / 2 && alone.0 <= room,
        "one handle's memo holds {alone:?} of the {room} there are"
    );
    // The writer reads as they do, and its memo is one of them.
    let others: Vec<Reader> = (0..15).map(|_| db.reader().unwrap()).collect();
    let every = || others.iter().chain([&first, &db as &Reader]);
    for round in 0..2 {
        for (at, r) in every().enumerate() {
            reads(r, at as u32 + round);
        }
    }
    let all: Vec<(u64, u64)> = every().map(held).collect();
    let (used, cap) = all.iter().fold((0, 0), |a, h| (a.0 + h.0, a.1 + h.1));
    // Each its share or half of it, a share being of a size that halves.
    assert!(
        used <= room && all.iter().all(|h| h.0 > room / 17 / 4),
        "{used} bytes of groups in 17 memos, for a room of {room}: {all:?}"
    );
    // The buffers are whole pages, twice a group, and beside them stand the
    // tables, which are halved with the rest.
    assert!(cap <= 3 * room, "17 memos of {cap} bytes: {all:?}");
    drop(others);
    reads(&first, 5);
    // The writer's memo is there still: a half of the room each, or the half
    // of that which stands with one more beside them.
    let again = held(&first);
    assert!(again.0 > room / 8, "two left, and one holds {again:?}");
    drop(first);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A table the merging scans have filed is not sorted again once it freezes:
/// its seal takes the order they made, and so does every handle that scans
/// over it until it lands. One no scan has read is the seal's to sort.
#[test]
fn a_seal_and_its_readers_take_the_order_the_scans_filed() {
    for scanned in [true, false] {
        let d = common::scratch(&format!("handle-seal-order-{scanned}"));
        let opts = Options {
            seal_bytes: 1 << 30,
            scan_block_cache: false,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut want = Kept::new();
        let handles: Vec<Reader> = (0..4).map(|_| db.reader().unwrap()).collect();
        for batch in 0..30u32 {
            for n in 0..100u32 {
                let i = (batch * 100 + n) * 7919 % 3_000;
                let (key, value) = (format!("key-{i:05}"), format!("{batch}"));
                db.put(key.as_bytes(), value.as_bytes());
                want.insert(key.into_bytes(), value.into_bytes());
            }
            db.commit().unwrap();
            if scanned {
                let r = &handles[batch as usize % 4];
                scan_is(r, &want, b"key-01", 200, "over the live table");
            }
        }
        let sorts = db.seal_waits().seal_sorts;
        db.hold_seal_landing(true);
        db.seal().unwrap();
        // A write above the frozen table, so that a scan reads both.
        db.put(b"key-00000", b"after");
        want.insert(b"key-00000".to_vec(), b"after".to_vec());
        db.commit().unwrap();
        if scanned {
            for r in &handles {
                scan_is(r, &want, b"", usize::MAX, "over the frozen table");
            }
            assert!(db.in_flight().0, "the seal landed under the scans");
        }
        db.hold_seal_landing(false);
        db.settle().unwrap();
        for r in &handles {
            scan_is(r, &want, b"", usize::MAX, "after the landing");
        }
        let sorted = (db.seal_waits().seal_sorts - sorts, db.frozen_sorts());
        let expect = if scanned { (0, 0) } else { (1, 0) };
        assert_eq!(sorted, expect, "sorts by the seal and by the readers");
        drop(handles);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Handles under each isolation over a store loaded in key order, walked at
/// random beside the writer: keys above every other put and left staged,
/// committed or dropped, a seal held at its landing and let go, and a scan or
/// a count by any handle, or the writer's own scan, between any two of these.
/// Each is held to the keys the walk itself has written, by whether their
/// commit was made, and not to another handle, which would share what one
/// keeps of the store. A few walks here, and more where
/// `SUPDB_HANDLE_WALKS` says how many.
#[test]
fn handles_beside_an_ordered_load_read_their_own_commit() {
    let walks: u64 = std::env::var("SUPDB_HANDLE_WALKS")
        .map(|n| n.parse().expect("SUPDB_HANDLE_WALKS is a number"))
        .unwrap_or(24);
    let rows = |keys: &[usize]| -> Rows {
        keys.iter()
            .map(|&i| (key(i), format!("v{i}").into_bytes()))
            .collect()
    };
    let scanned = |r: &Reader| match Call::Scan(b"".to_vec(), usize::MAX).plain(r) {
        Answer::Scan(_, rows) => rows,
        _ => unreachable!(),
    };
    // The landings with a batch staged that a scan had read.
    let mut across = 0;
    for seed in 0..walks {
        let what = format!("walk {seed}");
        let dir = common::scratch("handle-ordered-load");
        let opts = Options {
            // The default, by which puts in key order are a run.
            direct_puts: true,
            scan_block_cache: seed % 2 == 0,
            ..common::options()
        };
        let mut db = Db::create(&dir, opts).expect("create");
        let mut rng = (seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut draw = |n: usize| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng >> 11) as usize % n
        };
        let mut next = 0;
        let mut committed: Vec<usize> = Vec::new();
        let mut staged: Vec<usize> = Vec::new();
        let hs: Vec<Reader> = (0..3).map(|_| db.reader().expect("a handle")).collect();
        // What each handle is to read: a snapshot's keys, or none for the
        // store's as it stands.
        let mut held: Vec<Option<Vec<usize>>> = vec![None; hs.len()];
        hs[0].set_isolation(Isolation::Dirty);
        let (mut landing, mut read, mut wrote) = (false, false, false);
        for step in 0..500 {
            let what = format!("{what}, step {step}");
            // Half of what moves the store is looked at next by one who
            // reads what is staged: the writer, or the first handle.
            let looks = std::mem::take(&mut wrote) && draw(2) == 0;
            let step = if looks { 11 + 2 * draw(2) } else { draw(19) };
            wrote = step < 9;
            match step {
                0 | 1 => {
                    for _ in 0..=draw(4) {
                        db.put(&key(next), format!("v{next}").as_bytes());
                        staged.push(next);
                        next += 1;
                    }
                    read = false;
                }
                2 => {
                    db.commit().expect("commit");
                    committed.append(&mut staged);
                }
                3 if !landing => {
                    db.rollback().expect("rollback");
                    staged.clear();
                }
                4..=6 if !landing && !committed.is_empty() => {
                    db.commit().expect("commit");
                    committed.append(&mut staged);
                    db.hold_seal_landing(true);
                    db.seal().expect("seal");
                    landing = true;
                }
                // Mostly beside keys staged and read.
                7 | 8 if landing && ((read && !staged.is_empty()) || draw(4) == 0) => {
                    db.hold_seal_landing(false);
                    db.settle().expect("settle");
                    landing = false;
                    across += u32::from(read && !staged.is_empty() && db.live_ordered());
                }
                9 => {
                    let i = 1 + draw(hs.len() - 1);
                    if held[i].take().is_some() {
                        hs[i].release();
                    } else {
                        hs[i].snapshot();
                        held[i] = Some(committed.clone());
                    }
                }
                10 => {
                    let to = match draw(4) {
                        0 => Isolation::Latest,
                        _ => Isolation::Dirty,
                    };
                    hs[0].set_isolation(to);
                }
                11 => {
                    let mut got = Rows::new();
                    db.scan(
                        b"",
                        usize::MAX,
                        kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
                    )
                    .expect("scan");
                    assert!(
                        got == rows(&[&committed[..], &staged].concat()),
                        "{what}: the writer's own"
                    );
                    read = true;
                }
                n => {
                    let i = if looks { 0 } else { draw(hs.len()) };
                    let dirty = hs[i].isolation() == Isolation::Dirty;
                    let want = match &held[i] {
                        Some(keys) => keys.clone(),
                        None if dirty => [&committed[..], &staged].concat(),
                        None => committed.clone(),
                    };
                    if n == 12 && next > 0 {
                        let k = next - 1 - draw(next.min(8));
                        let count = hs[i].count(&key(k)).expect("count");
                        assert_eq!(count, u64::from(want.contains(&k)), "{what}: {k}");
                    } else {
                        assert!(scanned(&hs[i]) == rows(&want), "{what}: handle {i}");
                        read |= dirty;
                    }
                }
            }
        }
        db.hold_seal_landing(false);
        drop(hs);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(
        across > 0,
        "premise: a landing beside a run's staged keys, read"
    );
}
