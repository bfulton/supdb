//! A step that cannot open a file, the process out of descriptors: its
//! answer is the system's, of the kind and with the code the system gave,
//! in the step's words; and the store's keeping of the failure answers
//! every later call with the same code under it. A binary of its own: the
//! limit it lowers is the process's, and every other test would meet it.

#![cfg(target_os = "linux")]

use supdb::{Db, ErrorKind, Options, Upkeep};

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

#[test]
fn a_step_out_of_descriptors_answers_the_systems_kind_and_code() {
    let dir = std::env::temp_dir().join(format!("supdb-next-nofile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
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
        e.to_string().ends_with(&emfile.to_string()),
        "the step's words, then the system's: {e}"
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
