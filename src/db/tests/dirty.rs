use super::*;

/// Where a test looks in from inside the engine, on the thread that comes
/// by there (`look`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum At {
    /// The writer between a run's close and its staged tail's frames
    /// (`Db::leave_direct`).
    LeftRun,
    /// The writer between the cut of a run's staged tail from its table
    /// and the publish of the table that has it (`Db::close_direct_under`).
    RunCut,
    /// A read under `Isolation::Dirty` that found the live table a run the
    /// writer is leaving (`Reader::dirty_at`).
    RunLeaving,
    /// A read under `Isolation::Dirty` between the write log's length and
    /// the write it names (`MemTable::written_at`).
    LogRead,
}

type Look = (At, Box<dyn FnOnce()>);

thread_local! {
    static LOOK: std::cell::RefCell<Option<Look>> = const { std::cell::RefCell::new(None) };
}

/// This thread comes by `at`: the look a test set there, once.
pub(super) fn look(at: At) {
    let set = LOOK.with(|l| {
        let mut l = l.borrow_mut();
        l.take_if(|(there, _)| *there == at)
    });
    if let Some((_, look)) = set {
        look();
    }
}

fn set_look(at: At, look: impl FnOnce() + 'static) {
    LOOK.with(|l| *l.borrow_mut() = Some((at, Box::new(look))));
}

