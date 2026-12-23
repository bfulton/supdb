use super::*;

type Look = Box<dyn FnMut()>;

thread_local! {
    /// What a test reads as this thread's writer leaves a run, its table
    /// frozen and the staged tail not yet all in the log; see `left`.
    static LOOK: std::cell::RefCell<Option<Look>> = const { std::cell::RefCell::new(None) };
}

/// The writer between a run's close and its staged tail's frames
/// (`Db::leave_direct`): the look a test set on this thread, once.
pub(super) fn left() {
    if let Some(mut look) = LOOK.with(|l| l.borrow_mut().take()) {
        look();
    }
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
        LOOK.with(|l| {
            *l.borrow_mut() = Some(Box::new(move || {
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
            }))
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
