//! A step that cannot open a file, the process out of descriptors: its
//! answer is the system's, of the kind and with the code the system gave,
//! in the step's words; and the store's keeping of the failure answers
//! every later call with the same code under it. A binary of its own: the
//! limit it lowers is the process's, and every other test would meet it.

#![cfg(target_os = "linux")]

use supdb::{Db, ErrorKind, Options, SyncPolicy, Upkeep};

mod common;

/// The process kept from every descriptor past the three standard ones,
/// and the limit as it was, for `lift`. The limit is put under every
/// descriptor the store holds, not at the count held: a seal closes the
/// ordered run's file on the writer's side while the store's work opens
/// the segment's, and a limit at the count would leave the work the
/// numbers that close freed.
fn spend_descriptors() -> libc::rlimit {
    let low: Vec<u64> = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u64>().ok())
        .filter(|&n| n < 3)
        .collect();
    assert_eq!(
        low.len(),
        3,
        "premise: the three standard descriptors are open"
    );
    let mut was = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a limit read into a value of its type.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut was) }, 0);
    let three = libc::rlimit {
        rlim_cur: 3,
        rlim_max: was.rlim_max,
    };
    // SAFETY: as above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &three) }, 0);
    let spent = std::fs::File::open("/dev/null").expect_err("premise: no descriptor is left");
    assert_eq!(
        spent.raw_os_error(),
        Some(libc::EMFILE),
        "premise: an open answers too many open files"
    );
    was
}

fn lift(was: libc::rlimit) {
    // SAFETY: a limit of its type, as it was.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &was) }, 0);
}

