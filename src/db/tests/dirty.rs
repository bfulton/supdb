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
    /// The writer with a dropped batch's key put back in the live table and
    /// not yet logged again (`MemTable::unlink_staged`).
    HeadBack,
    /// A count between a key's head and what the entry keeps of its chain
    /// (`MemTable::count_kept`).
    CountHead,
    /// The same count between what it read and its look at the head again.
    CountRead,
    /// The writer with a write at its key's head, the entry's count and mark
    /// still those of the write before it (`MemTable::write`, `put_with`).
    HeadStored,
    /// The writer with the write's count stored too, and neither the mark of
    /// its tombstone nor its log entry.
    Counted,
    /// The writer with a commit's batch lent to the upkeep and not yet
    /// synced (`Db::commit`).
    BeforeSync,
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

pub(super) fn set_look(at: At, look: impl FnOnce() + 'static) {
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

/// A read under `Isolation::Dirty` begun while the writer drops a batch from
/// the table where it lies answers every key with what was committed or what
/// was staged: at each key put back, where the log's last entry names a key
/// whose newest chunk is older than other keys' committed ones, or one that
/// holds none.
#[test]
fn a_dirty_read_begun_while_a_batch_is_dropped_reads_every_committed_key() {
    let keys = [&b"a"[..], b"b", b"c", b"d", b"new"];
    for last in keys {
        let name = String::from_utf8_lossy(last).into_owned();
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-dirty-drop-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            direct_ingest: false,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        // One key's committed value in a segment, the others' in the table.
        db.append(b"d", b"old");
        db.commit().unwrap();
        db.flush().unwrap();
        for k in &keys[..3] {
            db.append(k, b"old");
        }
        // Enough beside them that the batch is not weighed over it.
        db.append(b"zz", &[b'v'; 4000]);
        db.commit().unwrap();
        let dirty = db.reader().unwrap();
        dirty.set_isolation(Isolation::Dirty);
        for k in keys.iter().filter(|&&k| k != last).chain([&last]) {
            db.put(k, b"staged");
        }
        let seen = std::rc::Rc::new(std::cell::Cell::new(0));
        fn again(dirty: Reader, seen: std::rc::Rc<std::cell::Cell<u32>>) {
            set_look(At::HeadBack, move || {
                seen.set(seen.get() + 1);
                let mut scan = Vec::new();
                dirty
                    .scan(b"", usize::MAX, |k, v| {
                        scan.push((k.to_vec(), v.to_vec()));
                    })
                    .unwrap();
                for k in [&b"a"[..], b"b", b"c", b"d", b"new"] {
                    let mut point = Vec::new();
                    dirty.read_all(k, |v| point.push(v.to_vec())).unwrap();
                    let scan: Vec<_> = scan
                        .iter()
                        .filter(|(at, _)| at == k)
                        .map(|(_, v)| v.clone())
                        .collect();
                    let n = dirty.count(k).unwrap();
                    // Each read by itself: the next may begin a key later.
                    assert!(n == 1 || (n == 0 && k == b"new"), "{k:?}: {n} counted");
                    for got in [&point, &scan] {
                        let sound = match got.as_slice() {
                            [v] => v == b"staged" || (v == b"old" && k != b"new"),
                            [] => k == b"new",
                            _ => false,
                        };
                        assert!(sound, "{k:?}: {got:?}");
                    }
                }
                again(dirty, seen);
            });
        }
        again(dirty, seen.clone());
        db.rollback().unwrap();
        LOOK.with(|l| l.borrow_mut().take());
        assert_eq!(seen.get(), 5, "premise: a look at each key put back");
        assert_eq!(db.seal_waits().tables_remade, 0, "premise: where it lies");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
