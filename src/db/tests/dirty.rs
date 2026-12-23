use super::*;

/// Where a test looks in from inside the engine, on the thread that comes
/// by there (`look`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum At {
    /// The writer between a run's close and its staged tail's frames
    /// (`Db::leave_direct`).
    LeftRun,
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