/// The limit is the process's, so the tests take turns.
static LIMIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn a_step_out_of_descriptors_answers_the_systems_kind_and_code() {
    let _turn = LIMIT.lock().unwrap_or_else(|e| e.into_inner());
    let dir = common::scratch("nofile");
    let mut db = Db::create(
        &dir,
        Options {
            one_file: false,
            publish_in_background: false,
            upkeep: Upkeep::Inline,
            ..common::options()
        },
    )
    .unwrap();
    for i in 0..5_000u32 {
        db.append(format!("key {i:08}").as_bytes(), &[7; 100]);
    }
    db.commit().unwrap();
    // The seal hands its step to the store's own work, whose failure is
    // kept (`Db::lost`) and answered from the settle on.
    let spent = spend_descriptors();
    let sealed = db.seal();
    let settled = db.settle();
    lift(spent);
    sealed.expect("the seal is handed, not made, on the writer's call");
    let e = settled.expect_err("the premise: a seal with no descriptor to make its file fails");
    let emfile = std::io::Error::from_raw_os_error(libc::EMFILE);
    assert_eq!(e.kind(), ErrorKind::Kept, "the seal's failure, kept: {e}");
    assert_eq!(
        e.as_io().kind(),
        emfile.kind(),
        "the system's kind inside: {e}"
    );
    assert_eq!(
        e.raw_os_error(),
        Some(libc::EMFILE),
        "the system's code under it: {e}"
    );
    assert!(
        e.to_string().contains(&emfile.to_string()) && e.to_string().ends_with("`ulimit -n`"),
        "the step's words, then the system's, then the limit's name: {e}"
    );
    // Kept: every call after it answers the same, the code under it, with
    // the descriptors back.
    let after = db.commit().expect_err("the failure is kept");
    assert_eq!(after.kind(), ErrorKind::Kept, "{after}");
    assert_eq!(after.as_io().kind(), emfile.kind(), "{after}");
    assert_eq!(
        after.raw_os_error(),
        Some(libc::EMFILE),
        "a kept answer's code: {after}"
    );
    assert_eq!(after.to_string(), e.to_string());
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An open holds the log's files and the runs it finds open from before
/// their pages go, no more of them than a bound however many lives killed
/// one after another left, each seal of theirs unlanded: it answers with
/// fewer descriptors to spend than there are files, and with every life's
/// commits.
#[test]
fn killed_lives_leave_many_files_of_the_log_and_an_open_holds_few() {
    let _turn = LIMIT.lock().unwrap_or_else(|e| e.into_inner());
    for (form, ordered) in [("log", false), ("runs", true)] {
        let dir = common::scratch("held-few");
        let opts = Options {
            one_file: false,
            direct_ingest: ordered,
            direct_puts: ordered,
            sync: SyncPolicy::EveryN(1 << 30),
            seal_bytes: 16 << 10,
            ..common::options()
        };
        let key = |life: usize, i: usize| {
            let at = life * 1000 + i;
            format!("k{:06}", if ordered { at } else { 999_999 - at }).into_bytes()
        };
        let files = |prefix: &str| {
            std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.unwrap().file_name().into_string().ok())
                .filter(|n| n.starts_with(prefix))
                .filter(|n| std::fs::metadata(dir.join(n)).unwrap().len() > 0)
                .count()
        };
        // The keys each life put, by its place.
        let mut put: Vec<usize> = Vec::new();
        let mut most = 0;
        drop(Db::create(&dir, opts.clone()).unwrap());
        for life in 0..9 {
            let mut was = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: a limit read into a value of its type.
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut was) }, 0);
            let few = libc::rlimit {
                rlim_cur: std::fs::read_dir("/proc/self/fd").unwrap().count() as u64 + 24,
                rlim_max: was.rlim_max,
            };
            lift(few);
            let db = Db::open(&dir, opts.clone());
            lift(was);
            let mut db = db.unwrap_or_else(|e| panic!("{form} life {life}: {e}"));
            for (l, &n) in put.iter().enumerate() {
                let (mut got, want) = (0, key(l, n - 1));
                db.scan(
                    &want,
                    1,
                    common::kv(&mut |k: &[u8], _: &[u8]| {
                        got += usize::from(k == want);
                    }),
                )
                .unwrap();
                assert_eq!(got, 1, "{form}: life {l} in life {life}");
            }
            // Killed as the third seal is held: a fourth would be waited for.
            db.settle().unwrap();
            db.hold_seal_landing(true);
            let prefix = if ordered { "direct-" } else { "wal-" };
            let mut n = 0;
            let found = files(prefix);
            while files(prefix) < found + 3 && n < 180 {
                db.put(&key(life, n), &[7; 200]);
                db.commit().unwrap();
                n += 1;
            }
            put.push(n);
            db.crash();
            let held = files("wal-") + files("direct-");
            most = most.max(held);
        }
        // The open finishes the runs it finds, and leaves the log's files to
        // the seals to come.
        assert_eq!(most > 20, !ordered, "{form}: premise: {most}, {put:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A run of ordered ingest whose file is made and whose next step finds no
/// descriptor is not begun: the commit answers the limit and its file is
/// gone, however often it is tried, and with a descriptor back the batch
/// commits once.
#[test]
fn a_run_refused_as_it_begins_leaves_no_file() {
    let _turn = LIMIT.lock().unwrap_or_else(|e| e.into_inner());
    let dir = common::scratch("nofile-run");
    let opts = Options {
        one_file: false,
        run_spare: false,
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    db.append(b"a", b"first");
    db.commit().unwrap();
    db.flush().unwrap();
    let runs = || {
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.unwrap().file_name().into_string().ok())
            .filter(|n| n.starts_with("direct-"))
            .collect();
        names.sort();
        names
    };
    // The flushed run's, where its name stands until a later slot.
    let stood = runs();
    // Every number below the last one taken here is in use, so the limit
    // says how many are left: one, for the file, and none for its watch.
    let null = || std::fs::File::open("/dev/null");
    let fill: Vec<_> = (0..64).map(|_| null().unwrap()).collect();
    let last = std::os::fd::AsRawFd::as_raw_fd(fill.last().unwrap());
    let mut was = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a limit read into a value of its type.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut was) }, 0);
    lift(libc::rlimit {
        rlim_cur: last as u64 + 2,
        rlim_max: was.rlim_max,
    });
    {
        let _one = null().expect("premise: one descriptor is left");
        let e = null().expect_err("premise: and no second");
        assert_eq!(e.raw_os_error(), Some(libc::EMFILE));
    }
    let mut answers = Vec::new();
    for _ in 0..3 {
        db.append(b"b", b"second");
        answers.push(db.commit());
    }
    lift(was);
    for a in answers {
        let e = a.expect_err("no descriptor for the run's watch");
        assert_eq!(e.raw_os_error(), Some(libc::EMFILE), "{e}");
    }
    assert_eq!(runs(), stood, "files of runs never begun");
    db.append(b"b", b"second");
    db.commit().unwrap();
    drop((db, fill));
    let db = Db::open(&dir, opts).unwrap();
    let mut got = Vec::new();
    db.read_all(b"b", |v| got.push(v.to_vec())).unwrap();
    assert_eq!(got, [b"second".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