/// The position a read under `Isolation::Dirty` takes is one position: a
/// writer that writes another key, and then the key the log's last entry
/// names again, between the reader's look at the log and its look at that
/// key leaves the reader with the log, the count and the watermark of all
/// three writes, never a log that stops before a write the watermark shows.
#[test]
fn a_dirty_position_is_of_one_moment_beside_a_writer() {
    let dir = std::env::temp_dir().join(format!("supdb-next-dirty-at-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"a", b"1");
    let mem = {
        let _op = db.op();
        db.mem().clone()
    };
    assert!(
        !mem.ordered && mem.shared.is_none(),
        "premise: the one writer's hashed table"
    );
    assert_eq!(mem.log_len(), 1, "premise: one write");
    let db = std::rc::Rc::new(std::cell::RefCell::new(db));
    let (theirs, done) = (db.clone(), std::rc::Rc::new(std::cell::Cell::new(false)));
    let ran = done.clone();
    set_look(At::LogRead, move || {
        let mut db = theirs.borrow_mut();
        db.put(b"b", b"2");
        db.put(b"a", b"3");
        ran.set(true);
    });
    let (log, len, wm) = mem.written_at();
    assert!(done.get(), "premise: the writer wrote in between");
    assert_eq!((log, len), (3, 2), "the writes and the keys the read is of");
    let shown = |k: &[u8]| {
        let e = mem.get(k, len).expect("a key of the table");
        MemTable::head(e) < wm
    };
    assert!(shown(b"a") && shown(b"b"), "the watermark shows both");
    drop(mem);
    drop(std::rc::Rc::into_inner(db).expect("the look is spent"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A handle under `Isolation::Dirty` reads the keys staged in a run while
/// the writer leaves the run, by a point read and by a scan, in the order
/// they were staged, and one under `Isolation::Latest` reads none of them:
/// with the run's file open behind a commit, and with nothing of the run
/// committed.
#[test]
fn a_dirty_handle_reads_the_staged_tail_while_the_writer_leaves_a_run() {
    for committed in [0usize, 300] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-leave-run-{committed}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            direct_ingest: true,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let key = |i: usize| format!("k{i:06}").into_bytes();
        for i in 0..committed {
            db.append(&key(i), b"committed");
        }
        db.commit().unwrap();
        for i in committed..committed + 40 {
            db.append(&key(i), format!("staged {i}").as_bytes());
        }
        let ordered = {
            let _op = db.op();
            db.mem().ordered
        };
        assert!(ordered, "premise: the staged keys are in a run");
        assert_eq!(db.direct.is_some(), committed > 0, "premise: its file");
        let dirty = db.reader().unwrap();
        dirty.set_isolation(Isolation::Dirty);
        let latest = db.reader().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        set_look(At::LeftRun, move || {
            let walk = |r: &Reader| {
                let mut got = Vec::new();
                r.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
                    .unwrap();
                got
            };
            let mut point = Vec::new();
            dirty
                .read_all(&key(committed + 7), |v| point.push(v.to_vec()))
                .unwrap();
            tx.send((point, walk(&dirty), walk(&latest))).unwrap();
        });
        // Below the run's greatest: the write leaves the run.
        db.append(b"a", b"below");
        let (point, scan, seen) = rx.try_recv().expect("premise: the writer left the run");
        let want: Vec<_> = (0..committed + 40)
            .map(|i| match i < committed {
                true => (key(i), b"committed".to_vec()),
                false => (key(i), format!("staged {i}").into_bytes()),
            })
            .collect();
        let tag = format!("{committed} committed");
        let bytes = |r: std::ops::Range<usize>| -> usize {
            want[r].iter().map(|(k, v)| k.len() + v.len()).sum()
        };
        assert_eq!(
            db.mem_bytes,
            bytes(committed..want.len()) + "abelow".len(),
            "{tag}: the live table is charged the tail and the write"
        );
        assert_eq!(
            point,
            [want[committed + 7].1.clone()],
            "{tag}: a point read of a staged key"
        );
        assert!(
            scan == want,
            "{tag}: a scan reads {} of {}",
            scan.len(),
            want.len()
        );
        assert!(
            seen == want[..committed],
            "{tag}: a staged key read under Latest"
        );
        db.commit().unwrap();
        let mut n = 0;
        db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
        assert_eq!(n, want.len() + 1, "{tag}: committed");
        // And by the log, which holds the tail behind the run.
        db.crash();
        let db = Db::open(&dir, Options::default()).unwrap();
        let mut n = 0;
        db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
        assert_eq!(n, want.len() + 1, "{tag}: recovered");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A read under `Isolation::Dirty` that begins after the writer has cut a
/// run's staged tail from the run's table and before the table that has it
/// is live reads the tail: it waits for that publish and answers from it,
/// begun as a read of its own and as a handle's move inside another read.
#[test]
fn a_dirty_read_begun_while_a_run_is_cut_reads_its_staged_tail() {
    for nested in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-run-cut-{nested}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            direct_ingest: true,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        for i in 0..300 {
            db.append(format!("k{i:06}").as_bytes(), b"committed");
        }
        db.commit().unwrap();
        db.append(b"k000300", b"staged");
        assert!(db.direct.is_some(), "premise: a run with a file");
        let r = db.reader().unwrap();
        #[derive(Debug, PartialEq)]
        enum Said {
            Waits,
            Read(Vec<Vec<u8>>),
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let rx = std::rc::Rc::new(rx);
        let next = |rx: &std::sync::mpsc::Receiver<Said>| {
            rx.recv_timeout(std::time::Duration::from_secs(30))
                .expect("the reader says what it met")
        };
        let first = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (met, theirs) = (first.clone(), rx.clone());
        set_look(At::RunCut, move || {
            let waits = tx.clone();
            let reader = std::thread::spawn(move || {
                set_look(At::RunLeaving, move || waits.send(Said::Waits).unwrap());
                let mut got = Vec::new();
                let mut staged = || {
                    r.set_isolation(Isolation::Dirty);
                    r.read_all(b"k000300", |v| got.push(v.to_vec())).unwrap();
                };
                if nested {
                    r.read_all(b"k000000", |_| staged()).unwrap();
                } else {
                    staged();
                }
                tx.send(Said::Read(got)).unwrap();
            });
            // The writer goes on once the read has met the cut run, whether
            // it waits there or has answered from it.
            *met.borrow_mut() = Some((next(&theirs), reader));
        });
        // Below the run's greatest: the write leaves the run.
        db.append(b"a", b"below");
        let (first, reader) = first
            .borrow_mut()
            .take()
            .expect("premise: the writer cut the run");
        assert_eq!(first, Said::Waits, "nested {nested}: what the read met");
        assert_eq!(
            next(&rx),
            Said::Read(vec![b"staged".to_vec()]),
            "nested {nested}: the staged key"
        );
        reader.join().unwrap();
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A writer that panics between a run's cut and the publish of the table in
/// its place leaves no read under `Isolation::Dirty` waiting: the word on
/// the run goes with the unwinding, and the read answers from the run.
#[test]
fn a_dirty_read_does_not_wait_for_a_writer_that_panicked() {
    let dir = std::env::temp_dir().join(format!("supdb-next-run-panic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: true,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.append(b"k1", b"committed");
    db.commit().unwrap();
    db.append(b"k2", b"staged");
    assert!(db.direct.is_some(), "premise: a run with a file");
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Dirty);
    set_look(At::RunCut, || panic!("a test's, at the cut"));
    let left = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.append(b"a", b"below")));
    assert!(left.is_err(), "premise: the writer panicked at the cut");
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut got = Vec::new();
        r.read_all(b"k1", |v| got.push(v.to_vec())).unwrap();
        tx.send(got).unwrap();
    });
    let got = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the read answers");
    assert_eq!(got, [b"committed".to_vec()]);
    reader.join().unwrap();
    db.crash();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A cursor made after its handle took a snapshot from inside an operation
/// is of the snapshot whole: every key it holds, of a table longer than the
/// one the handle read before, and none the writer has staged and not
/// committed, though the handle's own reads were under `Isolation::Dirty`
/// and another cursor of theirs still stands.
#[test]
fn a_cursor_over_a_snapshot_taken_inside_a_dirty_read_is_the_snapshots() {
    let dir = std::env::temp_dir().join(format!("supdb-next-dirty-moved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let walked = |c: &mut Cursor<'_>| {
        let mut keys = Vec::new();
        while let Some((k, _)) = c.next_value().unwrap() {
            keys.push(k.to_vec());
        }
        keys
    };

    // A table that grew past the one the handle's cursor is over.
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    for i in 0..10 {
        db.put(&key(i), b"v");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Dirty);
    let c0 = r.cursor(b"", usize::MAX);
    db.flush().unwrap();
    for i in 10..3_010 {
        db.put(&key(i), b"v");
    }
    db.commit().unwrap();
    r.snapshot();
    let keys = walked(&mut r.cursor(b"", usize::MAX));
    assert_eq!(keys.len(), 3_010, "every key of the snapshot");
    assert!(keys.iter().enumerate().all(|(i, k)| *k == key(i)));
    drop(c0);
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();

    // A key staged at the snapshot, and one more once the cursor is made.
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"a", b"v");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Dirty);
    let c0 = r.cursor(b"", usize::MAX);
    db.put(b"b", b"staged");
    let beside = db.reader().unwrap();
    beside.set_isolation(Isolation::Dirty);
    assert_eq!(beside.count(b"b").unwrap(), 1, "premise: staged");
    drop(beside);
    r.snapshot();
    let mut c = r.cursor(b"", usize::MAX);
    db.put(b"c", b"staged");
    assert_eq!(walked(&mut c), [b"a"], "what was committed alone");
    drop((c, c0));
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A range under `Isolation::Dirty` walks its later pages by the order its
/// first used, though a key was put since: over a table of many unsealed
/// keys, ranges that each see a new key build a few orders between them and
/// not one each.
#[test]
fn a_dirty_ranges_later_pages_sort_no_table_again() {
    const KEYS: usize = 20_000;
    const RANGES: usize = 50;
    let dir = std::env::temp_dir().join(format!("supdb-next-dirty-pages-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..KEYS {
        db.put(format!("k{i:06}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Dirty);
    r.scan(b"", 1, |_, _| {}).unwrap();
    let built = db.snapshot_builds();
    for i in 0..RANGES {
        let mut n = 0;
        r.scan_prefix(format!("k{:04}", 100 + i).as_bytes(), usize::MAX, |_, _| {
            if n == 0 {
                db.put(format!("n{i:06}").as_bytes(), b"v");
            }
            n += 1;
        })
        .unwrap();
        assert_eq!(n, 100, "range {i}, of more pages than one");
    }
    {
        let _op = db.op();
        assert_eq!(db.r.mem_len(), KEYS + RANGES, "premise: none sealed");
    }
    let built = db.snapshot_builds() - built;
    assert!(built <= 3, "{built} orders built in {RANGES} ranges");
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
