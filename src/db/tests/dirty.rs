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
    /// A read under `Isolation::Dirty` that has its position, before it
    /// reads by it (`Reader::dirty_at`).
    Positioned,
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
    /// still those of the write before it (`MemTable::write`, `put`).
    HeadStored,
    /// The writer with the write's count stored too, and not its log entry
    /// (`MemTable::write`).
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
    let dir = crate::scratch::path("dirty-at");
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
        let dir = crate::scratch::path(&format!("leave-run-{committed}"));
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
        let dir = crate::scratch::path(&format!("run-cut-{nested}"));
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
    let dir = crate::scratch::path("run-panic");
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
/// the table where it lies answers every key with what was committed, of a
/// handle whose own blocks hold the batch too: at each key put back, where the
/// log's last entry names a key whose newest chunk is older than other keys'
/// committed ones, or one that holds none.
#[test]
fn a_dirty_read_begun_while_a_batch_is_dropped_reads_every_committed_key() {
    let keys = [&b"a"[..], b"b", b"c", b"d", b"new"];
    for (last, read) in keys.iter().flat_map(|&k| [(k, false), (k, true)]) {
        let name = String::from_utf8_lossy(last).into_owned();
        let dir = crate::scratch::path(&format!("dirty-drop-{name}"));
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
        if read {
            // The handle's own blocks and snapshot hold the batch.
            let mut n = 0;
            for _ in 0..3 {
                dirty
                    .scan(b"", usize::MAX, |_, v| n += usize::from(v == b"staged"))
                    .unwrap();
            }
            assert_eq!(n, 15, "premise: the batch read by the handle");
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
                    assert_eq!(n, u64::from(k != b"new"), "{k:?} counted");
                    for got in [&point, &scan] {
                        let sound = match got.as_slice() {
                            [v] => v == b"old" && k != b"new",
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

/// A read under `Isolation::Dirty` begun before a rollback keeps the batch
/// it dropped to its end, of a hashed table too: the table is made again,
/// and the batch is not taken out of the one the read walks. With no such
/// read in progress the next is taken out where it lies, though the handle
/// stands, or one reads commits.
#[test]
fn a_dirty_read_keeps_the_batch_a_rollback_drops() {
    let dir = crate::scratch::path("dirty-kept");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let committed: Vec<_> = (0..40u8)
        .map(|i| (vec![b'k', i], vec![b'v'; 100]))
        .collect();
    for (k, v) in &committed {
        db.put(k, v);
    }
    db.commit().unwrap();
    let h = db.reader().unwrap();
    let staged = |db: &mut Db| {
        db.put(&[b'k', 7], b"staged");
        db.put(b"new", b"staged");
        db.delete(&[b'k', 9]);
    };
    let whole = |r: &Reader| {
        let mut got = Vec::new();
        r.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .unwrap();
        got
    };
    staged(&mut db);
    h.set_isolation(Isolation::Dirty);
    let batch = whole(&h);
    assert_eq!(batch.len(), 40, "premise: one put more and one deleted");
    // Inside a scan's callback, and then beside a cursor.
    let mut first = true;
    let mut seen = Vec::new();
    h.scan(b"", usize::MAX, |k, v| {
        if std::mem::take(&mut first) {
            db.rollback().unwrap();
            db.put(b"after", b"it");
            assert_eq!(whole(&h), batch, "a scan inside it");
            assert_eq!(h.count(b"new").unwrap(), 1);
            assert_eq!(h.count(&[b'k', 9]).unwrap(), 0);
        }
        seen.push((k.to_vec(), v.to_vec()));
    })
    .unwrap();
    assert_eq!(seen, batch, "the scan's own walk");
    assert_eq!(db.seal_waits().tables_remade, 1);
    db.rollback().unwrap();
    assert_eq!(whole(&h), committed, "one begun after");

    staged(&mut db);
    let c = h.cursor(b"", usize::MAX);
    let was = db.seal_waits().tables_remade;
    db.rollback().unwrap();
    assert_eq!(whole(&h), batch, "beside its cursor");
    drop(c);
    assert_eq!(db.seal_waits().tables_remade, was + 1);

    // A handle that began under a commit, and moved inside its read.
    staged(&mut db);
    h.set_isolation(Isolation::Latest);
    let mut n = 0;
    h.scan(b"", usize::MAX, |k, v| {
        if n == 0 {
            h.set_isolation(Isolation::Dirty);
            assert_eq!(whole(&h), batch, "premise: moved");
            db.rollback().unwrap();
            assert_eq!(whole(&h), batch, "moved inside a read");
        }
        assert_eq!((k, v), (&committed[n].0[..], &committed[n].1[..]));
        n += 1;
    })
    .unwrap();
    assert_eq!(n, 40);
    let was = db.seal_waits().tables_remade;

    // A later epoch than any the batch was read at.
    db.flush().unwrap();
    db.settle().unwrap();
    for (k, v) in &committed {
        db.put(k, v);
    }
    db.commit().unwrap();
    h.set_isolation(Isolation::Latest);
    staged(&mut db);
    let c = h.cursor(b"", usize::MAX);
    db.rollback().unwrap();
    assert_eq!(whole(&h), committed);
    drop(c);
    assert_eq!(db.seal_waits().tables_remade, was, "where it lies");
    drop(h);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A batch a Dirty read holds, dropped where the copy without it is refused
/// its blocks: it is not taken from under the read, no read begun after it
/// takes the batch again, and the failure is kept and said.
#[test]
fn a_batch_a_dirty_read_holds_is_kept_with_the_failure_where_no_copy_is_to_be_had() {
    let dir = crate::scratch::path("dirty-lost");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"a", b"old");
    db.commit().unwrap();
    let h = db.reader().unwrap();
    let dirty = db.reader().unwrap();
    dirty.set_isolation(Isolation::Dirty);
    db.put(b"a", b"staged");
    db.put(b"b", b"staged");
    let whole = |r: &Reader| {
        let mut got = Vec::new();
        r.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .unwrap();
        got
    };
    let old = vec![(b"a".to_vec(), b"old".to_vec())];
    let c = dirty.cursor(b"", usize::MAX);
    let batch = whole(&dirty);
    assert_eq!(batch.len(), 2, "premise");
    db.refuse_blocks(BlockSite::Any, 0, u64::MAX);
    let e = db.rollback().unwrap_err().to_string();
    db.refuse_blocks(BlockSite::Any, 0, 0);
    assert!(e.contains("refused"), "{e}");
    assert_eq!(whole(&dirty), batch, "the read keeps it");
    drop(c);
    assert_eq!(whole(&dirty), old, "the next is of the commit");
    assert_eq!(whole(&h), old, "a handle reads the commit");
    assert_eq!(whole(&db), old, "and the writer");
    db.put(b"c", b"after");
    let kept = db.commit().unwrap_err().to_string();
    assert!(kept.contains("refused"), "{kept}");
    drop((h, dirty, db));
    let db = Db::open(&dir, Options::default()).unwrap();
    assert_eq!(whole(&db), old, "and a reopen");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A cursor made after its handle took a snapshot from inside an operation
/// is of the snapshot whole: every key it holds, of a table longer than the
/// one the handle read before, and none the writer has staged and not
/// committed, though the handle's own reads were under `Isolation::Dirty`
/// and another cursor of theirs still stands.
#[test]
fn a_cursor_over_a_snapshot_taken_inside_a_dirty_read_is_the_snapshots() {
    let dir = crate::scratch::path("dirty-moved");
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
    let dir = crate::scratch::path("dirty-pages");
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

/// How the run a read is over loses its staged writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    /// A write below the run's greatest key moves them to another table.
    Below,
    /// The same, and a commit behind it.
    BelowCommitted,
    /// The same, and a flush.
    BelowFlushed,
    /// A rollback drops them.
    RolledBack,
}

const CUTS: [Cut; 4] = [
    Cut::Below,
    Cut::BelowCommitted,
    Cut::BelowFlushed,
    Cut::RolledBack,
];

/// The writer's live table.
fn live(db: &Db) -> std::sync::Arc<MemTable> {
    let _op = db.op();
    db.r.mem().clone()
}

fn run_key(i: usize) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

/// A store whose live table is a run of `committed` keys with `staged`
/// more behind them, and a handle of it under `isolation`.
fn staged_run(
    name: &str,
    committed: usize,
    staged: usize,
    isolation: Isolation,
) -> (PathBuf, Db, Reader) {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, run_opts()).unwrap();
    for i in 0..committed + staged {
        db.append(&run_key(i), &run_value(i));
        if i + 1 == committed {
            db.commit().unwrap();
        }
    }
    assert!(live(&db).ordered, "premise: a run");
    assert!(db.direct.is_some(), "premise: its file");
    assert_eq!(live(&db).committed_len(), committed, "premise: the commit");
    let r = db.reader().unwrap();
    r.set_isolation(isolation);
    (dir, db, r)
}

/// Values of a run past what a word of its table names among them, which an
/// entry of its own does.
fn run_opts() -> Options {
    Options {
        inline_bytes: 128 << 10,
        ..Options::default()
    }
}

fn run_value(i: usize) -> Vec<u8> {
    let len = if i % 1_000 == 2 { 70_000 } else { i % 40 };
    vec![i as u8; len]
}

fn cut(db: &mut Db, how: Cut) {
    let run = live(db);
    match how {
        Cut::RolledBack => db.rollback().unwrap(),
        _ => db.put(b"a", b"below"),
    }
    match how {
        Cut::BelowCommitted => db.commit().unwrap(),
        Cut::BelowFlushed => {
            db.flush().unwrap();
            db.settle().unwrap();
        }
        _ => {}
    }
    assert!(!std::sync::Arc::ptr_eq(&run, &live(db)), "premise: left");
    assert_eq!(run.len(), run.committed_len(), "premise: cut");
}

/// The keys of the store after `cut`, for a read that begins then.
fn after_cut(how: Cut, committed: usize, staged: usize) -> usize {
    match how {
        Cut::RolledBack => committed,
        _ => committed + staged + 1,
    }
}

fn is_the_nth(n: usize, k: &[u8], v: &[u8]) {
    assert_eq!((k, v), (&run_key(n)[..], &run_value(n)[..]), "key {n}");
}

const RUNS: [(usize, usize); 2] = [(3_000, 5), (5, 3_000)];

/// A cursor made over a run's staged writes hands over every one of them,
/// where the writer cuts them from the run before the cursor's first page
/// and where it does after the first value: they are what the cursor began
/// with, dropped by a rollback or moved to another table. A read that
/// begins once the cursor is gone is of the store as the writer left it.
#[test]
fn a_dirty_cursor_keeps_the_staged_writes_a_cut_takes_from_its_run() {
    for (committed, staged) in RUNS {
        for how in CUTS {
            for first in [0, 1, 1_500] {
                let tag = format!("{committed}+{staged}, {how:?} after {first}");
                let (dir, mut db, r) =
                    staged_run("dirty-cut-cursor", committed, staged, Isolation::Dirty);
                let mut c = r.cursor(b"", usize::MAX);
                let mut n = 0;
                while n < first {
                    let (k, v) = c.next_value().unwrap().expect("a key");
                    is_the_nth(n, k, v);
                    n += 1;
                }
                cut(&mut db, how);
                while let Some((k, v)) = c.next_value().unwrap() {
                    is_the_nth(n, k, v);
                    n += 1;
                }
                assert_eq!(n, committed + staged, "{tag}: the cursor's keys");
                drop(c);
                let after = after_cut(how, committed, staged);
                assert_eq!(
                    r.scan(b"", usize::MAX, |_, _| {}).unwrap(),
                    after,
                    "{tag}: a scan begun after"
                );
                drop(r);
                drop(db);
                std::fs::remove_dir_all(&dir).unwrap();
            }
        }
    }
}

/// What is read inside a scan's callback, and beside a cursor that stands,
/// is of what the scan or the cursor is of, whatever the writer has cut
/// from the run since: a scan, a page of one, a count, a read of a key's
/// values and of its one value.
#[test]
fn reads_inside_a_dirty_read_keep_the_staged_writes_a_cut_takes() {
    for (committed, staged) in RUNS {
        for how in CUTS {
            let tag = format!("{committed}+{staged}, {how:?}");
            let all = committed + staged;
            let last = run_key(all - 1);
            let reads = |r: &Reader, tag: &str| {
                let mut n = 0;
                let scanned = r.scan(b"", usize::MAX, |k, v| {
                    is_the_nth(n, k, v);
                    n += 1;
                });
                assert_eq!((scanned.unwrap(), n), (all, all), "{tag}: a scan");
                let mut paged = 0;
                let mut from = Vec::new();
                loop {
                    let page = r.scan_page(&from, 1_000, |k, v| {
                        is_the_nth(paged, k, v);
                        paged += 1;
                    });
                    match page.unwrap().next {
                        Some(next) => from = next,
                        None => break,
                    }
                }
                assert_eq!(paged, all, "{tag}: its pages");
                assert_eq!(r.count(&last).unwrap(), 1, "{tag}: a count");
                let mut got = Vec::new();
                r.read_all(&last, |v| got.push(v.to_vec())).unwrap();
                assert_eq!(got, [run_value(all - 1)], "{tag}: a read");
            };
            let (dir, mut db, r) =
                staged_run("dirty-cut-inside", committed, staged, Isolation::Dirty);
            let mut n = 0;
            r.scan(b"", usize::MAX, |k, v| {
                if n == 0 {
                    cut(&mut db, how);
                    reads(&r, &format!("{tag}, in a scan"));
                }
                is_the_nth(n, k, v);
                n += 1;
            })
            .unwrap();
            assert_eq!(n, all, "{tag}: the scan itself");
            drop((r, db));
            std::fs::remove_dir_all(&dir).unwrap();

            let (dir, mut db, r) =
                staged_run("dirty-cut-beside", committed, staged, Isolation::Dirty);
            let c = r.cursor(b"", usize::MAX);
            cut(&mut db, how);
            reads(&r, &format!("{tag}, beside a cursor"));
            drop(c);
            drop((r, db));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}

/// A cut that leaves the run no entry leaves a read that began before it
/// the ones it began with: a run whose first commit fails is cut so, and
/// stays live (`Db::cut_run_at_mark`).
#[test]
fn a_dirty_read_keeps_the_staged_writes_of_a_run_cut_to_nothing() {
    for deleted in [false, true] {
        cut_to_nothing(deleted);
    }
}

fn cut_to_nothing(deleted: bool) {
    let dir = crate::scratch::path("dirty-cut-0");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, run_opts()).unwrap();
    if deleted {
        // A delete a segment holds, which every read of a key asks after.
        db.put(b"a", b"v");
        db.commit().unwrap();
        db.flush().unwrap();
        db.delete(b"a");
        db.commit().unwrap();
        db.hold_seal_landing(true);
        db.seal().unwrap();
    }
    for i in 0..5 {
        db.append(&run_key(i), &run_value(i));
    }
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Dirty);
    let c = r.cursor(b"", usize::MAX);
    assert_eq!(r.state().has_tombstones(), deleted, "premise: a delete");
    let run = live(&db);
    assert!(run.ordered, "premise: a run");
    run.truncate_entries(db.wkey.writing(), 0);
    assert!(run.is_empty(), "premise: no entry left");
    assert_eq!(r.count(&run_key(4)).unwrap(), 1, "a count");
    let mut got = Vec::new();
    r.read_all(&run_key(4), |v| got.push(v.to_vec())).unwrap();
    assert_eq!(got, [run_value(4)], "a read");
    let newest = r.holds_newest(&run_key(4), Some(&run_value(4)));
    assert!(newest.unwrap(), "its newest value");
    assert_eq!(r.scan(b"", usize::MAX, |_, _| {}).unwrap(), 5, "a scan");
    drop(c);
    db.hold_seal_landing(false);
    assert_eq!(r.scan(b"", usize::MAX, |_, _| {}).unwrap(), 0, "one after");
    drop(r);
    db.crash();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A batch dropped from a run that cannot be closed yet, the device refusing
/// what the run's commits left for a whole write piece or the kernel a block of
/// the next table, is dropped all the same, and the run is left to be read and
/// written no more: a read under `Isolation::Dirty` keeps every record it began
/// with whatever is put after, none begun after it reads the batch, nor does the
/// writer or any other handle, and a write refused while the run cannot be closed
/// is its commit's answer and no failure the store keeps. Then the run closes
/// before the next write, whose batch begins a run of its own, and a reopen holds
/// the commits. By `rollback`, which answers `Ok`, and by a commit that answers a
/// write refused for its size, whose batch goes the same way.
#[test]
fn a_staged_batch_goes_from_a_run_that_cannot_be_closed_yet() {
    const COMMITTED: usize = 100;
    const STAGED: usize = 300;
    const AFTER: usize = 1_000;
    assert!(
        crate::bytes::processors() > 1,
        "premise: a commit waits for a piece"
    );
    // The commits, and the first `after` records of the batch behind them.
    let holds = |r: &Reader, after: usize, tag: &str| {
        let mut want = (0..COMMITTED).chain(AFTER..AFTER + after);
        r.scan(b"", usize::MAX, |k, v| {
            let n = want.next().unwrap_or_else(|| panic!("{tag}: {k:?}"));
            is_the_nth(n, k, v);
        })
        .unwrap();
        assert_eq!(want.next(), None, "{tag}");
    };
    for (sync, device) in [
        (SyncPolicy::Explicit, true),
        (SyncPolicy::Unlogged, true),
        (SyncPolicy::Explicit, false),
        (SyncPolicy::EveryN(1_000), false),
        (SyncPolicy::Always, false),
    ] {
        for by_commit in [false, true] {
            let tag = format!("{sync:?}, the device {device}, by a commit {by_commit}");
            let dir = crate::scratch::path("dirty-close-refused");
            let _ = std::fs::remove_dir_all(&dir);
            let opts = Options { sync, ..run_opts() };
            let mut db = Db::create(&dir, opts).unwrap();
            for i in 0..COMMITTED {
                db.put(&run_key(i), &run_value(i));
            }
            db.commit().unwrap();
            let (_, held) = db.run_written_and_held().expect("premise: a run");
            assert_eq!(held > 0, sync.by_hand(), "{tag}: premise: its commit waits");
            let snapshot = db.reader().unwrap();
            snapshot.snapshot();
            for i in COMMITTED..COMMITTED + STAGED {
                db.put(&run_key(i), &run_value(i));
            }
            // Filed in the writer's own forms, the batch with the rest.
            assert_eq!(held_by(&db), COMMITTED + STAGED, "{tag}: premise");
            let filed = |db: &Db| db.fs().scan_keys.borrow().is_some();
            assert!(filed(&db), "{tag}: premise: the writer's snapshot");
            let latest = db.reader().unwrap();
            let r = db.reader().unwrap();
            r.set_isolation(Isolation::Dirty);
            let dropped = db.seal_waits().batches_dropped;
            let mut n = 0;
            r.scan(b"", usize::MAX, |k, v| {
                // At the first record of the batch, which a write would be over.
                if n == COMMITTED {
                    if device {
                        db.fail_next_two_run_writes();
                    } else {
                        // The next table's index, which no read asks for.
                        db.refuse_blocks(BlockSite::IndexDoubling, 0, u64::MAX);
                    }
                    if by_commit {
                        db.put(&vec![b'z'; MAX_KEY_LEN + 1], b"too long");
                        let e = db.commit().unwrap_err();
                        assert_ne!(e.kind(), crate::ErrorKind::Kept, "{tag}: {e}");
                    } else {
                        db.rollback().unwrap_or_else(|e| panic!("{tag}: {e}"));
                    }
                    assert!(db.direct.is_some(), "{tag}: premise: the run stands");
                    assert!(db.table_handed(), "{tag}: to be written no more");
                    let now = db.seal_waits().batches_dropped;
                    assert_eq!(now, dropped + 1, "{tag}: dropped");
                    assert!(!filed(&db), "{tag}: with the forms that held it");
                    holds(&db, 0, &format!("{tag}: the writer"));
                    db.put(&run_key(AFTER), b"refused with the run's close");
                    let e = db.commit().unwrap_err();
                    assert_ne!(e.kind(), crate::ErrorKind::Kept, "{tag}: {e}");
                    db.refuse_blocks(BlockSite::IndexDoubling, 0, 0);
                    assert!(!db.fail_no_run_write(), "{tag}: premise: refused twice");
                    for i in AFTER..AFTER + STAGED {
                        db.put(&run_key(i), &run_value(i));
                    }
                    assert!(!db.table_handed(), "{tag}: the run closed for a write");
                    holds(&latest, 0, &format!("{tag}: a handle"));
                }
                is_the_nth(n, k, v);
                n += 1;
            })
            .unwrap();
            assert_eq!(n, COMMITTED + STAGED, "{tag}: the scan begun before it");
            db.commit().unwrap_or_else(|e| panic!("{tag}: after: {e}"));
            for (h, who) in [(&*db, "the writer"), (&latest, "a handle"), (&r, "dirty")] {
                holds(h, STAGED, &format!("{tag}: {who}, behind a commit"));
            }
            holds(&snapshot, 0, &format!("{tag}: a snapshot"));
            assert!(db.direct.is_some(), "{tag}: a run of its own");
            db.sync().unwrap();
            drop((snapshot, latest, r));
            db.crash();
            let db = Db::open(&dir, Options::default()).unwrap();
            holds(&db, STAGED, &format!("{tag}: reopened"));
            drop(db);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}

/// A run's first batch, dropped where the next table is refused a block: there
/// is no file yet and no commit for the run to stand on, so the batch cannot be
/// dropped, and the store keeps that (`Db::rollback`).
#[test]
fn a_runs_first_batch_whose_drop_is_refused_memory_is_kept() {
    let dir = crate::scratch::path("dirty-first-refused");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, run_opts()).unwrap();
    db.put(&run_key(0), &run_value(0));
    assert!(live(&db).ordered, "premise: the table of a run");
    assert!(db.direct.is_none(), "premise: with nothing committed");
    db.refuse_blocks(BlockSite::IndexDoubling, 0, u64::MAX);
    for what in ["the rollback", "the one after"] {
        let e = db.rollback().expect_err(what);
        assert_eq!(e.kind(), crate::ErrorKind::Kept, "{what}: {e}");
    }
    assert!(db.blocks_refused() > 0, "premise: a block refused");
    db.refuse_blocks(BlockSite::IndexDoubling, 0, 0);
    let e = db.commit().expect_err("a commit");
    assert_eq!(e.kind(), crate::ErrorKind::Kept, "{e}");
    drop(db);
    let db = Db::open(&dir, Options::default()).unwrap();
    assert_eq!(held_by(&db), 0, "reopened");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// How many records `r` holds, the first so many of a run's.
fn held_by(r: &Reader) -> usize {
    let mut n = 0;
    r.scan(b"", usize::MAX, |k, v| {
        is_the_nth(n, k, v);
        n += 1;
    })
    .unwrap();
    n
}

/// A record laid in a run after its cut would go over one a read may be at:
/// a checked build refuses it before a byte is laid.
#[cfg(debug_assertions)]
#[test]
fn a_write_into_a_run_that_was_cut_is_refused_before_a_byte_of_it() {
    let (dir, mut db, r) = staged_run("dirty-cut-write", 5, 5, Isolation::Dirty);
    let run = live(&db);
    let c = r.cursor(b"", usize::MAX);
    run.truncate_entries(db.wkey.writing(), 5);
    let wrote = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run.append_ordered(db.wkey.writing(), &run_key(5), b"over it")
    }));
    let said = wrote.expect_err("refused");
    let said = said.downcast_ref::<String>().expect("its words");
    assert!(said.contains("a write into a run that was cut"), "{said}");
    let mut got = Vec::new();
    r.read_all(&run_key(5), |v| got.push(v.to_vec())).unwrap();
    assert_eq!(got, [run_value(5)], "the record as it lay");
    drop(c);
    drop(r);
    db.crash();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A read under `Isolation::Dirty` whose position is taken before a run's
/// cut, and which reads the run after it, answers what stood at its
/// position: a scan, a page of one, a count, a read and a cursor.
#[test]
fn a_dirty_read_a_cut_overtakes_answers_from_its_position() {
    type Ask = fn(&Reader, &[u8]) -> usize;
    let asks: [(&str, Ask, usize); 5] = [
        (
            "scan",
            |r, _| r.scan(b"", usize::MAX, |_, _| {}).unwrap(),
            305,
        ),
        (
            "page",
            |r, _| r.scan_page(b"", 1_000, |_, _| {}).unwrap().keys,
            305,
        ),
        ("count", |r, k| r.count(k).unwrap() as usize, 1),
        (
            "read",
            |r, k| {
                let mut n = 0;
                r.read_all(k, |_| n += 1).unwrap();
                n
            },
            1,
        ),
        (
            "cursor",
            |r, _| {
                let mut c = r.cursor(b"", usize::MAX);
                let mut n = 0;
                while c.next_value().unwrap().is_some() {
                    n += 1;
                }
                n
            },
            305,
        ),
    ];
    for how in [Cut::Below, Cut::RolledBack] {
        for (what, ask, want) in &asks {
            let (dir, db, r) = staged_run("dirty-cut-race", 300, 5, Isolation::Dirty);
            let db = std::rc::Rc::new(std::cell::RefCell::new(Some(db)));
            let theirs = db.clone();
            set_look(At::Positioned, move || {
                cut(theirs.borrow_mut().as_mut().expect("the store"), how);
            });
            assert_eq!(ask(&r, &run_key(304)), *want, "{what}, {how:?}");
            let spent = LOOK.with(|l| l.borrow().is_none());
            assert!(spent, "premise: cut under the {what}");
            drop(r);
            drop(db.borrow_mut().take());
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}

/// A handle under a commit's isolation reads the commit across a cut, as
/// it did before the staged writes were made.
#[test]
fn a_cut_shows_no_staged_write_to_a_read_of_a_commit() {
    for isolation in [Isolation::Latest, Isolation::Snapshot] {
        for how in CUTS {
            let (dir, mut db, r) = staged_run("latest-cut", 300, 5, isolation);
            if isolation == Isolation::Snapshot {
                r.snapshot();
            }
            let c = r.cursor(b"", usize::MAX);
            cut(&mut db, how);
            assert_eq!(r.count(&run_key(304)).unwrap(), 0, "{isolation:?} {how:?}");
            assert_eq!(r.scan(b"", usize::MAX, |_, _| {}).unwrap(), 300);
            drop(c);
            drop((r, db));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
