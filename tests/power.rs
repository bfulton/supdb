//! Power cuts through the tests' file layer (`tests/cutfs`): what no sync
//! covered is lost or torn, at every step a store's history takes.
//!
//! The layer binds this binary's writes, syncs and changes of names, so
//! the binary is its own: a test elsewhere that counts a process-wide
//! effect sees none of it.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use supdb::{Db, Options, Reader, SyncPolicy};

mod common;
mod cutfs;

use common::{scratch, scratch_in, vf, wait_for_with};
use cutfs::Mode;

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn sync_dir(d: &Path) {
    std::fs::File::open(d).unwrap().sync_all().unwrap();
}

// -- the layer itself ------------------------------------------------------

/// A read the layer makes for itself and cannot -- each made past the
/// process's limit of descriptors -- ends the test, naming the call: a
/// sync's image, a sync's fault, a write a write-back rule fails, the cut's
/// read of a file's bytes, and the watch's at its start. Taken as no
/// image, a sync answered `Ok` and the cut laid the file as of an older
/// one, a value the engine synced read as lost. Each in a child of its
/// own, since the limit is the process's.
#[test]
fn a_read_the_layer_cannot_make_ends_the_test_naming_the_call() {
    const NAME: &str = "a_read_the_layer_cannot_make_ends_the_test_naming_the_call";
    if let Some(mode) = std::env::var_os("CUTFS_READ_CHILD") {
        own_read_child(mode.to_str().unwrap());
        return;
    }
    // Each read, and how it fails: past the limit, or by the layer's liar
    // where a read past the limit fails first (the listing before the
    // reads of the files it names).
    let limit = "Too many open files";
    let liar = "the liar's error";
    for (mode, call, how, lie) in [
        ("sync", "fsync of /proc/self/fd/", limit, None),
        ("fault", "a sync's fault of /proc/self/fd/", limit, None),
        ("writeback", "write of /proc/self/fd/", limit, None),
        ("listing", "the listing of ", limit, None),
        ("cut", "the cut of ", liar, Some("the cut")),
        (
            "watch",
            "the watch's start of ",
            liar,
            Some("the watch's start"),
        ),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env("CUTFS_READ_CHILD", mode);
        if let Some(l) = lie {
            child.env("CUTFS_LIAR", l);
        }
        let out = child.output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{mode}: the child passed: {err}");
        assert!(
            err.contains(&format!("cutfs: the layer's own read for {call}")) && err.contains(how),
            "{mode}: the child did not end on the layer's read for {call}: {err}"
        );
    }
}

/// The process's descriptors spent up to its limit, and the limit as it
/// was, for `lift`.
fn spend_descriptors() -> (libc::rlimit, Vec<std::fs::File>) {
    let most = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u64>().ok())
        .max()
        .unwrap();
    let mut was = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a limit read into a value of its type.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut was) }, 0);
    let low = libc::rlimit {
        rlim_cur: most + 1,
        rlim_max: was.rlim_max,
    };
    // SAFETY: as above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &low) }, 0);
    let mut held = Vec::new();
    let spent = loop {
        match std::fs::File::open("/dev/null") {
            Ok(h) => held.push(h),
            Err(e) => break e,
        }
    };
    assert_eq!(
        spent.raw_os_error(),
        Some(libc::EMFILE),
        "premise: an open answers too many open files"
    );
    (was, held)
}

fn lift((was, held): (libc::rlimit, Vec<std::fs::File>)) {
    drop(held);
    // SAFETY: a limit of its type, as it was.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &was) }, 0);
}

/// The child of `a_read_the_layer_cannot_make_ends_the_test_naming_the_call`
/// for one of the layer's reads.
fn own_read_child(mode: &str) {
    let d = scratch("cut-layer-own-read");
    if mode == "watch" {
        std::fs::write(d.join("f"), b"kept").unwrap();
        let s = cutfs::watch(&[&d]);
        drop(s);
        return;
    }
    let s = cutfs::watch(&[&d]);
    let mut f = std::fs::File::create(d.join("f")).unwrap();
    match mode {
        "fault" => s.fault(Box::new(|w: &str, p: &Path| {
            (w == "fsync" && p.ends_with("f")).then_some(libc::EIO)
        })),
        "writeback" => s.fail_writeback(Box::new(|w, _p| w.contains("write"))),
        _ => {}
    }
    if mode == "writeback" {
        let spent = spend_descriptors();
        let wrote = std::io::Write::write_all(&mut f, b"kept");
        lift(spent);
        assert!(wrote.is_ok(), "the write: {wrote:?}");
        return;
    }
    std::io::Write::write_all(&mut f, b"kept").unwrap();
    sync_dir(&d);
    if mode == "listing" {
        f.sync_all().unwrap();
        let spent = spend_descriptors();
        s.cut_now();
        lift(spent);
        return;
    }
    if mode == "cut" {
        f.sync_all().unwrap();
        s.cut_now();
        return;
    }
    let spent = spend_descriptors();
    let synced = f.sync_all();
    lift(spent);
    if mode == "fault" {
        assert!(synced.is_err(), "the failed sync answered Ok");
        return;
    }
    assert!(synced.is_ok(), "the sync: {synced:?}");
    drop(f);
    s.cut_now();
    s.restore(cutfs::Mode::Drop);
    assert_eq!(
        std::fs::read(d.join("f")).unwrap(),
        b"kept",
        "the synced file after the cut"
    );
}

#[test]
fn a_file_no_sync_covered_is_lost_and_one_synced_with_its_name_is_kept() {
    use std::io::Write;
    let d = scratch("cut-layer-basic");
    let s = cutfs::watch(&[&d]);
    // Written, never synced.
    std::fs::write(d.join("a"), b"lost").unwrap();
    // Synced, its name not.
    let mut f = std::fs::File::create(d.join("b")).unwrap();
    f.write_all(b"data only").unwrap();
    f.sync_data().unwrap();
    // Synced, and its name.
    let mut f = std::fs::File::create(d.join("c")).unwrap();
    f.write_all(b"kept").unwrap();
    f.sync_all().unwrap();
    sync_dir(&d);
    // Written past its sync.
    f.write_all(b" and more").unwrap();
    assert!(s.steps() >= 6, "the layer counted the steps: {}", s.steps());
    s.restore(Mode::Drop);
    assert_eq!(
        names(&d),
        vec!["a", "b", "c"],
        "every name is synced by the barrier"
    );
    assert_eq!(
        std::fs::read(d.join("a")).unwrap(),
        b"",
        "unsynced bytes are gone"
    );
    assert_eq!(std::fs::read(d.join("b")).unwrap(), b"data only");
    assert_eq!(std::fs::read(d.join("c")).unwrap(), b"kept");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_name_no_barrier_covered_is_lost() {
    use std::io::Write;
    let d = scratch("cut-layer-names");
    std::fs::write(d.join("old"), b"old bytes").unwrap();
    let s = cutfs::watch(&[&d]);
    let mut f = std::fs::File::create(d.join("tmp")).unwrap();
    f.write_all(b"new bytes").unwrap();
    f.sync_all().unwrap();
    std::fs::rename(d.join("tmp"), d.join("old")).unwrap();
    std::fs::write(d.join("x"), b"").unwrap();
    std::fs::remove_file(d.join("x")).unwrap();
    s.restore(Mode::Drop);
    assert_eq!(names(&d), vec!["old"], "the rename and the create are lost");
    assert_eq!(std::fs::read(d.join("old")).unwrap(), b"old bytes");
    // And with the barrier, kept.
    let mut f = std::fs::File::create(d.join("tmp")).unwrap();
    f.write_all(b"new bytes").unwrap();
    f.sync_all().unwrap();
    std::fs::rename(d.join("tmp"), d.join("old")).unwrap();
    sync_dir(&d);
    s.restore(Mode::Drop);
    assert_eq!(names(&d), vec!["old"]);
    assert_eq!(std::fs::read(d.join("old")).unwrap(), b"new bytes");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A directory synced, renamed, and its parent synced behind the rename
/// keeps the files its own sync covered, of it and of a directory below
/// it; with the parent not synced the old name stands, as it was.
#[test]
fn a_directory_renamed_keeps_what_its_sync_covered() {
    let d = scratch("cut-layer-dir-rename");
    let s = cutfs::watch(&[&d]);
    let make = |at: &str| {
        std::fs::create_dir_all(d.join(at).join("sub")).unwrap();
        for f in [d.join(at).join("f"), d.join(at).join("sub/g")] {
            std::fs::write(&f, b"kept").unwrap();
            std::fs::File::open(&f).unwrap().sync_all().unwrap();
        }
        sync_dir(&d.join(at).join("sub"));
        sync_dir(&d.join(at));
        sync_dir(&d);
    };
    make("a");
    std::fs::rename(d.join("a"), d.join("b")).unwrap();
    s.restore(Mode::Drop);
    assert_eq!(names(&d), vec!["a"], "no barrier behind the rename");
    assert_eq!(std::fs::read(d.join("a/f")).unwrap(), b"kept");
    std::fs::rename(d.join("a"), d.join("b")).unwrap();
    std::fs::write(d.join("b/late"), b"lost").unwrap();
    sync_dir(&d);
    s.restore(Mode::Drop);
    assert_eq!(names(&d), vec!["b"], "a barrier behind the rename");
    assert_eq!(names(&d.join("b")), vec!["f", "sub"]);
    assert_eq!(std::fs::read(d.join("b/f")).unwrap(), b"kept");
    assert_eq!(std::fs::read(d.join("b/sub/g")).unwrap(), b"kept");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A rule's failure of a call that changes names is that call's answer,
/// and the change is not made.
#[test]
fn a_change_of_names_the_layer_fails_is_not_made() {
    let d = scratch("cut-layer-name-fault");
    std::fs::write(d.join("a"), b"a").unwrap();
    let s = cutfs::watch(&[&d]);
    let at = |n: &str| d.join(n);
    type Call<'a> = (&'a str, Box<dyn Fn() -> std::io::Result<()> + 'a>);
    let calls: [Call<'_>; 5] = [
        ("rename", Box::new(|| std::fs::rename(at("a"), at("b")))),
        ("unlink", Box::new(|| std::fs::remove_file(at("a")))),
        ("link", Box::new(|| std::fs::hard_link(at("a"), at("b")))),
        ("mkdir", Box::new(|| std::fs::create_dir(at("b")))),
        (
            "create",
            Box::new(|| std::fs::File::create(at("b")).map(drop)),
        ),
    ];
    for (what, call) in &calls {
        let faults = s.faults();
        let named = what.to_string();
        s.fault(Box::new(move |w, _| (w == named).then_some(libc::EIO)));
        let e = call().err().and_then(|e| e.raw_os_error());
        assert_eq!(e, Some(libc::EIO), "{what}");
        assert_eq!(s.faults(), faults + 1, "{what}: one failure");
        assert_eq!(names(&d), vec!["a"], "{what} was made");
    }
    sync_dir(&d);
    s.check_names();
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The layer keeps each directory's names from the calls it binds and
/// holds them to the directory at each directory sync and each cut: a name
/// changed by a call it does not bind (`renameat2`, made as a raw system
/// call) is raised at the next sync, with both listings; the names the
/// calls it binds changed are held to the directory and agree.
#[test]
fn a_name_changed_past_the_layer_is_raised_at_the_next_directory_sync() {
    let d = scratch("cut-layer-kept-names");
    let s = cutfs::watch(&[&d]);
    // Each kind of call the layer binds, the directory synced and its
    // names held to the kept ones after each, so that no call's change
    // stands in for another's.
    let gone = std::ffi::CString::new(d.join("d").as_os_str().as_encoded_bytes()).unwrap();
    type Call<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let calls: [Call<'_>; 7] = [
        (
            "create",
            Box::new(|| std::fs::write(d.join("a"), b"a").unwrap()),
        ),
        (
            "rename",
            Box::new(|| std::fs::rename(d.join("a"), d.join("b")).unwrap()),
        ),
        (
            "link",
            Box::new(|| std::fs::hard_link(d.join("b"), d.join("c")).unwrap()),
        ),
        (
            "unlink",
            Box::new(|| std::fs::remove_file(d.join("b")).unwrap()),
        ),
        (
            "mkdir",
            Box::new(|| std::fs::create_dir(d.join("sub")).unwrap()),
        ),
        (
            "rmdir",
            Box::new(|| std::fs::remove_dir(d.join("sub")).unwrap()),
        ),
        (
            "unlinkat",
            Box::new(|| {
                std::fs::write(d.join("d"), b"d").unwrap();
                sync_dir(&d);
                // SAFETY: a NUL-terminated path, the call's own arguments.
                let r = unsafe { libc::unlinkat(libc::AT_FDCWD, gone.as_ptr(), 0) };
                assert_eq!(r, 0, "premise: unlinkat made");
            }),
        ),
    ];
    let mut held = 0;
    for (what, call) in &calls {
        let at = s.check_names();
        call();
        sync_dir(&d);
        held = s.check_names();
        assert!(
            held > at,
            "premise: the listing after {what} held to the kept names"
        );
    }
    assert!(held > 0);
    let (from, to) = (
        std::ffi::CString::new(d.join("c").as_os_str().as_encoded_bytes()).unwrap(),
        std::ffi::CString::new(d.join("e").as_os_str().as_encoded_bytes()).unwrap(),
    );
    // SAFETY: two NUL-terminated paths, the call's documented arguments.
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            0,
        )
    };
    assert_eq!(r, 0, "premise: the rename past the layer made");
    sync_dir(&d);
    let raised = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.check_names()))
        .err()
        .and_then(|e| e.downcast::<String>().ok())
        .expect("a name changed past the layer was not raised");
    assert!(
        raised.contains("the layer's names differ")
            && raised.contains("e (")
            && raised.contains("c ("),
        "{raised}"
    );
    // Told once: the kept names follow the directory.
    sync_dir(&d);
    s.check_names();
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A writeback error the layer records at a write (`cutfs::WbFault`),
/// line 2: every description open on the file then is told once, at its
/// next sync, and a dup is the description it duplicates.
#[test]
fn a_writeback_error_is_told_once_to_each_description_open_at_it() {
    use std::io::Write;
    let d = scratch("wb-open-at");
    let s = cutfs::watch(&[&d]);
    let mut a = std::fs::File::create(d.join("f")).unwrap();
    let b = std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("f"))
        .unwrap();
    let a2 = a.try_clone().unwrap();
    sync_dir(&d);
    s.fail_writeback(Box::new(|w, _p| w.contains("write")));
    a.write_all(b"lost").unwrap();
    assert!(a.sync_data().is_err(), "the writing description told");
    assert!(
        a2.sync_data().is_ok(),
        "its dup, the same description, told already"
    );
    assert!(a.sync_data().is_ok(), "told once");
    assert!(
        b.sync_data().is_err(),
        "another description open at the record told"
    );
    assert!(b.sync_data().is_ok(), "told once");
    drop((a, a2, b));
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Line 3: a description opened after the record is told it only while no
/// description has been; once one has, a later open answers `Ok`. The
/// descriptions open at the record are each told whatever the new ones were.
#[test]
fn a_writeback_error_is_told_to_a_later_open_only_while_no_one_was_told() {
    use std::io::Write;
    let d = scratch("wb-later-open");
    let s = cutfs::watch(&[&d]);
    let mut a = std::fs::File::create(d.join("f")).unwrap();
    sync_dir(&d);
    s.fail_writeback(Box::new(|w, _p| w.contains("write")));
    a.write_all(b"lost").unwrap();
    let c = std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("f"))
        .unwrap();
    assert!(
        c.sync_data().is_err(),
        "the first open after an untold error is told it"
    );
    let e = std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("f"))
        .unwrap();
    assert!(e.sync_data().is_ok(), "an open after one was told is not");
    assert!(
        a.sync_data().is_err(),
        "the description open at the record is told still"
    );
    drop((a, c, e));
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Line 4: the record lives while a description pins the file; once the
/// last closes, an open answers `Ok` -- over bytes a cut shows lost.
#[test]
fn a_writeback_error_goes_with_the_files_last_description() {
    use std::io::Write;
    let d = scratch("wb-last-close");
    let s = cutfs::watch(&[&d]);
    {
        let mut a = std::fs::File::create(d.join("f")).unwrap();
        a.write_all(b"kept").unwrap();
        a.sync_data().unwrap();
    }
    sync_dir(&d);
    s.fail_writeback(Box::new(|w, _p| w.contains("write")));
    {
        let mut a = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join("f"))
            .unwrap();
        a.write_all(b"lost").unwrap();
    }
    let e = std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("f"))
        .unwrap();
    assert!(
        e.sync_data().is_ok(),
        "an open after the last description closed is told nothing"
    );
    drop(e);
    s.restore(Mode::Drop);
    assert_eq!(
        std::fs::read(d.join("f")).unwrap(),
        b"kept",
        "the failed writeback's bytes are lost"
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_cut_at_a_step_is_taken_before_its_call() {
    use std::io::Write;
    let d = scratch("cut-layer-step");
    let s = cutfs::watch(&[&d]);
    let mut f = std::fs::File::create(d.join("f")).unwrap();
    sync_dir(&d);
    let base = s.steps();
    // Steps: write, fsync, write, fsync.
    s.cut_at(base + 4);
    f.write_all(b"one").unwrap();
    f.sync_data().unwrap();
    assert!(!s.taken());
    f.write_all(b"two").unwrap();
    f.sync_data().unwrap();
    assert!(s.taken(), "the cut came at the second sync");
    s.restore(Mode::Drop);
    assert_eq!(std::fs::read(d.join("f")).unwrap(), b"one");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_tear_keeps_sectors_of_each_side_and_nothing_else() {
    use std::io::Write;
    let d = scratch("cut-layer-tear");
    let s = cutfs::watch(&[&d]);
    let mut f = std::fs::File::create(d.join("f")).unwrap();
    f.write_all(&[1u8; 4096]).unwrap();
    f.sync_all().unwrap();
    sync_dir(&d);
    drop(f);
    let mut seen_new = false;
    let mut seen_old = false;
    for seed in 0..64 {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join("f"))
            .unwrap();
        f.write_all(&[2u8; 8192]).unwrap();
        drop(f);
        s.restore(Mode::Tear(seed));
        let b = std::fs::read(d.join("f")).unwrap();
        assert!(
            b.len() == 4096 || b.len() == 8192,
            "a length of one side: {}",
            b.len()
        );
        for (i, sec) in b.chunks(512).enumerate() {
            let v = sec[0];
            assert!(sec.iter().all(|&x| x == v), "a sector whole: {i}");
            assert!(
                v == 2 || (v == 1 && i < 8) || (v == 0 && i >= 8),
                "sector {i} holds {v}"
            );
            seen_new |= v == 2;
            seen_old |= v == 1;
        }
        // Back to the synced state for the next seed.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(d.join("f"))
            .unwrap();
        f.write_all(&[1u8; 4096]).unwrap();
        f.sync_all().unwrap();
    }
    assert!(seen_new && seen_old, "the tears kept both sides");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The states a device most often leaves are among the tears: over some
/// hundred of them, a file of 64 sectors no sync covered is laid whole, not
/// at all, as a prefix, without one of its pages, by whole pages and by the
/// sector.
#[test]
fn a_tear_lays_a_file_whole_by_pages_and_by_sectors() {
    let d = scratch("cut-layer-patterns");
    let s = cutfs::watch(&[&d]);
    let mut seen = std::collections::BTreeMap::new();
    for seed in 0..400 {
        // Synced with nothing in it, over what the last tear left.
        let f = std::fs::File::create(d.join("f")).unwrap();
        f.sync_all().unwrap();
        sync_dir(&d);
        std::fs::write(d.join("f"), [2u8; 64 * 512]).unwrap();
        s.restore(Mode::Tear(seed));
        let b = std::fs::read(d.join("f")).unwrap();
        let of: Vec<bool> = b.chunks(512).map(|c| c[0] == 2).collect();
        let pages: Vec<usize> = of
            .chunks(8)
            .map(|p| p.iter().filter(|&&s| s).count())
            .collect();
        let given = of.iter().filter(|&&s| s).count();
        let shape = if b.is_empty() {
            "none"
        } else if given == 64 {
            "whole"
        } else if given == 56 && pages.contains(&0) {
            "but a page"
        } else if of[..given].iter().all(|&s| s) {
            "a prefix"
        } else if pages.iter().all(|&n| n == 0 || n == 8) {
            "pages"
        } else {
            "sectors"
        };
        *seen.entry(shape).or_insert(0) += 1;
    }
    let shapes: Vec<&str> = seen.keys().copied().collect();
    assert_eq!(
        shapes,
        [
            "a prefix",
            "but a page",
            "none",
            "pages",
            "sectors",
            "whole"
        ],
        "{seen:?}"
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Seeds side by side are two tears of a cut, whichever of them is even,
/// and a slot no sync covered is torn under every seed that asks for it
/// (`Mode::TearSlot`), where a plain tear lays some of them whole.
#[test]
fn seeds_side_by_side_tear_apart_and_a_slot_asked_for_is_torn() {
    let d = scratch("cut-layer-seeds");
    let s = cutfs::watch(&[&d]);
    let laid = |mode: Mode| {
        let f = std::fs::File::create(d.join("manifest")).unwrap();
        f.sync_all().unwrap();
        sync_dir(&d);
        std::fs::write(d.join("manifest"), [2u8; 8 * 512]).unwrap();
        s.restore(mode);
        (std::fs::read(d.join("manifest")).unwrap(), s.torn().len())
    };
    let plain: Vec<_> = (0..65).map(|n| laid(Mode::Tear(n))).collect();
    for even in [0, 1] {
        let apart = (even..64).step_by(2).filter(|&n| plain[n] != plain[n + 1]);
        let apart = apart.count();
        assert!(apart > 16, "from {even}: {apart} of 32 pairs apart");
    }
    assert!(
        plain.iter().any(|(_, torn)| *torn == 0),
        "premise: a plain tear lays a slot whole"
    );
    for n in 0..64 {
        let (bytes, torn) = laid(Mode::TearSlot(n));
        assert_eq!(torn, 1, "seed {n} left the slot whole: {bytes:?}");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A sector written twice since its sync is laid in some tear as the first
/// write left it, and a file unlinked or renamed over with no barrier
/// behind it as it stood when its name went.
#[test]
fn a_tear_lays_a_sectors_middle_state_and_a_gone_files_bytes() {
    use std::os::unix::fs::FileExt;
    let d = scratch("cut-layer-middle");
    let s = cutfs::watch(&[&d]);
    let (mut middle, mut unlinked, mut over) = (false, false, false);
    for seed in 0..64 {
        for n in names(&d) {
            std::fs::remove_file(d.join(n)).unwrap();
        }
        for n in ["f", "g", "h"] {
            let f = std::fs::File::create(d.join(n)).unwrap();
            f.write_all_at(&[1u8; 1024], 0).unwrap();
            f.sync_all().unwrap();
        }
        sync_dir(&d);
        let write = |n: &str, b: u8| {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(d.join(n))
                .unwrap();
            f.write_all_at(&[b; 1024], 0).unwrap();
        };
        write("f", 2);
        write("f", 3);
        write("g", 4);
        std::fs::remove_file(d.join("g")).unwrap();
        write("h", 5);
        std::fs::write(d.join("tmp"), b"new").unwrap();
        std::fs::rename(d.join("tmp"), d.join("h")).unwrap();
        s.restore(Mode::Tear(seed * 2 + 1));
        middle |= std::fs::read(d.join("f")).unwrap().contains(&2);
        unlinked |= std::fs::read(d.join("g")).is_ok_and(|b| b.contains(&4));
        over |= std::fs::read(d.join("h")).is_ok_and(|b| b.contains(&5));
    }
    assert!(middle, "no tear laid the first of two writes");
    assert!(unlinked, "no tear laid what an unlinked file held");
    assert!(over, "no tear laid what a file renamed over held");
    // A sync covers the writes before it: none of their states is laid.
    let f = std::fs::File::create(d.join("f")).unwrap();
    f.write_all_at(&[6u8; 1024], 0).unwrap();
    f.write_all_at(&[7u8; 1024], 0).unwrap();
    f.sync_all().unwrap();
    sync_dir(&d);
    f.write_all_at(&[8u8; 1024], 0).unwrap();
    s.cut_now();
    drop(f);
    s.restore(Mode::Tear(9));
    let b = std::fs::read(d.join("f")).unwrap();
    assert!(b.iter().all(|&x| x == 7 || x == 8), "{b:?}");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A process killed at a cut leaves every write it made and no sync more
/// than it made: the bytes and the names stand, a cut after it with nothing
/// synced since loses what the first would have, and a sync since keeps
/// what it covers.
#[test]
fn a_kill_keeps_every_write_and_syncs_none() {
    use std::io::Write;
    let d = scratch("layer-kill");
    let s = cutfs::watch(&[&d]);
    for name in ["kept", "gone", "wide"] {
        let mut f = std::fs::File::create(d.join(name)).unwrap();
        f.write_all(b"synced").unwrap();
        f.sync_all().unwrap();
    }
    sync_dir(&d);
    let lay = || {
        for name in ["kept", "wide"] {
            std::fs::OpenOptions::new()
                .append(true)
                .open(d.join(name))
                .unwrap()
                .write_all(b" and not")
                .unwrap();
        }
        std::fs::remove_file(d.join("gone")).unwrap();
        std::fs::rename(d.join("wide"), d.join("moved")).unwrap();
        let mut f = std::fs::File::create(d.join("new")).unwrap();
        f.write_all(b"new").unwrap();
        f.sync_all().unwrap();
        s.kill();
        assert_eq!(names(&d), ["kept", "moved", "new"]);
        assert_eq!(std::fs::read(d.join("kept")).unwrap(), b"synced and not");
        assert_eq!(std::fs::read(d.join("moved")).unwrap(), b"synced and not");
    };
    lay();
    s.restore(Mode::Drop);
    assert_eq!(names(&d), ["gone", "kept", "wide"]);
    for name in ["gone", "kept", "wide"] {
        assert_eq!(std::fs::read(d.join(name)).unwrap(), b"synced", "{name}");
    }
    lay();
    std::fs::File::open(d.join("kept"))
        .unwrap()
        .sync_all()
        .unwrap();
    sync_dir(&d);
    s.restore(Mode::Drop);
    assert_eq!(names(&d), ["kept", "moved", "new"]);
    assert_eq!(std::fs::read(d.join("kept")).unwrap(), b"synced and not");
    assert_eq!(std::fs::read(d.join("moved")).unwrap(), b"synced");
    assert_eq!(std::fs::read(d.join("new")).unwrap(), b"new");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

// -- the store -------------------------------------------------------------

fn read_vec(db: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    out
}

fn key(i: usize) -> Vec<u8> {
    format!("k{:04}", i % 37).into_bytes()
}

fn val(i: usize) -> Vec<u8> {
    format!("v{i:06}-").repeat(1 + i % 5).into_bytes()
}

/// The values commit `c` of every history here appends.
const VALUES: usize = 3;

/// The key commit `c` deletes, where it deletes one: every sixth commit,
/// a key the history gave a value before and gives another after.
fn deleted(c: usize) -> Option<Vec<u8>> {
    (c % 6 == 5).then(|| key(c * VALUES - 10))
}

/// The writes of commit `c`, not committed: a delete, where the commit has
/// one, and its appends.
fn write(db: &mut Db, c: usize) {
    if let Some(k) = deleted(c) {
        db.delete(&k);
    }
    for i in c * VALUES..(c + 1) * VALUES {
        db.append(&key(i), &val(i));
    }
}

/// Whether commit `c` of a history that drops batches (`DROPS`) puts the pin:
/// all but every fourth, which comes behind a dropped batch that replaced it,
/// so that what the drop left of it stands for the cuts to find.
fn pinned(c: usize) -> bool {
    c % 4 != 3
}

/// The values of every key after the commits `cs`, in that order (`write`).
fn written(cs: impl Iterator<Item = usize>) -> Vec<Vec<Vec<u8>>> {
    let mut want: Vec<Vec<Vec<u8>>> = vec![Vec::new(); 37];
    for c in cs {
        if deleted(c).is_some() {
            want[(c * VALUES - 10) % 37].clear();
        }
        for i in c * VALUES..(c + 1) * VALUES {
            want[i % 37].push(val(i));
        }
    }
    want
}

/// The values of every key a store holds, by the hash and by the order.
fn values(db: &Reader) -> Vec<Vec<Vec<u8>>> {
    let got = by_hash(db);
    in_order(db, &got).unwrap_or_else(|e| panic!("{e}"));
    got
}

/// The values of every key, each by a read of its own, which asks no
/// ordered index.
fn by_hash(db: &Reader) -> Vec<Vec<Vec<u8>>> {
    (0..37).map(|k| read_vec(db, &key(k))).collect()
}

/// That the ordered indexes hold what the reads by hash gave (`by_hash`): a
/// scan of one value from each key, and from between it and the next,
/// begins at the first key at or past there that has any, and a scan of all
/// gives every value in order.
fn in_order(db: &Reader, got: &[Vec<Vec<u8>>]) -> Result<(), String> {
    let ours = |k: &[u8]| k.len() == 5 && k[0] == b'k';
    let of = |r: std::ops::Range<usize>| -> Vec<(Vec<u8>, Vec<u8>)> {
        let at = |k: usize| got[k].iter().map(move |v| (key(k), v.clone()));
        r.flat_map(at).collect()
    };
    let scan = |from: &[u8], most: usize| {
        let mut out = Vec::new();
        db.scan(
            from,
            most,
            common::kv(&mut |k, v| out.push((k.to_vec(), v.to_vec()))),
        )
        .map(|_| out)
        .map_err(|e| format!("a scan from {:?}: {e}", String::from_utf8_lossy(from)))
    };
    let mut all = scan(b"", usize::MAX)?;
    all.retain(|(k, _)| ours(k));
    if all != of(0..37) {
        return Err(format!("a scan of all gives {} values", all.len()));
    }
    for k in 0..37 {
        for past in [false, true] {
            let mut from = key(k);
            if past {
                from.push(b'x');
            }
            let first = scan(&from, 1)?.into_iter().find(|(k, _)| ours(k));
            let want = of(k + usize::from(past)..37).into_iter().next();
            if first != want {
                return Err(format!(
                    "a scan from {:?} begins at {:?}, not {:?}",
                    String::from_utf8_lossy(&from),
                    first.map(|f| String::from_utf8_lossy(&f.0).into_owned()),
                    want.map(|f| String::from_utf8_lossy(&f.0).into_owned())
                ));
            }
        }
    }
    Ok(())
}

/// The commits of the history the store holds, each whole, up to `most`.
fn c_of(db: &Reader, most: usize) -> usize {
    let got = values(db);
    (0..=most)
        .rev()
        .find(|&k| written(0..k) == got)
        .unwrap_or_else(|| panic!("the store holds no prefix of {most} commits: {got:?}"))
}

thread_local! {
    /// The batches dropped by the histories this thread runs, where they drop
    /// any: one that puts `pin` before every other commit, taken back by a
    /// rollback.
    static DROPS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// A history of `n` commits of three appends each under `opts`, with a
/// seal, a flush or a sync every few: the count of commits that a call
/// which returned before the cut promised, and the count that returned at
/// all.
fn history(d: &Path, opts: &Options, s: &cutfs::Session, n: usize) -> (usize, usize) {
    history_with(d, opts, s, n, false)
}

/// `history`, with each seal's thread held before its durable phase from
/// the seal until the flush after it, and landed then, where `loose` says
/// (`Db::hold_seal_durable`, `Db::settle`): the run the seal closes is
/// still under its temp name when the writer looks (`Db::note_loose_run`),
/// and through the commits after it, so it is always taken as loose and
/// synced by the writer's next due sync; and the flush finds it landed.
/// Unheld, a seal thread that landed the run first left it out of the
/// writer's syncs, and they were as many as the threads' order made them.
fn history_with(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    n: usize,
    loose: bool,
) -> (usize, usize) {
    history_in(Db::create(d, opts.clone()).unwrap(), opts, s, n, loose)
}

/// `history_with` in a store already made.
fn history_in(
    mut db: Db,
    opts: &Options,
    s: &cutfs::Session,
    n: usize,
    loose: bool,
) -> (usize, usize) {
    // The commits a returned commit promised by the policy: under
    // `EveryN(n)` the commit that finds n standing unsynced syncs them, and
    // nothing (a seal's sync, an explicit one) leaves more, so once commit
    // t returns every commit through t - (n - 1) is on the device; under
    // `Always` every one.
    let window = match opts.sync {
        SyncPolicy::Always => Some(1),
        SyncPolicy::EveryN(n) => Some(n.max(1) as usize),
        SyncPolicy::Explicit | SyncPolicy::Unlogged => None,
    };
    let mut acked = 0;
    let mut done: usize = 0;
    for c in 0..n {
        // A batch that replaces the committed value of `pin`, dropped, before
        // every other commit (`DROPS`).
        if let Some(dropped) = DROPS.get() {
            if c % 2 == 1 {
                db.put(b"pin", format!("drop{c:04}").as_bytes());
                if db.rollback().is_err() {
                    break;
                }
                DROPS.set(Some(dropped + 1));
            }
            if pinned(c) {
                db.put(b"pin", format!("pin-{c:04}").as_bytes());
            }
        }
        write(&mut db, c);
        if db.commit().is_err() {
            break;
        }
        done += 1;
        if let Some(n) = window {
            if !s.taken() {
                acked = acked.max((done + 1).saturating_sub(n));
            }
        }
        let r = match c % 7 {
            3 if loose => held_seal(&mut db).map(|()| false),
            3 => db.seal().map(|()| false),
            5 if loose => land_held(&mut db).and_then(|()| db.flush()).map(|()| true),
            5 => db.flush().map(|()| true),
            6 => db.sync().map(|()| true),
            _ => Ok(false),
        };
        match r {
            Ok(promised) => {
                if promised && !s.taken() {
                    acked = done;
                }
            }
            Err(_) => break,
        }
    }
    if loose {
        let _ = land_held(&mut db);
    }
    // The cut where none came during the history, with the store alive.
    s.cut_now();
    gone(db, opts);
    (acked, done)
}

/// A seal whose thread waits before its durable phase until `land_held`
/// (`history_with`).
fn held_seal(db: &mut Db) -> supdb::Result<()> {
    db.hold_seal_durable(true);
    db.seal()
}

/// The hold `held_seal` took lifted, whatever the seal answered, and the
/// seal landed: a flush, a settle or the next seal waits for the lift.
fn land_held(db: &mut Db) -> supdb::Result<()> {
    db.hold_seal_durable(false);
    db.settle()
}

/// The watched directory `d` emptied, and its names synced.
fn clear(d: &Path) {
    for e in std::fs::read_dir(d).unwrap().flatten() {
        let _ = std::fs::remove_file(e.path());
    }
    sync_dir(d);
}

/// The store ended once the cut is taken: by a drop, since whatever it
/// writes after the cut is no part of what the restore lays. A crash
/// (`Db::crash`) forgets the store's descriptors, and the hundreds of cuts
/// a test takes would hold the process's every one.
fn gone(db: Db, _opts: &Options) {
    drop(db);
}

/// The store at `d` holds the first `k` commits of the history for some
/// `k` between `at_least` and `at_most`: each key's values are a prefix of
/// its own, of one length across keys, and the pin the k-th's.
fn holds_a_prefix(
    d: &Path,
    opts: &Options,
    at_least: usize,
    at_most: usize,
) -> Result<usize, String> {
    let before = indexes_of(d);
    let db = match Db::open(d, opts.clone()) {
        Ok(db) => db,
        // A cut inside the creation, which never returned: no store, said
        // so, and the creation takes the directory again.
        Err(e) if at_least == 0 && e.kind() == supdb::ErrorKind::NoStore => {
            if !e.to_string().contains("no store at") {
                return Err(format!("open: {e}"));
            }
            let db = Db::create(d, opts.clone()).map_err(|e| format!("create again: {e}"))?;
            let held: usize = (0..37)
                .map(key)
                .chain([b"pin".to_vec()])
                .map(|k| read_vec(&db, &k).len())
                .sum();
            gone(db, opts);
            if held != 0 {
                return Err(format!("a store made again holds {held} values"));
            }
            return Ok(0);
        }
        Err(e) => return Err(format!("open: {e}")),
    };
    let got = by_hash(&db);
    if let Err(e) = in_order(&db, &got) {
        gone(db, opts);
        return Err(e);
    }
    let pin = read_vec(&db, b"pin");
    // Not one the open's own merge wrote. A store of one file is asked once
    // it is open.
    let one = !Db::one_names(d).is_empty();
    let stood = indexes_of(d)
        .iter()
        .filter(|&n| one || before.contains(n))
        .count() as u64;
    ORD_READ.with(|c| c.set(c.get() + stood.saturating_sub(db.ord_rebuilt())));
    if db.ord_rebuilt() > 0 {
        let at = LAID.with(|l| l.get());
        ORD_REBUILT.with(|c| {
            let mut v = c.get();
            v[at] += 1;
            c.set(v);
        });
    }
    for k in at_least..=at_most {
        let want = written(0..k);
        // Commit c left `pin-{c}` where it put it (`pinned`), and the batch
        // dropped before it nothing.
        let want_pin: Vec<Vec<u8>> = (0..k)
            .rfind(|&c| DROPS.get().is_some() && pinned(c))
            .map(|c| format!("pin-{c:04}").into_bytes())
            .into_iter()
            .collect();
        if want == got && pin == want_pin {
            gone(db, opts);
            return Ok(k);
        }
    }
    let total: usize = got.iter().map(|v| v.len()).sum();
    gone(db, opts);
    // The values held by the write that made each, in each key's order.
    let held: Vec<String> = got
        .iter()
        .enumerate()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| {
            let at: Vec<String> = v
                .iter()
                .map(|x| {
                    String::from_utf8_lossy(&x[1..7])
                        .trim_start_matches('0')
                        .to_string()
                })
                .collect();
            format!("k{k}=[{}]", at.join(","))
        })
        .collect();
    Err(format!(
        "the store holds {total} values, no prefix of {at_least} to {at_most} commits: {}; pin {:?}",
        held.join(" "),
        pin.iter().map(|v| String::from_utf8_lossy(v)).collect::<Vec<_>>()
    ))
}

thread_local! {
    /// The reopens of this thread whose open rebuilt an ordered index
    /// (`Db::ord_rebuilt`), by how the cut was laid: dropped, then torn.
    static ORD_REBUILT: std::cell::Cell<[u64; 2]> = const { std::cell::Cell::new([0; 2]) };
    /// The indexes a cut left under their own names, each whole.
    static ORD_WHOLE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The indexes whose names a sync covered before a cut
    /// (`covered_indexes`).
    static ORD_COVERED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The indexes the reopens of this thread took as a cut left them.
    static ORD_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// How the cut being read was laid, an index into `ORD_REBUILT`.
    static LAID: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The names of runs' files the cuts of this thread laid without.
    static LOST_RUNS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Whether a reopen's history seals and settles after its second commit
    /// (`reopened_history`), so that a manifest slot is written in it.
    static SEAL_IN_REOPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The commits the last reopen past a kill held (`killed_history`).
    static REPLAYED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The options the life after a kill opens under, where they are not
    /// the ones the store was made under (`killed_history`).
    static REOPEN_AS: std::cell::RefCell<Option<Options>> = const { std::cell::RefCell::new(None) };
    /// Whether a control's skip names syncs after the reopen past a kill,
    /// and not the reopen's own (`killed_history`).
    static SKIP_AFTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether a history past a kill is a control's (`killed_history`): the
    /// life before the kill settled, its seals landed and its last commits in
    /// the log alone, and the cut taken as the promise is made.
    static SETTLED_KILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Of the cuts of this thread's matrices: the ones laid with a manifest
    /// slot torn, and the ones whose store reopened short of the commits
    /// made before the cut.
    static CUT_COUNTS: std::cell::Cell<[u64; 2]> = const { std::cell::Cell::new([0; 2]) };
}

/// Every step of a history cut, each state dropped and torn, and every
/// reopen a prefix of what was committed that holds every commit that
/// returned before the cut.
fn every_step(name: &str, opts: Options, n: usize, tears: u64) {
    let at = CUT_COUNTS.with(|c| c.get());
    every_step_but(name, opts, n, tears, None);
    // What the matrix is for, each held to having happened in it: a cut
    // that lost a commit, and where each cut is torn twice, one that tore a
    // slot: its second tears tear every slot no sync has covered at their
    // cut (`Mode::TearSlot`), since a matrix whose draws alone tore one
    // tore none where the machine was slow.
    let now = CUT_COUNTS.with(|c| c.get());
    let (torn, lost) = (now[0] - at[0], now[1] - at[1]);
    eprintln!("{name}: cuts with a slot torn {torn}, reopened short of the commits made {lost}");
    assert!(lost > 0, "{name}: premise: a cut lost a commit");
    assert!(
        tears < 2 || torn > 0,
        "{name}: premise: a cut tore a manifest slot"
    );
}

/// The failures a matrix gathers before it ends (`CUT_FAILS`).
fn most_fails() -> usize {
    let set = std::env::var("CUT_FAILS").ok();
    set.and_then(|v| v.parse().ok()).unwrap_or(3)
}

/// `every_step`, with the syncs `skip` names taken as not made: the
/// failures, where `skip` is given, for the control to read.
fn every_step_but(
    name: &str,
    opts: Options,
    n: usize,
    tears: u64,
    skip: Option<fn(&str, &Path) -> bool>,
) -> Vec<String> {
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    // A first pass for the count of steps.
    history(&d, &opts, &s, n);
    let total = s.steps();
    // From the creation's first step: a cut inside it is no store, made
    // again (`holds_a_prefix`).
    let from = 1;
    assert!(total > 20, "the history took {total} steps");
    s.restore(Mode::Drop);
    let mut fails = Vec::new();
    let most = most_fails();
    for at in from..=total + 1 {
        // The second tear is the one held to a slot's (`every_step`).
        let tear = |t: u64| match t {
            1 => Mode::TearSlot(at * 131 + t),
            _ => Mode::Tear(at * 131 + t),
        };
        for mode in std::iter::once(Mode::Drop).chain((0..tears).map(tear)) {
            clear(&d);
            s.restore(Mode::Drop);
            if let Some(f) = skip {
                s.skip(Box::new(move |w: &str, p: &Path| f(w, p)));
            }
            s.cut_at(at);
            let (acked, done) = history(&d, &opts, &s, n);
            let cut = s.cut_step();
            let trail = s.trail();
            let to_the_cut = s.cut_trail().expect("a cut");
            LAID.with(|l| l.set(usize::from(mode != Mode::Drop)));
            let lost = s.restore(mode);
            LOST_RUNS.with(|c| {
                c.set(c.get() + lost.iter().filter(|n| n.starts_with("direct-")).count() as u64)
            });
            let laid: Vec<String> = names(&d)
                .into_iter()
                .map(|n| {
                    let m = std::fs::metadata(d.join(&n)).unwrap();
                    use std::os::unix::fs::MetadataExt;
                    format!("{n} {} bytes, inode {}", m.len(), m.ino())
                })
                .collect();
            let kept = scratch(&format!("{name}-laid"));
            for n in names(&d) {
                std::fs::copy(d.join(&n), kept.join(&n)).unwrap();
            }
            // A name the directory's sync covered is there after any cut.
            if skip.is_none() {
                let covered = covered_indexes(&d, &to_the_cut);
                ORD_COVERED.with(|c| c.set(c.get() + covered.len() as u64));
                for n in covered {
                    let l = format!("cut before step {at}, {mode:?}: {n} lost");
                    assert!(names(&kept).contains(&n), "{l}\n  {}", trail.join("\n  "));
                }
            }
            let slot_torn = s
                .torn()
                .iter()
                .any(|n| n == "manifest" || n == "manifest.alt");
            let named = if skip.is_none() {
                named_indexes_are_whole(&kept)
            } else {
                Ok(())
            };
            let held = named.and_then(|()| holds_a_prefix(&d, &opts, acked, done));
            CUT_COUNTS.with(|c| {
                let mut v = c.get();
                v[0] += u64::from(slot_torn);
                v[1] += u64::from(held.as_ref().is_ok_and(|&k| k < done));
                c.set(v);
            });
            if let Err(e) = held {
                if skip.is_some() {
                    // A control's cuts are to fail, and are not read.
                    std::fs::remove_dir_all(&kept).unwrap();
                } else {
                    let to = d.with_file_name(format!(
                        "{}-fail{}",
                        d.file_name().unwrap().to_string_lossy(),
                        fails.len()
                    ));
                    let _ = std::fs::remove_dir_all(&to);
                    std::fs::rename(&kept, &to).unwrap();
                }
                fails.push(format!(
                    "cut before step {at} ({cut:?}), {mode:?}: {e}; {acked} commits returned before it\n  laid: {}\n  {}",
                    laid.join("; "),
                    trail.join("\n  ")
                ));
                if fails.len() >= most {
                    break;
                }
            } else {
                // What the cut left is kept to be read where it failed.
                std::fs::remove_dir_all(&kept).unwrap();
            }
        }
        if fails.len() >= most {
            break;
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    if skip.is_none() {
        assert!(fails.is_empty(), "{}", fails.join("\n\n"));
    }
    fails
}

/// The ordered indexes of the store at `d`, by their names: in the
/// directory or in its data file, plain or under a cipher.
fn indexes_of(d: &Path) -> Vec<String> {
    let named = |n: &String| {
        (n.starts_with("ord-") && n.ends_with(".oidx"))
            || (n.starts_with("x-") && n.ends_with(".o"))
    };
    let all = names(d).into_iter().chain(Db::one_names(d));
    all.filter(named).collect()
}

/// The indexes whose names a sync of the store's directory covered before
/// the cut, by the `trail` of its steps, each step's thread seen past it:
/// renamed, the directory synced after, and unlinked by nobody since.
fn covered_indexes(d: &Path, trail: &[String]) -> Vec<String> {
    let steps: Vec<(&str, &str, &str)> = trail
        .iter()
        .filter_map(|l| {
            let mut w = l.splitn(4, ' ').skip(1);
            Some((w.next()?, w.next()?, w.next()?))
        })
        .collect();
    // The place in the trail where the call of step `at` had returned.
    let past = |at: usize| (at + 1..steps.len()).find(|&i| steps[i].0 == steps[at].0);
    let dir = d.to_string_lossy();
    let mut out = Vec::new();
    for (i, &(_, what, path)) in steps.iter().enumerate() {
        let name = Path::new(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        if what != "rename" || !(name.starts_with("ord-") && name.ends_with(".oidx")) {
            continue;
        }
        let Some(named) = past(i) else { continue };
        let synced = |j: usize| steps[j].1 == "fsync" && steps[j].2 == dir && past(j).is_some();
        let gone = steps[i..].iter().any(|s| s.1 == "unlink" && s.2 == path);
        if !gone && (named..steps.len()).any(synced) {
            out.push(name.into_owned());
        }
    }
    out
}

/// `every_step`, whose reopens took an ordered index as a cut left it, and
/// read in its order (`in_order`).
fn every_step_by_order(name: &str, opts: Options, n: usize, one_in: u64) {
    let at = ORD_READ.with(|c| c.get());
    every_step(name, opts, n, one_in);
    let now = ORD_READ.with(|c| c.get());
    assert!(now > at, "{name}: premise: an index read as a cut left it");
}

/// An ordered index has its name only once its bytes are synced, so none a
/// power cut leaves under that name is torn: looked at here in a store of
/// files in the clear, and in every form by what its reopen reads
/// (`every_step_by_order`).
fn named_indexes_are_whole(d: &Path) -> Result<(), String> {
    for n in names(d) {
        if !(n.starts_with("ord-") && n.ends_with(".oidx")) {
            continue;
        }
        let b = std::fs::read(d.join(&n)).unwrap();
        let (body, crc) = b.split_at(b.len().saturating_sub(4));
        if common::crc32c_from(0, body).to_le_bytes() != crc {
            return Err(format!("{n} has its name and not its bytes"));
        }
        ORD_WHOLE.with(|c| c.set(c.get() + 1));
    }
    Ok(())
}

fn base() -> Options {
    Options {
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        sync: SyncPolicy::Always,
        direct_puts: true,
        ..common::options()
    }
}

/// The arms of `arms` under a cipher, where the library has one; none
/// where it has not.
fn ciphered<const N: usize>(arms: [(&'static str, Options); N]) -> Vec<(&'static str, Options)> {
    #[cfg(feature = "cipher")]
    return arms.into_iter().map(|(n, o)| (n, cipher(o))).collect();
    #[cfg(not(feature = "cipher"))]
    {
        let _ = arms;
        Vec::new()
    }
}

/// `ciphered`, for arms that carry something beside their options.
fn ciphered_with<T, const N: usize>(
    arms: [(&'static str, Options, T); N],
) -> Vec<(&'static str, Options, T)> {
    #[cfg(feature = "cipher")]
    return arms
        .into_iter()
        .map(|(n, o, t)| (n, cipher(o), t))
        .collect();
    #[cfg(not(feature = "cipher"))]
    {
        let _ = arms;
        Vec::new()
    }
}

#[cfg(feature = "cipher")]
fn cipher(o: Options) -> Options {
    Options {
        encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5a; 32]),
            common::Gcm::new,
        )),
        ..o
    }
}

fn one(o: Options) -> Options {
    Options {
        one_file: true,
        ..o
    }
}

fn every(n: u32) -> Options {
    Options {
        sync: SyncPolicy::EveryN(n),
        ..base()
    }
}

fn held() -> Options {
    Options {
        sync: SyncPolicy::Explicit,
        ..base()
    }
}

#[test]
fn every_step_under_always_reopens_to_what_returned() {
    let at = ORD_REBUILT.with(|c| c.get());
    every_step("cut-always", base(), 24, 2);
    // An ordered index has its name once it is synced, and the name waits
    // for the directory's next sync: reopens whose open rebuilt one, from a
    // cut dropped and from one torn by sector, are among those that
    // answered right. In a store of one file an index has no name of its own.
    let now = ORD_REBUILT.with(|c| c.get());
    assert!(
        now[0] > at[0] && now[1] > at[1],
        "premise: an index rebuilt after a dropped cut and after a torn one: {at:?} to {now:?}"
    );
    // This history's indexes are merged away before they are written behind
    // their landings, or are written after its last sync of the directory
    // (`an_index_written_behind_has_its_name_from_the_directorys_next_sync`).
    // Written at them, their names are among what the cuts leave.
    let landing = Options {
        ords_behind: false,
        ..base()
    };
    every_step_by_order("cut-always-landing", landing, 14, 1);
    // Looked at in the directory, so of a store of files alone.
    assert!(
        common::one_file_switch()
            || (ORD_WHOLE.with(|c| c.get()) > 0 && ORD_COVERED.with(|c| c.get()) > 0),
        "premise: an index under its name after a cut"
    );
}

/// An index written behind its landing promises nobody its name: a cut
/// after its rename leaves it out, and the open composes it; and the
/// directory's next sync, a later seal's, makes it durable, and the open
/// then reads it.
#[test]
#[cfg(target_os = "linux")]
fn an_index_written_behind_has_its_name_from_the_directorys_next_sync() {
    let opts = Options {
        // No merge takes the first index's segment.
        l0_trigger: 8,
        partition_on_flush: false,
        ..Owes::Table.opts(SyncPolicy::Always)
    };
    for later in [false, true] {
        let d = scratch("ords-owed-name");
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.delete(b"o00000!");
        ordered_commits(&mut db, 0, RUN).unwrap();
        db.flush().unwrap();
        common::wait_for("the index written", || db.seal_waits().ords_behind == 1);
        slot_waited(&s);
        let first = common::ord_names(&d);
        assert_eq!(first.len(), 1, "premise: {first:?}");
        if later {
            db.hold_ords_behind(true);
            db.delete(b"o00000!");
            ordered_commits(&mut db, RUN, RUN + 1).unwrap();
            db.flush().unwrap();
            // The flush is answered ahead of the slot that names its segment,
            // without which the open has the commit from the log and no index
            // to compose.
            common::wait_for("the index's write", || db.seal_waits().ords_held > 0);
            slot_waited(&s);
        }
        s.cut_now();
        db.hold_ords_behind(false);
        drop(db);
        assert_eq!(
            covered_indexes(&d, &s.cut_trail().unwrap()).len(),
            usize::from(later)
        );
        s.restore(Mode::Drop);
        drop(s);
        let laid = names(&d);
        assert_eq!(laid.contains(&first[0]), later, "{later}: {laid:?}");
        let n = RUN + usize::from(later);
        let (held, rebuilt) = owed_and_reopened(&d, &opts, n, "the name");
        assert_eq!((held, rebuilt), (n, 1), "{later}: the one not named");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[test]
fn every_step_under_every_n_reopens_to_what_a_sync_promised() {
    every_step("cut-every", every(3), 24, 2);
}

#[test]
fn every_step_of_a_held_log_reopens_to_what_a_sync_promised() {
    every_step("cut-held", held(), 24, 2);
}

/// A held log, a batch that replaced a committed value dropped before every
/// other commit: the drop writes nothing, and a cut at every step, in the
/// clear and under a cipher, reopens to what a sync promised, the replaced
/// key's value its last kept commit's.
#[test]
fn every_step_of_a_held_log_dropping_what_it_replaced_reopens_to_what_a_sync_promised() {
    DROPS.set(Some(0));
    every_step("cut-dropped", held(), 24, 2);
    #[cfg(feature = "cipher")]
    every_step("cut-dropped-cipher", cipher(held()), 24, 1);
    assert!(DROPS.take() > Some(0), "premise: a batch dropped");
}

#[test]
#[cfg(feature = "cipher")]
fn every_step_under_a_cipher_reopens_to_what_returned() {
    every_step_by_order("cut-cipher", cipher(base()), 24, 2);
    every_step("cut-cipher-held", cipher(held()), 24, 1);
}

/// Under a cipher, a sync every few commits, beside `Always` and a held
/// log.
#[test]
#[cfg(feature = "cipher")]
fn every_step_under_a_cipher_by_count_reopens_to_what_a_sync_promised() {
    every_step("cut-cipher-every", cipher(every(3)), 24, 1);
}

#[test]
fn every_step_in_one_file_reopens_to_what_returned() {
    every_step_by_order("cut-one", one(base()), 24, 2);
    every_step("cut-one-held", one(held()), 24, 1);
}

#[test]
#[cfg(feature = "cipher")]
fn every_step_in_one_file_under_a_cipher_reopens_to_what_returned() {
    every_step_by_order("cut-one-cipher", one(cipher(base())), 24, 2);
}

/// The forms the matrices run in, each with a control of its own: under a
/// cipher too, where the library has one.
fn forms() -> Vec<(&'static str, Options)> {
    let files = || common::files(base());
    [("files", files()), ("one", one(base()))]
        .into_iter()
        .chain(ciphered([("cipher", files()), ("one-cipher", one(base()))]))
        .collect()
}

/// A control's cuts are to fail, and none of what they left is kept beside
/// the store named `name`, which is gone.
fn no_cut_is_kept(name: &str) {
    let kept = common::scratch_left(name);
    assert!(kept.is_empty(), "{name}: left behind: {kept:?}");
}

/// The control: the log's syncs taken as not made, and the same history
/// reopens without what its commits were promised -- in each form a matrix
/// runs in, the log named in the clear in each.
#[test]
fn the_log_without_its_sync_fails_the_cut() {
    for (form, opts) in forms() {
        let name = format!("cut-no-wal-sync-{form}");
        let fails = every_step_but(
            &name,
            opts,
            24,
            0,
            Some(|w, p| {
                w == "fdatasync"
                    && p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("wal-"))
            }),
        );
        assert!(
            !fails.is_empty(),
            "{form}: a log never synced lost nothing a cut can see"
        );
        no_cut_is_kept(&name);
    }
}

/// The control: the directory's syncs taken as not made, and the names a
/// seal and a run's close made are lost.
#[test]
fn the_directory_without_its_sync_fails_the_cut() {
    for (form, opts) in forms() {
        let name = format!("cut-no-dir-sync-{form}");
        let fails = every_step_but(
            &name,
            opts,
            24,
            0,
            Some(|w, p| w == "fsync" && std::fs::metadata(p).is_ok_and(|m| m.is_dir())),
        );
        assert!(
            !fails.is_empty(),
            "{form}: a directory never synced lost nothing a cut can see"
        );
        no_cut_is_kept(&name);
    }
}

/// A creation's order, read off the layer's trail and held at every cut
/// inside it: the temp name is the store's first after the lock and the
/// marker, a barrier stands behind it before any other name of the
/// directory changes, and the first slot is named only by the temp name's
/// rename, so no cut leaves a slot the creation had not finished. Every
/// cut, dropped and torn, opens as no store or as a store holding nothing.
#[test]
fn a_creation_names_its_temp_behind_a_barrier_and_its_first_slot_whole_at_every_cut() {
    for (name, opts) in [
        ("create-order-files", base()),
        ("create-order-one", one(base())),
    ]
    .into_iter()
    .chain(ciphered([("create-order-cipher", base())]))
    {
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        let db = Db::create(&d, opts.clone()).unwrap();
        s.cut_now();
        drop(db);
        let total = s.steps();
        let root = std::fs::canonicalize(&d).unwrap();
        let steps: Vec<(String, PathBuf)> = s
            .trail()
            .iter()
            .filter(|l| l.starts_with('s'))
            .map(|l| {
                let mut w = l.splitn(4, ' ');
                let (_, _, what, p) = (w.next(), w.next(), w.next().unwrap(), w.next().unwrap());
                (what.to_string(), PathBuf::from(p))
            })
            .collect();
        assert_eq!(
            steps.len() as u64,
            total,
            "{name}: the trail holds every step"
        );
        let in_root = |p: &Path| p.parent() == Some(root.as_path());
        let base_name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
        let changes = |w: &str| matches!(w, "create" | "rename" | "unlink" | "mkdir");
        let temp = steps
            .iter()
            .position(|(w, p)| w == "create" && in_root(p) && base_name(p) == "manifest.tmp")
            .unwrap_or_else(|| panic!("{name}: no temp name made"));
        for (w, p) in &steps[..temp] {
            let n = base_name(p);
            assert!(
                !changes(w) || n == "LOCK" || n.starts_with("supdb.cipher"),
                "{name}: {w} {n} before the temp name"
            );
        }
        let next = steps[temp + 1..]
            .iter()
            .position(|(w, p)| (changes(w) && in_root(p)) || (w == "fsync" && *p == root))
            .map(|i| &steps[temp + 1 + i])
            .unwrap_or_else(|| panic!("{name}: nothing after the temp name"));
        assert_eq!(
            (next.0.as_str(), next.1.as_path()),
            ("fsync", root.as_path()),
            "{name}: the temp name behind no barrier"
        );
        let slot = root.join("manifest");
        for (i, (w, p)) in steps.iter().enumerate() {
            if *p == slot {
                assert!(
                    w == "rename"
                        && i > 0
                        && steps[i - 1] == ("rename".into(), root.join("manifest.tmp")),
                    "{name}: the first slot named by {w}, not the temp name's rename"
                );
            }
        }
        // Every cut inside the creation, dropped and torn.
        for at in 1..=total {
            for mode in std::iter::once(Mode::Drop).chain((0..24).map(|t| Mode::Tear(at * 131 + t)))
            {
                clear(&d);
                s.restore(Mode::Drop);
                s.cut_at(at);
                let made = Db::create(&d, opts.clone());
                s.cut_now();
                drop(made);
                s.restore(mode);
                match Db::open(&d, opts.clone()) {
                    Ok(db) => {
                        let held: usize = (0..37).map(|k| read_vec(&db, &key(k)).len()).sum();
                        assert_eq!(held, 0, "{name}: cut before step {at}, {mode:?}");
                    }
                    Err(e) => assert!(
                        e.kind() == supdb::ErrorKind::NoStore
                            && e.to_string().contains("no store at"),
                        "{name}: cut before step {at}, {mode:?}: {e}"
                    ),
                }
            }
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A checkpoint holds no log and its slot says so. The first slot its own
/// life writes says a log stands, which the open began under a name no
/// barrier had covered: at every cut of that life the store opens and
/// holds what the checkpoint did, never refused for a log the cut took.
#[test]
fn a_checkpoints_first_life_cut_at_any_step_is_not_refused_for_its_log() {
    let opts = Options {
        sync: SyncPolicy::EveryN(1 << 30),
        ..base()
    };
    let commits = |db: &mut Db, from: usize, to: usize| {
        for i in from * 3..to * 3 {
            db.append(&key(i), &val(i));
            if i % 3 == 2 {
                db.commit().unwrap();
            }
        }
    };
    let (d, c) = (scratch("cp-life"), scratch("cp-life-of"));
    let checkpointed = |opts: &Options| {
        clear(&d);
        let _ = std::fs::remove_dir_all(&c);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        commits(&mut db, 0, 2);
        db.checkpoint(&c).unwrap();
        drop(db);
        let found = files_of(&c);
        assert!(!found.iter().any(|(n, _)| n.starts_with("wal-")));
        found
    };
    let life = |s: &cutfs::Session, opts: &Options| {
        let mut db = Db::open(&d, opts.clone()).unwrap();
        commits(&mut db, 2, 4);
        db.seal().unwrap();
        db.settle().unwrap();
        s.cut_now();
        drop(db);
    };
    let found = checkpointed(&opts);
    lay(&d, &found);
    let s = cutfs::watch(&[&d]);
    life(&s, &opts);
    let total = s.steps();
    let mut slots = 0;
    for at in 1..=total {
        for mode in std::iter::once(Mode::Drop).chain((0..12).map(|t| Mode::Tear(at * 131 + t))) {
            s.restore(Mode::Drop);
            lay(&d, &found);
            s.restore(Mode::Drop);
            s.cut_at(at);
            life(&s, &opts);
            s.restore(mode);
            slots += usize::from(files_of(&d) != found);
            holds_a_prefix(&d, &opts, 2, 4)
                .unwrap_or_else(|e| panic!("cut before step {at}, {mode:?}: {e}"));
        }
    }
    assert!(slots > 0, "no cut left the life anything");
    drop(s);
    for p in [&d, &c] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// A form file in a store of files is named only once its bytes are
/// synced: on the layer's trail every rename of a form file's temp name
/// comes after a sync of that temp name since it was made, on its build's
/// thread, and the store has built at least one.
#[test]
fn a_form_file_is_named_only_after_its_bytes_are_synced() {
    let d = scratch("form-synced");
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        zpages_stride: supdb::ZStride::Forced,
        one_file: false,
        ..base()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // Keys out of order, so the seals are segments a form is built for
    // and not a run of ordered ingest.
    for i in 0..3000u32 {
        let k = i.wrapping_mul(2_654_435_761) % 100_000;
        db.append(format!("k{k:06}").as_bytes(), &[b'v'; 40]);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // The builds run on a thread of their own: waited for by their count,
    // under a bound.
    {
        // The settles and the failure's words both read the store.
        let db = std::cell::RefCell::new(&mut db);
        wait_for_with(
            || {
                db.borrow_mut().settle().unwrap();
                db.borrow().zpage_counts().builds > 0
            },
            || {
                format!(
                    "premise: a form file built: {:?}",
                    db.borrow().zpage_counts()
                )
            },
        );
    }
    s.cut_now();
    drop(db);
    let trail = s.trail();
    drop(s);
    let steps: Vec<(&str, &str, &str)> = trail
        .iter()
        .filter(|l| l.starts_with('s'))
        .map(|l| {
            let mut w = l.splitn(4, ' ');
            let (_, t, what, p) = (
                w.next(),
                w.next().unwrap(),
                w.next().unwrap(),
                w.next().unwrap(),
            );
            (t, what, p)
        })
        .collect();
    let mut named = 0;
    for (i, &(t, what, p)) in steps.iter().enumerate() {
        if what != "rename" || !(p.contains("/zpg-") && p.ends_with(".tmp")) {
            continue;
        }
        let made = steps[..i]
            .iter()
            .rposition(|&(_, w, q)| w == "create" && q == p)
            .unwrap_or_else(|| panic!("{p} renamed and never made"));
        assert!(
            steps[made..i]
                .iter()
                .any(|&(u, w, q)| q == p && u == t && (w == "fdatasync" || w == "fsync")),
            "{p} named before its bytes were synced"
        );
        named += 1;
    }
    assert!(named > 0, "premise: a form file built");
    let _ = std::fs::remove_dir_all(&d);
}

/// A form build's sync in a store kept in one file, where the file rides
/// the data file's and the plan asks for the build's own, is made through
/// the handle the build wrote by and answers the build: failed by the
/// device, the build fails, its file named nowhere, and the store keeps
/// the failure as it keeps any failed sync of its files -- the sync was
/// the data file's, whose lost pages are whoever's were dirty: the wait
/// for the builds answers it, every call after it does, and the build is
/// not tried again.
#[test]
fn a_form_builds_failed_sync_in_one_file_fails_the_build_and_is_kept() {
    let d = scratch("form-sync-fails-one");
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..one(base())
    };
    let mut db = Db::create(&d, opts).unwrap();
    // No build syncs before the rule that fails its sync is set.
    db.hold_zpage_build(true);
    for i in 0..3000u32 {
        let k = i.wrapping_mul(2_654_435_761) % 100_000;
        db.append(format!("k{k:06}").as_bytes(), &[b'v'; 40]);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // The build's sync of the data file, failed once on the builder's
    // thread.
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let f = failed.clone();
    s.fault(Box::new(move |w: &str, p: &Path| {
        let builder = common::panics::on().is_some_and(|n| n.starts_with("supdb-zbuild"));
        (builder
            && w == "fdatasync"
            && p.ends_with("store.one")
            && f.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0)
            .then_some(libc::EIO)
    }));
    db.hold_zpage_build(false);
    let kept = |what: &str, r: supdb::Result<()>| match r {
        Ok(()) => panic!("{what} answered Ok after a build's failed sync of the data file"),
        Err(e) => assert!(
            e.to_string().contains(
                "the store refuses every commit, sync, flush and settle until it is reopened"
            ) && e.to_string().contains("a sync of the store's files failed"),
            "{what}: {e}"
        ),
    };
    kept("the wait for the builds", db.zpages_settle());
    let c = db.zpage_counts();
    assert!(
        failed.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "premise: a build synced the data file on its thread: {c:?}"
    );
    assert!(
        c.build_failed >= 1,
        "the failed sync failed its build: {c:?}"
    );
    db.append(b"after", b"v");
    kept("a commit after", db.commit());
    kept("a flush after", db.flush());
    kept("a sync after", db.sync());
    kept("a settle after", db.settle());
    kept("the wait for the builds, again", db.zpages_settle());
    assert_eq!(
        db.zpage_counts().build_retries,
        0,
        "a build whose sync failed is not tried again"
    );
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// What a creation a crash ended before its first slot landed leaves --
/// the lock, the temp name, the first log file, the data file of a store
/// in one file -- is no store: the open says so and changes nothing, and
/// the creation takes the directory again, in the clear and under a
/// cipher with its marker. The open decides it under the store's lock, so
/// a creation in flight, which holds it, is answered in the lock's words.
#[test]
fn a_creation_cut_before_its_slot_is_no_store_and_is_made_again() {
    for (name, opts, left) in [
        (
            "cut-create-files",
            base(),
            vec!["LOCK", "manifest.tmp", "wal-00000000"],
        ),
        (
            "cut-create-one",
            one(base()),
            vec!["LOCK", "manifest.tmp", "store.one"],
        ),
    ]
    .into_iter()
    .chain(ciphered_with([(
        "cut-create-cipher",
        base(),
        vec!["LOCK", "supdb.cipher", "manifest.tmp"],
    )])) {
        let d = scratch(name);
        for n in &left {
            std::fs::write(d.join(n), b"").unwrap();
        }
        let before = names(&d);
        // A creation in flight holds the lock: answered in the lock's own
        // words, the open deciding under it.
        {
            let held = std::fs::File::open(d.join("LOCK")).unwrap();
            held.try_lock().unwrap();
            let e = Db::open(&d, opts.clone()).err().expect("held");
            assert_eq!(e.kind(), supdb::ErrorKind::Locked, "{name}: {e}");
            assert!(e.to_string().contains("LOCK is held"), "{name}: {e}");
            assert_eq!(names(&d), before, "{name}: the open changed the directory");
        }
        let e = Db::open(&d, opts.clone()).err().expect("no store");
        assert_eq!(e.kind(), supdb::ErrorKind::NoStore, "{name}: {e}");
        assert!(e.to_string().contains("no store at"), "{name}: {e}");
        assert_eq!(names(&d), before, "{name}: the open changed the directory");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.append(b"k", b"v");
        db.commit().unwrap();
        db.close().unwrap();
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(read_vec(&db, b"k"), vec![b"v".to_vec()], "{name}");
        drop(db);
        assert!(
            !names(&d).iter().any(|n| n == "manifest.tmp"),
            "{name}: {:?}",
            names(&d)
        );
        let _ = std::fs::remove_dir_all(&d);
    }
    // Beside anything a creation does not write, the leavings are not
    // swept: a store under a cipher is still made in an empty directory
    // alone.
    let d = scratch("cut-create-foreign");
    for n in ["LOCK", "manifest.tmp", "notes.txt"] {
        std::fs::write(d.join(n), b"").unwrap();
    }
    #[cfg(feature = "cipher")]
    {
        let e = Db::create(&d, cipher(base())).err().expect("refused");
        assert!(e.to_string().contains("empty directory"), "{e}");
        assert!(names(&d).iter().any(|n| n == "notes.txt"));
    }
    let _ = std::fs::remove_dir_all(&d);
}

// -- the items on devices --------------------------------------------------

/// A history under `opts` whose calls `fault` fails as a device would:
/// the commits a returned call promised, the commits that may stand (each
/// that returned, and the first that failed), and each commit, sync and
/// flush after the first failure that answered `Ok`: a failure is kept.
fn faulted_history(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    n: usize,
    fault: cutfs::Fault,
    made: &std::sync::atomic::AtomicBool,
    loose: bool,
) -> (usize, usize, Vec<String>) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    s.fault(fault);
    let always = matches!(opts.sync, SyncPolicy::Always);
    // Under `EveryN(n)` a returned commit promises every commit through n
    // - 1 before it (`history`), counted while none has failed.
    let every = match opts.sync {
        SyncPolicy::EveryN(n) => Some(n.max(1) as usize),
        _ => None,
    };
    let (mut acked, mut done) = (0, 0);
    let mut wrong: Vec<String> = Vec::new();
    let mut failed = false;
    let mut stopped = false;
    for c in 0..n {
        write(&mut db, c);
        match db.commit() {
            Ok(()) if failed => {
                wrong.push(format!("commit {c} answered Ok after the failure"));
            }
            Ok(()) if !stopped => {
                done = c + 1;
                if always {
                    acked = done;
                } else if let (Some(n), false) = (every, failed) {
                    acked = acked.max((done + 1).saturating_sub(n));
                }
            }
            Ok(()) => {}
            Err(_) => {
                if !stopped {
                    done = c + 1;
                }
                failed = true;
                stopped = true;
            }
        }
        let call = match c % 7 {
            3 if loose => Some(("seal", held_seal(&mut db), false)),
            3 => Some(("seal", db.seal(), false)),
            // The landing's own answer is not the flush's: under a kept
            // failure it is the failure, which the flush's is held to.
            5 if loose => {
                let _ = land_held(&mut db);
                Some(("flush", db.flush(), true))
            }
            5 => Some(("flush", db.flush(), true)),
            6 => Some(("sync", db.sync(), true)),
            _ => None,
        };
        if let Some((what, r, promises)) = call {
            match r {
                Ok(()) if failed => {
                    wrong.push(format!(
                        "{what} after commit {c} answered Ok after the failure"
                    ));
                }
                Ok(()) => {
                    if promises && !stopped {
                        acked = done;
                    }
                }
                Err(_) => failed = true,
            }
        }
    }
    if loose {
        let _ = land_held(&mut db);
    }
    // A failure no call has answered yet is the last ones' to answer.
    if failed || made.load(std::sync::atomic::Ordering::Acquire) {
        if db.flush().is_ok() {
            wrong.push("the last flush answered Ok after the failure".into());
        }
        if db.sync().is_ok() {
            wrong.push("the last sync answered Ok after the failure".into());
        }
    }
    s.cut_now();
    drop(db);
    (acked, done, wrong)
}

/// Each call the rule names failed in turn, the k-th for each k up to the
/// count a history makes, and for each: every commit, sync and
/// flush after it answers the failure, and the store reopens, dropped and torn, to a
/// prefix of what was committed that holds everything a call promised.
fn every_failed(name: &str, opts: Options, n: usize, hits: fn(&str, &Path) -> bool) {
    every_failed_beside(name, opts, n, hits, None, false);
}

/// The commits of a second life in `two_lives`, numbered past every one of
/// the first's, so that a commit the reopen dropped is told from the one
/// made in its place.
const SECOND: usize = 600;

/// How a life ends, in `two_lives`: a power cut, or the process's death,
/// which leaves unsynced what was.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Cut(Mode),
    Kill,
}

/// A store whose life ends twice: a history (`history`) cut or killed
/// before each of its steps, the store opened, commits made in it and
/// synced, and a power cut that drops every byte no sync covered. The
/// second cut comes in turn once the commits are made, with the store alive,
/// and before a step of the open or of the commits, so that what the open
/// does is cut as what the history did is. What is left is what the open
/// answered with and the commits since, in order, and all of them that a
/// call which returned before the cut promised: under `SyncPolicy::Always`
/// the open's own answer is one, held to with no commit after it in every
/// third. The failures, and of the reopens the ones that found commits, the
/// ones short of what the first life had made, and the ones cut inside.
fn two_lives(
    name: &str,
    opts: &Options,
    n: usize,
    ends: &[fn(u64) -> End],
) -> (Vec<String>, [usize; 3]) {
    let always = matches!(opts.sync, SyncPolicy::Always);
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    history(&d, opts, &s, n);
    let total = s.steps();
    s.restore(Mode::Drop);
    let mut fails = Vec::new();
    let mut counts = [0; 3];
    for at in 1..=total + 1 {
        for end in ends {
            let end = end(at);
            clear(&d);
            s.restore(Mode::Drop);
            s.cut_at(at);
            let (acked, done) = history(&d, opts, &s, n);
            let cut = s.cut_step();
            match end {
                End::Cut(mode) => drop(s.restore(mode)),
                End::Kill => s.kill(),
            }
            if at % 2 == 1 {
                s.cut_at(1 + at * 7 % 40);
            }
            let mut db = match Db::open(&d, opts.clone()) {
                Ok(db) => db,
                Err(e) if acked == 0 && e.kind() == supdb::ErrorKind::NoStore => continue,
                Err(e) => {
                    fails.push(format!(
                        "{name}: {end:?} before step {at} ({cut:?}): open: {e}"
                    ));
                    continue;
                }
            };
            let inside = s.taken();
            let k = c_of(&db, done);
            assert!(
                k >= acked,
                "{name}: {end:?} before step {at}: {k} held of {acked} promised"
            );
            counts[0] += usize::from(k > 0);
            counts[1] += usize::from(k < done);
            counts[2] += usize::from(inside);
            // The commits promised, of the `k` found and the ones made.
            let mut promised = if always && !inside { k } else { acked };
            let more = if always && at % 3 == 0 { 0 } else { 4 };
            for c in 0..more {
                write(&mut db, SECOND + c);
                db.commit().unwrap();
                if always && !s.taken() {
                    promised = k + c + 1;
                }
            }
            if !always {
                db.sync().unwrap();
                if !s.taken() {
                    promised = k + more;
                }
            }
            s.cut_now();
            let (again, trail) = (s.cut_step(), s.cut_trail().unwrap());
            drop(db);
            s.restore(Mode::Drop);
            // Of a creation killed before it returned and opened since, with
            // no commit promised, the cut may leave no store.
            let held = match Db::open(&d, opts.clone()) {
                Err(e) if promised == 0 && e.kind() == supdb::ErrorKind::NoStore => continue,
                r => r.map(|db| values(&db)),
            };
            let made = |m: usize| written((0..k).chain(SECOND..SECOND + more).take(m));
            let ok = |got: &_| (promised..=k + more).any(|m| made(m) == *got);
            if !held.as_ref().is_ok_and(ok) {
                fails.push(format!(
                    "{name}: {end:?} before step {at} ({cut:?}), {k} commits held of {done}, \
                     {more} more and the cut {again:?}, {promised} promised: {held:?}\n  {}",
                    trail.join("\n  ")
                ));
            }
        }
        if fails.len() >= most_fails() {
            break;
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    (fails, counts)
}

/// What an open answers with, and what its life commits and syncs behind
/// it, stands through a power cut, whatever ended the life before: a cut
/// that dropped or tore what no sync covered, or a kill between any two
/// calls, which leaves it for the open to make durable.
fn holds_through_two_lives(name: &str, opts: &Options) {
    let ends: [fn(u64) -> End; 3] = [
        |_| End::Cut(Mode::Drop),
        |at| End::Cut(Mode::Tear(at * 131)),
        |_| End::Kill,
    ];
    let (fails, counts) = two_lives(name, opts, 24, &ends);
    let [held, short, inside] = counts;
    eprintln!(
        "{name}: reopens that held commits {held}, short of the ones made {short}, cut inside {inside}; failures {}",
        fails.len()
    );
    assert!(fails.is_empty(), "{}", fails.join("\n\n"));
    assert!(!counts.contains(&0), "{name}: premise: {counts:?}");
}

#[test]
fn a_store_opened_past_a_cut_or_a_kill_holds_what_it_answered_through_the_next_cut() {
    holds_through_two_lives("two-always", &base());
}

#[test]
fn a_store_opened_so_under_every_n_holds_what_it_synced_through_the_next_cut() {
    holds_through_two_lives("two-every", &every(5));
}

#[test]
fn a_store_opened_so_with_a_held_log_holds_what_it_synced_through_the_next_cut() {
    holds_through_two_lives("two-held", &held());
}

#[test]
fn a_store_in_one_file_opened_so_holds_what_it_answered_through_the_next_cut() {
    holds_through_two_lives("two-one", &one(base()));
}

/// A commit the open cut from the end of the log stays cut. The first life
/// flushes a commit, makes one in a run of ordered ingest and one in the log
/// behind it, and the power cut keeps the log's bytes and loses the run's
/// name: the history ends at the hole, and the open cuts the log there. The
/// second life's commit is ordered ingest again, whose sync is of its run
/// and not of the log, and takes the sequence the lost run had, which is
/// the one the cut commit follows. The power cut after it brings back
/// whatever of the log's end no sync took away, and the open after would
/// read the cut commit as the history's next.
#[test]
fn a_commit_cut_from_the_end_of_the_log_does_not_follow_the_life_after() {
    let d = scratch("tail-cut");
    let opts = common::files(base());
    let first = common::files(every(u32::MAX));
    let mut db = Db::create(&d, first).unwrap();
    let commit = |db: &mut Db, k: &[u8]| {
        db.append(k, b"v");
        db.commit().unwrap();
    };
    commit(&mut db, b"m");
    db.flush().unwrap();
    db.settle().unwrap();
    // The run's close is handed to a seal, held here before its slot:
    // landed, a slot would name what the cut below loses.
    db.hold_seal_durable(true);
    commit(&mut db, b"x-lost");
    commit(&mut db, b"b-cut");
    db.crash();
    let mut found = files_of(&d);
    // The run's name, and the one its close may have given it since.
    let run = |n: &str| n.starts_with("direct-") || n.starts_with("pcs-");
    assert!(
        found.iter().any(|(n, _)| run(n)),
        "premise: the second commit's run"
    );
    found.retain(|(n, _)| !run(n));
    let s = cutfs::watch(&[&d]);
    lay(&d, &found);
    s.restore(Mode::Drop);
    let log = |d: &Path| -> u64 {
        let logs = files_of(d)
            .into_iter()
            .filter(|(n, _)| n.starts_with("wal-"));
        logs.map(|(_, b)| b.len() as u64).sum()
    };
    let before = log(&d);
    let mut db = Db::open(&d, opts.clone()).unwrap();
    let held = |db: &Db| -> Vec<&[u8]> {
        let keys: [&[u8]; 4] = [b"b-cut", b"m", b"x-lost", b"y-after"];
        keys.into_iter()
            .filter(|k| !read_vec(db, k).is_empty())
            .collect()
    };
    assert_eq!(
        held(&db),
        [b"m"],
        "premise: the history ends at the lost run"
    );
    let after = log(&d);
    assert!(after < before, "premise: the open cut the log");
    commit(&mut db, b"y-after");
    assert_eq!(
        log(&d),
        after,
        "premise: the second life's commit is in a run"
    );
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(held(&db), [&b"m"[..], b"y-after"]);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// `every_failed` of histories whose seals each leave their run loose for
/// the writer (`history_with`): the calls the rule names are then as many
/// in every whole history, and that is held, so that every one of them is
/// failed in turn and none is left to the threads' order.
fn every_failed_loose(name: &str, opts: Options, n: usize, hits: fn(&str, &Path) -> bool) {
    every_failed_beside(name, opts, n, hits, None, true);
}

/// `every_failed`, with the syncs `park` names held at their tickets
/// (`cutfs::Session::before_ticket`) until the failure is made, for at most
/// fifty milliseconds: a sync of another description beside the failed one
/// then comes after it, and is owed its error. The bound is the writer's:
/// it waits for a run's helper at the run's finish, so a park with no end
/// would hold the writer whose call is to fail. The counts of syncs owed
/// the error and of parks the failure ended, each its own premise.
fn every_failed_beside(
    name: &str,
    opts: Options,
    n: usize,
    hits: fn(&str, &Path) -> bool,
    park: Option<fn(&str, &Path) -> bool>,
    loose: bool,
) -> (u64, u64) {
    every_failed_as(name, opts, n, libc::EIO, hits, park, loose)
}

/// `every_failed_beside`, each failure answered as `errno`.
fn every_failed_as(
    name: &str,
    opts: Options,
    n: usize,
    errno: i32,
    hits: fn(&str, &Path) -> bool,
    park: Option<fn(&str, &Path) -> bool>,
    loose: bool,
) -> (u64, u64) {
    let made = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let by_failure = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut owed = 0;
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    // The count of the calls the rule names.
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    // How many of the calls a whole history makes, three times: a number
    // the store's other threads can move (a loose run's sync is skipped
    // where its landing came first), so three histories bound no fourth. A
    // call may not be reached in a history that made fewer, and is printed;
    // the first is made by every history, and with the runs left loose each
    // is.
    let mut counts = Vec::new();
    for _ in 0..3 {
        seen.store(0, std::sync::atomic::Ordering::Relaxed);
        // Counted from the store's making, as `faulted_history` fails them.
        let db = Db::create(&d, opts.clone()).unwrap();
        // Set for each history: a restore takes the session's rule away.
        let count = seen.clone();
        s.fault(Box::new(move |w, p| {
            if hits(w, p) {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            None
        }));
        history_in(db, &opts, &s, n, loose);
        counts.push(seen.load(std::sync::atomic::Ordering::Relaxed));
        // The history's cut taken up, and the directory emptied for the
        // next.
        s.restore(Mode::Drop);
        clear(&d);
        s.restore(Mode::Drop);
    }
    let (least, total) = (*counts.iter().min().unwrap(), *counts.iter().max().unwrap());
    assert!(least > 0, "{name}: the history made none of the calls");
    assert!(
        !loose || least == total,
        "{name}: premise: histories whose seals leave their runs loose make the calls as \
         many times each, and these made {counts:?}"
    );
    s.restore(Mode::Drop);
    let mut missed = Vec::new();
    if let Some(park) = park {
        let made = made.clone();
        let by_failure = by_failure.clone();
        s.before_ticket(std::sync::Arc::new(move |w: &str, p: &Path| {
            // A sync that begins after the failure is no park: only one
            // waiting when the failure comes is counted as ended by it.
            if park(w, p) && !made.load(std::sync::atomic::Ordering::Acquire) {
                let t = std::time::Instant::now();
                while !made.load(std::sync::atomic::Ordering::Acquire)
                    && t.elapsed() < std::time::Duration::from_millis(50)
                {
                    std::thread::yield_now();
                }
                if made.load(std::sync::atomic::Ordering::Acquire) {
                    by_failure.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }));
    }
    let mut fails = Vec::new();
    let mut answered = 0;
    for k in 1..=total {
        for mode in [Mode::Drop, Mode::Tear(k * 977)] {
            clear(&d);
            s.restore(Mode::Drop);
            made.store(false, std::sync::atomic::Ordering::Release);
            let faults = s.faults();
            let made_here = made.clone();
            let made = made.clone();
            let mut left = k;
            let (acked, done, wrong) = faulted_history(
                &d,
                &opts,
                &s,
                n,
                Box::new(move |w, p| {
                    // Inside the layer's hook, which must not unwind.
                    if left > 0 && hits(w, p) {
                        left -= 1;
                        if left == 0 {
                            made.store(true, std::sync::atomic::Ordering::Release);
                            return Some(errno);
                        }
                    }
                    None
                }),
                &made_here,
                loose,
            );
            // The layer's count of failures is the session's: this
            // iteration's is what it added.
            answered += u64::from(s.faults() > faults);
            if !made_here.load(std::sync::atomic::Ordering::Acquire) {
                if loose || k == 1 {
                    fails.push(format!(
                        "{name}, failure {k}, {mode:?}: the {k}th call was never made, \
                         where whole histories made {counts:?}"
                    ));
                } else {
                    missed.push((k, mode));
                }
            }
            let trail = s.trail();
            owed += trail.iter().filter(|l| l.contains("is owed errno")).count() as u64;
            if !wrong.is_empty() {
                fails.push(format!("{name}, failure {k}: {wrong:?}"));
            }
            LAID.with(|l| l.set(usize::from(mode != Mode::Drop)));
            s.restore(mode);
            if let Err(e) = holds_a_prefix(&d, &opts, acked, done) {
                fails.push(format!(
                    "{name}, failure {k}, {mode:?}: {e}; {acked} commits promised\n  {}",
                    trail.join("\n  ")
                ));
            }
            if fails.len() >= 3 {
                break;
            }
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    assert!(fails.is_empty(), "{}", fails.join("\n\n"));
    if !missed.is_empty() {
        eprintln!(
            "{name}: whole histories made {counts:?} of the calls; failures not reached: {missed:?}"
        );
    }
    assert_eq!(
        answered,
        total * 2 - missed.len() as u64,
        "{name}: a failure made and not answered by the layer"
    );
    (owed, by_failure.load(std::sync::atomic::Ordering::Relaxed))
}

fn named(p: &Path, prefix: &str) -> bool {
    p.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
}

/// A device out of space under the log's write, and under a run's
/// (ROADMAP, "A log's device errors held on a device that makes them"):
/// the commit answers `StorageFull` and none of its batch is read, the
/// commits after it go on once the space is back, and a cut after them
/// reopens to every commit acknowledged and none of the failed one.
#[test]
fn a_full_device_fails_a_write_and_the_store_commits_once_space_is_freed() {
    let cases: [(&str, &'static str, Options); 2] = [
        (
            "wal",
            "wal-",
            Options {
                direct_ingest: false,
                ..base()
            },
        ),
        ("run", "direct-", base()),
    ];
    for (tag, prefix, opts) in cases {
        let d = scratch(&format!("full-{tag}"));
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let k = |b: usize, j: usize| format!("b{b:04}-{j}").into_bytes();
        let batch = |db: &mut Db, b: usize| {
            for j in 0..4 {
                db.append(&k(b, j), &val(b * 4 + j));
            }
            db.commit()
        };
        for b in 0..20 {
            batch(&mut db, b).unwrap();
        }
        let mut armed = true;
        s.fault(Box::new(move |w, p| {
            if armed && w.contains("write") && named(p, prefix) {
                armed = false;
                return Some(libc::ENOSPC);
            }
            None
        }));
        let e = batch(&mut db, 20).expect_err("the full device");
        assert_eq!(s.faults(), 1, "{tag}: premise, the write failed");
        assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
        assert_eq!(db.count(&k(20, 0)).unwrap(), 0, "{tag}: the failed batch");
        for b in 21..30 {
            batch(&mut db, b)
                .unwrap_or_else(|e| panic!("{tag}: batch {b} once space is back: {e}"));
        }
        s.cut_now();
        drop(db);
        s.restore(Mode::Drop);
        let db = Db::open(&d, opts.clone()).unwrap();
        for b in (0..30).filter(|&b| b != 20) {
            for j in 0..4 {
                assert_eq!(
                    read_vec(&db, &k(b, j)),
                    vec![val(b * 4 + j)],
                    "{tag}: batch {b} acknowledged"
                );
            }
        }
        assert_eq!(
            db.count(&k(20, 0)).unwrap(),
            0,
            "{tag}: the failed batch reopened"
        );
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The stores these loads are made in, none of which seals by what they
/// commit: one under each policy, in files and in one, and under a cipher where
/// a commit writes its frames. A run's commits wait for write pieces of `piece`
/// where they wait for any (`Options::held_runs_whole`).
fn loaded(piece: usize) -> Vec<(String, Options)> {
    let mut arms = Vec::new();
    for sync in [
        SyncPolicy::Always,
        SyncPolicy::EveryN(1000),
        SyncPolicy::Explicit,
        SyncPolicy::Unlogged,
    ] {
        let mut o = Options {
            sync,
            direct_puts: true,
            ..common::options()
        };
        o.segment.write_piece = piece;
        arms.push((format!("{sync:?}, in one file"), one(o.clone())));
        #[cfg(feature = "cipher")]
        if matches!(sync, SyncPolicy::Always | SyncPolicy::EveryN(_)) {
            arms.push((format!("{sync:?}, under a cipher"), cipher(o.clone())));
        }
        arms.push((format!("{sync:?}"), o));
    }
    arms
}

/// Whether a store under `opts` keeps files in the clear, one a segment.
fn in_the_clear(opts: &Options) -> bool {
    !opts.one_file && !common::is_cipher(opts)
}

/// A load in key order: its commits, each of `keys` keys above every key before
/// it, whether the store took those or not.
struct Load {
    keys: usize,
    next: usize,
    /// The commits the store acknowledged; how many of them a power cut may not
    /// take, and how many the process's death may not.
    made: Vec<usize>,
    synced: usize,
    written: usize,
}

impl Load {
    fn of(keys: usize) -> Load {
        Load {
            keys,
            next: 0,
            made: Vec::new(),
            synced: 0,
            written: 0,
        }
    }

    fn key(b: usize, j: usize) -> Vec<u8> {
        format!("b{b:05}-{j:04}").into_bytes()
    }

    /// The next batch put and committed, and what the run's thread was left of it
    /// written or refused, so that the next commit knows which. What it answers
    /// before the cut is taken is what the cut is held to.
    fn commit(&mut self, db: &mut Db, s: &cutfs::Session, sync: SyncPolicy) -> supdb::Result<()> {
        let b = self.next;
        self.next += 1;
        for j in 0..self.keys {
            db.put(&Load::key(b, j), &val(b * 7 + j));
        }
        db.commit()?;
        db.run_pieces_written();
        self.made.push(b);
        if !s.taken() {
            match sync {
                SyncPolicy::Always => self.covered(),
                SyncPolicy::EveryN(_) => self.written = self.made.len(),
                SyncPolicy::Explicit | SyncPolicy::Unlogged => {}
            }
        }
        Ok(())
    }

    /// Every commit so far behind a sync.
    fn covered(&mut self) {
        self.synced = self.made.len();
        self.written = self.synced;
    }

    /// How many of the commits `r` holds: the first so many, each whole, and no
    /// other key.
    fn held_by(&self, r: &Reader, tag: &str) -> usize {
        let keys = self.keys;
        let of = |&b: &usize| (0..keys).map(move |j| (b, j));
        let (mut want, mut n) = (self.made.iter().flat_map(of), 0);
        let mut each = |k: &[u8], v: &[u8]| {
            let Some((b, j)) = want.next() else {
                panic!("{tag}: {} past every commit", String::from_utf8_lossy(k));
            };
            assert_eq!(k, Load::key(b, j), "{tag}");
            assert_eq!(v, val(b * 7 + j), "{tag}: key {j} of commit {b}");
            n += 1;
        };
        r.scan(b"", usize::MAX, common::kv(&mut each)).unwrap();
        assert_eq!(n % keys, 0, "{tag}: a commit in part");
        n / keys
    }
}

/// Whether the call of this name asks the disk for room: a write, the kernel's
/// copy of a file into another, or the reservation a store of one file makes
/// before a write.
fn asks_room(w: &str) -> bool {
    writes_to(w) || ["copy_file_range", "sendfile", "fallocate"].contains(&w)
}

/// Every write of the session's files refused while the flag is up, as a disk
/// with no room left refuses them: one over bytes its file has among them, as
/// where each write is given blocks of its own, but for the log's, whose header
/// a sync writes over on the way to it, and, where `slots` says so, for a
/// manifest's slot, whose refusal a store keeps.
fn full_while(
    s: &cutfs::Session,
    full: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    slots: bool,
) {
    let full = full.clone();
    s.fault(Box::new(move |w, p| {
        let now = full.load(std::sync::atomic::Ordering::SeqCst) && asks_room(w);
        let now = now && !(slots && named(p, "manifest"));
        (now && (cutfs::grows() > 0 || !named(p, "wal-"))).then_some(libc::ENOSPC)
    }));
}

/// The answer of a call on a disk that may be full: an error is the device's,
/// which the store does not keep.
fn kept_by_nothing(r: supdb::Result<()>, tag: &str) -> bool {
    let Err(e) = r else { return true };
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
    false
}

/// A commit of a load sealed and landed, three more, and then, on a full disk,
/// more until `refused` of them are refused: each answers the device's error and
/// commits nothing, asking for room once at the most, the commits before it are
/// read on by the writer, by a handle under each isolation and by a snapshot,
/// and what the other calls and the sealed run's index are refused the store
/// keeps no more than it keeps that. Then room, and every call answers `Ok`:
/// four commits more, in a run again, a `sync`, a `flush` and a last commit.
fn load_over_a_full_disk(
    db: &mut Db,
    s: &cutfs::Session,
    load: &mut Load,
    opts: &Options,
    refused: usize,
    tag: &str,
) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let sync = opts.sync;
    let full = std::sync::Arc::new(AtomicBool::new(false));
    full_while(s, &full, false);
    load.commit(db, s, sync).unwrap();
    db.hold_ords_behind(true);
    db.seal().unwrap();
    wait_for_with(
        || db.in_flight() == (false, false),
        || format!("{tag}: the seal landed"),
    );
    for _ in 0..3 {
        load.commit(db, s, sync).unwrap();
    }
    if in_the_clear(opts) && cfg!(target_os = "linux") {
        let owed = db.seal_waits().ords_owed;
        assert_eq!(owed, 1, "{tag}: premise: the sealed run's index");
    }
    let handles = [(); 3].map(|()| db.reader().unwrap());
    let [latest, dirty, snapshot] = &handles;
    dirty.set_isolation(supdb::Isolation::Dirty);
    snapshot.snapshot();
    let read = |db: &Db, load: &Load, at: &str| {
        let all = load.made.len();
        for (r, n, who) in [
            (&**db, all, "the writer"),
            (latest, all, "a handle"),
            (dirty, all, "a dirty handle"),
            (snapshot, 4, "a snapshot"),
        ] {
            assert_eq!(load.held_by(r, tag), n, "{tag}, {at}: {who}");
        }
    };
    full.store(true, SeqCst);
    db.hold_ords_behind(false);
    let asks = || {
        let trail = s.trail();
        let of = |l: &&String| l.contains(" create") && l.contains("held.tmp");
        trail.iter().filter(of).count()
    };
    let mut left = refused;
    while left > 0 {
        assert!(load.next < 5_000, "{tag}: premise: a commit refused");
        let before = asks();
        if !kept_by_nothing(load.commit(db, s, sync), tag) {
            left -= 1;
            read(db, load, "refused");
            assert!(asks() <= before + 1, "{tag}: room asked again in a batch");
        }
    }
    // What a run holds for a whole piece is refused before room is asked for.
    let holds = matches!(sync, SyncPolicy::Explicit | SyncPolicy::Unlogged);
    assert!(
        asks() > 0 || holds || s.taken(),
        "{tag}: premise: room asked"
    );
    assert!(db.run_written_and_held().is_some(), "{tag}: its run stands");
    kept_by_nothing(db.sync(), tag);
    assert!(!kept_by_nothing(db.flush(), tag), "{tag}: a flush, no room");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: of nothing: {e}"));
    // What the segment work had in hand has met the full disk by here.
    db.settle()
        .unwrap_or_else(|e| panic!("{tag}: settled: {e}"));
    read(db, load, "on the full disk");
    full.store(false, SeqCst);
    let with_room = |r: supdb::Result<()>, what: &str| {
        r.unwrap_or_else(|e| panic!("{tag}: {what}, with room: {e}"));
    };
    for _ in 0..4 {
        with_room(load.commit(db, s, sync), "a commit");
        read(db, load, "with room");
    }
    assert!(db.run_written_and_held().is_some(), "{tag}: a run again");
    for what in ["a sync", "a flush"] {
        with_room(
            match what {
                "a sync" => db.sync(),
                _ => db.flush(),
            },
            what,
        );
        if !s.taken() {
            load.covered();
        }
        read(db, load, what);
    }
    with_room(load.commit(db, s, sync), "the last commit");
}

/// An ordered load over a disk that fills and has room again goes on without
/// being reopened, under every policy (`load_over_a_full_disk`), and what it
/// committed is in the store that is opened after it, and nothing else.
#[test]
fn an_ordered_load_over_a_full_disk_goes_on_once_there_is_room() {
    for (arm, opts) in loaded(64 << 10) {
        for (keys, refused) in [(10, 1), (10, 4), (1_000, 2)] {
            for closes in [true, false] {
                let tag = format!("{arm}, {keys} keys, {refused} refused, closed {closes}");
                let d = scratch("full-load");
                let s = cutfs::watch(&[&d]);
                let mut db = Db::create(&d, opts.clone()).unwrap();
                let mut load = Load::of(keys);
                load_over_a_full_disk(&mut db, &s, &mut load, &opts, refused, &tag);
                let asked = names(&d).into_iter().find(|n| n.ends_with("held.tmp"));
                assert_eq!(asked, None, "{tag}: what asked for room is gone");
                // A store of no log, dropped, promises what a sync covered.
                let least = if closes {
                    db.close()
                        .unwrap_or_else(|e| panic!("{tag}: the close: {e}"));
                    load.made.len()
                } else {
                    drop(db);
                    match opts.sync {
                        SyncPolicy::Unlogged => load.synced,
                        _ => load.made.len(),
                    }
                };
                let db = Db::open(&d, opts.clone()).unwrap();
                let n = load.held_by(&db, &tag);
                assert!(n >= least, "{tag}: reopened with {n} of {least} commits");
                drop(db);
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
}

/// The same load with a power cut, or the process's death, before each step of
/// it: the store opened after it holds the first of the commits made, each
/// whole, every one the cut may not take among them, and nothing of a refused
/// one.
#[test]
fn an_ordered_load_over_a_full_disk_cut_at_any_step_reopens_to_its_commits() {
    for (arm, opts) in loaded(4 << 10) {
        // The two policies whose commits are written as they return take a step
        // in two each, and so do the two that hold them: the one the steps the
        // other leaves. The other forms of a store, one in five, or more of a
        // load so short that one in five is few.
        let second = matches!(opts.sync, SyncPolicy::EveryN(_) | SyncPolicy::Unlogged);
        let apart = if in_the_clear(&opts) { 2 } else { 5 };
        let d = scratch("full-load-cut");
        let s = cutfs::watch(&[&d]);
        let before = s.steps();
        let mut db = Db::create(&d, opts.clone()).unwrap();
        load_over_a_full_disk(&mut db, &s, &mut Load::of(20), &opts, 2, &arm);
        drop(db);
        let steps = (s.steps() - before) as usize;
        clear(&d);
        let apart = apart.min(steps / 18).max(1);
        let mut cuts = [0; 3];
        for at in (1 + u64::from(second)..).step_by(apart) {
            let way = cuts.iter().sum::<usize>() % 3;
            let tag = format!("{arm}, cut at step {at}, {way}");
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let mut load = Load::of(20);
            s.cut_at(s.steps() + at);
            load_over_a_full_disk(&mut db, &s, &mut load, &opts, 2, &tag);
            drop(db);
            if !s.taken() {
                break;
            }
            // A store under a cipher has directories in its own, which the
            // layer's death of a process does not lay.
            let least = match way {
                0 if !common::is_cipher(&opts) => {
                    s.kill();
                    load.written
                }
                1 => {
                    s.restore(Mode::Drop);
                    load.synced
                }
                _ => {
                    s.restore(Mode::Tear(at));
                    load.synced
                }
            };
            cuts[way] += 1;
            let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: the open: {e}"));
            let n = load.held_by(&db, &tag);
            assert!(n >= least, "{tag}: {n} of {least} commits promised");
            drop(db);
            clear(&d);
        }
        assert!(cuts.iter().all(|&n| n > 3), "{arm}: premise: {cuts:?}");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What a commit answers of a write the device had no room to take.
const NOT_TAKEN: &str = "a write was not taken";

/// The next batch of a load put and committed in a store that takes each write
/// by itself, whatever the commit answers: whether it answered `Ok`. What the
/// writer and `h`, where there is one, read after it is every write made: all of
/// the batch, or none where the commit says that the store did not take them.
fn single_writes(load: &mut Load, db: &mut Db, h: Option<&Reader>, tag: &str) -> bool {
    for j in 0..load.keys {
        db.put(&Load::key(load.next, j), &val(load.next * 7 + j));
    }
    let answer = db.commit();
    let taken = answer
        .as_ref()
        .map_or_else(|e| !e.to_string().contains(NOT_TAKEN), |()| true);
    if taken {
        load.made.push(load.next);
    }
    load.next += 1;
    let took = kept_by_nothing(answer, tag);
    db.run_pieces_written();
    for (r, who) in h
        .iter()
        .flat_map(|h| [(&**db, "the writer"), (*h, "a handle")])
    {
        assert_eq!(load.held_by(r, tag), load.made.len(), "{tag}: {who}");
    }
    took
}

/// A load in a store that takes each write by itself (`Atomicity::Write`), over
/// a disk that fills before the run's first commit or behind three: a commit
/// the disk refuses answers the device's error and takes no write back. With
/// room the store goes on without being reopened, the records of a run begun
/// again read through its own file where its table gives their blocks up, and a
/// `sync` has every write on the device.
#[test]
fn a_load_of_single_writes_over_a_full_disk_takes_none_back() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    // A run that holds its commits, and one that writes each out.
    for (piece, hold) in [
        (4 << 10, 64 << 20),
        (1 << 20, 64 << 20),
        (64 << 10, 1 << 20),
    ] {
        for before in [0, 3] {
            let tag = format!("pieces of {piece}, {hold} held, {before} commits before");
            let d = scratch("full-single");
            let s = cutfs::watch(&[&d]);
            let mut opts = Options {
                sync: SyncPolicy::Unlogged,
                atomicity: supdb::Atomicity::Write,
                direct_puts: true,
                wal_hold_bytes: hold,
                ..common::options()
            };
            opts.segment.write_piece = piece;
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let h = db.reader().unwrap();
            let mut load = Load::of(1_000);
            let full = std::sync::Arc::new(AtomicBool::new(false));
            full_while(&s, &full, false);
            for _ in 0..before {
                assert!(single_writes(&mut load, &mut db, Some(&h), &tag), "{tag}");
            }
            let run = db.run_written_and_held();
            assert_eq!(run.is_some(), before > 0, "{tag}: premise: its run");
            full.store(true, SeqCst);
            let mut refused = 0;
            while refused < 3 {
                refused += u32::from(!single_writes(&mut load, &mut db, Some(&h), &tag));
            }
            assert!(!kept_by_nothing(db.sync(), &tag), "{tag}: a sync, no room");
            full.store(false, SeqCst);
            for _ in 0..3 {
                let took = single_writes(&mut load, &mut db, Some(&h), &tag);
                assert!(took, "{tag}: with room");
            }
            assert!(db.run_written_and_held().is_some(), "{tag}: a run again");
            while before == 0 && db.stream_recycled() == 0 {
                assert!(load.next < 3_000, "{tag}: premise: a block given up");
                assert!(single_writes(&mut load, &mut db, None, &tag), "{tag}");
            }
            assert!(single_writes(&mut load, &mut db, Some(&h), &tag), "{tag}");
            db.sync().unwrap();
            drop(h);
            drop(db);
            s.restore(Mode::Drop);
            let db = Db::open(&d, opts).unwrap();
            assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}: reopened");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Where each write stands by itself a refused commit's writes stand, and no
/// commit seals the table that holds them while the device refuses their run: it
/// is held to the size a seal takes any other at (`Db::hold_run_writes`). Past it
/// a write is not taken, which the next commit says and a conditional one
/// answers, and a handle's is told to ask again; none of it is kept. With room
/// the next write, or a commit of nothing, closes the run, and the store goes on
/// with every write it took and no other, through a power cut. Of a run with
/// commits and of one the device let nobody begin; whose commits are each
/// refused, or held in memory until the seal is.
#[test]
fn a_refused_runs_table_of_single_writes_is_held_to_what_a_seal_takes() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    const SEAL: usize = 256 << 10;
    // Of a batch of a thousand keys, as the store counts them.
    const BATCH: usize = 35_000;
    for (piece, hold) in [
        (4 << 10, 64 << 20),
        (1 << 20, 64 << 20),
        (64 << 10, 128 << 10),
    ] {
        for before in [0, 3] {
            let tag = format!("pieces of {piece}, {hold} held, {before} commits before");
            let d = scratch("full-bounded");
            let s = cutfs::watch(&[&d]);
            let mut opts = Options {
                sync: SyncPolicy::Unlogged,
                atomicity: supdb::Atomicity::Write,
                direct_puts: true,
                seal_bytes: SEAL,
                wal_hold_bytes: hold,
                ..common::options()
            };
            opts.segment.write_piece = piece;
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let h = db.reader().unwrap();
            let mut load = Load::of(1_000);
            let full = std::sync::Arc::new(AtomicBool::new(false));
            full_while(&s, &full, false);
            for _ in 0..before {
                assert!(single_writes(&mut load, &mut db, Some(&h), &tag), "{tag}");
            }
            full.store(true, SeqCst);
            let mut not_taken = 0;
            while not_taken < 3 {
                let (was, made) = (db.live_table_bytes(), load.made.len());
                let took = single_writes(&mut load, &mut db, Some(&h), &tag);
                let now = db.live_table_bytes();
                assert!(now <= SEAL + BATCH, "{tag}: {now} bytes in the table");
                if load.made.len() == made {
                    assert!(!took && now == was, "{tag}: {was} bytes, and {now}");
                    assert!(now >= SEAL, "{tag}: refused at {now} bytes");
                    not_taken += 1;
                }
                assert!(load.next < 40, "{tag}: premise: a table due for a seal");
            }
            let next = load.next;
            let first = Load::key(next, 0);
            let e = db.put_if(&first, None, b"none").expect_err("no room");
            assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
            assert!(e.to_string().contains(NOT_TAKEN), "{tag}: {e}");
            assert!(!h.put(&first, b"none").unwrap(), "{tag}: a handle's, asked");
            assert!(!kept_by_nothing(db.commit(), &tag), "{tag}: of nothing");
            assert_eq!(load.held_by(&h, &tag), load.made.len(), "{tag}");
            // A seal closes the run first, and is refused as the run's close is.
            let e = db.seal().expect_err("no room to close the run");
            assert!(e.to_string().contains("space"), "{tag}: {e}");
            assert_eq!(load.held_by(&h, &tag), load.made.len(), "{tag}: sealed");
            full.store(false, SeqCst);
            // The first call past the full disk: a conditional write, which
            // closes the run and goes into the table made for the handles behind
            // it, or a commit, for the handle that asked.
            let by_writer = usize::from(before > 0);
            if by_writer > 0 {
                let made = db.put_if(&first, None, &val(next * 7));
                assert!(made.unwrap(), "{tag}: with room");
            }
            let mut answered = 0;
            for j in by_writer..load.keys {
                while !h.put(&Load::key(next, j), &val(next * 7 + j)).unwrap() {
                    answered += u32::from(!kept_by_nothing(db.commit(), &tag));
                    assert!(answered < 2, "{tag}: refused, with room");
                }
            }
            load.made.push(next);
            load.next += 1;
            kept_by_nothing(db.commit(), &tag);
            for _ in 0..3 {
                let took = single_writes(&mut load, &mut db, Some(&h), &tag);
                assert!(took, "{tag}: with room");
            }
            db.sync().unwrap();
            drop(h);
            drop(db);
            s.restore(Mode::Drop);
            let db = Db::open(&d, opts).unwrap();
            assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}: reopened");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A commit that answers for a write the store did not take goes on as any other
/// does where each write stands by itself (`Db::look_behind_answer`): with one
/// such write in every batch the live table is still held to the size a seal takes
/// it at, be it a run's whose end the full disk refuses or, where nothing but a
/// write too long is refused, a run's or a hashed one's; and a handle that waits
/// for a table is given it, over a run held for its size too.
#[test]
fn a_write_refused_in_every_batch_leaves_the_table_its_seals() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    const SEAL: usize = 256 << 10;
    // Of a batch of a thousand keys, as the store counts them.
    const BATCH: usize = 35_000;
    let arms = [
        ("a run on a full disk", true, true),
        ("a run", true, false),
        ("keys in no order", false, false),
    ];
    for (tag, ordered, fills) in arms {
        let d = scratch("full-every-batch");
        let s = cutfs::watch(&[&d]);
        let mut opts = Options {
            sync: SyncPolicy::Unlogged,
            atomicity: supdb::Atomicity::Write,
            direct_puts: true,
            seal_bytes: SEAL,
            ..common::options()
        };
        opts.segment.write_piece = 4 << 10;
        let mut db = Db::create(&d, opts).unwrap();
        let mut load = Load::of(1_000);
        let full = std::sync::Arc::new(AtomicBool::new(false));
        full_while(&s, &full, false);
        for _ in 0..3 {
            assert!(single_writes(&mut load, &mut db, None, tag), "{tag}");
        }
        full.store(fills, SeqCst);
        // Until a commit of the run is refused: what its thread was refused is
        // told by the commit behind it.
        while fills && single_writes(&mut load, &mut db, None, tag) {
            assert!(load.next < 100, "{tag}: premise: a commit refused");
        }
        let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
        let refuse = |db: &mut Db| match fills {
            true => db.delete(&Load::key(0, 0)),
            false => db.append(&long, b"v"),
        };
        let kind = match fills {
            true => supdb::ErrorKind::Io,
            false => supdb::ErrorKind::Refused,
        };
        let refused = |db: &mut Db| {
            let e = db.commit().expect_err("a write refused in every batch");
            assert_eq!(e.kind(), kind, "{tag}: {e}");
        };
        let key = |n: u32| match ordered {
            true => format!("z{n:08}"),
            false => format!("{:08x}", n.wrapping_mul(0x9e37_79b1)),
        };
        let mut most = 0;
        for batch in 0..40 {
            refuse(&mut db);
            for j in 0..1_000 {
                db.put(key(batch * 1_000 + j).as_bytes(), &val(j as usize));
            }
            refused(&mut db);
            most = most.max(db.live_table_bytes());
        }
        assert!(most <= SEAL + BATCH, "{tag}: {most} bytes in the table");
        // And nothing is left to tell of once nothing is refused, but what the
        // last of them met of the full disk.
        full.store(false, SeqCst);
        if fills {
            kept_by_nothing(db.commit(), tag);
        }
        db.put(b"zz", b"1");
        db.commit()
            .unwrap_or_else(|e| panic!("{tag}: with room again: {e}"));
        if !fills {
            // Every write but the refused ones was taken.
            for n in (0..40_000).step_by(37) {
                let want = [val(n as usize % 1_000)];
                assert_eq!(read_vec(&db, key(n).as_bytes()), want, "{tag}: {n}");
            }
            let h = db.reader().unwrap();
            if ordered {
                // A run that is to be closed ahead of the next write, with no
                // write but the refused ones from here on.
                refuse(&mut db);
                for n in 0.. {
                    if db.live_table_bytes() >= SEAL {
                        break;
                    }
                    db.put(format!("zz{n:08}").as_bytes(), &val(n));
                }
                refused(&mut db);
                assert!(db.table_handed(), "{tag}, premise: a run held");
            }
            let mut asked = 0;
            while !h.put(b"a handle's", b"1").unwrap() {
                refuse(&mut db);
                refused(&mut db);
                asked += 1;
                assert!(asked < 4, "{tag}: a handle that waits for its table");
            }
        }
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Until there is room again, a write that would end the ordered load of a
/// refused commit's is not taken, and the next commit says so, while one that
/// goes on with that load is, and is read at once.
#[test]
fn an_ordered_write_behind_a_refused_one_that_ends_the_load_is_taken() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let tag = "a write that ends a refused load";
    let d = scratch("full-ends");
    let s = cutfs::watch(&[&d]);
    let mut opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: supdb::Atomicity::Write,
        direct_puts: true,
        ..common::options()
    };
    opts.segment.write_piece = 4 << 10;
    let mut db = Db::create(&d, opts).unwrap();
    let h = db.reader().unwrap();
    let mut load = Load::of(1_000);
    let full = std::sync::Arc::new(AtomicBool::new(false));
    full_while(&s, &full, false);
    for _ in 0..3 {
        assert!(single_writes(&mut load, &mut db, Some(&h), tag), "{tag}");
    }
    full.store(true, SeqCst);
    while single_writes(&mut load, &mut db, Some(&h), tag) {
        assert!(load.next < 40, "{tag}: premise: a commit refused");
    }
    assert!(!db.table_handed(), "{tag}: premise: below the seal's size");
    let (first, after) = (Load::key(0, 0), b"z".to_vec());
    db.delete(&first);
    db.put(&after, b"above");
    for turn in ["before the answer", "after it"] {
        for (r, who) in [(&*db, "the writer"), (&h, "a handle")] {
            let what = format!("{tag}: {who}, {turn}");
            assert_eq!(read_vec(r, &after), [b"above".to_vec()], "{what}");
            assert_eq!(read_vec(r, &first), [val(0)], "{what}: the delete");
        }
        if turn == "before the answer" {
            let e = db.commit().expect_err("the delete's refusal");
            assert!(e.to_string().contains(NOT_TAKEN), "{tag}: {e}");
        }
    }
    drop((h, db));
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that takes each write by itself over a disk that fills behind its
/// run's first commit: the run's table has come to what a seal takes, so that
/// the run is to be closed ahead of the next write (`Db::hold_run_writes`), and
/// every refusal has been told. The flag says whether the disk is full.
fn run_to_close(
    d: &Path,
    s: &cutfs::Session,
    tag: &str,
) -> (Db, Load, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let mut opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: supdb::Atomicity::Write,
        direct_puts: true,
        seal_bytes: 256 << 10,
        ..common::options()
    };
    opts.segment.write_piece = 4 << 10;
    let mut db = Db::create(d, opts).unwrap();
    let mut load = Load::of(1_000);
    let full = std::sync::Arc::new(AtomicBool::new(false));
    full_while(s, &full, false);
    assert!(single_writes(&mut load, &mut db, None, tag), "{tag}");
    full.store(true, SeqCst);
    while !db.table_handed() {
        single_writes(&mut load, &mut db, None, tag);
        assert!(load.next < 40, "{tag}: premise: a table due for a seal");
    }
    (db, load, full)
}

/// A write too long for the store, put ahead of others over a run that is to be
/// closed, is refused alone: those behind it are made where the disk has the room
/// of the close, asked for once, and where it has not the first of them asks it
/// and the others ask nothing. The commit tells of the write too long, the first.
#[test]
fn a_write_too_long_stops_no_write_behind_it_over_a_run_to_close() {
    use std::sync::atomic::Ordering::SeqCst;
    for room in [true, false] {
        let tag = format!("with room: {room}");
        let d = scratch("full-too-long");
        let s = cutfs::watch(&[&d]);
        let (mut db, mut load, full) = run_to_close(&d, &s, &tag);
        full.store(!room, SeqCst);
        let (before, failed) = (room_asked(&s), s.faults());
        db.append(&vec![b'k'; supdb::MAX_KEY_LEN + 1], b"v");
        let put = |db: &mut Db, j| db.put(&Load::key(load.next, j), &val(load.next * 7 + j));
        put(&mut db, 0);
        assert_eq!(s.faults() > failed, !room, "{tag}: asked");
        let asked = s.steps();
        for j in 1..load.keys {
            put(&mut db, j);
        }
        if room {
            assert_eq!(room_asked(&s), before + 1, "{tag}: asked for once");
            load.made.push(load.next);
        } else {
            assert_eq!(s.steps(), asked, "{tag}: asked again");
        }
        assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}");
        let e = db.commit().expect_err("the write too long");
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{tag}: {e}");
        assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}: told");
        full.store(false, SeqCst);
        db.commit()
            .unwrap_or_else(|e| panic!("{tag}: nothing waits: {e}"));
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A close that the full disk ends tells, beside the failure that ended it, of
/// the write before it that the store did not take, and of what the segment
/// work left to be told, which no step of the close came to: it is the last
/// call that can. So where the run is held for its size, and where it is open to
/// more, whose commit meets in the close what the write met before it.
#[test]
fn a_close_that_fails_tells_of_a_write_that_was_not_taken() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let lefts = [None, Some("a merge that failed before it")];
    for (left, held) in lefts.into_iter().flat_map(|l| [(l, true), (l, false)]) {
        let tag = format!("a close on a full disk, {left:?}, held {held}");
        let d = scratch("full-close-tells");
        let s = cutfs::watch(&[&d]);
        let db = if held {
            let (mut db, load, _full) = run_to_close(&d, &s, &tag);
            db.put(&Load::key(load.next, 0), b"v");
            db
        } else {
            let mut opts = Options {
                sync: SyncPolicy::Unlogged,
                atomicity: supdb::Atomicity::Write,
                direct_puts: true,
                ..common::options()
            };
            opts.segment.write_piece = 4 << 10;
            let mut db = Db::create(&d, opts).unwrap();
            let mut load = Load::of(1_000);
            let full = std::sync::Arc::new(AtomicBool::new(false));
            full_while(&s, &full, false);
            assert!(single_writes(&mut load, &mut db, None, &tag), "{tag}");
            full.store(true, SeqCst);
            while single_writes(&mut load, &mut db, None, &tag) {
                assert!(load.next < 40, "{tag}: premise: a commit refused");
            }
            assert!(!db.table_handed(), "{tag}: premise: open to more");
            db.delete(&Load::key(0, 0));
            db.put(b"z", b"above");
            db
        };
        if let Some(why) = left {
            db.put_segment_work_err(why);
        }
        let e = db.close().expect_err("no room");
        assert_eq!(e.raw_os_error(), Some(libc::ENOSPC), "{tag}: {e}");
        let e = e.to_string();
        for told in left.into_iter().chain([NOT_TAKEN]) {
            let at = e.find(told);
            assert!(at.is_some_and(|at| at > 0), "{tag}: {e}");
            assert_eq!(e.matches(told).count(), 1, "{tag}: {e}");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A conditional write over a run that waits to be closed
/// (`Db::hold_run_writes`) closes it first, and the table that leaves is the
/// handles' where one has asked: the key is checked there, in the write's own hold
/// of it, since a handle may have written it while the run's seal was waited for.
#[test]
fn a_conditional_write_that_closes_a_refused_run_sees_what_a_handle_wrote_meanwhile() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    for delete in [true, false] {
        let tag = format!("a delete: {delete}");
        let d = scratch("full-beside");
        let s = cutfs::watch(&[&d]);
        let mut opts = Options {
            sync: SyncPolicy::Unlogged,
            atomicity: supdb::Atomicity::Write,
            direct_puts: true,
            seal_bytes: 256 << 10,
            ..common::options()
        };
        opts.segment.write_piece = 4 << 10;
        let mut db = Db::create(&d, opts).unwrap();
        let h = db.reader().unwrap();
        let mut load = Load::of(1_000);
        let full = std::sync::Arc::new(AtomicBool::new(false));
        full_while(&s, &full, false);
        assert!(single_writes(&mut load, &mut db, Some(&h), &tag), "{tag}");
        full.store(true, SeqCst);
        let key = Load::key(0, 0);
        assert!(!h.put(&key, b"theirs").unwrap(), "{tag}: premise: it asks");
        while !db.table_handed() {
            single_writes(&mut load, &mut db, Some(&h), &tag);
            assert!(load.next < 40, "{tag}: premise: a table due for a seal");
        }
        kept_by_nothing(db.commit(), &tag);
        assert_eq!(read_vec(&db, &key), [val(0)], "{tag}");
        // With room, and the handle's put made at the first step of the close
        // that finds its table there.
        let (wrote, theirs) = (std::sync::Arc::new(AtomicBool::new(false)), key.clone());
        let put = wrote.clone();
        s.fault(Box::new(move |_, _| {
            if !put.load(SeqCst) && h.put(&theirs, b"theirs").unwrap() {
                put.store(true, SeqCst);
            }
            None
        }));
        let made = if delete {
            db.delete_if(&key, Some(&val(0)))
        } else {
            db.put_if(&key, Some(&val(0)), b"ours")
        };
        assert!(wrote.load(SeqCst), "{tag}: premise: the handle's was taken");
        assert!(!made.unwrap(), "{tag}: over the handle's write");
        assert_eq!(read_vec(&db, &key), [b"theirs".to_vec()], "{tag}");
        s.fault(Box::new(|_, _| None));
        db.commit().unwrap();
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The bytes of the files under `d`, a file of two names once.
fn bytes_under(d: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let files = std::fs::read_dir(d).unwrap().flatten();
    let long = files.filter_map(|e| e.metadata().ok().map(|m| (m.ino(), m.len())));
    let long: std::collections::HashMap<u64, u64> = long.collect();
    long.values().sum()
}

/// An ordered load on a disk that is given a little room at a time: whatever it
/// is given, a commit answers `Ok` or the device's error, never one the store
/// keeps, so that the seal of a run that was closed had the room it took
/// (`Db::run_close_writes`), of a small run and of one whose index is longer
/// than what the steps give. Each time the load goes on it fills the disk again,
/// and what it committed is what the store holds. So in a store that takes each
/// write by itself, whose refused run goes on as it stands, and is closed once its
/// table is due for a seal: by a commit that is refused, and by one that is not.
#[test]
fn an_ordered_load_given_room_a_little_at_a_time_never_keeps_a_refusal() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let sizes = [(20, 4 << 10), (1_000, 32 << 10)];
    let mut arms = loaded(4 << 10);
    let (_, held) = arms.last().expect("a store in the clear").clone();
    assert!(held.sync == SyncPolicy::Unlogged && !common::is_cipher(&held));
    arms.push((
        "single writes".into(),
        Options {
            atomicity: supdb::Atomicity::Write,
            seal_bytes: 256 << 10,
            ..held
        },
    ));
    let arms = arms.into_iter();
    for ((arm, mut opts), (keys, step)) in arms.flat_map(|a| sizes.map(|z| (a.clone(), z))) {
        let arm = format!("{arm}, {keys} keys");
        let single = opts.atomicity == supdb::Atomicity::Write;
        // No merge lands, whose slot the disk may refuse, which the store keeps.
        opts.compact = false;
        let d = scratch("full-by-a-little");
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut load = Load::of(keys);
        for _ in 0..40 {
            load.commit(&mut db, &s, opts.sync).unwrap();
        }
        db.settle().unwrap();
        let room = std::sync::Arc::new(AtomicU64::new(bytes_under(&d)));
        let (of, has) = (d.clone(), room.clone());
        s.fault(Box::new(move |w, _| {
            let takes = || bytes_under(&of) + cutfs::grows() <= has.load(SeqCst);
            (asks_room(w) && !takes()).then_some(libc::ENOSPC)
        }));
        let (mut refused, mut went_on) = (0, 0);
        for given in (0..).map(|i| 1 + i * 1_237 % step) {
            let held = db.table_handed();
            let (took, goes) = if single {
                let took = single_writes(&mut load, &mut db, None, &arm);
                (took, held && !db.table_handed())
            } else {
                let took = kept_by_nothing(load.commit(&mut db, &s, opts.sync), &arm);
                (took, took && refused > 0)
            };
            if goes {
                went_on += 1;
                refused = 0;
                if single {
                    // Full again: a store of one file has the run in its data file
                    // now and the run's own file gone, in whose room the next one
                    // would come to its seal with no room asked for.
                    kept_by_nothing(db.settle(), &arm);
                    room.store(bytes_under(&d), SeqCst);
                }
            }
            if !took {
                refused += 1;
                room.fetch_add(given, SeqCst);
            }
            if went_on == 3 {
                break;
            }
            assert!(load.next < 5_000, "{arm}: premise: goes on with room");
        }
        kept_by_nothing(db.settle(), &arm);
        room.store(u64::MAX, SeqCst);
        if single {
            // What the last commit left to be told.
            kept_by_nothing(db.commit(), &arm);
        }
        load.commit(&mut db, &s, opts.sync)
            .unwrap_or_else(|e| panic!("{arm}: with room: {e}"));
        assert_eq!(load.held_by(&db, &arm), load.made.len(), "{arm}");
        db.close()
            .unwrap_or_else(|e| panic!("{arm}: the close: {e}"));
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(load.held_by(&db, &arm), load.made.len(), "{arm}: reopened");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What a store did before the run that closes for want of room.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Before {
    /// A run sealed, and everything written of it.
    Settled,
    /// A run sealed and landed, its ordered index still to be written.
    Owed,
    /// Nothing, on a filesystem that gives no file a second name, as nothing has
    /// found out.
    NoLinks,
}

/// A run that closes behind a refused commit takes no more room than it asked the
/// disk for first (`Db::run_close_writes`): on a disk with just that much its
/// seal is made and nothing is kept, of a run of a few keys, whose files are
/// mostly what each has of its own, and of one whose ordered index is the most of
/// it. That index a store of one file lays on a boundary, past the end the piece
/// before it left: one a little over a power of two, which wastes the most.
///
/// What the store owes of an earlier run it writes before it asks, and not into
/// the room asked for. And it asks for the whole segment where the filesystem has
/// no hard links, in the store's first run too, whose file it copies, its index
/// written behind the records first: a store of
/// one file into its data file, on a boundary too, which is made longer by that
/// and no step ahead, and by the step again once the run has landed.
#[test]
fn a_run_closed_for_want_of_room_takes_no_more_than_it_asked_for() {
    for (arm, opts) in loaded(4 << 10) {
        for (keys, commits, before) in [
            (20, 1, Before::Settled),
            (1_000, if opts.one_file { 66 } else { 33 }, Before::Settled),
            (20, 1, Before::Owed),
            (1_000, 8, Before::NoLinks),
            (1_000, 25, Before::NoLinks),
        ] {
            let tag = format!("{arm}, {commits} commits of {keys} keys, {before:?}");
            let d = scratch("full-asked");
            let s = cutfs::watch(&[&d]);
            let links = before != Before::NoLinks;
            let no_link = move |w: &str| (!links && w == "link").then_some(libc::EPERM);
            s.fault(Box::new(move |w, _| no_link(w)));
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let mut load = Load::of(keys);
            if links {
                load.commit(&mut db, &s, opts.sync).unwrap();
                db.hold_ords_behind(before == Before::Owed);
                db.seal().unwrap();
                wait_for_with(
                    || db.in_flight() == (false, false),
                    || format!("{tag}: the seal landed"),
                );
            }
            if before == Before::Settled {
                db.settle().unwrap();
            }
            for _ in 0..commits {
                load.commit(&mut db, &s, opts.sync).unwrap();
            }
            let owes = before == Before::Owed && in_the_clear(&opts) && cfg!(target_os = "linux");
            let owed = db.seal_waits().ords_owed;
            assert_eq!(owed, u64::from(owes), "{tag}: premise: the index owed");
            db.hold_ords_behind(false);
            // Of a run that holds its commits, its thread's write and then the
            // writer's.
            let held = matches!(opts.sync, SyncPolicy::Explicit | SyncPolicy::Unlogged);
            let mut left = if held { 2 } else { 1 };
            let (of, mut asked, mut has) = (d.clone(), 0, None);
            s.fault(Box::new(move |w, p| {
                if let Some(e) = no_link(w) {
                    return Some(e);
                }
                if !asks_room(w) {
                    return None;
                }
                let refuses = left > 0 && !named(p, "ord-");
                left -= i32::from(refuses);
                let grows = cutfs::grows();
                if !refuses && p.to_string_lossy().ends_with("held.tmp") {
                    asked += grows;
                } else if !refuses && asked > 0 {
                    let now = bytes_under(&of);
                    let has = *has.get_or_insert(now + asked);
                    return (now + grows > has).then_some(libc::ENOSPC);
                }
                refuses.then_some(libc::ENOSPC)
            }));
            while kept_by_nothing(load.commit(&mut db, &s, opts.sync), &tag) {
                assert!(load.next < 1_000, "{tag}: premise: a commit refused");
            }
            assert!(db.run_written_and_held().is_none(), "{tag}: closed");
            let trail = s.trail();
            let first = |name: &str| {
                let of = |l: &String| l.contains(" create") && l.contains(name);
                trail.iter().position(of)
            };
            let asked = first("held.tmp").expect("premise: room asked");
            if owes {
                let index = first("ord-");
                let before = index.is_some_and(|at| at < asked);
                assert!(before, "{tag}: the index at {index:?}, the ask at {asked}");
                assert_eq!(db.seal_waits().ords_owed, 0, "{tag}: and the run's own");
            }
            // How far the data file goes past the last of its files.
            let ahead = |db: &Db| {
                let past = |n: &String| Db::one_place(&d, n).map(|(at, len)| at + len);
                let last = Db::one_names(&d).iter().filter_map(past).max();
                let end = db.stats().one.expect("a store of one file").end;
                end - last.expect("premise: files in it").next_multiple_of(4096)
            };
            let copies = opts.one_file && !links;
            if copies {
                assert_eq!(ahead(&db), 0, "{tag}: a step ahead, into the room asked");
            }
            kept_by_nothing(db.settle(), &tag);
            s.fault(Box::new(|_, _| None));
            load.commit(&mut db, &s, opts.sync)
                .unwrap_or_else(|e| panic!("{tag}: with room: {e}"));
            if copies {
                for _ in 0..16 {
                    load.commit(&mut db, &s, opts.sync).unwrap();
                }
                db.seal().unwrap();
                db.settle().unwrap();
                assert!(ahead(&db) >= 64 << 10, "{tag}: no step ahead after");
            }
            assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A disk whose own count says that it lacks the room a run's close takes is
/// asked for none (`vault::room_for`): that is the answer, and no byte is written
/// for it, where the write would take what others have. One that has it by its
/// count, or counts nothing, is asked by a write.
#[test]
fn a_disk_that_counts_too_little_free_is_asked_for_no_room() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let opts = Options {
        direct_puts: true,
        ..common::options()
    };
    for counts in [(1 << 30, 1 << 29), (0, 0)] {
        let tag = format!("counting {counts:?}");
        let d = scratch("full-counted");
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut load = Load::of(20);
        load.commit(&mut db, &s, opts.sync).unwrap();
        s.counts(Some((1 << 30, 60 << 10)));
        let full = std::sync::Arc::new(AtomicBool::new(true));
        full_while(&s, &full, false);
        let asked = |call: &str| {
            let trail = s.trail();
            let of = |l: &&String| l.contains(call) && l.contains("held.tmp");
            trail.iter().filter(of).count()
        };
        let writes = || asked("write");
        for turn in 1..4 {
            // Refused its own write, and then its run's close alone.
            assert!(!kept_by_nothing(load.commit(&mut db, &s, opts.sync), &tag));
            full.store(false, SeqCst);
            assert_eq!(asked(" create"), turn, "{tag}: asked, in turn {turn}");
            assert_eq!(writes(), 0, "{tag}: written, in turn {turn}");
        }
        s.counts(Some(counts));
        load.commit(&mut db, &s, opts.sync)
            .unwrap_or_else(|e| panic!("{tag}: with room: {e}"));
        assert!(writes() > 0, "{tag}: asked by a write");
        assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What a run of ordered ingest that holds its commits for a whole piece takes,
/// in the words of a premise: a store that runs on one processor makes none, since
/// the thread that writes the piece would stand in the way of a commit.
const ON_TWO: &str = "on two processors or more";

/// A store under `opts`, whose run holds its commits, and a load of it: the disk
/// has refused the run a write, its thread's alone (`by_thread`), which no call
/// told of since the writer then made it, or the writer's; and has room for what
/// the run holds still and little more, which the count returned says.
fn refused_run(
    d: &Path,
    s: &cutfs::Session,
    opts: &Options,
    by_thread: bool,
    tag: &str,
) -> (Db, Load, std::sync::Arc<std::sync::atomic::AtomicU64>) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    let room = std::sync::Arc::new(AtomicU64::new(u64::MAX));
    let refused = std::sync::Arc::new(AtomicBool::new(!by_thread));
    let (of, has, once) = (d.to_path_buf(), room.clone(), refused.clone());
    s.fault(Box::new(move |w, _| {
        if !asks_room(w) {
            return None;
        }
        let helps = common::panics::on().as_deref() == Some("supdb-helper");
        let full = || bytes_under(&of) + cutfs::grows() > has.load(SeqCst);
        ((helps && !once.swap(true, SeqCst)) || full()).then_some(libc::ENOSPC)
    }));
    let mut db = Db::create(d, opts.clone()).unwrap();
    let mut load = Load::of(20);
    while load.next < 20 || !refused.load(SeqCst) {
        load.commit(&mut db, s, opts.sync).unwrap();
        assert!(
            load.next < 1_000,
            "{tag}: premise: a thread refused, {ON_TWO}"
        );
    }
    // Its piece written by the writer, and a tail short of one behind it.
    load.commit(&mut db, s, opts.sync).unwrap();
    let held = |db: &Db| {
        let run = db.run_written_and_held().expect("premise: a run");
        assert!(run.1 > 0, "{tag}: premise: a tail held, {ON_TWO}");
        run.1
    };
    if !by_thread {
        held(&db);
        room.store(bytes_under(d), SeqCst);
        assert!(!kept_by_nothing(db.flush(), tag), "{tag}: premise: refused");
    }
    room.store(bytes_under(d) + held(&db) + (8 << 10), SeqCst);
    (db, load, room)
}

/// Whatever closes a run the disk has refused a write asks for the room of the
/// whole close first (`Db::run_close_asks`), the refusal an earlier call's answer
/// or its thread's, told to nobody. On a disk with room for the run's tail and not
/// for the index behind it, given a little more at a time, each call answers the
/// device's error, or drops what is staged, until there is room for all of it, and
/// the store keeps none. A `sync`, which needs no run closed, leaves this one open
/// and answers `Ok`, where it hands the table of any other to a seal.
#[test]
fn every_call_that_closes_a_refused_run_asks_for_the_room_first() {
    use std::sync::atomic::Ordering::SeqCst;
    type Call = fn(&mut Db) -> supdb::Result<()>;
    let calls: [(&str, Call); 5] = [
        ("a flush", |db| db.flush()),
        ("a seal", |db| db.seal()),
        ("a write below the run", |db| {
            db.delete(b"a");
            db.commit()
        }),
        ("a rollback", |db| {
            db.put(b"z", b"dropped");
            db.rollback()
        }),
        ("a sync", |db| db.sync()),
    ];
    let held = |o: &Options| matches!(o.sync, SyncPolicy::Explicit | SyncPolicy::Unlogged);
    for (arm, opts) in loaded(4 << 10).into_iter().filter(|(_, o)| held(o)) {
        for ((what, call), by_thread) in calls.iter().flat_map(|c| [(c, true), (c, false)]) {
            let syncs = *what == "a sync";
            if syncs && opts.sync != SyncPolicy::Explicit {
                continue;
            }
            let tag = format!("{arm}, {what}, refused by its thread: {by_thread}");
            let d = scratch("full-closes");
            let s = cutfs::watch(&[&d]);
            let opts = Options {
                compact: false,
                adaptive_shape: syncs,
                ..opts.clone()
            };
            let (mut db, mut load, room) = refused_run(&d, &s, &opts, by_thread, &tag);
            let mut turns = 0;
            while db.run_written_and_held().is_some() {
                let took = kept_by_nothing(call(&mut db), &tag);
                turns += 1;
                if syncs {
                    assert!(took, "{tag}: there is room for its tail");
                    assert!(db.run_written_and_held().is_some(), "{tag}: open");
                    break;
                }
                assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}");
                room.fetch_add(2_000, SeqCst);
                assert!(turns < 500, "{tag}: premise: closed with room");
            }
            assert!(syncs || turns > 10, "{tag}: closed in {turns} turns");
            kept_by_nothing(db.settle(), &tag);
            room.store(u64::MAX, SeqCst);
            load.commit(&mut db, &s, opts.sync)
                .unwrap_or_else(|e| panic!("{tag}: with room: {e}"));
            assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}");
            db.close()
                .unwrap_or_else(|e| panic!("{tag}: the close: {e}"));
            let db = Db::open(&d, opts).unwrap();
            assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}: reopened");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// How often a run that closes has asked the disk for its room: the files made
/// to ask with (`vault::room_for`).
fn room_asked(s: &cutfs::Session) -> usize {
    let of = |l: &&String| l.contains(" create") && l.contains("held.tmp");
    s.trail().iter().filter(of).count()
}

/// The close of a refused run with a batch staged behind its commits, a batch a
/// rollback drops or one a write below the run ends, asks for the index of those
/// commits all the same: on a disk with room for everything else of the close it
/// is refused before anything is written, and the store keeps nothing.
#[test]
fn a_refused_runs_close_over_a_staged_batch_asks_for_its_index_too() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    type Call = fn(&mut Db) -> supdb::Result<()>;
    let calls: [(&str, Call); 2] = [
        ("a rollback", |db| {
            db.put(b"z", b"dropped");
            db.rollback()
        }),
        ("a delete behind an ordered put", |db| {
            db.put(b"z", b"1");
            db.delete(b"a");
            db.commit()
        }),
    ];
    for (what, call) in calls {
        let d = scratch("full-staged");
        let s = cutfs::watch(&[&d]);
        let mut opts = Options {
            sync: SyncPolicy::Explicit,
            direct_puts: true,
            compact: false,
            adaptive_shape: false,
            ..common::files(common::options())
        };
        opts.segment.write_piece = 4 << 10;
        let room = std::sync::Arc::new(AtomicU64::new(u64::MAX));
        let (of, has) = (d.clone(), room.clone());
        s.fault(Box::new(move |w, _| {
            let full = || bytes_under(&of) + cutfs::grows() > has.load(SeqCst);
            (asks_room(w) && full()).then_some(libc::ENOSPC)
        }));
        let mut db = Db::create(&d, opts).unwrap();
        let mut load = Load::of(1_000);
        for _ in 0..25 {
            load.commit(&mut db, &s, SyncPolicy::Explicit).unwrap();
        }
        let tail = db.run_written_and_held().expect("premise: a run").1;
        assert!(tail > 0, "{what}: premise: a tail held, {ON_TWO}");
        room.store(bytes_under(&d), SeqCst);
        assert!(
            !kept_by_nothing(db.sync(), what),
            "{what}: premise: refused"
        );
        // The tail, all of the close but the index of 25,000 keys, which is
        // some 650 KB, and 100 KiB more.
        let short = 16 * 25_000 + (64 << 10);
        room.store(bytes_under(&d) + tail + short + (100 << 10), SeqCst);
        kept_by_nothing(call(&mut db), what);
        kept_by_nothing(db.commit(), what);
        assert_eq!(load.held_by(&db, what), 25, "{what}");
        room.store(u64::MAX, SeqCst);
        load.commit(&mut db, &s, SyncPolicy::Explicit).unwrap();
        assert_eq!(load.held_by(&db, what), 26, "{what}: with room");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The close of a refused run asks for nothing that the batch staged behind its
/// commits would take, since it writes none of it: a write that ends the run is
/// taken, and its batch with it, where the disk has the room of the commits'
/// close, however many writes were staged before it.
#[test]
fn a_refused_runs_close_asks_nothing_for_the_batch_behind_it() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    const STAGED: usize = 100_000;
    let tag = "a batch longer than its run";
    let d = scratch("full-staged-long");
    let s = cutfs::watch(&[&d]);
    let mut opts = Options {
        sync: SyncPolicy::Explicit,
        direct_puts: true,
        compact: false,
        adaptive_shape: false,
        ..common::files(common::options())
    };
    opts.segment.write_piece = 4 << 10;
    let room = std::sync::Arc::new(AtomicU64::new(u64::MAX));
    let (of, has) = (d.clone(), room.clone());
    s.fault(Box::new(move |w, _| {
        let full = || bytes_under(&of) + cutfs::grows() > has.load(SeqCst);
        (asks_room(w) && full()).then_some(libc::ENOSPC)
    }));
    let mut db = Db::create(&d, opts).unwrap();
    let mut load = Load::of(1_000);
    for _ in 0..25 {
        load.commit(&mut db, &s, SyncPolicy::Explicit).unwrap();
    }
    let tail = db.run_written_and_held().expect("premise: a run").1;
    assert!(tail > 0, "premise: a tail held, {ON_TWO}");
    room.store(bytes_under(&d), SeqCst);
    assert!(!kept_by_nothing(db.sync(), tag), "premise: refused");
    // The tail, the index of 25,000 keys, which is some 650 KB, the ordered
    // index's sixteen bytes of each, the slot's 64 KiB, and a little more.
    let close = tail + (700 << 10) + 16 * 25_000 + (64 << 10) + (100 << 10);
    assert!(
        16 * STAGED as u64 > 200 << 10,
        "premise: past the little more"
    );
    room.store(bytes_under(&d) + close, SeqCst);
    for i in 0..STAGED {
        db.put(format!("z{i:08}").as_bytes(), b"1");
    }
    db.delete(b"a");
    room.store(u64::MAX, SeqCst);
    db.commit().unwrap();
    for b in 0..25 {
        for j in [0, 999] {
            assert_eq!(read_vec(&db, &Load::key(b, j)).len(), 1, "{b} {j}");
        }
    }
    for i in (0..STAGED).step_by(97) {
        assert_eq!(read_vec(&db, format!("z{i:08}").as_bytes()), [b"1"], "{i}");
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The close of a refused run asks for what the manifest's slot takes too, which
/// in a store of many ranges is more than a few pages: the slot its landing
/// writes may have been written last before the store had them, and lacks the
/// name of every one; and the name of the run's own segment, which over a range
/// of long fences is more than a few pages by itself. Given a little more room at
/// a time, each call answers the device's error until there is room for all of
/// it, and the store keeps none.
#[test]
fn a_refused_runs_close_asks_for_the_slot_of_a_store_of_many_ranges() {
    for (ranges, shared, more) in [(150, 200, 2_000), (2, 40_000, 4_000)] {
        a_refused_runs_close_asks_for_the_slot(ranges, shared, more);
    }
}

fn a_refused_runs_close_asks_for_the_slot(ranges: usize, shared: usize, more: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let d = scratch("full-slot");
    let at = |parts: bool| Options {
        sync: SyncPolicy::Explicit,
        direct_puts: true,
        compact: parts,
        adaptive_shape: false,
        partition_bytes: Some(3 << 10),
        zpages: supdb::ZPages::Off,
        one_file: true,
        ..common::options()
    };
    // Keys that share what they begin with, so that a range is told from the
    // next by a fence as long: the slot has both of each in the file's name.
    let key = |i: usize| format!("{}{i:08}", "a".repeat(shared));
    let keys: Vec<String> = (0..10 * ranges).map(key).collect();
    let mut db = Db::create(&d, at(true)).unwrap();
    for k in &keys {
        db.put(k.as_bytes(), &[7; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    // The run's keys, above all of those.
    let run = |i: usize, j: usize| format!("b{i:03}{j:03}");
    let s = cutfs::watch(&[&d]);
    let room = std::sync::Arc::new(AtomicU64::new(u64::MAX));
    // The bytes of the last ask for a close's room that was given all of it.
    let given = std::sync::Arc::new(AtomicU64::new(0));
    let (of, has, ask) = (d.clone(), room.clone(), given.clone());
    s.fault(Box::new(move |w, p| {
        if !asks_room(w) {
            return None;
        }
        let full = bytes_under(&of) + cutfs::grows() > has.load(SeqCst);
        if !full && named(p, "seal-held") {
            ask.store(cutfs::grows(), SeqCst);
        }
        full.then_some(libc::ENOSPC)
    }));
    let mut opts = at(false);
    opts.segment.write_piece = 4 << 10;
    let mut db = Db::open(&d, opts).unwrap();
    let parts = db.levels().0;
    assert!(parts >= ranges, "premise: {parts} ranges");
    // A piece over each range, in one slot and not in the other.
    for k in keys.iter().step_by(5) {
        db.put(k.as_bytes(), b"over");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let slot = |n: &str| std::fs::metadata(d.join(n)).unwrap().len();
    let lacks = slot("manifest").abs_diff(slot("manifest.alt"));
    assert!(lacks > 96 << 10, "premise: a slot {lacks} bytes short");
    // A run that holds its commits, refused.
    for i in 0..10 {
        for j in 0..20 {
            db.put(run(i, j).as_bytes(), &val(j));
        }
        db.commit().unwrap();
    }
    let tail = db.run_written_and_held().expect("premise: a run").1;
    assert!(tail > 0, "premise: a tail held, {ON_TWO}");
    room.store(bytes_under(&d), SeqCst);
    assert!(!kept_by_nothing(db.sync(), "premise"), "premise: refused");
    let mut asked = 0;
    while !kept_by_nothing(db.flush(), "given a little more") {
        room.fetch_add(more, SeqCst);
        asked += more;
        assert!(asked < 2_000_000, "refused with {asked} more");
    }
    assert!(asked > lacks, "premise: {asked} given, {lacks} short");
    // What the slot its landing writes may take (`Db::run_close_writes`): what it
    // lacks of the other, a row for each file a segment may have been given
    // since, and the run's own name, the last range's fence in hex.
    let (parts, pieces) = db.levels();
    let rows = (128 * (parts + pieces) + 2 * shared) as u64;
    assert!(
        rows > 32 << 10,
        "premise: {rows} bytes beside the other slot's"
    );
    let (ask, least) = (given.load(SeqCst), lacks + rows + (64 << 10));
    assert!(
        ask >= least,
        "asked for {ask} bytes, the slot alone {least}"
    );
    room.store(u64::MAX, SeqCst);
    db.put(b"c", b"1");
    db.commit().unwrap();
    db.close().unwrap();
    let db = Db::open(&d, at(false)).unwrap();
    for k in keys.iter().step_by(5) {
        assert_eq!(read_vec(&db, k.as_bytes()), [b"over"]);
    }
    assert_eq!(read_vec(&db, run(9, 19).as_bytes()), [val(19)]);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A batch of writes that would each end a refused run asks the disk once for the
/// room of its close, and nothing more of it once refused, whether it was the
/// room that was refused, the tail of the run's own writes ahead of it, or the
/// memory that what is staged in it moves to. One behind a write too long for the
/// store, whose commit drops it, asks for none; in a store that takes each write
/// by itself, whose commit drops that one alone, it asks as any does.
#[test]
fn a_batch_asks_for_a_refused_runs_room_once() {
    for by_write in [false, true] {
        a_batch_asks_once(by_write);
    }
}

fn a_batch_asks_once(by_write: bool) {
    let tag = &format!("writes that end a refused run, each by itself: {by_write}");
    let d = scratch("full-asked-once");
    let s = cutfs::watch(&[&d]);
    let mut opts = Options {
        sync: SyncPolicy::Explicit,
        direct_puts: true,
        compact: false,
        adaptive_shape: false,
        ..common::files(common::options())
    };
    if by_write {
        (opts.sync, opts.atomicity) = (SyncPolicy::Unlogged, supdb::Atomicity::Write);
    }
    opts.segment.write_piece = 4 << 10;
    // Refused its tail by a flush: room for the tail and not for the index.
    let (mut db, mut load, room) = refused_run(&d, &s, &opts, false, tag);
    assert!(!db.table_handed(), "{tag}: premise: the run is not cut");
    let has = room.swap(0, std::sync::atomic::Ordering::SeqCst);
    for (batch, asks) in [
        ("no room for its tail", 0),
        ("none past it", 1),
        ("too long", usize::from(by_write)),
        ("no memory", 1),
    ] {
        if batch == "none past it" {
            room.store(has, std::sync::atomic::Ordering::SeqCst);
        }
        if batch == "too long" {
            db.append(&vec![b'k'; supdb::MAX_KEY_LEN + 1], b"v");
        }
        if batch == "no memory" {
            room.store(u64::MAX, std::sync::atomic::Ordering::SeqCst);
            // The run's next writes, staged in it.
            let b = load.next;
            load.next += 1;
            for j in 0..load.keys {
                db.put(&Load::key(b, j), &val(b * 7 + j));
            }
            if by_write {
                load.made.push(b);
            }
            db.refuse_blocks(supdb::db::BlockSite::ArenaTail, 0, u64::MAX);
        }
        let (before, failed) = (room_asked(&s), s.faults());
        db.delete(b"a000");
        assert_eq!(room_asked(&s), before + asks, "{tag}: {batch}");
        let (refused, by_disk) = (batch != "too long", batch != "no memory");
        assert_eq!(
            s.faults() > failed,
            (refused || by_write) && by_disk,
            "{tag}: {batch}: premise"
        );
        let blocks = db.blocks_refused();
        assert_eq!(blocks > 0, !by_disk, "{tag}: {batch}: premise: a block");
        let asked = s.steps();
        for i in 1..100 {
            db.delete(format!("a{i:03}").as_bytes());
        }
        assert_eq!(s.steps(), asked, "{tag}: {batch}: asked for no more");
        assert_eq!(db.blocks_refused(), blocks, "{tag}: {batch}: nor moved");
        db.refuse_blocks(supdb::db::BlockSite::ArenaTail, 0, 0);
        let e = db.commit().expect_err("the batch's refusal");
        let kind = match refused {
            true => supdb::ErrorKind::Io,
            false => supdb::ErrorKind::Refused,
        };
        assert_eq!(e.kind(), kind, "{tag}: {batch}: {e}");
        assert_eq!(load.held_by(&db, tag), load.made.len(), "{tag}: {batch}");
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit the disk has no room for answers once its run has closed for good,
/// where there is room for that: the seal in flight before it lands before the
/// room is asked for, and the run's own behind it, so that nothing of either is
/// left to be written where the next commit's batch may take the room. One the
/// device refuses for anything else waits for no landing.
#[test]
fn a_refused_commit_answers_behind_the_landing_of_its_run() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let arms = loaded(4 << 10).into_iter();
    for ((arm, opts), errno) in arms.flat_map(|a| [libc::ENOSPC, libc::EIO].map(|e| (a.clone(), e)))
    {
        if opts.one_file {
            // Which writes a slot of its own accord a while after a landing.
            continue;
        }
        let lands = errno == libc::ENOSPC;
        let arm = &format!("{arm}, {}", if lands { "no room" } else { "an error" });
        let d = scratch("full-landed");
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut load = Load::of(20);
        load.commit(&mut db, &s, opts.sync).unwrap();
        db.hold_seal_durable(true);
        db.seal().unwrap();
        wait_for_with(
            || db.levels() != (0, 0),
            || format!("{arm}: the seal before, written"),
        );
        // A run of a commit, which has a segment to close into.
        load.commit(&mut db, &s, opts.sync).unwrap();
        let of = |l: &&String| l.contains("write") && l.contains("manifest");
        let slots = || s.trail().iter().filter(of).count();
        let before = slots();
        // Of a run that holds its commits, its thread's and then the writer's.
        let held = matches!(opts.sync, SyncPolicy::Explicit | SyncPolicy::Unlogged);
        let refused = if held { 2 } else { 1 };
        let mut left = refused;
        s.fault(Box::new(move |w, _| {
            let refuses = left > 0 && writes_to(w);
            left -= u64::from(refuses);
            refuses.then_some(errno)
        }));
        let (h, joins) = (db.reader().unwrap(), db.seal_joins_begun());
        let answered = &AtomicBool::new(false);
        let waited = std::thread::scope(|sc| {
            sc.spawn(move || {
                let ends = || h.seal_joins_begun() > joins || answered.load(SeqCst);
                wait_for_with(ends, || format!("{arm}: a wait, or the answer"));
                h.hold_seal_durable_from_handle(false);
            });
            while kept_by_nothing(load.commit(&mut db, &s, opts.sync), arm) {
                assert!(load.next < 1_000, "{arm}: premise: a commit refused");
            }
            let waited = db.seal_joins_begun() > joins;
            answered.store(true, SeqCst);
            waited
        });
        assert_eq!(s.faults(), refused, "{arm}: premise: writes refused");
        assert!(db.run_written_and_held().is_none(), "{arm}: closed");
        assert_eq!(waited, lands, "{arm}: a landing waited for");
        if lands {
            let (trail, landed) = (s.trail(), slots());
            assert_eq!(landed, before + 2, "{arm}: a slot for each: {trail:?}");
            let held = trail.iter().position(|l| l.contains("held.tmp"));
            let asked = held.unwrap_or_else(|| panic!("{arm}: no room asked for: {trail:?}"));
            let slot = trail.iter().take(asked).filter(of).count();
            assert_eq!(slot, before + 1, "{arm}: asked too soon: {trail:?}");
        }
        db.settle().unwrap();
        assert_eq!(slots(), before + 2, "{arm}: a slot behind the commit");
        assert_eq!(load.held_by(&db, arm), load.made.len(), "{arm}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run whose batch the device refused goes on through another open of its
/// file, which is told of no writeback that failed before it was made once any
/// open has been told. So the file is synced first through the open its commits
/// were written by, and a failure of that sync is kept: the answer of the commit
/// that was refused, and of every call after it.
#[test]
fn a_run_is_synced_by_the_open_that_wrote_it_before_another_goes_on() {
    let d = scratch("run-old-open");
    let s = cutfs::watch(&[&d]);
    let sync = SyncPolicy::Explicit;
    let mut opts = Options {
        sync,
        direct_puts: true,
        ..common::options()
    };
    opts.segment.write_piece = 4 << 10;
    let mut db = Db::create(&d, opts).unwrap();
    let mut load = Load::of(20);
    while load.next < 20 {
        load.commit(&mut db, &s, sync).unwrap();
    }
    let (written, _) = db.run_written_and_held().expect("a run open");
    let (synced, _) = db.run_device_synced().expect("a run open");
    assert!(
        written > synced,
        "premise: commits on the file that no sync covers"
    );
    // The batch's write, by the run's thread and then by the writer, and the
    // first sync of the file behind them.
    let (mut writes, mut syncs) = (2, 1);
    s.fault(Box::new(move |w, p| {
        let run = named(p, "direct-");
        let refused = run && writes > 0 && writes_to(w);
        let failed = run && writes == 0 && syncs > 0 && w == "fdatasync";
        writes -= u32::from(refused);
        syncs -= u32::from(failed);
        (refused || failed).then_some(libc::EIO)
    }));
    let e = loop {
        if let Err(e) = load.commit(&mut db, &s, sync) {
            break e;
        }
        assert!(load.next < 1_000, "premise: a commit refused");
    };
    assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{e}");
    assert_eq!(s.faults(), 3, "premise: each was refused");
    for call in [Db::commit, Db::sync, Db::flush] {
        let e = call(&mut db).expect_err("kept until the store is reopened");
        assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{e}");
    }
    assert_eq!(load.held_by(&db, "kept"), load.made.len());
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A `sync` that has synced a run's file and is refused the word that says so,
/// written over the file's head, answers the device's error, and the next makes
/// it: the file says to an open that a sync of it returned.
#[test]
fn a_sync_refused_its_runs_word_says_it_the_next_time() {
    for sync in [SyncPolicy::EveryN(1000), SyncPolicy::Explicit] {
        let d = scratch("full-word");
        let s = cutfs::watch(&[&d]);
        let opts = Options {
            sync,
            direct_puts: true,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut load = Load::of(10);
        load.commit(&mut db, &s, sync).unwrap();
        let (mut synced, mut armed) = (false, true);
        s.fault(Box::new(move |w, p| {
            synced |= w == "fdatasync" && named(p, "direct-");
            let refused = armed && synced && writes_to(w);
            armed &= !refused;
            refused.then_some(libc::ENOSPC)
        }));
        let says = || {
            let run = names(&d).into_iter().find(|n| n.starts_with("direct-"));
            let head = std::fs::read(d.join(run.expect("premise: a run"))).unwrap();
            head[2560..2584].iter().any(|&b| b != 0)
        };
        assert!(!kept_by_nothing(db.sync(), "the word"), "{sync:?}: refused");
        assert_eq!(s.faults(), 1, "{sync:?}: premise: behind the run's sync");
        assert!(!says(), "{sync:?}: premise: the word is not there");
        db.sync().unwrap_or_else(|e| panic!("{sync:?}: again: {e}"));
        assert!(says(), "{sync:?}: a sync that returned, and no word of it");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The layer's own litmus: the error a failed sync leaves another description
/// owed goes with that one's close, and a file opened after it under the same
/// number is told nothing.
#[test]
fn an_error_owed_to_a_closed_descriptor_is_not_the_next_ones() {
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
    for closed in [true, false] {
        let d = scratch(&format!("owed-{closed}"));
        std::fs::create_dir_all(&d).unwrap();
        let s = cutfs::watch(&[&d]);
        let p = d.join("file");
        let f = std::fs::File::create(&p).unwrap();
        f.sync_all().unwrap();
        // A number no other thread's open is given.
        let high = |f: std::fs::File| {
            let fd = f.into_raw_fd();
            // SAFETY: a descriptor of this test's own, handed on once.
            unsafe {
                assert_eq!(libc::dup3(fd, 900, libc::O_CLOEXEC), 900);
                libc::close(fd);
                std::fs::File::from_raw_fd(900)
            }
        };
        let mut other = high(std::fs::File::open(&p).unwrap());
        let mut armed = true;
        s.fault(Box::new(move |w: &str, _: &Path| {
            (w == "fsync" && std::mem::take(&mut armed)).then_some(libc::EIO)
        }));
        f.sync_all().expect_err("the device's error");
        if closed {
            drop(other);
            other = high(std::fs::File::open(&p).unwrap());
        }
        assert_eq!(other.as_raw_fd(), 900, "premise: the same number");
        assert_eq!(other.sync_all().is_ok(), closed, "closed {closed}");
        drop((f, other, s));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The layer's own litmus: the pages a failed sync lost read back until they
/// are asked given back, and then as the device holds them; one written again
/// in place, with the same bytes, is covered by the next sync.
#[test]
fn the_pages_a_failed_sync_lost_read_as_the_device_holds_them_once_given_back() {
    use std::os::unix::fs::FileExt;
    for kept in [false, true] {
        for again in [false, true] {
            let d = scratch(&format!("lost-{kept}-{again}"));
            std::fs::create_dir_all(&d).unwrap();
            let s = cutfs::watch(&[&d]);
            let p = d.join("file");
            let f = std::fs::File::create(&p).unwrap();
            f.write_all_at(&[1; 8192], 0).unwrap();
            f.sync_all().unwrap();
            sync_dir(&d);
            f.write_all_at(&[2; 8192], 4096).unwrap();
            let mut armed = true;
            s.fault(Box::new(move |w: &str, _: &Path| {
                (w == "fdatasync" && std::mem::take(&mut armed)).then_some(libc::EIO)
            }));
            f.sync_data().expect_err("the device's error");
            f.sync_data().expect("and nothing left to write");
            let written = [vec![1; 4096], vec![2; 8192]].concat();
            let device = [vec![1; 8192], vec![0; 4096]].concat();
            assert_eq!(std::fs::read(&p).unwrap(), written, "the cache's");
            if kept {
                s.keep_pages();
            }
            if again {
                f.write_all_at(&[2; 4096], 8192).unwrap();
                f.sync_data().unwrap();
            }
            let f = std::fs::File::open(&p).unwrap();
            // SAFETY: an advice on an open file.
            let rc = unsafe {
                use std::os::fd::AsRawFd;
                libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED)
            };
            assert_eq!(rc, 0);
            let mut want = device.clone();
            if again && !kept {
                want[8192..].fill(2);
            }
            let read = std::fs::read(&p).unwrap();
            assert_eq!(read, if kept { written } else { want.clone() });
            s.cut_now();
            s.restore(Mode::Drop);
            assert_eq!(std::fs::read(&p).unwrap()[..8192], want[..8192]);
            if again {
                let last = std::fs::read(&p).unwrap().split_off(8192);
                assert_eq!(
                    last,
                    want[8192..],
                    "a page kept past its failed first write"
                );
            }
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The look for lost pages (`Session::lost_and_read`) passes over a file
/// that goes between its listing and its open, as a live store's may, and
/// says what the others lost.
#[test]
fn a_look_for_lost_pages_passes_over_a_file_gone_since_the_listing() {
    let d = scratch("lost-look");
    let s = cutfs::watch(&[&d]);
    s.fault(Box::new(|w, _| (w == "fsync").then_some(libc::EIO)));
    for n in ["goes", "stays"] {
        std::fs::write(d.join(n), [7u8; 5000]).unwrap();
        let f = std::fs::File::open(d.join(n)).unwrap();
        assert!(f.sync_all().is_err(), "premise: {n}'s sync fails");
    }
    let of = |found: Vec<(String, u64)>, n: &str| found.iter().filter(|f| f.0 == n).count();
    let all = s.lost_and_read();
    assert!(of(all.clone(), "goes") > 0, "premise: {all:?}");
    let stays = of(all, "stays");
    assert!(stays > 0, "premise");
    let left = s.lost_and_read_past(|| std::fs::remove_file(d.join("goes")).unwrap());
    assert_eq!((of(left.clone(), "goes"), of(left, "stays")), (0, stays));
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The layer's own litmus: a page a failed sync lost is dirty again once a
/// call writes it or cuts the file within it, though it then holds the bytes
/// that were lost, and the next sync covers it.
#[test]
fn a_lost_page_brought_back_to_the_bytes_lost_is_covered_by_the_next_sync() {
    use std::os::fd::AsRawFd;
    // A header, and zeroes the cut takes off, so that no call here leaves
    // the page's bytes other than they were.
    let head = [[7u8; 24].as_slice(), &[0; 8]].concat();
    let calls = [
        "none",
        "write",
        "writev",
        "pwrite",
        "pwritev",
        "copy_file_range",
        "ftruncate",
    ];
    for call in calls {
        let d = scratch(&format!("lost-again-{call}"));
        std::fs::create_dir_all(&d).unwrap();
        let s = cutfs::watch(&[&d]);
        let p = d.join("file");
        std::fs::write(&p, &head).unwrap();
        sync_dir(&d);
        let from = d.join("from");
        std::fs::write(&from, &head).unwrap();
        let from = std::fs::File::open(&from).unwrap();
        // Its offset at the header's start, for the calls that have none.
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        let mut armed = true;
        s.fault(Box::new(move |w: &str, _: &Path| {
            (w == "fdatasync" && std::mem::take(&mut armed)).then_some(libc::EIO)
        }));
        f.sync_data().expect_err("the device's error");
        let (fd, at, n) = (f.as_raw_fd(), head.as_ptr().cast(), head.len());
        let iov = libc::iovec {
            iov_base: head.as_ptr().cast_mut().cast(),
            iov_len: n,
        };
        // SAFETY: calls on an open file with the bytes of `head`, which
        // outlives them.
        let done = unsafe {
            match call {
                "none" => 0,
                "write" => libc::write(fd, at, n),
                "writev" => libc::writev(fd, &iov, 1),
                "pwrite" => libc::pwrite64(fd, at, n, 0),
                "pwritev" => libc::pwritev(fd, &iov, 1, 0),
                "copy_file_range" => {
                    let (a, b) = (std::ptr::null_mut(), std::ptr::null_mut());
                    libc::copy_file_range(from.as_raw_fd(), a, fd, b, n, 0)
                }
                _ => libc::ftruncate64(fd, 24) as isize + n as isize,
            }
        };
        assert_eq!(done, if call == "none" { 0 } else { n as isize }, "{call}");
        f.sync_data().expect("the error was told once");
        s.cut_now();
        s.restore(Mode::Drop);
        let read = std::fs::read(&p).unwrap();
        assert_eq!(read.starts_with(&head[..24]), call != "none", "{call}");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The layer's own litmus: what a second failed sync loses stays lost past a
/// later sync that answers `Ok`, a page written between the two failures
/// too, and so does what the first lost where that sync began between them.
#[test]
fn what_a_second_failed_sync_loses_is_not_covered_by_the_sync_after_it() {
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::Arc;
    for between in [false, true] {
        let d = scratch(&format!("lost-twice-{between}"));
        std::fs::create_dir_all(&d).unwrap();
        let s = cutfs::watch(&[&d]);
        let p = d.join("file");
        let f = Arc::new(std::fs::File::create(&p).unwrap());
        f.write_all_at(&[1; 8192], 0).unwrap();
        f.sync_all().unwrap();
        sync_dir(&d);
        let fail = Arc::new(AtomicBool::new(true));
        let armed = fail.clone();
        s.fault(Box::new(move |w: &str, _: &Path| {
            (w == "fdatasync" && armed.swap(false, SeqCst)).then_some(libc::EIO)
        }));
        f.write_all_at(&[2; 4096], 0).unwrap();
        f.sync_data().expect_err("the first failure");
        let second = {
            let (f, fail) = (f.clone(), fail.clone());
            move |page: u64| {
                f.write_all_at(&[3; 4096], page * 4096).unwrap();
                fail.store(true, SeqCst);
                f.sync_data().expect_err("the second failure");
            }
        };
        if between {
            // While the sync that answers `Ok` is with the device.
            let once = std::sync::Once::new();
            s.in_flight(Arc::new(move |_: &str, _: &Path| {
                once.call_once(|| second(1));
            }));
        } else {
            second(0);
        }
        f.sync_data().expect("each error was told once");
        s.cut_now();
        s.restore(Mode::Drop);
        let read = std::fs::read(&p).unwrap();
        assert_eq!([read[0], read[4096]], [1, 1], "between {between}");
        // The session first: it closes no file of its hook's under its lock.
        drop(s);
        drop(f);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An ask for a range gives back the lost pages of that range and touches no
/// other: what another thread wrote beside it meanwhile stands.
#[test]
fn an_ask_for_a_range_lays_back_the_lost_pages_of_it_alone() {
    use std::os::unix::fs::FileExt;
    let d = scratch("lost-range");
    std::fs::create_dir_all(&d).unwrap();
    let s = cutfs::watch(&[&d]);
    let p = d.join("file");
    let f = std::fs::File::create(&p).unwrap();
    f.write_all_at(&[1; 4 * 4096], 0).unwrap();
    f.sync_all().unwrap();
    f.write_all_at(&[2; 3 * 4096], 0).unwrap();
    let mut armed = true;
    s.fault(Box::new(move |w: &str, _: &Path| {
        (w == "fdatasync" && std::mem::take(&mut armed)).then_some(libc::EIO)
    }));
    f.sync_data().expect_err("the device's error");
    let ask = |at: i64, len: i64| {
        // SAFETY: an advice on an open file.
        let rc = unsafe {
            use std::os::fd::AsRawFd;
            libc::posix_fadvise(f.as_raw_fd(), at, len, libc::POSIX_FADV_DONTNEED)
        };
        assert_eq!(rc, 0);
        let b = std::fs::read(&p).unwrap();
        [0, 1, 2, 3].map(|i| b[i * 4096])
    };
    f.write_all_at(&[3; 4096], 3 * 4096).unwrap();
    assert_eq!(ask(4096, 4096), [2, 1, 2, 3], "the page asked for");
    assert_eq!(ask(0, 0), [1, 1, 1, 3], "and the rest, to the file's end");
    f.write_all_at(&[2; 4096], 0).unwrap();
    f.sync_data().unwrap();
    assert_eq!(
        ask(0, 0),
        [2, 1, 1, 3],
        "written again, with the bytes lost"
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A file cut to nothing, by an open or by a call, holds none of the pages a
/// failed sync lost: what is written over the place of one is the device's
/// once synced.
#[test]
fn a_file_cut_to_nothing_holds_none_of_the_pages_a_failed_sync_lost() {
    use std::os::unix::fs::FileExt;
    for by_open in [false, true] {
        let d = scratch(&format!("lost-emptied-{by_open}"));
        std::fs::create_dir_all(&d).unwrap();
        let s = cutfs::watch(&[&d]);
        let p = d.join("file");
        let f = std::fs::File::create(&p).unwrap();
        sync_dir(&d);
        f.write_all_at(&[4; 4096], 0).unwrap();
        let mut armed = true;
        s.fault(Box::new(move |w: &str, _: &Path| {
            (w == "fdatasync" && std::mem::take(&mut armed)).then_some(libc::EIO)
        }));
        f.sync_data().expect_err("the device's error");
        s.keep_pages();
        match by_open {
            true => drop(std::fs::File::create(&p).unwrap()),
            false => f.set_len(0).unwrap(),
        }
        f.write_all_at(&[4; 4096], 0).unwrap();
        f.sync_data().unwrap();
        s.cut_now();
        s.restore(Mode::Drop);
        assert_eq!(std::fs::read(&p).unwrap(), [4; 4096], "{by_open}");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An open after a failed sync, with no reboot between, takes nothing as
/// durable for having read it: what the page cache holds of the write the
/// device refused reads back clean, an fdatasync answers `Ok` over it, and a
/// commit behind it stood past a hole after a cut. Of the log, of a run of
/// ordered ingest and of a manifest slot, in every form: what the open after
/// the failure answers with, and what is committed after it, stands after a
/// cut, whether or not the lost pages could be given back.
#[test]
fn an_open_after_a_failed_sync_takes_only_what_the_device_holds() {
    let policies = [
        ("always", SyncPolicy::Always),
        ("one", SyncPolicy::EveryN(1)),
        ("explicit", SyncPolicy::Explicit),
    ];
    for (form, o) in forms() {
        for (policy, sync) in policies {
            for what in ["wal-", "direct-", "manifest"] {
                for (kept, more, crash) in (0..8).map(|i| (i & 1 != 0, i & 2 != 0, i & 4 != 0)) {
                    let tag = &format!("{form}-{policy}-{what}-{kept}-{more}-{crash}");
                    let d = scratch(&format!("lost-{tag}"));
                    let runs = what == "direct-";
                    let opts = Options {
                        sync,
                        direct_ingest: runs,
                        direct_puts: runs,
                        ..o.clone()
                    };
                    let s = cutfs::watch(&[&d]);
                    let mut db = Db::create(&d, opts.clone()).unwrap();
                    let k = |b: usize, j: usize| format!("b{b:04}-{j:04}").into_bytes();
                    let batch = |db: &mut Db, b: usize| {
                        for j in 0..100 {
                            let j = if runs { j } else { 99 - j };
                            db.put(&k(b, j), &[b as u8; 100]);
                        }
                        db.commit().and_then(|()| db.sync())
                    };
                    batch(&mut db, 0).unwrap();
                    batch(&mut db, 1).unwrap();
                    let prefix = what.to_string();
                    let mut armed = true;
                    s.fault(Box::new(move |w: &str, p: &Path| {
                        let hit = armed && w == "fdatasync" && named(p, &prefix);
                        armed &= !hit;
                        hit.then_some(libc::EIO)
                    }));
                    // The run's close syncs the file too, on the seal's
                    // thread, and where it is first the writer's sync has
                    // none to make: held until that one is made.
                    db.hold_seal_landing(runs);
                    let _release = db.release_seal_after(std::time::Duration::from_secs(30));
                    let failed = batch(&mut db, 2);
                    db.hold_seal_landing(false);
                    let failed = failed.and_then(|()| db.flush()).and_then(|()| db.settle());
                    if s.faults() == 0 {
                        // Under a cipher a run's records go to the log.
                        assert!(runs && form.contains("cipher"), "{tag}: premise");
                    } else {
                        failed.expect_err("the device's error is answered");
                    }
                    if crash {
                        db.crash();
                    } else {
                        drop(db);
                    }
                    if kept {
                        s.keep_pages();
                    }
                    let mut db = Db::open(&d, opts.clone())
                        .unwrap_or_else(|e| panic!("{tag}: the open after the failure: {e}"));
                    let has = |db: &Db, b: usize| {
                        let n = (0..100).filter(|&j| read_vec(db, &k(b, j)) == [[b as u8; 100]]);
                        n.count()
                    };
                    let third = has(&db, 2);
                    assert!([0, 100].contains(&third), "{tag}: whole or gone: {third}");
                    db.sync().unwrap();
                    if more {
                        batch(&mut db, 3).unwrap();
                        batch(&mut db, 4).unwrap();
                    }
                    s.cut_now();
                    gone(db, &opts);
                    s.restore(Mode::Drop);
                    drop(s);
                    let db = Db::open(&d, opts.clone())
                        .unwrap_or_else(|e| panic!("{tag}: the open after the cut: {e}"));
                    let more = if more { 100 } else { 0 };
                    let want = [100, 100, third, more, more];
                    let got = [0, 1, 2, 3, 4].map(|b| has(&db, b));
                    assert_eq!(got, want, "{tag}: what was answered stands");
                    drop(db);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }
}

/// Room of a store's one data file whose first write the device refused is
/// given to nothing while the page cache holds that write: ext4 leaves its
/// blocks marked unwritten and its pages as mapped, a segment written there
/// by the next life syncs with an `Ok`, and reads as zeroes once the pages
/// go. The seal that fails is over room no file has had, the life after it
/// seals into the same room, and the power goes behind its slot: every
/// commit stands, whether or not the pages could be given back, and where
/// the filesystem will not zero the room they are in.
#[test]
fn a_seal_after_a_failed_seal_stands_in_the_room_the_failure_was_in() {
    for (form, o) in forms().into_iter().filter(|(_, o)| o.one_file) {
        for i in 0..16 {
            let [kept, base, crash, refused] = [1, 2, 4, 8].map(|bit| i & bit != 0);
            let tag = &format!("{form}-{kept}-{base}-{crash}-{refused}");
            let d = scratch(&format!("room-{tag}"));
            // The flush is what seals: a batch over the store's limit is
            // sealed by its own commit, before the fault or after it.
            let opts = Options {
                sync: SyncPolicy::Always,
                seal_bytes: 1 << 20,
                ..o.clone()
            };
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let k = |b: usize, j: usize| format!("b{b:04}-{j:04}").into_bytes();
            let batch = |db: &mut Db, b: usize| {
                for j in (0..200).rev() {
                    db.put(&k(b, j), &[b as u8 + 1; 100]);
                }
                db.commit()
            };
            let mut batches = 1;
            if base {
                batch(&mut db, 0).unwrap();
                db.flush().unwrap();
                db.settle().unwrap();
                // Its form file's build, where the options ask for one, syncs
                // the data file too, and a sync of its own that fails is no
                // commit's: over before the fault is armed.
                db.zpages_settle().unwrap();
                batches = 2;
            }
            batch(&mut db, batches - 1).unwrap();
            let mut armed = true;
            s.fault(Box::new(move |w: &str, p: &Path| {
                let hit = armed && w == "fdatasync" && named(p, "store.one");
                armed &= !hit;
                hit.then_some(libc::EIO)
            }));
            db.flush()
                .and_then(|()| db.settle())
                .expect_err("the device's error is answered");
            assert_eq!(
                s.faults(),
                1,
                "{tag}: premise: a sync of the data file failed"
            );
            if crash {
                db.crash();
            } else {
                drop(db);
            }
            if kept {
                s.keep_pages();
            }
            let asks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let n = asks.clone();
            s.fault(Box::new(move |w: &str, p: &Path| {
                if w != "zero_range" || !named(p, "store.one") {
                    return None;
                }
                n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                refused.then_some(libc::EOPNOTSUPP)
            }));
            let mut db = Db::open(&d, opts.clone())
                .unwrap_or_else(|e| panic!("{tag}: the open after the failure: {e}"));
            // Room whose pages would not go is zeroed by the open itself, so
            // that it is of use in this life. A page may stay where none are
            // kept: one the kernel holds in one piece with a live file's.
            if kept {
                let asked = asks.load(std::sync::atomic::Ordering::Relaxed);
                assert!(asked > 0, "{tag}: the open zeroes the room held");
            }
            db.flush().unwrap();
            db.settle().unwrap();
            s.cut_now();
            gone(db, &opts);
            s.restore(Mode::Drop);
            drop(s);
            let db = Db::open(&d, opts.clone())
                .unwrap_or_else(|e| panic!("{tag}: the open after the cut: {e}"));
            for b in 0..batches {
                let n = (0..200).filter(|&j| read_vec(&db, &k(b, j)) == [[b as u8 + 1; 100]]);
                assert_eq!(n.count(), 200, "{tag}: batch {b} stands");
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The same within one life. A form file whose build the device fails is
/// removed, and the store goes on until the segment work takes the failure
/// in (`Db::hold_zpage_end`): the segment sealed meanwhile, for which the
/// data file is made no longer, is laid in the room the form file was in,
/// and stands after the power goes. The build fails at its sync, or before
/// it at a write, its pages still dirty and their writeback refused as the
/// room is looked at; the pages can be given back or not, and the
/// filesystem zeroes the room or will not, and then the segment is laid
/// somewhere else.
#[test]
fn a_seal_after_a_failed_form_stands_in_the_room_the_form_was_in() {
    for (form, o) in forms().into_iter().filter(|(_, o)| o.one_file) {
        for i in 0..8 {
            let [kept, refused, early] = [1, 2, 4].map(|bit| i & bit != 0);
            let tag = &format!("{form}-{kept}-{refused}-{early}");
            let d = scratch(&format!("form-room-{tag}"));
            let opts = Options {
                sync: SyncPolicy::Always,
                seal_bytes: 4 << 20,
                partition_bytes: Some(8 << 20),
                zpages: supdb::ZPages::Always,
                zpages_min_bytes: 0,
                ..o.clone()
            };
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.hold_zpage_build(true);
            let k = |b: usize, j: usize| format!("b{b:04}-{j:05}").into_bytes();
            let v = |b: usize, j: usize| {
                let mut x = (b * 7919 + j) as u64 + 1;
                let next = |_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                };
                (0..100).map(next).collect::<Vec<u8>>()
            };
            let keys = [12_000, 11_000];
            let batch = |db: &mut Db, b: usize| {
                for j in (0..keys[b]).rev() {
                    db.put(&k(b, j), &v(b, j));
                }
                db.commit()
            };
            // A snapshot of the base's first segment, taken before anything
            // is merged, keeps that segment's room from being free, and the
            // form is laid in room no file has had: a page refused there
            // alone keeps its block unwritten.
            db.hold_merge_start(true);
            batch(&mut db, 0).unwrap();
            db.seal().unwrap();
            common::wait_for("the base's seal to land", || {
                !db.in_flight().0 && db.levels() != (0, 0)
            });
            let r = db.reader().unwrap();
            r.snapshot();
            db.hold_merge_start(false);
            db.flush().unwrap();
            db.settle().unwrap();
            let (base, len) = Db::one_names(&d)
                .iter()
                .filter_map(|f| Db::one_place(&d, f))
                .max()
                .expect("the base has files");
            let end = base + len;
            if kept {
                s.keep_pages();
            }
            let builds = || common::panics::on().is_some_and(|n| n.starts_with("supdb-zbuild"));
            let mut writes = 0;
            s.fault(Box::new(move |w: &str, p: &Path| {
                if !named(p, "store.one") {
                    return None;
                }
                if w == "zero_range" {
                    return refused.then_some(libc::EOPNOTSUPP);
                }
                if !builds() {
                    return None;
                }
                writes += u32::from(w.starts_with("pwrite"));
                match early {
                    true => (w.starts_with("pwrite") && writes == 2).then_some(libc::ENOSPC),
                    false => (w == "fdatasync").then_some(libc::EIO),
                }
            }));
            if early {
                s.fail_writeback(Box::new(move |w, p| {
                    builds() && w.starts_with("pwrite") && named(p, "store.one")
                }));
            }
            // The build ends and its failure is not taken in yet.
            db.hold_zpage_end(true);
            db.hold_zpage_build(false);
            let t = std::time::Instant::now();
            while !db.zpage_end_held() {
                assert!(t.elapsed().as_secs() < 60, "{tag}: premise: a build ends");
                std::thread::yield_now();
            }
            assert!(s.faults() > 0, "{tag}: premise: it failed");
            if !refused {
                db.refuse_one_growth(true);
            }
            batch(&mut db, 1).unwrap();
            // A writeback's error is told to the look where a page was still
            // to be waited for, and else to the seal, which fails.
            let sealed = db.flush().is_ok();
            assert!(sealed || early && !kept, "{tag}: premise: a seal");
            if sealed {
                let trail = s.trail();
                let failed = trail.iter().position(|t| t.contains("the layer fails"));
                let failed = failed.expect("premise: the failure is told");
                // What the builder's thread asked for back from there on.
                let of_builder = |t: &&String| {
                    let mut w = t.split_whitespace().skip(1);
                    let (by, call) = (w.next(), w.next());
                    let is = call.is_some_and(|c| c.starts_with("pwrite") || c == "fdatasync");
                    is && by.is_some() && t.ends_with("store.one")
                };
                let told = trail[..failed].iter().rfind(of_builder);
                let by = told
                    .expect("the call that failed")
                    .split_whitespace()
                    .nth(1);
                let after = &trail[failed..];
                let room: Vec<_> = after
                    .iter()
                    .filter(|t| t.split_whitespace().nth(1) == by)
                    .filter_map(|t| {
                        let (at, n) = t
                            .split_once("dropped(")?
                            .1
                            .split_once(')')?
                            .0
                            .split_once(',')?;
                        let (at, n) = (at.parse::<u64>().ok()?, n.parse::<u64>().ok()?);
                        Some(at..at + n)
                    })
                    .collect();
                assert!(!room.is_empty(), "premise: the room is asked for back");
                assert!(
                    room.iter().all(|r| r.start >= end),
                    "{tag}: premise: the form's room is past the base's files: {room:?}, {end}"
                );
                let in_it = Db::one_names(&d).iter().any(|f| {
                    let (base, _) = Db::one_place(&d, f).expect("it has a place");
                    room.iter().any(|r| r.contains(&base))
                });
                // A sync has failed, or a writeback has at the look: what rode
                // beside the seal is not taken as covered by its sync.
                let c = db.stats().one.expect("a store in one file");
                assert!(c.listed < c.files, "{tag}: an index is listed: {c:?}");
                if !refused {
                    assert!(in_it, "{tag}: the seal is laid in the room");
                } else if kept {
                    assert!(!in_it, "{tag}: the seal is laid somewhere else");
                }
            }
            s.cut_now();
            db.hold_zpage_end(false);
            if early && kept {
                // The error was told to the look alone, and may be of a file
                // that rode: none is covered but by the table's sync, which
                // hears it, and the store keeps it.
                db.refuse_one_growth(false);
                let t = std::time::Instant::now();
                while db.commit().is_ok() {
                    assert!(t.elapsed().as_secs() < 60, "{tag}: the failure is kept");
                    std::thread::yield_now();
                }
            }
            drop(r);
            gone(db, &opts);
            s.restore(Mode::Drop);
            drop(s);
            let db = Db::open(&d, opts.clone())
                .unwrap_or_else(|e| panic!("{tag}: the open after the cut: {e}"));
            for (b, &keys) in keys.iter().enumerate() {
                let n = (0..keys).filter(|&j| read_vec(&db, &k(b, j)) == [v(b, j)]);
                assert_eq!(n.count(), keys, "{tag}: batch {b} stands");
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// An open that refuses a store kept in one file leaves its data file as it
/// found it, the free room included whose pages it could not give back.
#[test]
fn an_open_that_refuses_zeroes_no_room_of_the_data_file() {
    let d = scratch("room-refused");
    // The flush is what seals, under the fault.
    let opts = one(Options {
        sync: SyncPolicy::Always,
        seal_bytes: 1 << 20,
        ..base()
    });
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let batch = |db: &mut Db, b: usize| {
        for j in (0..200).rev() {
            db.put(format!("b{b}-{j:04}").as_bytes(), &[7; 100]);
        }
        db.commit()
    };
    batch(&mut db, 0).unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // A segment the slot names, taken before the seal that fails adds one
    // that no slot does.
    let names = Db::one_names(&d);
    let seg = names.iter().find(|n| n.ends_with(".sup"));
    let seg = seg.expect("premise: a segment in the data file");
    let place = Db::one_place(&d, seg);
    let (at, len) = place.expect("premise: it has a place");
    batch(&mut db, 1).unwrap();
    s.fault(Box::new(|w: &str, p: &Path| {
        (w == "fdatasync" && named(p, "store.one")).then_some(libc::EIO)
    }));
    db.flush().expect_err("the device's error is answered");
    s.fault(Box::new(|_: &str, _: &Path| None));
    assert_eq!(Db::one_place(&d, seg), place, "premise: it stands");
    db.crash();
    s.keep_pages();
    let path = d.join("store.one");
    let f = std::fs::File::options().write(true).open(&path).unwrap();
    let write = |b: &[u8], at: u64| {
        std::os::unix::fs::FileExt::write_all_at(&f, b, at).unwrap();
    };
    // Its first page, which the slot's row is held to before anything is
    // done, then a page of its keys, which its own open alone reads.
    for (what, at) in [("head", at), ("keys", at + len - 4096)] {
        let whole = std::fs::read(&path).unwrap();
        write(&[0xa5; 64], at);
        let was = std::fs::read(&path).unwrap();
        let e = Db::open(&d, opts.clone())
            .err()
            .unwrap_or_else(|| panic!("{what}: a damaged segment is refused"));
        assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{what}: {e}");
        let now = std::fs::read(&path).unwrap();
        assert!(now == was, "{what}: no byte changed: {e}");
        write(&whole[at as usize..at as usize + 64], at);
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The sync the segment work makes of a one-file store's data file at rest
/// (`Maint::one_look`), refused by the device in the middle of a life, is
/// kept as every failed sync is: it took the only report of the writes it
/// lost, so a segment laid over their room would sync with an `Ok` and read
/// as zeroes later. Every call after it answers it, reads go on, and a cut
/// then leaves a store that opens with every commit it answered `Ok`.
#[test]
fn a_refused_sync_at_rest_is_kept_and_costs_a_one_file_store_no_commit_at_a_cut() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    // What rides to the look's sync is the ordered index of a run of
    // ordered ingest, whose segment is a file of the directory's own: its
    // sync covers nothing of the data file. A form file is synced by its
    // build.
    let opts = Options {
        one_file: true,
        sync: SyncPolicy::Always,
        publish_in_background: true,
        ..common::options()
    };
    let d = scratch("look-sync");
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Every look's sync, by the thread that makes it: a seal's and a
    // merge's are on threads of their own.
    s.fault(Box::new(move |w: &str, p: &Path| {
        let look = common::panics::on().as_deref() == Some("supdb-maint");
        (look && w == "fdatasync" && named(p, "store.one")).then_some(libc::EIO)
    }));
    for i in 0..2000 {
        db.append(&key(i), &[1; 20]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for_with(
        || s.faults() > 0,
        || format!("a look's sync refused: {:?}", db.idle_counts()),
    );
    // Told by the first call after the segment work's turn, and by each
    // after that.
    let slept = |db: &Db| {
        let c = db.idle_counts();
        c.sleeps + c.clock_sleeps
    };
    let at = slept(&db);
    drop(db.pause_segment_work());
    wait_for_with(
        || slept(&db) > at,
        || format!("the segment work at rest: {:?}", db.idle_counts()),
    );
    for call in ["commit", "flush", "sync", "settle"] {
        let r = match call {
            "commit" => {
                db.put(&key(0), &[2; 20]);
                db.commit().map(|_| ())
            }
            "flush" => db.flush(),
            "sync" => db.sync(),
            _ => db.settle(),
        };
        let e = r.expect_err("the store goes on past a sync that failed");
        assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{call}: {e}");
    }
    let right = |db: &Db, when: &str| {
        for i in 0..2000 {
            assert_eq!(read_vec(db, &key(i)), [[1; 20]], "{when}: {i}");
        }
    };
    right(&db, "past the refusal");
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    drop(s);
    let mut db = Db::open(&d, opts).unwrap();
    right(&db, "opened");
    db.settle().unwrap();
    right(&db, "opened and settled");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A log whose pages an open could not give back is copied, synced and named
/// before the open trusts it, and no step of that loses a commit: a cut
/// before each of the open's steps, and each of the copy's calls refused,
/// leave a store that opens with every commit a sync had covered, and the
/// open that comes through sweeps the copy's temp name.
#[test]
fn a_held_log_is_copied_with_no_step_that_loses_a_commit() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let temp = |d: &Path| names(d).into_iter().any(|n| n.ends_with("held.tmp"));
    let mut left = 0;
    for (form, opts) in forms() {
        // A store closed with two commits durable in its log, its pages
        // held: the count finds each of a clean file's.
        let make = |tag: &str| {
            let d = scratch(&format!("held-{form}-{tag}"));
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            for b in 0..2 {
                for i in (b * 10..b * 10 + 10).rev() {
                    db.put(&key(i), &[7; 100]);
                }
                db.commit().unwrap();
            }
            db.crash();
            s.keep_pages();
            (d, s)
        };
        let whole = |d: &Path, tag: &str| {
            let db = Db::open(d, opts.clone()).unwrap_or_else(|e| panic!("{form} {tag}: {e}"));
            for i in 0..20 {
                assert_eq!(read_vec(&db, &key(i)), [[7; 100]], "{form} {tag}: {i}");
            }
            drop(db);
            assert!(!temp(d), "{form} {tag}: the temp name swept");
        };
        // Its steps, and that a copy of the log is among them.
        let (d, s) = make("count");
        let from = s.steps();
        let mut db = Db::open(&d, opts.clone()).unwrap();
        let steps = s.steps() - from;
        let trail = s.trail().join("\n");
        assert!(trail.contains("held.tmp"), "{form}: premise: {trail}");
        // And the log it goes on in is the copy, not the file it was made of.
        db.put(&key(20), &[7; 100]);
        db.commit().unwrap();
        s.cut_now();
        drop(db);
        s.restore(Mode::Drop);
        drop(s);
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(read_vec(&db, &key(20)), [[7; 100]], "{form}: after a copy");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        for n in 1..=steps {
            for mode in [Mode::Drop, Mode::Tear(n), Mode::Tear(n + 1000)] {
                let tag = format!("cut-{n}-{mode:?}");
                let (d, s) = make("cut");
                s.cut_at(s.steps() + n);
                let db = Db::open(&d, opts.clone()).unwrap();
                s.cut_now();
                drop(db);
                s.restore(mode);
                drop(s);
                left += usize::from(temp(&d));
                whole(&d, &tag);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
        for call in ["fsync", "rename", "fsync the directory"] {
            for nth in 0.. {
                let tag = format!("{call} {nth} refused");
                let (d, s) = make("refused");
                let (mut at, mut copied) = (0, false);
                let real = d.clone();
                // The open's own calls: the segment work's thread, which it
                // starts, syncs the directory too, on either side of the
                // open's return.
                let me = std::thread::current().id();
                s.fault(Box::new(move |w: &str, p: &Path| {
                    if std::thread::current().id() != me {
                        return None;
                    }
                    let held = p.to_string_lossy().ends_with("held.tmp");
                    let hit = match call {
                        // The copy's own, behind its rename, and no other
                        // the store's threads make beside it.
                        "fsync the directory" => {
                            w == "fsync" && p == real && std::mem::take(&mut copied)
                        }
                        _ => w == call && held,
                    };
                    copied |= w == "rename" && held;
                    at += usize::from(hit);
                    (hit && at == nth + 1).then_some(libc::EIO)
                }));
                let opened = Db::open(&d, opts.clone());
                let fired = s.faults() > 0;
                assert_eq!(opened.is_err(), fired, "{form} {tag}");
                assert!(!temp(&d), "{form} {tag}: no copy left");
                drop(opened);
                s.cut_now();
                s.restore(Mode::Drop);
                drop(s);
                whole(&d, &tag);
                let _ = std::fs::remove_dir_all(&d);
                if !fired {
                    assert!(nth > 0, "{form} {tag}: premise");
                    break;
                }
            }
        }
    }
    assert!(left > 0, "premise: a cut left the copy under its temp name");
}

/// What a killed process left written and not synced is in the page cache
/// dirty, where the open's first ask leaves it: the open has it written back
/// and takes it from there, with no copy of the file, and syncs it once, as
/// whatever it replays.
#[test]
fn a_log_a_killed_process_left_dirty_is_written_back_and_not_copied() {
    for (form, o) in forms() {
        let d = scratch(&format!("dirty-{form}"));
        let opts = Options {
            sync: SyncPolicy::EveryN(1000),
            ..o
        };
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in (0..10).rev() {
            db.put(format!("k{i}").as_bytes(), &[7; 100]);
        }
        db.commit().unwrap();
        db.crash();
        let from = s.trail().len();
        s.keep_pages_once("wal-");
        let db = Db::open(&d, opts).unwrap();
        for i in 0..10 {
            assert_eq!(read_vec(&db, format!("k{i}").as_bytes()), [[7; 100]]);
        }
        let did = s.trail().split_off(from);
        let of = |what: &str, name: &str| did.iter().any(|t| t.contains(what) && t.contains(name));
        assert!(of("sync_file_range", "wal-"), "{form}: premise: {did:#?}");
        assert!(!of("", "held.tmp"), "{form}: {did:#?}");
        let synced = did
            .iter()
            .filter(|t| t.contains("fdatasync") && t.contains("wal-"));
        assert_eq!(synced.count(), 1, "{form}: {did:#?}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An ordered index the device refuses fails whatever wrote it -- a seal, a
/// run's close, a merge -- as its segment's own refused bytes do, and no
/// read is given it: every key a commit acknowledged is scanned to and read
/// after the failure, with the kernel having taken the store's pages back,
/// and by the open after it.
#[test]
fn an_ordered_index_the_device_refuses_fails_its_landing_and_is_read_by_nobody() {
    use std::sync::{Arc, Mutex};
    let key = |i: usize| format!("k{:06}", i * 7).into_bytes();
    const N: usize = 3000;
    // Under a cipher the index is an envelope, read back by the piece.
    let arms = [("clear", common::files(base()))];
    let sealed = ciphered([("cipher", common::files(base()))]);
    // The index's bytes refused, and its sync alone, each on a thread of
    // the store's and inline.
    for ((arm, form), thread, call) in arms.into_iter().chain(sealed).flat_map(|a| {
        [
            (false, "write"),
            (true, "write"),
            (false, "sync"),
            (true, "sync"),
        ]
        .map(|(thread, call)| (a.clone(), thread, call))
    }) {
        for by in ["seal", "run", "merge"] {
            let tag = format!("{arm}, thread {thread}, a {by}, its {call} refused");
            let d = scratch(&format!("refused-ord-{arm}-{thread}-{by}-{call}"));
            let run = by == "run";
            let opts = Options {
                publish_in_background: thread,
                seal_bytes: 1 << 20,
                partition_bytes: Some(1 << 20),
                l0_trigger: if by == "merge" { 1 } else { 1000 },
                direct_puts: run,
                direct_ingest: run,
                ..form.clone()
            };
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            // Three rounds, a run's each past the one before it and the
            // others' over all of the keys.
            let round = |db: &mut Db, from: usize| {
                for j in 0..N / 3 {
                    let i = if run {
                        from * N / 3 + j
                    } else {
                        (N / 3 - 1 - j) * 3 + from
                    };
                    db.put(&key(i), &(i as u32).to_le_bytes());
                }
                db.commit().unwrap();
            };
            for from in 0..2 {
                round(&mut db, from);
                db.flush().and_then(|()| db.settle()).unwrap();
            }
            round(&mut db, 2);
            // The indexes written from here on, by name: a merge's after
            // the seal's it folds, which is never written where they are
            // written behind their landings.
            let wrote = Arc::new(Mutex::new(Vec::<String>::new()));
            let behind = thread && arm == "clear" && cfg!(target_os = "linux");
            let (w, at) = (wrote.clone(), usize::from(by == "merge" && !behind));
            let refused = move |c: &str, p: &Path| {
                let n = p.to_string_lossy();
                let sealed = n.trim_end_matches(".tmp").ends_with(".o");
                let index = named(p, "ord-") || sealed;
                if !(c.contains(call) && !c.contains("range") && index) {
                    return false;
                }
                let n = p.file_name().unwrap().to_string_lossy();
                let n = n.trim_end_matches(".tmp").to_string();
                let mut w = w.lock().unwrap();
                if !w.contains(&n) {
                    w.push(n.clone());
                }
                w.iter().position(|x| *x == n) >= Some(at)
            };
            if call == "write" {
                s.fail_writeback(Box::new(refused));
            } else {
                s.fault(Box::new(move |c, p| refused(c, p).then_some(libc::EIO)));
            }
            let told = db.flush().and_then(|()| db.settle());
            s.fail_writeback(Box::new(|_, _| false));
            s.fault(Box::new(|_, _| None));
            let wrote = wrote.lock().unwrap().clone();
            assert!(wrote.len() > at, "{tag}: premise: refused {wrote:?}");
            let right = |db: &Db, when: &str| {
                for i in 0..N {
                    let mut got = None;
                    db.scan(
                        &key(i),
                        1,
                        common::kv(&mut |k: &[u8], _: &[u8]| got = Some(k.to_vec())),
                    )
                    .unwrap();
                    assert_eq!(got, Some(key(i)), "{tag}: {when}: the scan from key {i}");
                    let v = read_vec(db, &key(i));
                    assert_eq!(v, [(i as u32).to_le_bytes()], "{tag}: {when}: key {i}");
                }
            };
            // The kernel takes the store's pages back, as it may at any time.
            for n in names(&d) {
                // One a thread of the store's took away since has none.
                let f = match std::fs::File::open(d.join(&n)) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    f => f.unwrap_or_else(|e| panic!("{tag}: {n}: {e}")),
                };
                // SAFETY: an advice on an open file.
                unsafe {
                    use std::os::fd::AsRawFd;
                    libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
                }
            }
            right(&db, "past the refusal");
            assert!(told.is_err(), "{tag}: the refusal of {wrote:?} is told");
            drop(db);
            let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
            right(&db, "reopened");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// An ordered index an older release wrote had its name before any sync, and
/// says so in its header, so an open makes it again from its segment: one
/// whose writeback failed is found whole in the page cache, and once the
/// kernel gave its pages back a scan from a key went to where the device's
/// bytes said, with no error. Made once: the next open takes it as it is.
#[test]
fn an_ordered_index_a_failed_writeback_lost_is_made_again_by_the_open() {
    let key = |i: usize| format!("k{:06}", i * 7).into_bytes();
    const N: usize = 3000;
    for kept in [false, true] {
        let tag = format!("kept {kept}");
        let d = scratch(&format!("lost-ord-{kept}"));
        let opts = Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(128 << 10),
            l0_trigger: 1,
            direct_puts: false,
            ..common::files(base())
        };
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in (0..N).rev() {
            db.put(&key(i), &(i as u32).to_le_bytes());
        }
        db.commit().unwrap();
        db.flush().and_then(|()| db.settle()).unwrap();
        db.close().unwrap();
        // Each index as a life whose device refused its writeback
        // leaves it: whole in the cache, and nothing on the device.
        s.fail_writeback(Box::new(|_, p| named(p, "ord-")));
        let ords: Vec<String> = names(&d)
            .into_iter()
            .filter(|n| n.starts_with("ord-"))
            .collect();
        assert!(!ords.is_empty(), "{tag}: premise");
        for n in &ords {
            let mut bytes = std::fs::read(d.join(n)).unwrap();
            // The source word's flag of an index synced before its name.
            assert_eq!(bytes[60], 3, "{tag}: premise: bound, and synced");
            bytes[60] = 1;
            let end = bytes.len() - 4;
            let crc = common::crc32c_from(0, &bytes[..end]);
            bytes[end..].copy_from_slice(&crc.to_le_bytes());
            std::fs::remove_file(d.join(n)).unwrap();
            std::fs::write(d.join(n), bytes).unwrap();
        }
        s.fail_writeback(Box::new(|_, _| false));
        if kept {
            s.keep_pages();
        }
        let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
        assert_eq!(
            db.ord_rebuilt(),
            ords.len() as u64,
            "{tag}: each made again"
        );
        let right = |db: &Db, when: &str| {
            for i in 0..N {
                let mut got = None;
                db.scan(
                    &key(i),
                    1,
                    common::kv(&mut |k: &[u8], _: &[u8]| got = Some(k.to_vec())),
                )
                .unwrap();
                assert_eq!(got, Some(key(i)), "{tag}: {when}: the scan from key {i}");
            }
        };
        right(&db, "as opened");
        // The kernel takes the pages back, as it may at any time.
        for n in &ords {
            let f = std::fs::File::open(d.join(n)).unwrap();
            // SAFETY: an advice on an open file.
            let rc = unsafe {
                use std::os::fd::AsRawFd;
                libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED)
            };
            assert_eq!(rc, 0);
        }
        right(&db, "with its pages given back");
        drop(db);
        let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
        assert_eq!(db.ord_rebuilt(), 0, "{tag}: and once");
        drop(db);
        s.cut_now();
        s.restore(Mode::Drop);
        drop(s);
        let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
        right(&db, "after a cut");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An overlay names itself and not what its layers are on. Where those are
/// memory every page stays, there is no device to have lost one, and the open
/// takes each file as it stands and copies none; where they are not, a file
/// another process has mapped is copied, as it is without the overlay.
#[test]
fn an_overlays_files_are_copied_only_where_its_layer_is_not_memory() {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    for (form, o) in forms() {
        for memory in [true, false] {
            let tag = format!("overlay-{form}-memory-{memory}");
            let d = scratch(&tag);
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, o.clone()).unwrap();
            db.put(b"in the log", b"v");
            db.commit().unwrap();
            db.crash();
            s.overlay();
            let logs: Vec<String> = names(&d)
                .into_iter()
                .filter(|n| n.starts_with("wal-") && !n.contains('.'))
                .collect();
            assert_eq!(logs.len(), 1, "{tag}: premise: {logs:?}");
            let log = d.join(&logs[0]);
            let f = std::fs::File::open(&log).unwrap();
            let len = f.metadata().unwrap().len() as usize;
            // SAFETY: a read-only shared mapping of an open file, read within
            // its length and unmapped below.
            let base = unsafe {
                let (prot, how) = (libc::PROT_READ, libc::MAP_SHARED);
                libc::mmap(std::ptr::null_mut(), len, prot, how, f.as_raw_fd(), 0)
            };
            assert_ne!(base, libc::MAP_FAILED, "{tag}");
            // SAFETY: as above: the mapping's first byte.
            let first = unsafe { std::ptr::read_volatile(base.cast::<u8>()) };
            assert!(first > 0, "{tag}: premise: a page mapped");
            if memory {
                s.keep_pages();
            }
            let ino = |p: &Path| std::fs::metadata(p).unwrap().ino();
            let listed = |d: &Path| -> Vec<(String, u64)> {
                let kept = |n: &String| n.starts_with("wal-") || n.starts_with("manifest");
                let l = names(d).into_iter().filter(kept);
                l.map(|n| (n.clone(), ino(&d.join(n)))).collect()
            };
            let (before, was) = (listed(&d), ino(&log));
            let db = Db::open(&d, o.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert_eq!(read_vec(&db, b"in the log"), [b"v".to_vec()], "{tag}");
            match memory {
                true => assert_eq!(listed(&d), before, "{tag}: nothing copied"),
                false => assert_ne!(ino(&log), was, "{tag}: the mapped file copied"),
            }
            drop(db);
            // SAFETY: the mapping made above, no longer read.
            unsafe { libc::munmap(base, len) };
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A log set aside whose copy cannot be written leaves no half of one: the
/// open fails, and once the device takes writes again the copy is whole.
#[test]
fn a_log_set_aside_that_cannot_be_written_leaves_no_half() {
    for call in ["write", "fsync"] {
        let d = scratch(&format!("aside-{call}"));
        let s = cutfs::watch(&[&d]);
        let opts = Options {
            direct_ingest: false,
            ..common::files(base())
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..20u32 {
            db.put(format!("k{i:04}").as_bytes(), &[b'v'; 100]);
            db.commit().unwrap();
        }
        db.crash();
        let (log, aside) = (d.join("wal-00000000"), d.join("wal-00000000.aside"));
        let mut lost = std::fs::read(&log).unwrap();
        assert!((513..=4096).contains(&lost.len()), "premise: one page");
        lost[..512].fill(0);
        std::fs::write(&log, &lost).unwrap();
        s.fault(Box::new(move |w, p| {
            let half = p.extension().is_some_and(|e| e == "aside");
            (w == call && half).then_some(libc::ENOSPC)
        }));
        let faults = s.faults();
        assert!(Db::open(&d, opts.clone()).is_err(), "{call}: opened");
        assert!(s.faults() > faults, "{call}: premise");
        assert!(!aside.exists(), "{call}: half a copy left");
        assert!(std::fs::read(&log).unwrap() == lost, "{call}: the log cut");
        s.fault(Box::new(|_, _| None));
        drop(Db::open(&d, opts).unwrap());
        assert!(std::fs::read(&aside).unwrap() == lost, "{call}");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The asks of the trail for the pages of files whose names begin with
/// `prefix`: the name, the place asked from, and the length, nothing where
/// it reaches the file's end.
fn asked(trail: &[String], prefix: &str) -> Vec<(String, u64, u64)> {
    trail
        .iter()
        .filter_map(|l| {
            let mut w = l.split(' ').skip(2);
            let range = w.next()?.strip_prefix("dropped(")?.strip_suffix(')')?;
            let (at, len) = range.split_once(',')?;
            let name = Path::new(w.next()?).file_name()?.to_string_lossy();
            name.starts_with(prefix)
                .then(|| (name.into_owned(), at.parse().unwrap(), len.parse().unwrap()))
        })
        .collect()
}

/// The first and the last page a sync wrote that failed, told to nobody, or
/// to another party than the store, and the process killed: the open after
/// reads no page of the log or of a run that the device does not hold as it
/// reads it, whatever the page's place among the commits a sync did cover,
/// and what it answers with stands past a cut. Under a policy that syncs
/// every commit it asks back no page of a run's commits before; and under
/// one that syncs when told to, the last sync's word covers what stood
/// before it in the run and nothing after. And the word the open's own life writes over what
/// it read lies to no open after it.
#[test]
fn an_open_asks_back_every_page_a_failed_sync_lost_and_few_that_one_covered() {
    let mut left = 0;
    for (form, o) in forms() {
        for (runs, always, size) in [
            (false, true, 90),
            (false, true, 1500),
            (false, true, 9000),
            (false, false, 90),
            (false, false, 1500),
            (true, true, 400),
            (true, true, 1500),
            (true, false, 1500),
        ] {
            // Commits before the last sync that returned, and after it: the
            // page the two share, and its place in the file, move with them.

            for (n, past) in (3..60).step_by(14).flat_map(|n| [(n, 1), (n, 3)]) {
                let tag = format!("{form} runs {runs} always {always} {size} {n}+{past}");
                let d = scratch("asked-back");
                let opts = Options {
                    sync: match always {
                        true => SyncPolicy::Always,
                        false => SyncPolicy::EveryN(1 << 30),
                    },
                    direct_ingest: runs,
                    direct_puts: runs,
                    // No seal, whose segment would hold what the log lost.
                    seal_bytes: 4 << 20,
                    ..o.clone()
                };
                let s = cutfs::watch(&[&d]);
                let mut db = Db::create(&d, opts.clone()).unwrap();
                // A run is begun by a commit of ascending keys, several.
                let per = if runs { 20 } else { 1 };
                let k = |i: usize, j: usize| match runs {
                    true => format!("k{i:06}-{j:02}").into_bytes(),
                    false => format!("k{:06}", 999_999 - i).into_bytes(),
                };
                let one = |db: &mut Db, i: usize| {
                    for j in 0..per {
                        db.put(&k(i, j), &vec![i as u8; size / per]);
                    }
                    db.commit()
                };
                for i in 0..n {
                    one(&mut db, i).unwrap();
                }
                db.sync().unwrap();
                let mut armed = true;
                s.fault(Box::new(move |w: &str, p: &Path| {
                    let of = named(p, "wal-") || named(p, "direct-");
                    let hit = armed && w == "fdatasync" && of;
                    armed &= !hit;
                    hit.then_some(libc::EIO)
                }));
                for i in n..n + past {
                    let done = one(&mut db, i);
                    assert_eq!(done.is_err(), always, "{tag}: premise");
                    if always {
                        break;
                    }
                }
                if !always {
                    db.sync().expect_err("the device's error");
                }
                assert_eq!(s.faults(), 1, "{tag}: premise");
                assert!(!s.lost_and_read().is_empty(), "{tag}: premise: pages lost");
                db.crash();
                let from = s.trail().len();
                let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
                assert_eq!(s.lost_and_read(), [], "{tag}: read as the device holds it");
                let asks = s.trail().split_off(from);
                let part = |prefix: &str| asked(&asks, prefix).iter().any(|a| a.1 > 8192);
                let (log, run) = (part("wal-"), part("direct-"));
                assert!(!log, "{tag}: a log's file is asked back whole");
                if runs && !form.contains("cipher") && n * size > 4 * 4096 {
                    assert!(run, "{tag}: the whole run: {asks:#?}");
                    // Which a finish that failed wrote again in place.
                    let head = asked(&asks, "direct-").iter().any(|a| a.1 == 0);
                    assert!(head, "{tag}: the first bytes: {asks:#?}");
                }
                left += usize::from(run);
                let has = |db: &Db| -> Vec<bool> {
                    (0..n + past)
                        .map(|i| {
                            let whole = |j| read_vec(db, &k(i, j)) == [vec![i as u8; size / per]];
                            let held = (0..per).filter(|&j| whole(j)).count();
                            assert!([0, per].contains(&held), "{tag}: whole or gone");
                            held > 0
                        })
                        .collect()
                };
                let answered = has(&db);
                assert!(answered[..n].iter().all(|&b| b), "{tag}: {answered:?}");
                // A life over what that open took: a page begun behind it,
                // the last commit's sync lost as the first life's was.
                s.fault(Box::new(|_, _| None));
                let mut db = db;
                let more = format!("a{:06}", n).into_bytes();
                db.put(&more, &[1; 5000]);
                db.commit().unwrap();
                s.fault(Box::new(|w: &str, p: &Path| {
                    let of = named(p, "wal-") || named(p, "direct-");
                    (w == "fdatasync" && of).then_some(libc::EIO)
                }));
                db.put(&more, &[2; 5000]);
                let _ = db.commit().and_then(|()| db.sync());
                db.crash();
                s.fault(Box::new(|_, _| None));
                let mut db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
                assert_eq!(s.lost_and_read(), [], "{tag}: the open after");
                assert_eq!(has(&db), answered, "{tag}: the open after");
                db.sync().unwrap();
                s.cut_now();
                gone(db, &opts);
                s.restore(Mode::Drop);
                drop(s);
                let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: the cut: {e}"));
                assert_eq!(has(&db), answered, "{tag}: what was answered stands");
                drop(db);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
    assert!(left > 0, "premise: a run asked back in part");
}

/// A log of several files, none covered by a slot, written with no sync but
/// one in the middle, which another party's sync then tells of the pages it
/// lost, or with no sync at all: the open reads every file as the device
/// holds it, and answers with what the sync covered.
#[test]
fn a_log_of_several_files_is_read_as_the_device_holds_it() {
    for (form, o) in forms() {
        for synced_at in [None, Some(5), Some(40), Some(75), Some(110)] {
            let tag = format!("{form} synced at {synced_at:?}");
            let d = scratch("asked-files");
            let opts = Options {
                sync: SyncPolicy::EveryN(1 << 30),
                direct_ingest: false,
                direct_puts: false,
                seal_bytes: 24 << 10,
                ..o.clone()
            };
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.hold_seal_landing(true);
            let k = |i: usize| format!("k{:06}", 999_999 - i).into_bytes();
            for i in 0..120 {
                db.put(&k(i), &[i as u8; 700]);
                db.commit().unwrap();
                if Some(i) == synced_at {
                    db.sync().unwrap();
                }
            }
            let logs: Vec<String> = names(&d)
                .into_iter()
                .filter(|n| n.starts_with("wal-") && !n.ends_with(".guard"))
                .collect();
            assert!(logs.len() > 2, "{tag}: premise: {logs:?}");
            // Every page no sync covered is lost, and somebody is told.
            s.fault(Box::new(|w: &str, p: &Path| {
                (w == "fdatasync" && named(p, "wal-")).then_some(libc::EIO)
            }));
            for l in &logs {
                let f = std::fs::File::open(d.join(l)).unwrap();
                let _ = f.sync_data();
            }
            s.fault(Box::new(|_, _| None));
            assert!(!s.lost_and_read().is_empty(), "{tag}: premise");
            db.crash();
            let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            let still = s.lost_and_read();
            assert_eq!(still, [], "{tag}: read as the device holds it");
            for i in 0..synced_at.map_or(0, |n| n + 1) {
                assert_eq!(read_vec(&db, &k(i)), [[i as u8; 700]], "{tag}: {i}");
            }
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Log files a killed process left whose pages the kernel loses after an
/// open has given them back, another party told of it, or the pages of a run
/// of ordered ingest the open finishes: a sync of the store's that answers
/// `Ok`, the open's or the one after, covers what the open read of it, and
/// one that cannot says so. The loss comes once the open has returned, or inside it,
/// at its first sync: with nothing for the open to remove, with a temp name
/// that is, before which it makes what it read durable, and beside a segment
/// no slot names.
#[test]
fn a_loss_told_to_another_party_past_an_opens_drop_is_told_to_the_store_too() {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    let mut answers = [0; 3];
    for (form, o) in forms() {
        for policy in [SyncPolicy::EveryN(1 << 30), SyncPolicy::Always] {
            for (lost, inside) in [
                ("older", false),
                ("live", false),
                ("older", true),
                ("live", true),
                ("all", true),
                ("all and a temp name", true),
                ("torn", true),
                ("all beside a segment", true),
                ("run", true),
                ("run copied", false),
            ] {
                // A run under a cipher is memory until it closes.
                let run = lost.starts_with("run");
                if run && form.contains("cipher") {
                    continue;
                }
                // A segment written and synced that no slot names, which has
                // the open sync the log ahead of its removal. A store in one
                // file has no segment's file to leave.
                let beside = lost == "all beside a segment";
                if beside && o.one_file {
                    continue;
                }
                let tag = format!("{form} {policy:?} {lost} inside {inside}");
                let d = scratch("told-elsewhere");
                let opts = Options {
                    sync: SyncPolicy::EveryN(1 << 30),
                    direct_ingest: run,
                    direct_puts: run,
                    seal_bytes: if run { 8 << 10 } else { 24 << 10 },
                    ..o.clone()
                };
                let s = std::sync::Arc::new(cutfs::watch(&[&d]));
                let mut db = Db::create(&d, opts.clone()).unwrap();
                if beside {
                    db.hold_seal_durable(true);
                } else {
                    db.hold_seal_landing(true);
                }
                let k =
                    |i: usize| format!("k{:06}", if run { i } else { 999_999 - i }).into_bytes();
                // A run takes a value its record holds, and its bytes reach
                // its file as it closes.
                let v = |i: usize| vec![i as u8; if run { 200 } else { 700 }];
                for i in 0..60 {
                    db.put(&k(i), &v(i));
                    // A run is begun by a commit of ascending keys, several.
                    if !run || i % 20 == 19 {
                        db.commit().unwrap();
                    }
                }
                // Under a cipher a segment's file has no name of its kind.
                let kind = if form.contains("cipher") {
                    "x-"
                } else {
                    "seg-"
                };
                let segment = || names(&d).iter().any(|n| n.starts_with(kind));
                let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while beside && !segment() {
                    assert!(std::time::Instant::now() < until, "{tag}: premise");
                    std::thread::yield_now();
                }
                db.crash();
                assert!(!beside || segment(), "{tag}: premise: {:?}", names(&d));
                let mut logs: Vec<String> = names(&d)
                    .into_iter()
                    .filter(|n| {
                        n.starts_with(if run { "direct-" } else { "wal-" })
                            && !n.ends_with(".guard")
                    })
                    .collect();
                logs.sort();
                assert!(logs.len() > usize::from(!run), "{tag}: premise: {logs:?}");
                let long = |n: &String| std::fs::metadata(d.join(n)).unwrap().len() > 7000;
                assert!(
                    !run || long(&logs[0]),
                    "{tag}: premise: a run of records: {:?}",
                    names(&d)
                        .iter()
                        .map(|n| (n.clone(), std::fs::metadata(d.join(n)).unwrap().len()))
                        .collect::<Vec<_>>()
                );
                match lost {
                    "older" => drop(logs.pop()),
                    "live" | "torn" => drop(logs.drain(..logs.len() - 1)),
                    _ => {}
                }
                // A tail behind the last commit, which the open cuts.
                if lost == "torn" {
                    let mut f = std::fs::OpenOptions::new()
                        .append(true)
                        .open(d.join(&logs[0]))
                        .unwrap();
                    std::io::Write::write_all(&mut f, &[7; 40]).unwrap();
                }
                if lost.ends_with("temp name") {
                    std::fs::write(d.join("seal-00009999.tmp"), b"").unwrap();
                }
                // Another party's sync, told the failure.
                let mine = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let party = mine.clone();
                s.fault(Box::new(move |w: &str, _: &Path| {
                    (party.load(SeqCst) && w == "fdatasync").then_some(libc::EIO)
                }));
                let told = std::sync::Arc::new(AtomicU32::new(0));
                let (heard, dir) = (told.clone(), d.clone());
                let tell = move || {
                    mine.store(true, SeqCst);
                    for l in &logs {
                        let f = std::fs::File::open(dir.join(l)).unwrap();
                        heard.fetch_add(u32::from(f.sync_data().is_err()), SeqCst);
                    }
                    mine.store(false, SeqCst);
                };
                if inside {
                    let (tell, once) = (tell.clone(), AtomicU32::new(0));
                    s.before_sync(std::sync::Arc::new(move |_: &str, p: &Path| {
                        if named(p, "manifest") && once.fetch_add(1, SeqCst) == 0 {
                            tell();
                        }
                    }));
                }
                if lost == "run copied" {
                    s.keep_pages();
                }
                let again = Options {
                    sync: policy,
                    ..opts.clone()
                };
                let opened = inside && policy == SyncPolicy::Always;
                let ok = match Db::open(&d, again.clone()) {
                    Err(e) => {
                        assert!(inside, "{tag}: {e}");
                        // The open that refuses has removed nothing: the
                        // segment stands.
                        let there = names(&d);
                        assert!(!beside || segment(), "{tag}: premise: {there:?}");
                        answers[0] += 1;
                        false
                    }
                    Ok(mut db) => {
                        let ahead = db.seal_waits().log_dry_walks;
                        assert!(!beside || ahead == 1, "{tag}: premise: {ahead}");
                        db.hold_seal_landing(true);
                        // The run a copy was made of is finished, and gone.
                        if !inside && !run {
                            tell();
                        }
                        // Under `Always` the open's own answer says that
                        // what it read is durable; under the other a sync's
                        // after it does.
                        let r = if opened {
                            Ok(())
                        } else {
                            for i in 60..64 {
                                db.put(&k(i), &v(i));
                            }
                            db.commit().and_then(|()| db.sync())
                        };
                        answers[if r.is_ok() { 1 } else { 2 }] += 1;
                        db.crash();
                        r.is_ok()
                    }
                };
                let premise = told.load(SeqCst) > 0 || lost == "run copied";
                assert!(premise, "{tag}: premise: somebody is told");
                if ok {
                    s.cut_now();
                    s.restore(cutfs::Mode::Drop);
                    let db = Db::open(&d, again)
                        .unwrap_or_else(|e| panic!("{tag}: the sync answered Ok: {e}"));
                    for i in 0..if opened { 60 } else { 64 } {
                        let there = read_vec(&db, &k(i)) == [v(i)];
                        assert!(there, "{tag}: the sync answered Ok, and {i} is lost");
                    }
                }
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
    assert!(answers[0] > 0 && answers[2] > 0, "premise: {answers:?}");
}

/// The log's files past those an open holds open (`HEARD_MAX`), left by lives
/// killed one after another: each is synced behind the drop of its pages,
/// since nothing hears of a loss of it later, and a sync that fails fails
/// the open, the directory as found.
#[test]
fn a_log_file_an_open_does_not_hold_is_synced_behind_its_drop() {
    let d = scratch("past-held");
    let opts = Options {
        sync: SyncPolicy::EveryN(1 << 30),
        seal_bytes: 8 << 10,
        direct_puts: false,
        ..common::files(base())
    };
    let logs = |d: &Path| -> usize {
        let log = |n: &String| n.starts_with("wal-");
        names(d).iter().filter(|n| log(n)).count()
    };
    drop(Db::create(&d, opts.clone()).unwrap());
    let mut n = 0;
    while logs(&d) < 20 {
        let mut db = Db::open(&d, opts.clone()).unwrap();
        db.hold_seal_landing(true);
        let found = logs(&d);
        while logs(&d) < found + 2 {
            db.put(format!("k{:06}", 999_999 - n).as_bytes(), &[7; 700]);
            db.commit().unwrap();
            n += 1;
        }
        db.crash();
    }
    let s = cutfs::watch(&[&d]);
    s.fault(Box::new(|w: &str, p: &Path| {
        (w == "fdatasync" && named(p, "wal-")).then_some(libc::EIO)
    }));
    let before = names(&d);
    let e = Db::open(&d, opts.clone())
        .err()
        .expect("a file nobody holds");
    assert!(e.to_string().contains("could not take wal-"), "{e}");
    assert_eq!(s.faults(), 1, "at the first of them");
    let after: Vec<String> = names(&d);
    assert_eq!(after, before);
    s.fault(Box::new(|_, _| None));
    let db = Db::open(&d, opts).unwrap();
    // The one whose sync failed holds nothing the open took.
    assert_eq!(s.lost_and_read(), []);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The layer's own rule for a `dup`: it is the description it was made of,
/// so it hears what that one is owed, beside it or once it is closed, and
/// hears it once.
#[test]
fn a_dup_made_after_a_failed_sync_is_owed_what_its_description_is() {
    for closed in [false, true] {
        let d = scratch("owed-dup");
        std::fs::create_dir_all(&d).unwrap();
        let s = cutfs::watch(&[&d]);
        let f = std::fs::File::create(d.join("file")).unwrap();
        std::io::Write::write_all(&mut &f, b"bytes").unwrap();
        s.fault(Box::new(|w: &str, _: &Path| {
            (w == "fdatasync").then_some(libc::EIO)
        }));
        let other = std::fs::File::open(d.join("file")).unwrap();
        other.sync_data().expect_err("the fault");
        s.fault(Box::new(|_, _| None));
        let dup = f.try_clone().unwrap();
        let first = (!closed).then_some(f);
        dup.sync_data()
            .expect_err("owed the error, as its description is");
        dup.sync_data().expect("told once");
        if let Some(f) = first {
            f.sync_data().expect("told by its dup");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Frames of the live log a slot covers and no sync of the log did, lost by
/// the kernel's own writeback, and the process killed: the log's page names
/// them for the slot (`Wal::name_covered`). The commits a second life syncs
/// behind them in the file are there after a power cut, whose walk of the
/// file meets no hole that only the cache had filled. A run beside the log
/// too. Of a log that holds its commits the slot's never reach the file, so
/// no page of it but the first is lost here: that arm is the control.
///
/// So too where a second slot, of a seal after, was written and its sync
/// refused, before the kill: the log names nothing for it, and of the two
/// slots whichever the open takes covers what the log's pages name.
#[test]
fn commits_synced_behind_frames_only_a_slot_covers_stand_past_a_cut() {
    let mut reached = 0;
    for (form, o) in forms() {
        for (kind, sync, runs) in [
            ("log", SyncPolicy::EveryN(1 << 30), false),
            ("run", SyncPolicy::EveryN(1 << 30), true),
            ("held", SyncPolicy::Explicit, false),
        ] {
            for (seal, size, refused) in [
                (false, 90, false),
                (false, 700, false),
                (true, 700, false),
                (true, 700, true),
            ] {
                let tag = format!("{form} {kind} seal {seal} {size} refused {refused}");
                let d = scratch("behind-slot");
                let opts = Options {
                    sync,
                    direct_ingest: runs,
                    direct_puts: runs,
                    seal_bytes: 4 << 20,
                    ..o.clone()
                };
                let s = cutfs::watch(&[&d]);
                let mut db = Db::create(&d, opts.clone()).unwrap();
                let k = |i: usize| format!("k{:06}", 999_999 - i).into_bytes();
                let put = |db: &mut Db, i: usize| {
                    db.put(&k(i), &vec![i as u8; size]);
                    db.commit().unwrap();
                };
                // The kernel's own writeback of the log's files, less one the
                // store has retired since the listing, as it may behind the
                // answer of a flush.
                let written_back = || {
                    for n in names(&d) {
                        if n.starts_with("wal-") || n.starts_with("direct-") {
                            match std::fs::File::open(d.join(n)) {
                                Ok(f) => drop(f.sync_data()),
                                Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
                            }
                        }
                    }
                };
                (0..20).for_each(|i| put(&mut db, i));
                written_back();
                (20..60).for_each(|i| put(&mut db, i));
                if runs {
                    // A run beside the log's frames.
                    for i in 0..40 {
                        db.put(format!("r{i:06}").as_bytes(), &[7; 700]);
                    }
                    db.commit().unwrap();
                }
                if seal {
                    db.seal().unwrap();
                    db.settle().unwrap();
                }
                // Leaves the page naming what the slot covers.
                db.flush().unwrap();
                s.fault(Box::new(|w: &str, p: &Path| {
                    let of = named(p, "wal-") || named(p, "direct-");
                    (w == "fdatasync" && of).then_some(libc::EIO)
                }));
                written_back();
                s.fault(Box::new(|_, _| None));
                // A header laid that names what the slot covers.
                (60..64).for_each(|i| put(&mut db, i));
                written_back();
                if refused {
                    let at = s.faults();
                    s.fault(Box::new(|w: &str, p: &Path| {
                        (w == "fdatasync" && named(p, "manifest")).then_some(libc::EIO)
                    }));
                    let _ = db.seal().and_then(|()| db.settle());
                    db.flush().expect_err("the slot's refused sync");
                    assert!(s.faults() > at, "{tag}: premise: a slot's sync refused");
                    s.fault(Box::new(|_, _| None));
                }
                let lost = s.lost_and_read();
                db.crash();
                let stood = names(&d);
                reached += usize::from(lost.iter().any(|(n, _)| stood.contains(n)));
                let mut db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
                assert_eq!(s.lost_and_read(), [], "{tag}: read as the device holds it");
                let took = (0..64)
                    .filter(|&i| !read_vec(&db, &k(i)).is_empty())
                    .count();
                assert!(took >= 60, "{tag}: the slot's: {took}");
                (64..70).for_each(|i| put(&mut db, i));
                db.sync().unwrap();
                s.cut_now();
                gone(db, &opts);
                s.restore(Mode::Drop);
                drop(s);
                let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: the cut: {e}"));
                for i in (0..took).chain(64..70) {
                    assert_eq!(read_vec(&db, &k(i)), [vec![i as u8; size]], "{tag}: {i}");
                }
                drop(db);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
    assert!(
        reached > 0,
        "premise: a file with lost pages stood at the kill"
    );
}

/// The first failure of a log's write or sync, the store ended and opened
/// again on a device that is well, two commits acknowledged, and the power
/// cut: the reopened store holds both, whatever the failure left of the
/// page they share with what was refused.
#[test]
fn commits_after_a_reopen_stand_whatever_a_failed_write_left_of_the_logs_page() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::Arc;
    let (mut fired, mut lost) = (0, Vec::new());
    for call in ["fdatasync", "pwritev"] {
        for policy in [SyncPolicy::Always, SyncPolicy::Explicit] {
            for crash in [false, true] {
                for size in [100usize, 9000] {
                    let tag = format!("{call} {policy:?} crash {crash} {size}");
                    let d = scratch("failed-page");
                    let s = cutfs::watch(&[&d]);
                    let o = Options {
                        sync: policy,
                        // No seal, whose segment would hold what the log lost.
                        seal_bytes: 1 << 20,
                        ..common::files(base())
                    };
                    let v = vec![b'v'; size];
                    let mut db = Db::create(&d, o.clone()).unwrap();
                    // Descending keys, which the log takes and no run does.
                    for k in ["k5", "k0"] {
                        db.put(k.as_bytes(), &v);
                        db.commit().unwrap();
                    }
                    db.sync().unwrap();
                    let hit = Arc::new(AtomicBool::new(false));
                    let h = hit.clone();
                    s.fault(Box::new(move |w, p| {
                        let log = p.file_name()?.to_string_lossy().starts_with("wal");
                        (w == call && log && !h.swap(true, SeqCst)).then_some(libc::EIO)
                    }));
                    db.put(b"k4", &v);
                    let (c, y) = (db.commit().is_err(), db.sync().is_err());
                    if hit.load(SeqCst) {
                        fired += 1;
                        assert!(c || y, "{tag}: a failure of the log's is told");
                    }
                    match crash {
                        true => db.crash(),
                        false => drop(db),
                    }
                    let mut db = Db::open(&d, o.clone()).unwrap();
                    for k in ["k3", "k2"] {
                        db.put(k.as_bytes(), &v);
                        db.commit().unwrap();
                        db.sync().unwrap();
                    }
                    s.cut_now();
                    drop(db);
                    s.restore(Mode::Drop);
                    let db = Db::open(&d, o).unwrap();
                    let gone: Vec<&str> = ["k0", "k2", "k3", "k5"]
                        .into_iter()
                        .filter(|k| read_vec(&db, k.as_bytes()) != [v.clone()])
                        .collect();
                    if !gone.is_empty() {
                        lost.push(format!("{tag}: {gone:?}"));
                    }
                    drop(db);
                    drop(s);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }
    assert!(fired > 0, "premise: a log's call failed");
    assert!(lost.is_empty(), "{lost:#?}");
}

/// An open that refuses leaves every file as it found it where the kernel
/// keeps the files' pages, which a sound store's open copies: a slot of a
/// newer release, a segment the slot names that is not there, a log file the
/// slot needs that is not there, one whose lost first sector its later pages
/// tell of. Every name, each file's inode and its bytes.
#[test]
fn a_refused_open_leaves_files_whose_pages_are_held_as_it_found_them() {
    use std::os::unix::fs::MetadataExt;
    for (form, o) in forms() {
        for harm in ["none", "newer", "segment", "log", "sector"] {
            let tag = format!("refused-held-{form}-{harm}");
            let d = scratch(&tag);
            let mut o = o.clone();
            if harm == "sector" {
                // The log past its first page, and no seal of it.
                o.seal_bytes = 1 << 20;
            }
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, o.clone()).unwrap();
            for b in 0..40u32 {
                for j in 0..20u32 {
                    let k = format!("k{:06}", (j * 7919 + b * 31) % 100_000);
                    db.put(k.as_bytes(), &[b as u8; 60]);
                }
                db.commit().unwrap();
            }
            db.flush().and_then(|()| db.settle()).unwrap();
            db.put(b"in the log", b"v");
            db.commit().unwrap();
            for i in (0..120u32).rev().filter(|_| harm == "sector") {
                db.put(format!("late{i:03}").as_bytes(), &[b'v'; 100]);
                db.commit().unwrap();
            }
            db.crash();
            let starts = |p: &[&str]| -> Vec<PathBuf> {
                let of = |n: &String| p.iter().any(|p| n.starts_with(p)) && !n.contains(".tmp");
                names(&d)
                    .into_iter()
                    .filter(of)
                    .map(|n| d.join(n))
                    .collect()
            };
            match harm {
                "newer" => {
                    for p in starts(&["manifest"]) {
                        let mut b = std::fs::read(&p).unwrap();
                        b[7] += 1;
                        std::fs::write(&p, b).unwrap();
                    }
                }
                "segment" if form.contains("one") => {
                    std::fs::remove_file(d.join("store.one")).unwrap()
                }
                "segment" => {
                    for p in starts(&["par-", "seg-", "pcs-", "x-"]) {
                        std::fs::remove_file(p).unwrap();
                    }
                }
                "log" => {
                    for p in starts(&["wal-"]) {
                        std::fs::remove_file(p).unwrap();
                    }
                }
                "sector" => {
                    for p in starts(&["wal-"]) {
                        lose_first_sector(&p);
                    }
                }
                _ => {}
            }
            let found = || -> Vec<(String, u64, Vec<u8>)> {
                names(&d)
                    .into_iter()
                    .map(|n| {
                        let p = d.join(&n);
                        let ino = std::fs::metadata(&p).unwrap().ino();
                        (n, ino, std::fs::read(&p).unwrap())
                    })
                    .collect()
            };
            let before = found();
            s.keep_pages();
            match Db::open(&d, o.clone()) {
                Ok(db) => {
                    assert_eq!(harm, "none", "{tag}: opened");
                    assert_eq!(read_vec(&db, b"in the log"), [b"v".to_vec()], "{tag}");
                    drop(db);
                    let made = |n: &str| {
                        let ino = |l: &[(String, u64, Vec<u8>)]| {
                            l.iter().find(|f| f.0.starts_with(n)).map(|f| f.1)
                        };
                        ino(&found()) != ino(&before)
                    };
                    assert!(made("manifest"), "{tag}: premise: a held file is copied");
                }
                Err(e) => {
                    assert_ne!(harm, "none", "{tag}: {e}");
                    let after = found();
                    let what = |l: &[(String, u64, Vec<u8>)]| -> Vec<(String, u64)> {
                        l.iter().map(|f| (f.0.clone(), f.1)).collect()
                    };
                    assert_eq!(what(&after), what(&before), "{tag}: {e}");
                    assert!(after == before, "{tag}: a file's bytes moved: {e}");
                }
            }
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A slot that reads otherwise once its held file is copied is not the slot
/// the open decided by: the open refuses, and the files it decided on stand
/// for the next. A device that took less of the copy than was written stands
/// for a kernel that let a page go between the read and the copy.
#[test]
fn a_held_slot_that_reads_otherwise_once_copied_is_refused() {
    for (form, o) in forms() {
        let d = scratch(&format!("held-otherwise-{form}"));
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, o.clone()).unwrap();
        for i in 0..50 {
            db.put(&key(i), &val(i));
            db.commit().unwrap();
        }
        db.flush().unwrap();
        db.crash();
        s.keep_pages();
        let hit = std::sync::Arc::new(std::sync::Mutex::new(false));
        let seen = hit.clone();
        s.before_sync(std::sync::Arc::new(move |_: &str, p: &Path| {
            if !p.to_string_lossy().ends_with("-held.tmp") {
                return;
            }
            let slot = std::fs::read(p).is_ok_and(|b| b.starts_with(b"SUPDBMA"));
            let mut hit = seen.lock().unwrap();
            if slot && !std::mem::replace(&mut *hit, true) {
                let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.set_len(9).unwrap();
            }
        }));
        let e = Db::open(&d, o.clone()).err().expect("the open refuses");
        assert!(*hit.lock().unwrap(), "{form}: premise: a slot's copy cut");
        assert!(e.to_string().contains("read otherwise"), "{form}: {e}");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run whose file has a name the store did not give it is copied before an
/// open finishes it. A copy that fails is not left behind; and a loss of the
/// run's own pages told to another party before the copy stands is the open's
/// to answer, which has a description from before it: the copy's sync says
/// nothing of the file it was read from.
#[test]
fn a_run_copied_by_an_open_leaves_no_part_and_answers_a_loss_of_its_file() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    use std::sync::Arc;
    for case in ["whole", "copy", "loss"] {
        let root = scratch(&format!("run-copied-{case}"));
        let (d, theirs) = (root.join("store"), root.join("theirs"));
        std::fs::create_dir_all(&d).unwrap();
        let opts = common::files(Options {
            direct_puts: true,
            ..every(u32::MAX)
        });
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..17 {
            db.put(format!("k{i:03}").as_bytes(), b"v");
        }
        db.commit().unwrap();
        db.crash();
        let run = names(&d)
            .into_iter()
            .find(|n| n.starts_with("direct-") && std::fs::metadata(d.join(n)).unwrap().len() > 0)
            .expect("premise: a run");
        let run = d.join(run);
        std::fs::hard_link(&run, &theirs).unwrap();
        let mine = Arc::new(AtomicBool::new(false));
        let party = mine.clone();
        s.fault(Box::new(move |w: &str, p: &Path| {
            let copy = case == "copy" && w.contains("sync") && named(p, "seal-");
            let lost = party.load(SeqCst) && named(p, "direct-");
            (copy || lost).then_some(libc::EIO)
        }));
        let told = Arc::new(AtomicU32::new(0));
        let (heard, of) = (told.clone(), run.clone());
        s.before_sync(Arc::new(move |_: &str, p: &Path| {
            if case == "loss" && named(p, "seal-") && !mine.swap(true, SeqCst) {
                let r = std::fs::File::open(&of).unwrap().sync_all();
                heard.fetch_add(u32::from(r.is_err()), SeqCst);
                mine.store(false, SeqCst);
            }
        }));
        let opened = Db::open(&d, opts);
        let copied = s.trail().iter().any(|t| t.contains("seal-"));
        assert!(copied, "{case}: premise: a copy is made");
        assert_eq!(told.load(SeqCst) > 0, case == "loss", "premise: told");
        match opened {
            Ok(db) => {
                assert_eq!(case, "whole", "opened");
                assert_eq!(read_vec(&db, b"k016"), [b"v".to_vec()]);
            }
            Err(e) => assert_ne!(case, "whole", "{e}"),
        }
        let left = names(&d).iter().any(|n| n.starts_with("seal-"));
        assert!(!left, "{case}: {:?}", names(&d));
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The first sector of the log file at `p` zeroed, as a page no sync covered
/// is lost, under later pages that name its commits as synced.
fn lose_first_sector(p: &Path) {
    let mut b = std::fs::read(p).unwrap();
    assert!(b.len() > 8192, "premise: pages past the first: {}", b.len());
    b[..512].fill(0);
    std::fs::write(p, b).unwrap();
}

/// A log that reads otherwise once its held file is copied is walked again,
/// and refused for what the copy says before the open removes a file, not
/// replayed by what the walk before it found.
#[test]
fn a_held_log_that_reads_otherwise_once_copied_is_walked_again() {
    for (form, mut o) in forms() {
        o.seal_bytes = 1 << 20;
        let d = scratch(&format!("held-log-otherwise-{form}"));
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, o.clone()).unwrap();
        for i in (0..90u32).rev() {
            db.put(format!("k{i:04}").as_bytes(), &[b'v'; 100]);
            db.commit().unwrap();
        }
        db.crash();
        // A file the open sweeps once it has decided, and a temp name, which
        // goes ahead of the copy that may need its room.
        let swept = d.join("spare-00009999");
        std::fs::write(&swept, b"left").unwrap();
        std::fs::write(d.join("compact-00009999.tmp"), b"left").unwrap();
        s.keep_pages();
        let hit = std::sync::Arc::new(std::sync::Mutex::new(false));
        let seen = hit.clone();
        s.before_sync(std::sync::Arc::new(move |_: &str, p: &Path| {
            if !p.to_string_lossy().ends_with("-held.tmp") {
                return;
            }
            let log = std::fs::read(p).is_ok_and(|b| b.len() > 8192);
            let mut hit = seen.lock().unwrap();
            if log && !std::mem::replace(&mut *hit, true) {
                lose_first_sector(p);
            }
        }));
        let e = Db::open(&d, o.clone()).err().expect("the open refuses");
        assert!(
            *hit.lock().unwrap(),
            "{form}: premise: the log's copy harmed"
        );
        assert!(e.to_string().contains("log"), "{form}: {e}");
        assert!(swept.exists(), "{form}: refused after its sweeps: {e}");
        assert!(
            e.to_string()
                .ends_with("nothing of the store's was removed"),
            "{form}: {e}"
        );
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A held log file is copied to a new one, and its guard is a name of the
/// file it was, without what is committed from here: the guard goes, and a
/// file that lost its name is not given back an older one's bytes.
#[test]
fn a_held_log_files_guard_goes_with_the_file_it_was_made_for() {
    use std::os::unix::fs::MetadataExt;
    for ((form, o), lost) in forms()
        .into_iter()
        .flat_map(|f| [(f.clone(), false), (f, true)])
    {
        let d = scratch(&format!("held-guard-{form}"));
        let mut db = Db::create(&d, o.clone()).unwrap();
        db.put(b"a", b"1");
        db.commit().unwrap();
        db.crash();
        let logs: Vec<String> = names(&d)
            .into_iter()
            .filter(|n| n.starts_with("wal-"))
            .collect();
        for n in &logs {
            std::fs::hard_link(d.join(n), d.join(format!("{n}.guard"))).unwrap();
        }
        // The mark of a directory failure the last life could not guard, which
        // has each log file guarded anew.
        if lost {
            std::fs::write(d.join("dir-lost"), b"").unwrap();
        }
        sync_dir(&d);
        let s = cutfs::watch(&[&d]);
        s.keep_pages();
        let ino = |n: &str| std::fs::metadata(d.join(n)).map(|m| m.ino()).ok();
        let was = ino(&logs[0]);
        let mut db = Db::open(&d, o.clone()).unwrap_or_else(|e| panic!("{form} {lost}: {e}"));
        assert_ne!(ino(&logs[0]), was, "{form}: premise: the file copied");
        assert!(!d.join("dir-lost").exists(), "{form}");
        for n in &logs {
            let guard = ino(&format!("{n}.guard"));
            assert!(guard.is_none() || guard == ino(n), "{form}: {n}");
        }
        db.put(b"b", b"2");
        db.commit().unwrap();
        db.crash();
        let db = Db::open(&d, o.clone()).unwrap();
        assert_eq!(read_vec(&db, b"b"), [b"2".to_vec()], "{form}");
        drop((db, s));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Under a cipher an ordered index's envelope is read by the piece, each
/// under its own tag, so one that is whole at its front and torn behind it
/// opens and stops the store at a scan, at this open and every one after.
/// None is left so: an open that finds an index missing makes it again
/// under the token of a segment a durable manifest names, and a cut before
/// each step of the life that does leaves a store that opens and scans to
/// every key.
#[test]
#[cfg(feature = "cipher")]
fn an_envelope_of_an_index_made_again_is_never_left_torn() {
    let key = |i: usize| format!("k{:06}", i * 7).into_bytes();
    const N: usize = 3000;
    let opts = cipher(Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(1 << 20),
        l0_trigger: 1000,
        direct_puts: false,
        ..common::files(base())
    });
    let index = |n: &String| n.starts_with("x-") && n.ends_with(".o");
    let made = scratch("torn-envelope-made");
    let mut db = Db::create(&made, opts.clone()).unwrap();
    for i in (0..N).rev() {
        db.put(&key(i), b"v");
    }
    db.commit().unwrap();
    db.flush().and_then(|()| db.settle()).unwrap();
    db.close().unwrap();
    let gone: Vec<String> = names(&made).into_iter().filter(index).collect();
    assert!(!gone.is_empty(), "premise: an index with an envelope");
    for n in &gone {
        assert!(std::fs::metadata(made.join(n)).unwrap().len() > 3 * 4096);
        std::fs::remove_file(made.join(n)).unwrap();
    }
    let life = |d: &Path| {
        let mut db = Db::open(d, opts.clone()).unwrap();
        db.put(b"z", b"z");
        let _ = db.commit();
        let _ = db.flush().and_then(|()| db.settle());
    };
    let copied = |d: &Path| {
        for n in names(&made) {
            std::fs::copy(made.join(&n), d.join(&n)).unwrap();
        }
    };
    let (mut steps, mut at, mut stood) = (u64::MAX, 0, 0);
    while at <= steps {
        for mode in std::iter::once(Mode::Drop).chain((0..8).map(|t| Mode::Tear(at * 131 + t))) {
            let tag = format!("before step {at}, {mode:?}");
            let d = scratch("torn-envelope");
            copied(&d);
            let s = cutfs::watch(&[&d]);
            if at == 0 {
                life(&d);
                steps = s.steps();
                let again = names(&d).iter().filter(|n| gone.contains(n)).count();
                assert_eq!(again, gone.len(), "premise: written again");
                drop(s);
                break;
            }
            s.cut_at(at);
            life(&d);
            s.cut_now();
            s.restore(mode);
            drop(s);
            // Past the header's page every sector is ciphertext.
            for n in names(&d).iter().filter(|n| gone.contains(n)) {
                let b = std::fs::read(d.join(n)).unwrap();
                let lost = |c: &[u8]| c.iter().all(|x| *x == 0);
                let torn = b.len() <= 4096 || b[4096..].chunks(512).any(lost);
                assert!(!torn, "{tag}: {n} has its name and not its bytes");
                stood += 1;
            }
            let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            for i in 0..N {
                let mut got = None;
                let r = db.scan(
                    &key(i),
                    1,
                    common::kv(&mut |k: &[u8], _: &[u8]| got = Some(k.to_vec())),
                );
                r.unwrap_or_else(|e| panic!("{tag}: the scan from key {i}: {e}"));
                assert_eq!(got, Some(key(i)), "{tag}: the scan from key {i}");
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
        at += 1;
    }
    assert!(stood > 0, "premise: a cut that left the envelope");
    let _ = std::fs::remove_dir_all(&made);
}

/// The same of every slot a seal, a merge, a promotion or a run's close
/// writes, and of every sync of a run's file, each failed in turn under the
/// policies whose commits no sync covers: what the open after the failure
/// answers with stands once its `sync` has returned, with nothing committed
/// between.
#[test]
fn every_slot_and_run_a_failed_sync_lost_is_not_taken_by_the_next_open() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    const N: usize = 300;
    let policies = [
        ("every", SyncPolicy::EveryN(1000)),
        ("explicit", SyncPolicy::Explicit),
    ];
    let mut failed = std::collections::BTreeMap::new();
    for (form, o) in forms() {
        for (policy, sync) in policies {
            for life in ["seal", "merge", "promotion", "run"] {
                let runs = life == "run";
                let opts = Options {
                    sync,
                    direct_ingest: runs,
                    direct_puts: runs,
                    promote: life == "promotion",
                    l0_trigger: if life == "merge" { 1 } else { 1000 },
                    ..o.clone()
                };
                for (file, kept) in [
                    ("manifest", false),
                    ("manifest", true),
                    ("direct-", false),
                    ("direct-", true),
                ] {
                    for nth in 0.. {
                        let tag = &format!("{form}-{policy}-{life}-{file}-{kept}-{nth}");
                        let d = scratch(&format!("lost-each-{tag}"));
                        let s = cutfs::watch(&[&d]);
                        let mut db = Db::create(&d, opts.clone()).unwrap();
                        let mut at = 0;
                        s.fault(Box::new(move |w: &str, p: &Path| {
                            let of = matches!(w, "fsync" | "fdatasync") && named(p, file);
                            at += usize::from(of);
                            (of && at == nth + 1).then_some(libc::EIO)
                        }));
                        let ordered = runs || life == "promotion";
                        let mut committed = 0;
                        let mut live = |db: &mut Db| -> supdb::Result<()> {
                            for part in 0..2 {
                                for j in 0..N / 2 {
                                    let j = if ordered { j } else { N / 2 - 1 - j };
                                    db.put(&key(part * N / 2 + j), &[7; 100]);
                                }
                                db.commit()?;
                                committed += N / 2;
                                db.flush()?;
                            }
                            db.settle()
                        };
                        let ended = live(&mut db);
                        let fired = s.faults() > 0;
                        if !fired {
                            ended.unwrap();
                            let did = match life {
                                "merge" => db.seal_waits().merges,
                                "promotion" => db.promotions().0,
                                _ => db.seal_waits().publishes,
                            };
                            assert!(did > 0, "{tag}: premise: a {life}");
                        } else {
                            *failed.entry((life, file)).or_insert(0) += 1;
                        }
                        drop(db);
                        if fired {
                            if kept {
                                s.keep_pages();
                            }
                            let mut db = Db::open(&d, opts.clone())
                                .unwrap_or_else(|e| panic!("{tag}: after the failure: {e}"));
                            let has = |db: &Db| -> Vec<usize> {
                                (0..N)
                                    .filter(|&i| read_vec(db, &key(i)) == [[7; 100]])
                                    .collect()
                            };
                            let answered = has(&db);
                            // A slot's failed sync loses no commit: each is
                            // in the log or in the segments besides.
                            if file == "manifest" {
                                assert!(answered.len() >= committed, "{tag}: every commit");
                            }
                            db.sync().unwrap();
                            s.cut_now();
                            drop(db);
                            s.restore(Mode::Drop);
                            let db = Db::open(&d, opts.clone())
                                .unwrap_or_else(|e| panic!("{tag}: after the cut: {e}"));
                            assert_eq!(has(&db), answered, "{tag}: what was answered stands");
                        }
                        drop(s);
                        let _ = std::fs::remove_dir_all(&d);
                        if !fired {
                            break;
                        }
                    }
                }
            }
        }
    }
    println!("{failed:?}");
    for life in ["seal", "merge", "promotion", "run"] {
        assert!(failed.contains_key(&(life, "manifest")), "premise: {life}");
    }
    assert!(failed.contains_key(&("run", "direct-")), "premise: a run's");
}

/// And of what an open leaves for the next open: the range a run was noted
/// by, whose sync failed in the open that took the run.
#[test]
fn an_open_after_a_failed_sync_makes_the_range_again() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    for kept in [false, true] {
        let tag = &format!("range-{kept}");
        let d = scratch(&format!("lost-{tag}"));
        let opts = Options {
            direct_ingest: true,
            direct_puts: true,
            seal_bytes: 1 << 20,
            ..common::files(base())
        };
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..400 {
            db.put(&key(i), &[7; 100]);
        }
        db.commit().unwrap();
        let mut armed = true;
        s.fault(Box::new(move |w: &str, p: &Path| {
            let hit = armed && w == "fdatasync" && named(p, "cov-");
            armed &= !hit;
            hit.then_some(libc::EIO)
        }));
        db.crash();
        assert!(
            Db::open(&d, opts.clone()).is_err(),
            "{tag}: the range's sync"
        );
        assert!(names(&d).iter().any(|n| n.starts_with("cov-")), "{tag}");
        // Another's, which no search for the range's run reads.
        std::fs::create_dir(d.join("direct-x.tmp")).unwrap();
        assert_eq!(s.faults(), 1, "{tag}: premise");
        if kept {
            s.keep_pages();
        }
        let steps = s.trail().len();
        let holds = |db: &Db| (0..400).all(|i| read_vec(db, &key(i)) == [[7; 100]]);
        let mut db = Db::open(&d, opts.clone()).expect(tag);
        assert!(holds(&db), "{tag}: after the failure");
        // Up to the first removal but a temp name's, which precedes a copy.
        let moved = |n: &str| {
            let to = format!("/{n}");
            let trail = s.trail();
            let ends = |l: &&String| l.contains("unlink") && !l.contains(".tmp");
            let mut opened = trail[steps..].iter().take_while(|l| !ends(l));
            opened.any(|l| l.contains("rename") && l.contains(&to))
        };
        assert_eq!(moved("manifest"), kept, "{tag}: premise: a file copied");
        db.sync().unwrap();
        s.cut_now();
        gone(db, &opts);
        s.restore(Mode::Drop);
        drop(s);
        let covs: Vec<String> = names(&d)
            .into_iter()
            .filter(|n| n.starts_with("cov-"))
            .collect();
        assert_eq!(covs.len(), 1, "{tag}: {covs:?}");
        let note = std::fs::read(d.join(&covs[0])).unwrap();
        assert!(note.ends_with(&key(0)), "{tag}: {note:?}");
        let db = Db::open(&d, opts.clone()).expect(tag);
        assert!(holds(&db), "{tag}: after the cut");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// And of a run the open finishes as a piece: each sync the open makes of
/// the run's file failed in turn, and of the piece's ordered index beside
/// it. The next open holds every commit, and so does the one after a cut.
#[test]
fn a_run_whose_finish_failed_its_sync_is_finished_again_from_the_device() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let opts = Options {
        direct_ingest: true,
        direct_puts: true,
        seal_bytes: 1 << 20,
        ..common::files(base())
    };
    for (file, kept) in [
        ("direct-", false),
        ("direct-", true),
        ("ord-", false),
        ("ord-", true),
    ] {
        let mut failed = 0;
        for nth in 0.. {
            let tag = &format!("{file}{kept}-{nth}");
            let d = scratch(&format!("lost-finish-{tag}"));
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            for i in 0..400 {
                db.put(&key(i), &[7; 100]);
            }
            db.commit().unwrap();
            db.crash();
            let mut at = 0;
            s.fault(Box::new(move |w: &str, p: &Path| {
                let of = matches!(w, "fsync" | "fdatasync") && named(p, file);
                at += usize::from(of);
                (of && at == nth + 1).then_some(libc::EIO)
            }));
            let first = Db::open(&d, opts.clone());
            if s.faults() == 0 {
                drop(first.expect(tag));
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
                break;
            }
            failed += 1;
            assert!(first.is_err(), "{tag}: the open answers the failure");
            if kept {
                s.keep_pages();
            }
            let holds = |db: &Db| (0..400).all(|i| read_vec(db, &key(i)) == [[7; 100]]);
            let mut db = Db::open(&d, opts.clone()).expect(tag);
            assert!(holds(&db), "{tag}: after the failure");
            db.sync().unwrap();
            s.cut_now();
            gone(db, &opts);
            s.restore(Mode::Drop);
            drop(s);
            let db = Db::open(&d, opts.clone()).expect(tag);
            assert!(holds(&db), "{tag}: after the cut");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
        assert!(failed > 0, "premise: a sync of {file} failed");
    }
}

/// A rotation that cannot rename the spare it took into place removes it, and the rotation made again goes on in a new file with
/// every acknowledged commit.
#[test]
fn a_rotation_that_fails_on_a_spare_leaves_no_spare() {
    let d = scratch("sparefail");
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, base()).unwrap();
    let before = s.faults();
    // The writer's rename of a spare into the log's place, and not the
    // segment work's of a log to a spare.
    let writer = std::thread::current().id();
    s.fault(Box::new(move |w, p| {
        let takes = w == "rename" && named(p, "spare-");
        (takes && std::thread::current().id() == writer).then_some(libc::ENOSPC)
    }));
    // Keys out of order, so that every commit takes the log and none a run
    // of ordered ingest.
    let mut model = std::collections::BTreeMap::new();
    let mut i = 0usize;
    let refused = 'fails: loop {
        for _ in 0..8 {
            let (k, v) = (key(i * 17 % 37), val(i));
            db.put(&k, &v);
            if let Err(e) = db.commit() {
                break 'fails Some(e);
            }
            model.insert(k, v);
            i += 1;
        }
        if let Err(e) = db.seal() {
            break Some(e);
        }
        db.settle().unwrap();
        if s.faults() > before || i > 4000 {
            break None;
        }
    };
    assert_eq!(s.faults(), before + 1, "premise: a recycle failed");
    let e = refused.expect("the rotation is answered");
    assert_eq!(e.raw_os_error(), Some(libc::ENOSPC), "{e}");
    let left: Vec<_> = names(&d)
        .into_iter()
        .filter(|n| n.starts_with("spare-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    s.fault(Box::new(|_, _| None));
    db.put(b"z", b"after");
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    drop(db);
    let db = Db::open(&d, base()).unwrap();
    for (k, v) in &model {
        assert_eq!(read_vec(&db, k), vec![v.clone()]);
    }
    assert_eq!(read_vec(&db, b"z"), vec![b"after".to_vec()]);
    drop((db, s));
    let _ = std::fs::remove_dir_all(&d);
}

/// The layer's own litmus: a call that changes names and is failed is not
/// made, whichever of its steps the fault is for, and answers the errno.
#[test]
fn a_faulted_link_or_rename_makes_no_name() {
    let d = scratch("litmus-names");
    std::fs::create_dir_all(&d).unwrap();
    let s = cutfs::watch(&[&d]);
    let (a, b) = (d.join("a"), d.join("b"));
    std::fs::write(&a, b"a").unwrap();
    // A link is a step of its new name, and a rename one of each of its two.
    for (what, path) in [
        ("link", "b"),
        ("rename", "a"),
        ("rename", "b"),
        ("unlink", "a"),
    ] {
        let mut armed = true;
        s.fault(Box::new(move |w, p| {
            if armed && w.contains(what) && named(p, path) {
                armed = false;
                return Some(libc::EMLINK);
            }
            None
        }));
        let before = s.faults();
        let call = || match what {
            "link" => std::fs::hard_link(&a, &b),
            "rename" => std::fs::rename(&a, &b),
            _ => std::fs::remove_file(&a),
        };
        let e = call().expect_err(what);
        assert_eq!(s.faults(), before + 1, "premise: {what} of {path} failed");
        assert_eq!(e.raw_os_error(), Some(libc::EMLINK), "{what}: {e}");
        assert!(a.exists() && !b.exists(), "{what} of {path} was made");
    }
    std::fs::hard_link(&a, &b).unwrap();
    assert!(b.exists(), "the call after it is made");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The layer's own litmus: a sync of one description beside a failed sync
/// of another description of the same file is before the failure on both
/// counts or after it on both. Parked at its ticket while the other fails,
/// the sync is owed the error; one that returns is one whose bytes a cut
/// keeps -- never the bytes lost with no error answered.
#[test]
fn a_sync_beside_another_descriptions_failure_is_before_it_or_after_it_on_both_counts() {
    use std::os::unix::fs::FileExt;
    let d = scratch("layer-owed-race");
    let f = d.join("file");
    std::fs::write(&f, vec![1u8; 4096]).unwrap();
    sync_dir(&d);
    std::fs::File::open(&f).unwrap().sync_all().unwrap();
    let s = cutfs::watch(&[&d]);
    let a = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
    let b = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
    a.write_all_at(&[2u8; 4096], 0).unwrap();
    let parked = std::sync::Arc::new(std::sync::Barrier::new(2));
    let release = std::sync::Arc::new(std::sync::Barrier::new(2));
    {
        let (parked, release) = (parked.clone(), release.clone());
        s.before_ticket(std::sync::Arc::new(move |w: &str, p: &Path| {
            if w == "fsync" && p.ends_with("file") {
                parked.wait();
                release.wait();
            }
        }));
    }
    s.fault(Box::new(|w: &str, p: &Path| {
        (w == "fdatasync" && p.ends_with("file")).then_some(libc::EIO)
    }));
    let synced = std::thread::spawn(move || a.sync_all().is_ok());
    parked.wait();
    assert!(
        b.sync_data().is_err(),
        "premise: the other description's sync fails"
    );
    release.wait();
    let returned = synced.join().unwrap();
    assert_eq!(s.faults(), 1, "premise: one failure");
    s.restore(Mode::Drop);
    drop(s);
    let kept = std::fs::read(&f).unwrap();
    assert!(
        !returned || kept == vec![2u8; 4096],
        "a sync after the failure returned and its bytes were lost"
    );
    assert!(
        !returned,
        "a sync parked past the failure is owed its error"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// The log's device errors (ROADMAP, "A log's device errors held on a
/// device that makes them"): its fdatasync failed at each of its calls.
#[test]
fn a_failed_sync_of_the_log_is_kept_and_the_store_reopens_to_what_returned() {
    let wal = |w: &str, p: &Path| w == "fdatasync" && named(p, "wal-");
    every_failed("fail-wal-always", base(), 24, wal);
    every_failed("fail-wal-every", every(3), 24, wal);
    every_failed("fail-wal-held", held(), 24, wal);
}

/// The same of a run of ordered ingest's file, by its writer and by its
/// helper thread, each seal's run left loose for the writer
/// (`every_failed_loose`): whether a seal's thread landed the run before
/// the writer looked was the threads' order, and under load a whole
/// history made one sync fewer than the failure it was asked for.
#[test]
fn a_failed_sync_of_a_run_is_kept_and_the_store_reopens_to_what_returned() {
    let run = |w: &str, p: &Path| w == "fdatasync" && named(p, "direct-");
    every_failed_loose("fail-run-always", base(), 24, run);
    every_failed_loose("fail-run-every", every(3), 24, run);
}

/// The same with the close of the run beside the writer's failing sync of
/// its file: a run closed loose by a seal is synced by the writer's next
/// due sync through its own open of the file (`LooseRun`, taken from the
/// file's making), and by its close on the segment work's thread through
/// the run writer's description. The close's fsync is held before its step
/// -- the one hold asked, before the run is closed -- and the writer's due
/// sync, made once the hold is occupied, fails; the failure ends the hold,
/// and the close, on a description open before the failure, is answered
/// the error. Per run length: one hold asked, occupied, ended by the
/// failure, one sync answered the error; the store keeps the failure, and
/// reopens, dropped and torn, to a prefix holding every promised commit.
/// Beside it the same failure with the close held by the engine's own seam
/// (`Db::hold_seal_sync`). Under `Always` a commit's own sync fails
/// before any close is handed (`fail-run-always`), so no close is beside it.
#[test]
fn a_failed_sync_of_a_run_beside_its_closes_sync_is_kept_and_the_store_reopens_to_what_returned() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    use std::sync::Arc;
    let opts = common::files(every(3));
    let deadline = std::time::Duration::from_secs(30);
    let mut fails = Vec::new();
    for (form, run_len) in [("layer", 1usize), ("layer", 2), ("seam", 1), ("seam", 2)] {
        for mode in [Mode::Drop, Mode::Tear(run_len as u64 * 977)] {
            let name = format!("fail-run-beside-{form}-{run_len}");
            let d = scratch(&name);
            let s = cutfs::watch(&[&d]);
            // SAFETY: gettid reads this thread's id.
            let writer = unsafe { libc::syscall(libc::SYS_gettid) };
            // A commit the store promised, in a segment before any call is
            // failed or held.
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.append(b"b0000", b"before");
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            // Each commit after it, in order, and whether it answered `Ok`.
            let mut commits: Vec<(String, &[u8], bool)> =
                vec![("b0000".into(), &b"before"[..], true)];
            let (asked, occupied, ended, made, closed) = (
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU64::new(0)),
            );
            let layer = form == "layer";
            {
                // The failure made once the layer has answered it, the
                // descriptions it owes recorded; and the close's sync
                // answered, what the counts are read after.
                let (closed, made) = (closed.clone(), made.clone());
                s.after_sync(Arc::new(
                    move |w: &str, p: &Path, e: Option<i32>, _fd: libc::c_int| {
                        if !named(p, "direct-") {
                            return;
                        }
                        // SAFETY: as above.
                        let mine = unsafe { libc::syscall(libc::SYS_gettid) } == writer;
                        if mine && w == "fdatasync" && e == Some(libc::EIO) {
                            made.store(true, SeqCst);
                        }
                        if !mine && w == "fsync" {
                            closed.fetch_add(1, SeqCst);
                        }
                    },
                ));
            }
            {
                let fired = Arc::new(AtomicBool::new(false));
                s.fault(Box::new(move |w, p| {
                    // SAFETY: as above.
                    let mine = unsafe { libc::syscall(libc::SYS_gettid) } == writer;
                    if mine && w == "fdatasync" && named(p, "direct-") && !fired.swap(true, SeqCst)
                    {
                        return Some(libc::EIO);
                    }
                    None
                }));
                if layer {
                    asked.fetch_add(1, SeqCst);
                    let (occupied, ended, made) = (occupied.clone(), ended.clone(), made.clone());
                    s.before_sync(Arc::new(move |w: &str, p: &Path| {
                        if !named(p, "direct-") {
                            return;
                        }
                        // SAFETY: as above.
                        let mine = unsafe { libc::syscall(libc::SYS_gettid) } == writer;
                        let t = std::time::Instant::now();
                        if !mine && w == "fsync" && occupied.fetch_add(1, SeqCst) == 0 {
                            while !made.load(SeqCst) && t.elapsed() < deadline {
                                std::thread::yield_now();
                            }
                            ended.fetch_add(u64::from(made.load(SeqCst)), SeqCst);
                        } else if mine && w == "fdatasync" && !made.load(SeqCst) {
                            // The failing call waits for the hold.
                            while occupied.load(SeqCst) == 0 && t.elapsed() < deadline {
                                std::thread::yield_now();
                            }
                        }
                    }));
                }
            }
            if !layer {
                db.hold_seal_sync(true);
            }
            for c in 0..run_len {
                db.append(format!("r{c:04}").as_bytes(), b"run");
                db.commit().unwrap();
                commits.push((format!("r{c:04}"), b"run", true));
            }
            db.seal().unwrap();
            // The writer's commits until its policy's sync is due, which
            // covers the loose run.
            let mut due = None;
            for c in 0..3 {
                db.append(format!("a{c:04}").as_bytes(), b"after");
                let r = db.commit();
                commits.push((format!("a{c:04}"), b"after", r.is_ok()));
                if made.load(SeqCst) && due.is_none() {
                    due = Some(r.is_ok());
                }
            }
            if !layer {
                assert_eq!(closed.load(SeqCst), 0, "{name}: the close's sync was held");
                db.hold_seal_sync(false);
            }
            let kept = (db.flush().is_err(), db.sync().is_err());
            // The flush answers the kept failure without waiting for the
            // close, which answers on its own thread: waited for by its
            // count, under a bound.
            let t = std::time::Instant::now();
            while closed.load(SeqCst) == 0 && t.elapsed() < deadline {
                std::thread::yield_now();
            }
            let trail = s.trail();
            let answered = trail.iter().filter(|l| l.contains("is owed errno")).count() as u64;
            if layer {
                let counts = (
                    asked.load(SeqCst),
                    occupied.load(SeqCst),
                    ended.load(SeqCst),
                    answered,
                );
                if counts != (1, 1, 1, 1) {
                    fails.push(format!(
                        "{name}, {mode:?}: asked, occupied, ended by the failure, answered: {counts:?}, the close's syncs answered {}\n  {}",
                        closed.load(SeqCst),
                        trail.join("\n  ")
                    ));
                }
            }
            if due != Some(false) || kept != (true, true) {
                fails.push(format!(
                    "{name}, {mode:?}: the due commit answered {due:?}, the flush and sync after {kept:?}"
                ));
            }
            s.cut_now();
            drop(db);
            s.restore(mode);
            drop(s);
            match Db::open(&d, opts.clone()) {
                Ok(back) => {
                    // Every commit with its value, a prefix of them in
                    // order, the promised one at least, and at most the
                    // first that failed.
                    let got: Vec<Vec<Vec<u8>>> = commits
                        .iter()
                        .map(|(k, _, _)| read_vec(&back, k.as_bytes()))
                        .collect();
                    let most = commits.iter().position(|c| !c.2).unwrap() + 1;
                    let prefix = (1..=most).any(|n| {
                        got.iter().zip(&commits).enumerate().all(|(i, (g, c))| {
                            if i < n {
                                *g == [c.1.to_vec()]
                            } else {
                                g.is_empty()
                            }
                        })
                    });
                    if !prefix {
                        fails.push(format!(
                            "{name}, {mode:?}: reopened as no prefix of {commits:?}: {got:?}"
                        ));
                    }
                }
                Err(e) => fails.push(format!("{name}, {mode:?}: the reopen: {e}")),
            }
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n\n"));
}

/// A seal's failed fsync: of its segment, and, in a history of its own,
/// each of the directory's once the store is made, a seal's behind its
/// landing among them.
#[test]
fn a_failed_sync_of_a_seal_is_kept_and_the_store_reopens_to_what_returned() {
    // A store of files: kept in one file, a seal's segment is no file of
    // its own to fail the sync of.
    every_failed("fail-seal", common::files(base()), 24, |w, p| {
        w == "fsync"
            && (named(p, "seal-") || named(p, "pcs-") || named(p, "seg-") || named(p, "par-"))
    });
    every_failed("fail-dir", common::files(base()), 24, |w, p| {
        w == "fsync" && p.is_dir()
    });
}

/// A device out of space at each write in turn of a seal's segments and of
/// their indexes, and of a manifest slot, of a store of separate files: kept,
/// as a failed sync of theirs is, and nothing a call promised is lost.
#[test]
fn a_full_device_at_a_write_of_a_seal_or_a_slot_is_kept() {
    let full = |name, hits| {
        every_failed_as(
            name,
            common::files(base()),
            24,
            libc::ENOSPC,
            hits,
            None,
            false,
        )
    };
    full("full-seal", |w, p| {
        // Asked first, of every write.
        writes_to(w)
            && !of_a_merge(p)
            && !on_a_merge()
            && ["seal-", "pcs-", "seg-", "ord-"]
                .iter()
                .any(|n| named(p, n))
    });
    full("full-slot", |w, p| writes_to(w) && named(p, "manifest"));
}

/// Whether the call writes a file's bytes, the layer's own steps aside.
fn writes_to(w: &str) -> bool {
    w.contains("write") && w != "writeback"
}

/// Whether this is a merge's thread: a seal's writes an index of the same
/// name.
fn on_a_merge() -> bool {
    common::panics::on().as_deref() == Some("supdb-merge")
}

/// Whether the file at `p`, one a write has just been made to, is an ordered
/// index of a merge's output: the segment work writes those of the merges a
/// call waits for behind their landings, on the thread that writes a
/// seal's. Told by the temp name the segment of the index's id was written
/// under last, so that it is asked of every write of a history.
fn of_a_merge(p: &Path) -> bool {
    static MADE: std::sync::Mutex<Vec<(std::path::PathBuf, bool)>> =
        std::sync::Mutex::new(Vec::new());
    let name = p.file_name().unwrap().to_string_lossy();
    let mut parts = name.split(['-', '.']);
    let (Some(kind), Some(id)) = (parts.next(), parts.next()) else {
        return false;
    };
    let of = p.with_file_name(id);
    let mut made = MADE.lock().unwrap();
    if ["seal", "direct", "compact"].contains(&kind) {
        made.retain(|(d, _)| *d != of);
        made.push((of, kind == "compact"));
        return false;
    }
    kind == "ord" && made.contains(&(of, true))
}

/// A device out of space at each write in turn of a merge's outputs, a
/// partition's or its index's: every commit and every seal goes on, the merge
/// is made again once there is room, by a flush that answers `Ok`, and a
/// power cut after it leaves every commit. A flush that merges answers the
/// refusal it waited for; one that leaves the merges to the background
/// (`partition_on_flush` off) answers none, and the settle after it may. An
/// index written behind the merge a flush waited for (`Options::ords_behind`)
/// puts nothing off and is told to nobody: the merge has landed, and its
/// index is read from memory.
#[test]
fn a_full_device_at_a_merges_write_leaves_the_merge_to_be_made_again() {
    for partition in [true, false] {
        full_at_a_merges_write("full-merge", true, partition);
        full_at_a_merges_write("full-merge-later", false, partition);
    }
}

/// Every write of a history's partitions refused in turn, or of their
/// indexes: apart, since how many indexes are written behind their merges
/// before the next merge replaces them is the background's timing, and the
/// last flush's always is.
fn full_at_a_merges_write(name: &str, partition_on_flush: bool, partition: bool) {
    const COMMITS: usize = 24;
    let opts = Options {
        partition_on_flush,
        ..common::files(base())
    };
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    let (mut met, mut answered) = (0, 0);
    // Of the writes refused, an index's behind its merge: the rest are the
    // merge's thread's.
    let behind = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    for k in 1.. {
        clear(&d);
        s.restore(Mode::Drop);
        let faults = s.faults();
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut left = k;
        let (late, was) = (
            behind.clone(),
            behind.load(std::sync::atomic::Ordering::Relaxed),
        );
        s.fault(Box::new(move |w, p| {
            if !writes_to(w) {
                return None;
            }
            // Asked of every write (`of_a_merge`).
            let index = of_a_merge(p);
            let hits = match partition {
                true => on_a_merge() && a_merges_partition(p),
                false => index,
            };
            if left == 0 || !hits {
                return None;
            }
            left -= 1;
            if left == 0 && !on_a_merge() {
                late.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            (left == 0).then_some(libc::ENOSPC)
        }));
        let mut full = 0;
        let mut told = |what: &str, r: supdb::Result<()>| {
            if let Err(e) = r {
                assert_eq!(
                    e.raw_os_error(),
                    Some(libc::ENOSPC),
                    "write {k}, {what}: {e}"
                );
                full += 1;
            }
        };
        for c in 0..COMMITS {
            write(&mut db, c);
            db.commit()
                .unwrap_or_else(|e| panic!("write {k}: commit {c}: {e}"));
            match c % 7 {
                3 => db
                    .seal()
                    .unwrap_or_else(|e| panic!("write {k}: a seal: {e}")),
                5 if partition_on_flush => told("a flush", db.flush()),
                5 => db
                    .flush()
                    .unwrap_or_else(|e| panic!("write {k}: a flush: {e}")),
                _ => (),
            }
        }
        match partition_on_flush {
            true => {
                told("a flush", db.flush());
                common::wait_for("the index behind the flush", || {
                    db.seal_waits().ords_owed == 0
                });
            }
            // Who waits for the merges here.
            false => {
                db.flush()
                    .unwrap_or_else(|e| panic!("write {k}: a flush: {e}"));
                told("a settle", db.settle());
            }
        }
        let hit = s.faults() - faults;
        assert!(hit <= 1, "write {k}: one write refused, and {hit} were");
        assert!(
            full <= hit,
            "write {k}: {hit} refused, and answered {full} times"
        );
        let late = behind.load(std::sync::atomic::Ordering::Relaxed) - was;
        assert_eq!(
            db.stats().merges_put_off,
            hit - late,
            "write {k}: counted, {late} behind its merge"
        );
        assert!(
            full <= hit - late,
            "write {k}: a landed merge's index is told"
        );
        db.flush()
            .unwrap_or_else(|e| panic!("write {k}: a flush with room again: {e}"));
        db.settle().unwrap();
        assert_eq!(db.levels().1, 0, "write {k}: every piece merged");
        s.cut_now();
        drop(db);
        s.restore(Mode::Drop);
        holds_a_prefix(&d, &opts, COMMITS, COMMITS).unwrap_or_else(|e| panic!("write {k}: {e}"));
        met += hit;
        answered += full;
        // The history that makes fewer such writes than `k`.
        if hit == 0 {
            break;
        }
    }
    let behind = behind.load(std::sync::atomic::Ordering::Relaxed);
    let what = if partition { "partition" } else { "index" };
    eprintln!(
        "{name}: {met} writes of a merge's {what} refused, {behind} behind a merge, \
         {answered} answered by a call"
    );
    let least = if partition { 4 } else { 1 };
    assert!(
        met >= least,
        "premise: a merge's writes were refused: {met}"
    );
    // A flush that waits for its merge writes the index behind it, and is
    // what a refused partition is told to. Off, whether the settle is what
    // meets one is the background's timing.
    if partition_on_flush {
        let (late, told) = if partition { (0, met) } else { (met, 0) };
        assert_eq!((behind, answered), (late, told), "{name}: {what}");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A write of a merge's outputs, a partition's or its index's.
fn an_output(w: &str, p: &std::path::Path) -> bool {
    writes_to(w) && (a_merges_partition(p) || named(p, "ord-"))
}

/// Whether a merge writes its partition at `p`: under the name it has until
/// it lands (`compact-`), and never under the partition's own.
fn a_merges_partition(p: &std::path::Path) -> bool {
    named(p, "compact-")
}

/// A store that leaves its merges to the background, each of a merge's calls
/// that `hits` names refused with `code`, and the first call of its commits that
/// answers: `None` once a merge was refused and `COMMITS` more were taken.
/// With it the merges put off since that first refusal, and the seconds.
fn refused_for_long(
    d: &std::path::Path,
    s: &cutfs::Session,
    code: i32,
    hits: impl Fn(&str, &std::path::Path) -> bool + Send + 'static,
    publish_in_background: bool,
) -> (Db, Option<supdb::Error>, u64, u64) {
    const COMMITS: usize = 400;
    let opts = Options {
        partition_on_flush: false,
        publish_in_background,
        ..common::files(base())
    };
    let mut db = Db::create(d, opts).unwrap();
    s.fault(Box::new(move |w, p| {
        (on_a_merge() && hits(w, p)).then_some(code)
    }));
    let faults = s.faults();
    let began = std::time::Instant::now();
    let mut c = 0;
    while s.faults() == faults {
        assert!(began.elapsed().as_secs() < 60, "premise: a merge writes");
        write(&mut db, c);
        if let Err(e) = db.commit() {
            return (db, Some(e), 0, 0);
        }
        c += 1;
    }
    let since = std::time::Instant::now();
    for c in c..c + COMMITS {
        write(&mut db, c);
        if let Err(e) = db.commit() {
            return (db, Some(e), 0, 0);
        }
    }
    let put_off = db.stats().merges_put_off;
    (db, None, put_off, since.elapsed().as_secs())
}

/// A device that stays full to every merge, a quota or the memory as well:
/// each commit is taken, the merges refused are counted with the reason, and
/// they are begun by the store's own clock and not by the commits. With room
/// again the store merges, and the reason is gone.
#[test]
fn a_device_that_stays_full_to_the_merges_is_not_asked_at_every_commit() {
    for code in [libc::ENOSPC, libc::EDQUOT, libc::ENOMEM] {
        let d = scratch(&format!("full-for-long-{code}"));
        let s = cutfs::watch(&[&d]);
        let (mut db, told, put_off, secs) = refused_for_long(&d, &s, code, an_output, true);
        assert!(told.is_none(), "{code}: a commit answered {told:?}");
        eprintln!("full-for-long {code}: {put_off} merges put off, {secs} s");
        assert!(put_off > 0, "{code}: a refused merge is counted");
        assert_eq!(db.stats().merge_put_off_for, Some(code));
        assert!(put_off <= 4 + 2 * secs, "{code}: {put_off} in {secs} s");
        s.fault(Box::new(|_, _| None));
        db.flush().unwrap();
        db.settle().unwrap();
        let after = db.stats();
        assert!(after.merges_put_off >= put_off, "the count only goes up");
        assert_eq!(after.merge_put_off_for, None, "a merge landed since");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A writer past the pieces its room allows waits for the merges to take them,
/// and for none behind one the device had no room for: that one lets it go,
/// though the next range's merge is in flight by then, to be refused as well.
/// Waited for one after another they kept a commit from returning for as long
/// as the device was full and a range was due.
#[test]
fn a_writer_past_its_pieces_goes_on_from_a_merge_that_found_no_room() {
    use std::sync::mpsc::RecvTimeoutError::Timeout;
    use std::time::Duration;
    let d = scratch("full-pieces");
    let s = cutfs::watch(&[&d]);
    // A room with nothing to spare, where a piece that stands is past the
    // allowance and takes the merges longer than any wait of a test's.
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_room(64 << 20, 64 << 20, 0);
    inject.set_room_piece(4 << 20);
    inject.set_piece_ns(u64::MAX - 1);
    let opts = Options {
        memory_budget: None,
        seal_bytes: 1 << 30,
        l0_trigger: 2,
        // One merge at a time, over one range of several.
        merge_parallel: 1,
        merge_parallel_quiet: 1,
        merge_bytes_cap: 1,
        zpages_inject: Some(inject),
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts).unwrap();
    let keys = || (0..200).map(|i| format!("key-{i:04}").into_bytes());
    let seal = |db: &mut Db, round: u8| {
        keys().for_each(|k| db.append(&k, &[round; 400]));
        db.commit().unwrap();
        db.seal().unwrap();
    };
    seal(&mut db, 0);
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 2, "premise: {} partitions", db.levels().0);
    // Every range due, and the first one's merge held at its start.
    db.hold_merge_start(true);
    (1..3).for_each(|round| seal(&mut db, round));
    common::wait_for("a merge, the seals landed", || {
        db.stats().merges_in_flight == 1
    });
    let hold = db.reader().unwrap();
    s.fault(Box::new(move |w, p| {
        (on_a_merge() && an_output(w, p)).then(|| {
            // The next range's merge stands where it begins.
            hold.hold_merge_starts_from_handle(true);
            libc::ENOSPC
        })
    }));
    let (h, parks) = (db.reader().unwrap(), db.wake_counts().room.0);
    // The writer's one way out its wake.
    h.set_wait_floor(Duration::from_secs(600));
    let (back, returned) = std::sync::mpsc::channel();
    let beside = std::thread::spawn(move || {
        common::wait_past("the writer's park for the pieces", parks, || {
            h.wake_counts().room.0
        });
        let mut held = Duration::from_secs(10);
        let mut more = 0;
        loop {
            h.hold_merge_starts_from_handle(false);
            if returned.recv_timeout(held) != Err(Timeout) {
                return more;
            }
            (more, held) = (more + 1, Duration::from_millis(50));
        }
    });
    seal(&mut db, 3);
    back.send(()).unwrap();
    assert_eq!(
        beside.join().unwrap(),
        0,
        "merges waited for past the first"
    );
    common::wait_for("the next range's merge", || {
        db.stats().merges_in_flight == 1
    });
    assert_eq!(db.stats().merges_put_off, 1, "premise: one was refused");
    s.fault(Box::new(|_, _| None));
    db.hold_merge_start(false);
    db.flush().unwrap();
    db.settle().unwrap();
    for k in keys() {
        let mut got = Vec::new();
        db.read_all(&k, common::vf(&mut |v: &[u8]| got.push(v[0])))
            .unwrap();
        assert_eq!(got, [0, 1, 2, 3]);
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A settle answers the merge it waits for that found no room, which the
/// flush before it began and did not wait for. The store has no thread of its
/// own here, so that nobody but the settle can be the one to join it.
#[test]
fn a_settle_answers_the_merge_it_waits_for_that_found_no_room() {
    let d = scratch("full-settle");
    let s = cutfs::watch(&[&d]);
    let (mut db, told, _, _) = refused_for_long(&d, &s, libc::ENOSPC, an_output, false);
    assert!(told.is_none(), "a commit answered {told:?}");
    db.flush().unwrap();
    let e = db.settle().expect_err("no room, and pieces to merge");
    assert_eq!(e.raw_os_error(), Some(libc::ENOSPC), "{e}");
    s.fault(Box::new(|_, _| None));
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.stats().merge_put_off_for, None, "a merge landed since");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A close that finds no room for a merge makes it again, under another name,
/// and tells of the one failure once, and of any other beside it: one that had
/// waited as the close began, or one the segment work leaves while a step of the
/// close is being made, which no step comes to. So where its flush waits for the
/// merge, and where its settle does, and where each write stands by itself.
#[test]
fn a_close_on_a_full_disk_tells_of_it_once() {
    const OTHER: &str = "another merge's failure";
    let stores = [(true, false), (true, true), (false, false)];
    let arms = stores.into_iter().flat_map(|(flush, by_write)| {
        ["no other", "before it", "meanwhile"].map(|other| (flush, by_write, other))
    });
    for (by_its_flush, by_write, other) in arms {
        let tag =
            format!("its flush waits for the merge: {by_its_flush}, by write: {by_write}, {other}");
        let d = scratch("full-close-once");
        let s = cutfs::watch(&[&d]);
        let (db, told) = if by_its_flush {
            let mut opts = common::files(base());
            if by_write {
                opts.sync = SyncPolicy::Unlogged;
                opts.atomicity = supdb::Atomicity::Write;
            }
            let mut db = Db::create(&d, opts).unwrap();
            s.fault(Box::new(|w, p| {
                (on_a_merge() && an_output(w, p)).then_some(libc::ENOSPC)
            }));
            let told = (0..40).find_map(|c| {
                write(&mut db, c);
                db.commit().err()
            });
            (db, told)
        } else {
            let (db, told, _, _) = refused_for_long(&d, &s, libc::ENOSPC, an_output, true);
            (db, told)
        };
        assert!(told.is_none(), "{tag}: a commit answered {told:?}");
        let mut leaves = None;
        match other {
            "before it" => db.put_segment_work_err(OTHER),
            "meanwhile" => leaves = Some(db.reader().unwrap()),
            _ => {}
        }
        s.fault(Box::new(move |w, p| {
            if !(on_a_merge() && an_output(w, p)) {
                return None;
            }
            if let Some(h) = leaves.take() {
                h.put_segment_work_err(OTHER);
            }
            Some(libc::ENOSPC)
        }));
        let before = s.faults();
        let e = db.close().expect_err("no room for its merge");
        let met = s.faults() - before;
        assert!(
            met > 1,
            "{tag}: premise: made again and refused again: {met}"
        );
        assert_eq!(e.raw_os_error(), Some(libc::ENOSPC), "{tag}: {e}");
        let told = |what: &str| e.to_string().matches(what).count();
        assert_eq!(told("os error 28"), 1, "{tag}: {e}");
        assert_eq!(told(OTHER), usize::from(other != "no other"), "{tag}: {e}");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A settle of the close that fails once is made again, and does not end the
/// close: the write refused before it, which the close met first, stays the
/// answer, and the merge that found no room is told beside it, the one the
/// close's flush began and its settle is the first to wait for.
#[test]
fn a_close_whose_settle_fails_once_goes_on_past_it() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    for background in [false, true] {
        let what = format!("a thread {background}");
        let d = scratch(&format!("full-close-settles-once-{background}"));
        let s = cutfs::watch(&[&d]);
        let (mut db, told, _, _) = refused_for_long(&d, &s, libc::ENOSPC, an_output, background);
        assert!(told.is_none(), "{what}: a commit answered {told:?}");
        // Room for every merge but the next.
        let (refused, one) = (s.faults(), AtomicBool::new(false));
        s.fault(Box::new(move |w, p| {
            (on_a_merge() && an_output(w, p) && !one.swap(true, SeqCst)).then_some(libc::ENOSPC)
        }));
        db.append(&vec![b'k'; supdb::MAX_KEY_LEN + 1], b"v");
        let e = db.close().expect_err("a refusal, and no room for a merge");
        assert_eq!(
            s.faults(),
            refused + 1,
            "{what}: premise: one merge refused"
        );
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {e}");
        let words = e.to_string();
        assert_eq!(words.matches("os error 28").count(), 1, "{what}: {words}");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A settle makes again a merge that was put off, though nobody waited for
/// it and no delete makes its range due, and answers it while there is no
/// room.
#[test]
fn a_settle_makes_again_a_merge_that_was_put_off() {
    for background in [true, false] {
        let d = scratch(&format!("full-again-{background}"));
        let s = cutfs::watch(&[&d]);
        let (mut db, told, _, _) = refused_for_long(&d, &s, libc::ENOSPC, an_output, background);
        assert!(told.is_none(), "a commit answered {told:?}");
        for _ in 0..2 {
            let e = db.settle().expect_err("no room");
            assert_eq!(e.raw_os_error(), Some(libc::ENOSPC), "{e}");
        }
        s.fault(Box::new(|_, _| None));
        db.settle().unwrap();
        assert_eq!(db.stats().merge_put_off_for, None, "{background}: landed");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A merge's sync that finds no room, as where a filesystem allocates late,
/// is a failed sync, which the store keeps, and no merge put off.
#[test]
fn a_merges_sync_that_finds_no_room_is_kept_and_not_put_off() {
    let d = scratch("full-sync");
    let s = cutfs::watch(&[&d]);
    let sync = |w: &str, _: &std::path::Path| w.contains("sync");
    let (mut db, told, _, _) = refused_for_long(&d, &s, libc::ENOSPC, sync, true);
    let e = told.expect("a commit answers it");
    assert!(e.to_string().contains("until it is reopened"), "{e}");
    let stats = db.stats();
    assert_eq!((stats.merges_put_off, stats.merge_put_off_for), (0, None));
    db.commit().expect_err("kept, and answered again");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge's write that fails for anything but room, of its partition or of
/// the index, is the next commit's to tell, and no merge put off.
#[test]
fn a_merges_failed_write_is_told_to_a_commit() {
    for partition in [true, false] {
        let d = scratch(&format!("merge-eio-{partition}"));
        let s = cutfs::watch(&[&d]);
        let hits = move |w: &str, p: &std::path::Path| {
            an_output(w, p) && a_merges_partition(p) == partition
        };
        let (db, told, _, _) = refused_for_long(&d, &s, libc::EIO, hits, true);
        let e = told.expect("a commit answers it");
        assert_eq!(e.raw_os_error(), Some(libc::EIO), "{partition}: {e}");
        let stats = db.stats();
        assert_eq!((stats.merges_put_off, stats.merge_put_off_for), (0, None));
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A seal over more partitions than it holds files open for syncs the
/// pieces it closes on the way as it does the rest: once it is settled a
/// power cut that leaves only what a sync covered takes none of them. And
/// a failed sync of one it closed on the way is answered, and named by no
/// manifest: the store opens past the cut to every commit all the same.
#[test]
fn a_seal_across_many_partitions_syncs_every_piece() {
    a_seal_across_many_partitions(false);
    a_seal_across_many_partitions(true);
}

fn a_seal_across_many_partitions(fails: bool) {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    const N: usize = 16_000;
    let d = scratch("seal-many");
    let opts = |l0_trigger| Options {
        seal_bytes: 64 << 20,
        l0_trigger,
        direct_ingest: false,
        ..common::files(base())
    };
    let key = |i: usize| format!("key {i:08}").into_bytes();
    let mut db = Db::create(&d, opts(2)).unwrap();
    for from in [0, 1] {
        for i in (from..N).step_by(2) {
            db.append(&key(i), &[7; 100]);
        }
        db.flush().unwrap();
        db.settle().unwrap();
    }
    db.close().unwrap();
    let s = cutfs::watch(&[&d]);
    let mut db = Db::open(&d, opts(1000)).unwrap();
    for i in (0..N).step_by(7) {
        db.put(&key(i), b"over");
    }
    db.commit().unwrap();
    let synced = std::sync::Arc::new(AtomicU64::new(0));
    let n = synced.clone();
    s.fault(Box::new(move |w, p| {
        let first = w == "fsync" && named(p, "pcs-") && n.fetch_add(1, SeqCst) == 0;
        (first && fails).then_some(libc::EIO)
    }));
    let sealed = db.seal().and_then(|()| db.settle());
    if fails {
        let e = sealed.expect_err("a seal over a piece's failed sync");
        assert_eq!(e.raw_os_error(), Some(libc::EIO), "{e}");
        assert_eq!(synced.load(SeqCst), 1, "no piece synced past the failure");
    } else {
        sealed.unwrap();
        let pieces = db.levels().1;
        assert!(pieces > 130, "premise: a seal of {pieces} pieces");
        assert_eq!(synced.load(SeqCst), pieces as u64, "a sync a piece");
    }
    db.crash();
    s.restore(Mode::Drop);
    let db = Db::open(&d, opts(1000)).unwrap();
    for i in 0..N {
        let mut got = Vec::new();
        db.read_all(&key(i), vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        let want: &[u8] = if i % 7 == 0 { b"over" } else { &[7; 100] };
        assert_eq!(got, [want], "key {i}");
    }
    drop((db, s));
    let _ = std::fs::remove_dir_all(&d);
}

/// The syncs an open makes, by the layer's count at the libc call: the
/// trail's lines of the open's steps that sync a file, and those that sync
/// the directory.
fn open_syncs(d: &Path, opts: &Options, s: &cutfs::Session) -> (Vec<String>, Vec<String>) {
    let from = s.trail().len();
    let db = Db::open(d, opts.clone()).unwrap();
    let trail: Vec<String> = s.trail().split_off(from);
    drop(db);
    // The log's files and the runs': the slots are synced as the open
    // found them, by design (`SlotChoice`).
    let file = trail
        .iter()
        .filter(|l| l.contains(" fdatasync ") || l.contains(" fsync "))
        .filter(|l| l.contains("/wal-") || l.contains("/spare-") || l.contains("/direct-"))
        .cloned()
        .collect();
    // The layer names a path as the kernel resolves it.
    let real = std::fs::canonicalize(d).unwrap();
    let dirs = trail
        .iter()
        .filter(|l| l.contains(" fsync ") && l.ends_with(&*real.to_string_lossy()))
        .cloned()
        .collect();
    (file, dirs)
}

/// A reopen with nothing to replay makes no fdatasync of the log's files
/// or a run's, counted at the libc call the engine's every
/// sync goes through, with no seam the open's path must remember to call:
/// after a close, and after a crash that a flush had left nothing to
/// replay.
#[test]
fn a_reopen_with_nothing_replayed_makes_no_fdatasync() {
    for (name, opts) in [
        ("reopen-always", base()),
        ("reopen-every", every(8)),
        ("reopen-held", held()),
    ] {
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for c in 0..5 {
            write(&mut db, c);
            db.commit().unwrap();
        }
        db.close().unwrap();
        let (files, _) = open_syncs(&d, &opts, &s);
        assert!(
            files.is_empty(),
            "{name}: an open after a close synced {files:?}"
        );
        let mut db = Db::open(&d, opts.clone()).unwrap();
        db.append(b"after", b"close");
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.crash();
        let (files, _) = open_syncs(&d, &opts, &s);
        assert!(
            files.is_empty(),
            "{name}: an open after a flushed crash synced {files:?}"
        );
        // The control: an open with a commit to replay does sync.
        let mut db = Db::open(&d, opts.clone()).unwrap();
        db.append(b"replayed", b"v");
        db.commit().unwrap();
        db.sync().unwrap();
        db.crash();
        let (files, _) = open_syncs(&d, &opts, &s);
        assert!(
            !files.is_empty(),
            "{name}: an open that replayed a commit synced nothing"
        );
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A history past a kill: `n` commits that no sync covers, the store
/// killed as a process is (its page cache kept, its threads ended), the
/// reopen, and `n` more commits with a sync every few. What the reopen
/// replayed is promised once it returns, under every policy. `open_dir` is the
/// flag a control's rule reads, set while the reopen runs, or after it.
/// A control's (`SETTLED_KILL`) seals before the kill only a group a later
/// commit follows, and settles: else its seals race the kill, and where they
/// land first the reopen replays nothing. It is cut as the call its rule was
/// in returns, the reopen or the first sync after it (`SKIP_AFTER`): by a
/// step's number, the steps of the store's own thread moved it past the few
/// between that return and the next sync of the log.
fn killed_history(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    n: usize,
    open_dir: &std::sync::atomic::AtomicBool,
) -> (usize, usize) {
    let settled = SETTLED_KILL.with(|k| k.get());
    let mut db = Db::create(d, opts.clone()).unwrap();
    let mut acked = 0;
    for c in 0..n {
        write(&mut db, c);
        db.commit().unwrap();
        if c % 4 == 3 && (!settled || c + 4 < n) {
            db.seal().unwrap();
        }
    }
    if settled {
        db.settle().unwrap();
    }
    db.crash();
    // The life after the kill, under its own policy where a test set one
    // (`REOPEN_AS`), and the window a control's rule reads: the reopen, or
    // what comes after it (`SKIP_AFTER`).
    let opts = &REOPEN_AS
        .with(|r| r.borrow().clone())
        .unwrap_or_else(|| opts.clone());
    let after = SKIP_AFTER.with(|a| a.get());
    open_dir.store(!after, std::sync::atomic::Ordering::SeqCst);
    let mut db = Db::open(d, opts.clone()).unwrap();
    open_dir.store(after, std::sync::atomic::Ordering::SeqCst);
    // The commits an open replayed are durable once it returns, whatever
    // the policy; those after it are promised as the policy promises them.
    let always = matches!(opts.sync, SyncPolicy::Always);
    // What the reopen holds is what the kill left it: every commit, but
    // for a held log's, whose batches the process held unwritten are gone
    // with it. The history goes on from there.
    let held = c_of(&db, n);
    REPLAYED.with(|r| r.set(held));
    let mut done = held;
    if !s.taken() {
        acked = done;
    }
    if settled && !after {
        s.cut_now();
    }
    for c in held..held + n {
        write(&mut db, c);
        db.commit().unwrap();
        done += 1;
        if always && !s.taken() {
            acked = done;
        }
        if c % 4 == 3 {
            db.sync().unwrap();
            if !s.taken() {
                acked = done;
            }
            if settled {
                s.cut_now();
            }
        }
    }
    s.cut_now();
    drop(db);
    (acked, done)
}

/// A sync of a directory.
fn a_dir_sync(w: &str, p: &Path) -> bool {
    w == "fsync" && std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

/// A sync of a log file.
fn a_log_sync(w: &str, p: &Path) -> bool {
    (w == "fdatasync" || w == "fsync") && named(p, "wal-")
}

/// The sync of a log file's copy, which a reopen makes under a temp name
/// where the kernel keeps the file's pages (`Db::copy_held`), and not a
/// slot's, made under the same name: known by its length, since a rule is
/// asked under the layer's lock and can read no file.
fn a_log_copys_sync(w: &str, p: &Path) -> bool {
    let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    let copy = named(p, "seal-held.tmp") || named(p, "x-held.tmp");
    let of = |n: &str| len(&p.with_file_name(n)) == len(p);
    w == "fsync" && copy && of("wal-00000000") && !of("manifest") && !of("manifest.alt")
}

/// Every step of a history past a kill cut, dropped and torn: every open
/// reads what was acknowledged, the reopen's replay among it.
fn every_step_past_a_kill(name: &str, opts: Options, n: usize) -> Vec<String> {
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    let open_dir = std::sync::atomic::AtomicBool::new(false);
    killed_history(&d, &opts, &s, n, &open_dir);
    let total = s.steps();
    s.restore(Mode::Drop);
    let mut fails = Vec::new();
    for at in 1..=total + 1 {
        for mode in [Mode::Drop, Mode::Tear(at * 31)] {
            clear(&d);
            s.restore(Mode::Drop);
            s.cut_at(at);
            let (acked, done) = killed_history(&d, &opts, &s, n, &open_dir);
            let cut = s.cut_step();
            s.restore(mode);
            if let Err(e) = holds_a_prefix(&d, &opts, acked, done) {
                fails.push(format!(
                    "{name}: cut before step {at} ({cut:?}), {mode:?}: {e}; {acked} promised"
                ));
            }
            if fails.len() >= 3 {
                break;
            }
        }
        if fails.len() >= 3 {
            break;
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    fails
}

/// A control's history past a kill (`SETTLED_KILL`), the syncs `rule` names
/// in its window taken as not made, and what its one cut lost of what was
/// promised, `None` where nothing. With the log's pages `kept` the reopen
/// copies the log and syncs the copy, whose sync `rule` names too; else the
/// kernel may keep them, as it does a page it is moving.
fn a_promise_past_a_kill_unsynced(
    name: &str,
    opts: &Options,
    n: usize,
    kept: bool,
    rule: fn(&str, &Path) -> bool,
) -> Option<String> {
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    let window = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = window.clone();
    s.skip(Box::new(move |w, p| {
        flag.load(std::sync::atomic::Ordering::SeqCst) && rule(w, p)
    }));
    if kept {
        s.keep_pages();
    }
    let (acked, done) = killed_history(&d, opts, &s, n, &window);
    let copied = |l: &String| l.contains(" rename ") && l.contains("-held.tmp");
    assert!(
        !kept || s.trail().iter().any(copied),
        "{name}: premise: the reopen copied what the kernel kept"
    );
    assert!(
        s.skipped() > 0,
        "{name}: premise: the control's rule took a sync as not made"
    );
    assert!(acked > 0, "{name}: premise: a promise before the cut");
    s.restore(Mode::Drop);
    let lost = holds_a_prefix(&d, opts, acked, done).err();
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    lost
}

/// Power cuts past a kill (ROADMAP, "A log's power cuts held on a device
/// that loses pages"): through the reopen, its replay, a sync, a seal and
/// the log's rotation, under each policy.
#[test]
fn every_step_past_a_kill_reopens_to_what_was_acknowledged() {
    for (name, opts) in [
        ("kill-every", every(u32::MAX)),
        ("kill-held", held()),
        ("kill-one", one(every(u32::MAX))),
    ] {
        let fails = every_step_past_a_kill(name, opts, 12);
        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }
}

/// A run of ordered ingest cut beside the log (ROADMAP, "A run's file cut
/// beside its log"): the histories' keys climb to the greatest and wrap,
/// so each holds runs and logged writes in turn, and the matrix's cuts
/// lose a run's name where no barrier covered it, its bytes where no sync
/// did, and the log's beside them; every reopen is a prefix holding what
/// was promised. Held to a count that some cut laid a state without a
/// run's file whose name the cut found.
#[test]
fn a_run_cut_beside_its_log_and_its_name_lost_reopens_to_what_returned() {
    LOST_RUNS.with(|c| c.set(0));
    every_step("cut-run-log", every(2), 24, 2);
    every_step("cut-run-log-held", held(), 24, 2);
    let lost = LOST_RUNS.with(|c| c.get());
    assert!(lost > 0, "no cut lost a run's name");
}

/// A spare log that a cut left holding a lost life of the log it becomes is
/// not read as that log. A life a cut takes back rotated the log into a
/// spare and wrote frames there, and the cut kept the spare's bytes and
/// lost its new name; the store reopened at the same point rotated the same
/// spare into the same log again, and a cut after the seal's barrier and
/// before the log's first sync lost the header the rotation wrote, laying
/// the lost life's frames under the log's own id. Where the lost life's
/// first frame was the next sequence they replayed as this history's, and
/// where it lay past it the open refused a gap. The store reopens holding
/// the commits of the life that returned, and none of the lost life's: in
/// the clear and under a cipher, of files and in one file, both ways.
#[test]
fn a_spare_holding_a_lost_lifes_log_is_not_read_as_the_log_it_becomes() {
    for (name, opts) in [
        ("spare-life", every(64)),
        ("spare-life-one", one(every(64))),
    ]
    .into_iter()
    .chain(ciphered([
        ("spare-life-cipher", every(64)),
        ("spare-life-one-cipher", one(every(64))),
    ])) {
        for past in [false, true] {
            lost_life_in_a_spare(&format!("{name}-{past}"), &opts, past);
        }
    }
}

/// The two cuts of `a_spare_holding_a_lost_lifes_log_is_not_read_as_the_log_it_becomes`,
/// built by hand: the lost life's frames at the next sequence, or `past` it
/// (its values shorter, so that its log rotates commits later).
fn lost_life_in_a_spare(name: &str, opts: &Options, past: bool) {
    let copy = |from: &Path, to: &str| {
        let to = scratch(&format!("{name}-{to}"));
        for n in names(from) {
            std::fs::copy(from.join(&n), to.join(&n)).unwrap();
        }
        to
    };
    // Life 0: committed, synced and sealed until a spare stands, keys out
    // of order so that every commit takes the log and none a run of
    // ordered ingest; ended as a crash ends it, since a close gives the
    // spares back. Each life after in a copy of its own, since a store
    // under a cipher that a crash ended stays held in the process.
    let start = scratch(name);
    let mut db = Db::create(&start, opts.clone()).unwrap();
    let mut i = 0usize;
    while !names(&start).iter().any(|n| n.starts_with("spare-")) {
        for _ in 0..8 {
            db.put(&key(i * 17 % 37), &val(i));
            db.commit().unwrap();
            i += 1;
        }
        db.sync().unwrap();
        db.seal().unwrap();
        assert!(i < 4000, "{name}: no spare after {i} commits");
    }
    db.crash();
    let life0 = copy(&start, "life0");
    let _ = std::fs::remove_dir_all(&start);
    let spares: Vec<String> = names(&life0)
        .into_iter()
        .filter(|n| n.starts_with("spare-"))
        .collect();
    let born = |d: &Path| -> Vec<String> {
        names(d)
            .into_iter()
            .filter(|n| n.starts_with("wal-") && !life0.join(n).exists())
            .collect()
    };
    // The lost life: commits until the log rotates, and frames after in
    // the log it made, marked `L` where life 1's have `v`; as long as life
    // 1's, so that the log rotates at the same commit, or shorter.
    let lost = |i: usize| {
        let mut v = if past {
            format!("v{i:06}-").into_bytes()
        } else {
            val(i)
        };
        v[0] = b'L';
        v
    };
    let lost_life = copy(&life0, "lost");
    let mut db = Db::open(&lost_life, opts.clone()).unwrap();
    let mut j = i;
    while born(&lost_life).is_empty() {
        db.put(&key(j * 17 % 37), &lost(j));
        db.commit().unwrap();
        j += 1;
        assert!(j < i + 4000, "{name}: no rotation");
    }
    for j in j..j + 8 {
        db.put(&key(j * 17 % 37), &lost(j));
        db.commit().unwrap();
    }
    db.sync().unwrap();
    db.crash();
    let log = born(&lost_life);
    assert_eq!(
        log.len(),
        1,
        "{name}: one log made: {:?}",
        names(&lost_life)
    );
    let log = log[0].clone();
    let future = std::fs::read(lost_life.join(&log)).unwrap();
    // The cut's state: life 0, its spare holding the lost life's log, as a
    // life that recycled the spare left it.
    let d = copy(&life0, "cut");
    let spare = d.join(&spares[0]);
    std::fs::write(&spare, &future).unwrap();
    std::fs::File::open(&spare).unwrap().sync_all().unwrap();
    sync_dir(&d);
    // Life 1, other values, to its own rotation into the same log; then a
    // seal, whose barrier makes the log's name durable and whose manifest
    // covers every commit before it, and a cut before any sync of the new
    // log.
    let s = cutfs::watch(&[&d]);
    let mut db = Db::open(&d, opts.clone()).unwrap();
    let mut j = i;
    while !names(&d).contains(&log) {
        db.put(&key(j * 17 % 37), &val(j));
        db.commit().unwrap();
        j += 1;
        assert!(j < i + 4000, "{name}: no rotation in life 1");
    }
    assert!(
        born(&d) == vec![log.clone()],
        "{name}: premise: the rotation made the same log again: {:?}",
        names(&d)
    );
    db.seal().unwrap();
    db.settle().unwrap();
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{name}: the open refused: {e}"));
    let r = db.reader().unwrap();
    // Every commit of life 1 a seal covered, and nothing of the lost life.
    let mut want: Vec<Vec<Vec<u8>>> = vec![Vec::new(); 37];
    for k in 0..j {
        want[k * 17 % 37] = vec![val(k)];
    }
    for (k, want) in want.iter().enumerate() {
        assert_eq!(
            &read_vec(&r, &key(k)),
            want,
            "{name}: key {k} holds life 1's last value"
        );
    }
    drop(r);
    db.close().unwrap();
    drop(s);
    for p in [&d, &life0, &lost_life] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// A log file the open finds before the live one is not recycled into the
/// log it becomes. A life a cut takes back found the file in the chain,
/// retired it at its first landing into the spare, rotated the log into it
/// under a later id and wrote frames there; the cut lost the renames and
/// kept the bytes under the file's old name, where the next open walks
/// none of them, the seed being another id's. The next life did the same,
/// and a cut after the seal's barrier and before the log's first sync lost
/// the header the rotation wrote, laying the lost life's frames under the
/// same log's id, which replayed them as this history's: in the fuzz, a
/// run of ordered ingest whose numbers the frames held refused the open,
/// and elsewhere commits no returned call made. The store reopens holding
/// the commits of the life that returned, and none of the lost life's: in
/// the clear and under a cipher, of files and in one file.
#[test]
fn a_log_found_before_the_live_one_holding_a_lost_lifes_log_is_not_recycled() {
    for (name, opts) in [
        ("found-life", every(64)),
        ("found-life-one", one(every(64))),
    ]
    .into_iter()
    .chain(ciphered([
        ("found-life-cipher", every(64)),
        ("found-life-one-cipher", one(every(64))),
    ])) {
        // Landed on the writer's thread: the two lives rotate the log at
        // the same commits.
        let opts = Options {
            upkeep: supdb::Upkeep::Inline,
            ..opts
        };
        lost_life_in_a_found_log(name, &opts);
    }
}

/// The cuts of `a_log_found_before_the_live_one_holding_a_lost_lifes_log_is_not_recycled`,
/// built by hand.
fn lost_life_in_a_found_log(name: &str, opts: &Options) {
    let copy = |from: &Path, to: &str| {
        let to = scratch(&format!("{name}-{to}"));
        for n in names(from) {
            std::fs::copy(from.join(&n), to.join(&n)).unwrap();
        }
        to
    };
    let logs = |d: &Path| -> Vec<String> {
        names(d)
            .into_iter()
            .filter(|n| n.starts_with("wal-") && !n.ends_with(".aside"))
            .collect()
    };
    // A commit of `v` at `i`, a key below the first commit's, so that
    // every commit takes the log and none a run of ordered ingest; and
    // whatever seal it started landed, so that a life retires and rotates
    // at the same commits however its seals' threads ran.
    let commits = |db: &mut Db, v: &dyn Fn(usize) -> Vec<u8>, i: usize| {
        db.put(&key(i * 17 % 36), &v(i));
        db.commit().unwrap();
        db.settle().unwrap();
        i + 1
    };
    // Life 0: committed, synced and sealed until a spare stands; ended as
    // a crash ends it. Then the cut that lost the spare's retirement: the
    // file back under its log's name, before the live one, every frame of
    // it below what the manifest covers.
    let start = scratch(name);
    let mut db = Db::create(&start, opts.clone()).unwrap();
    db.put(&key(36), &val(36));
    db.commit().unwrap();
    let mut i = 0;
    while !names(&start).iter().any(|n| n.starts_with("spare-")) {
        i = commits(&mut db, &val, i);
        db.sync().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert!(i < 4000, "{name}: no spare after {i} commits");
    }
    db.crash();
    let life0 = copy(&start, "life0");
    let _ = std::fs::remove_dir_all(&start);
    let spare = names(&life0)
        .into_iter()
        .find(|n| n.starts_with("spare-"))
        .unwrap();
    let found = spare.replacen("spare-", "wal-", 1);
    std::fs::rename(life0.join(&spare), life0.join(&found)).unwrap();
    sync_dir(&life0);
    assert!(
        logs(&life0).len() == 2 && logs(&life0)[0] == found,
        "{name}: premise: the open finds the file before the live one: {:?}",
        names(&life0)
    );
    // A life from life 0: commits of `v` until a landing has retired the
    // found file and the log has rotated after it: the log that rotation
    // made, which at the base took the found file as its spare, and the
    // next commit's number.
    let to_rotation = |d: &Path, db: &mut Db, v: &dyn Fn(usize) -> Vec<u8>| {
        let mut j = i;
        while d.join(&found).exists() {
            j = commits(db, v, j);
            assert!(j < i + 4000, "{name}: the found file never retired");
        }
        let before = logs(d);
        loop {
            if let Some(n) = logs(d).into_iter().find(|n| !before.contains(n)) {
                return (n, j);
            }
            j = commits(db, v, j);
            assert!(j < i + 4000, "{name}: no rotation after the retirement");
        }
    };
    // The lost life: to that rotation, and frames after in the log it
    // made, marked `L` where life 1's have `v`.
    let lost = |i: usize| {
        let mut v = val(i);
        v[0] = b'L';
        v
    };
    let lost_life = copy(&life0, "lost");
    let mut db = Db::open(&lost_life, opts.clone()).unwrap();
    let (log, j) = to_rotation(&lost_life, &mut db, &lost);
    for j in j..j + 8 {
        commits(&mut db, &lost, j);
    }
    db.sync().unwrap();
    db.crash();
    let future = std::fs::read(lost_life.join(&log)).unwrap();
    // The cut's state: life 0, its found file holding the lost life's log,
    // as a life that recycled the file left it.
    let d = copy(&life0, "cut");
    std::fs::write(d.join(&found), &future).unwrap();
    std::fs::File::open(d.join(&found))
        .unwrap()
        .sync_all()
        .unwrap();
    sync_dir(&d);
    // Life 1, other values, to its own rotation into the same log; then a
    // seal, whose barrier makes the log's name durable and whose
    // manifest covers every commit before it, and a cut before any sync of
    // the new log.
    let s = cutfs::watch(&[&d]);
    let mut db = Db::open(&d, opts.clone()).unwrap();
    let (again, j) = to_rotation(&d, &mut db, &val);
    assert_eq!(
        again, log,
        "{name}: premise: the rotation made the lost life's log again"
    );
    db.seal().unwrap();
    db.settle().unwrap();
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{name}: the open refused: {e}"));
    let r = db.reader().unwrap();
    // Every commit of life 1 a seal covered, and nothing of the lost life.
    let mut want: Vec<Vec<Vec<u8>>> = vec![Vec::new(); 37];
    want[36] = vec![val(36)];
    for k in 0..j {
        want[k * 17 % 36] = vec![val(k)];
    }
    for (k, want) in want.iter().enumerate() {
        assert_eq!(
            &read_vec(&r, &key(k)),
            want,
            "{name}: key {k} holds life 1's last value"
        );
    }
    drop(r);
    db.close().unwrap();
    drop(s);
    for p in [&d, &life0, &lost_life] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// A log the open finds past the end of history stays gone. An open that
/// ends the log at one file removes the files after it, which hold frames
/// of a life a cut took back; this life then writes its own frames at the
/// same sequences, and a cut that loses the removal must not bring the old
/// file back to be read after them.
#[test]
fn a_log_past_the_end_of_history_stays_gone() {
    // Life A's options, with seals small enough to rotate the log, and life
    // 1's: its own policy, its seals out of reach so that its frames stay
    // in the log the open kept.
    let held = |o: Options| Options {
        seal_bytes: 64 << 20,
        ..o
    };
    for (name, small, big) in [
        ("past-end", every(1 << 20), held(every(1 << 20))),
        (
            "past-end-one",
            one(every(1 << 20)),
            held(one(every(1 << 20))),
        ),
        ("past-end-always", every(1 << 20), held(base())),
        (
            "past-end-nospare",
            every(1 << 20),
            held(Options {
                run_spare: false,
                ..every(1 << 20)
            }),
        ),
    ] {
        let copy = |from: &Path, to: &str| {
            let to = scratch(&format!("{name}-{to}"));
            for n in names(from) {
                std::fs::copy(from.join(&n), to.join(&n)).unwrap();
            }
            to
        };
        // Life 0: a few commits, synced; crashed.
        let start = scratch(name);
        let mut db = Db::create(&start, big.clone()).unwrap();
        for i in 0..8 {
            db.put(&key(i * 17 % 37), &val(i));
            db.commit().unwrap();
        }
        db.sync().unwrap();
        db.crash();
        let life0 = copy(&start, "life0");
        let _ = std::fs::remove_dir_all(&start);
        let logs = |d: &Path| -> Vec<String> {
            names(d)
                .into_iter()
                .filter(|n| n.starts_with("wal-") && !n.ends_with(".aside"))
                .collect()
        };
        // Life A, which a cut takes back: commits, unsynced, until seals
        // have rotated the log twice, and more in the last log.
        let lost = |i: usize| {
            let mut v = val(i);
            v[0] = b'L';
            v
        };
        let a = copy(&life0, "a");
        let mut db = Db::open(&a, small.clone()).unwrap();
        // The rotations read off the engine's own count, not the
        // directory's logs: a seal begun after the first rotation lands
        // some commits before the second, and its landing renames life 0's
        // log to a spare, so a count of names that it beat bought a third
        // rotation. The seals' durable landings held as well, so that the
        // state is one shape whichever thread is ahead: no log retired, and
        // none of life A's recycled from a spare with a retiree's frames
        // past its tail.
        db.hold_seal_durable(true);
        let rotations = db.seal_waits().wal_rotations;
        let mut j = 8;
        while db.seal_waits().wal_rotations < rotations + 2 {
            db.put(&key(j * 17 % 37), &lost(j));
            db.commit().unwrap();
            j += 1;
            assert!(j < 4000, "{name}: no rotation");
        }
        let first = j;
        for j in j..j + 32 {
            db.put(&key(j * 17 % 37), &lost(j));
            db.commit().unwrap();
        }
        assert!(
            logs(&life0).iter().all(|n| a.join(n).exists()),
            "{name}: premise: no landing retired life 0's logs: {:?}",
            names(&a)
        );
        // The two logs life A made, as they stand before the crash.
        let later: Vec<(String, Vec<u8>)> = logs(&a)
            .into_iter()
            .filter(|n| !life0.join(n).exists())
            .map(|n| {
                let b = std::fs::read(a.join(&n)).unwrap();
                (n, b)
            })
            .collect();
        assert_eq!(
            later.len(),
            2,
            "{name}: two logs after two rotations: {:?}",
            names(&a)
                .iter()
                .map(|n| format!(
                    "{n} {}",
                    std::fs::metadata(a.join(n)).map_or(0, |m| m.len())
                ))
                .collect::<Vec<_>>()
        );
        db.hold_seal_durable(false);
        db.crash();
        // The cut's state: life 0's log, whose tail life A wrote lost, and
        // life A's two logs after it: the first begins past a gap under a
        // loose boundary, where the log ends, and the second lies past the
        // end of history.
        let state = copy(&life0, "state");
        for (n, b) in &later {
            std::fs::write(state.join(n), b).unwrap();
        }
        // Life 1 from that state, cut at each of its steps: the open
        // removes the log past the end, and commits of its own go past that
        // log's first sequence, synced. No reopen holds a value of life A's
        // or refuses, and once the sync returned it holds every commit.
        let d = scratch(&format!("{name}-cut"));
        let lay = || {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                std::fs::remove_file(e.path()).unwrap();
            }
            for n in names(&state) {
                std::fs::copy(state.join(&n), d.join(&n)).unwrap();
                std::fs::File::open(d.join(&n)).unwrap().sync_all().unwrap();
            }
            sync_dir(&d);
        };
        let mut want: Vec<Vec<Vec<u8>>> = vec![Vec::new(); 37];
        for k in 0..8 {
            want[k * 17 % 37] = vec![val(k)];
        }
        let life1 = |s: &cutfs::Session| -> bool {
            let mut db = Db::open(&d, big.clone()).unwrap();
            if !s.taken() {
                assert!(
                    names(&d).contains(&later[0].0) && !names(&d).contains(&later[1].0),
                    "{name}: premise: the open removed the log past the end: {:?}",
                    names(&d)
                );
            }
            for k in 8..first + 16 {
                db.put(&key(k * 17 % 37), &format!("w{k:06}").into_bytes());
                db.commit().unwrap();
            }
            db.sync().unwrap();
            let acked = !s.taken();
            drop(db);
            acked
        };
        let mut every = want.clone();
        for k in 8..first + 16 {
            every[k * 17 % 37] = vec![format!("w{k:06}").into_bytes()];
        }
        lay();
        let s = cutfs::watch(&[&d]);
        life1(&s);
        let total = s.steps();
        drop(s);
        for at in 1..=total + 1 {
            lay();
            let s = cutfs::watch(&[&d]);
            s.cut_at(at);
            let acked = life1(&s);
            let cut = s.cut_step();
            s.restore(Mode::Drop);
            let db = Db::open(&d, big.clone())
                .unwrap_or_else(|e| panic!("{name}: cut at {cut:?}: the open refused: {e}"));
            let r = db.reader().unwrap();
            for (k, every) in every.iter().enumerate() {
                let got = read_vec(&r, &key(k));
                assert!(
                    got.iter().all(|v| v[0] != b'L'),
                    "{name}: cut at {cut:?}: key {k} holds a value of life A"
                );
                if acked {
                    assert_eq!(&got, every, "{name}: cut at {cut:?}: key {k}");
                }
            }
            drop(r);
            db.close().unwrap();
            drop(s);
        }
        for p in [&d, &life0, &a, &state] {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

/// A run of ordered ingest the open finds holding no commit stays gone. A
/// crash left a run whose writes reached no marker; the open removes it,
/// and this life's commits take its numbers through the log, synced. A cut
/// that lost the removal brought the run back inside the log's frames,
/// where the next open refused the store (fuzz seed 1475): the removal is
/// behind a barrier before the open returns, and such a run, which holds no
/// number, is let go by the open that finds it.
#[test]
fn an_empty_run_the_open_removes_stays_gone() {
    let name = "empty-run";
    let opts = every(1 << 20);
    // Life 0: a run closed by a key below it and that key's commit through
    // the log, synced and sealed; then a run opened past them, crashed.
    let state = scratch(name);
    let mut db = Db::create(&state, opts.clone()).unwrap();
    db.append(b"m", b"run");
    db.commit().unwrap();
    db.put(b"a", b"log");
    db.commit().unwrap();
    db.sync().unwrap();
    db.flush().unwrap();
    for i in 0..16u32 {
        db.append(format!("z{i:04}").as_bytes(), &[b'L'; 64]);
        db.commit().unwrap();
    }
    db.sync().unwrap();
    db.crash();
    // The run cut back to its first page: its note stands and no marker,
    // the run the fuzz met (seed 1475). That it holds no commit is held
    // below: the open removes it and no write of it reads.
    let run: Vec<String> = names(&state)
        .into_iter()
        .filter(|n| n.starts_with("direct-"))
        .collect();
    assert_eq!(run.len(), 1, "premise: one run left: {:?}", names(&state));
    let run = run[0].clone();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(state.join(&run))
        .unwrap();
    assert!(
        f.metadata().unwrap().len() > 4096,
        "premise: the run wrote past its first page"
    );
    f.set_len(4096).unwrap();
    drop(f);
    let has_run = |d: &Path| names(d).contains(&run);
    let run_bytes = std::fs::read(state.join(&run)).unwrap();
    let saved = scratch(&format!("{name}-state"));
    for n in names(&state) {
        std::fs::copy(state.join(&n), saved.join(&n)).unwrap();
    }
    let _ = std::fs::remove_dir_all(&state);
    // Life 1 from that state, cut at each of its steps: the open removes the
    // run, and commits of its own through the log go past its start, synced.
    let d = scratch(&format!("{name}-cut"));
    let lay = || {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            std::fs::remove_file(e.path()).unwrap();
        }
        for n in names(&saved) {
            std::fs::copy(saved.join(&n), d.join(&n)).unwrap();
            std::fs::File::open(d.join(&n)).unwrap().sync_all().unwrap();
        }
        sync_dir(&d);
    };
    let n = 24usize;
    let life1 = |s: &cutfs::Session, opened: &mut u64| -> bool {
        let mut db = Db::open(&d, opts.clone()).unwrap();
        *opened = s.steps();
        if !s.taken() {
            assert!(
                !has_run(&d),
                "premise: the open removed the run: {:?}",
                names(&d)
            );
        }
        for k in 0..n {
            db.put(
                format!("b{k:04}").as_bytes(),
                &format!("w{k:04}").into_bytes(),
            );
            db.commit().unwrap();
        }
        db.sync().unwrap();
        let acked = !s.taken();
        drop(db);
        acked
    };
    let holds = |db: &Db, what: &str| {
        let r = db.reader().unwrap();
        assert_eq!(
            read_vec(&r, b"m"),
            vec![b"run".to_vec()],
            "{what}: life 0's run"
        );
        assert_eq!(
            read_vec(&r, b"a"),
            vec![b"log".to_vec()],
            "{what}: life 0's log"
        );
        for i in 0..64u32 {
            assert!(
                read_vec(&r, format!("z{i:04}").as_bytes()).is_empty(),
                "{what}: a write of the run no marker covered"
            );
        }
        for k in 0..n {
            assert_eq!(
                read_vec(&r, format!("b{k:04}").as_bytes()),
                vec![format!("w{k:04}").into_bytes()],
                "{what}: life 1's commit {k}"
            );
        }
    };
    lay();
    let s = cutfs::watch(&[&d]);
    let mut opened = 0;
    life1(&s, &mut opened);
    let total = s.steps();
    drop(s);
    assert!(
        opened > 0 && opened < total,
        "premise: life 1 writes past its open"
    );
    let mut past_open = 0;
    for at in 1..=total + 1 {
        lay();
        let s = cutfs::watch(&[&d]);
        s.cut_at(at);
        let acked = life1(&s, &mut opened);
        let cut = s.cut_step();
        s.restore(Mode::Drop);
        // A cut past the open's return keeps its removal.
        if at > opened {
            past_open += 1;
            assert!(
                !has_run(&d),
                "cut at {cut:?}, past the open's return: the run's removal was lost: {:?}",
                names(&d)
            );
        }
        let db = Db::open(&d, opts.clone())
            .unwrap_or_else(|e| panic!("cut at {cut:?}: the open refused: {e}"));
        if acked {
            holds(&db, &format!("cut at {cut:?}"));
        }
        db.close().unwrap();
        drop(s);
    }
    assert!(past_open > 0, "premise: some cut came past the open");
    // A store whose open removed the run without a barrier, as one before
    // this did, and a cut that lost the removal: the run is back inside the
    // log's frames, holding no number, and the open lets it go.
    lay();
    let mut db = Db::open(&d, opts.clone()).unwrap();
    for k in 0..n {
        db.put(
            format!("b{k:04}").as_bytes(),
            &format!("w{k:04}").into_bytes(),
        );
        db.commit().unwrap();
    }
    db.sync().unwrap();
    db.crash();
    std::fs::write(d.join(&run), &run_bytes).unwrap();
    let db = Db::open(&d, opts.clone())
        .unwrap_or_else(|e| panic!("the run brought back: the open refused: {e}"));
    assert!(!has_run(&d), "the run brought back stays: {:?}", names(&d));
    holds(&db, "the run brought back");
    db.close().unwrap();
    for p in [&d, &saved] {
        let _ = std::fs::remove_dir_all(p);
    }
}

// -- a reopen that writes, under a cipher ----------------------------------

/// Every file of `d` with its bytes, by name.
fn files_of(d: &Path) -> Vec<(String, Vec<u8>)> {
    names(d)
        .into_iter()
        .map(|n| {
            let b = std::fs::read(d.join(&n)).unwrap();
            (n, b)
        })
        .collect()
}

/// `d` made to hold exactly `files`, each synced and the names with them:
/// what the layer takes as on the device.
fn lay(d: &Path, files: &[(String, Vec<u8>)]) {
    use std::io::Write;
    for e in std::fs::read_dir(d).unwrap().flatten() {
        let _ = std::fs::remove_file(e.path());
    }
    for (n, b) in files {
        let mut f = std::fs::File::create(d.join(n)).unwrap();
        f.write_all(b).unwrap();
        f.sync_all().unwrap();
    }
    sync_dir(d);
}

/// A reopen of the store `found` is, and `n` commits past the `from` it
/// holds, with a sync every fourth: the commits a call that returned
/// before the cut promised, and the ones that returned at all.
#[cfg(feature = "cipher")]
fn reopened_history(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    from: usize,
    n: usize,
) -> (usize, usize) {
    let mut db = Db::open(d, opts.clone()).unwrap();
    let every = matches!(opts.sync, SyncPolicy::Always);
    let (mut acked, mut done) = (from, from);
    for c in from..from + n {
        write(&mut db, c);
        db.commit().unwrap();
        done += 1;
        if every && !s.taken() {
            acked = done;
        }
        if c == from + 1 && SEAL_IN_REOPEN.with(|v| v.get()) {
            db.seal().unwrap();
            db.settle().unwrap();
        }
        if c % 4 == 3 {
            db.sync().unwrap();
            if !s.taken() {
                acked = done;
            }
        }
    }
    s.cut_now();
    drop(db);
    (acked, done)
}

/// Every step of a reopen of the store `found` and of the commits past
/// it, cut, dropped and torn: every open after reads the `from` commits
/// the store held and what a call promised since. The calls the cuts
/// were taken before, each once.
#[cfg(feature = "cipher")]
fn every_step_of_a_reopen(
    name: &str,
    opts: &Options,
    found: &[(String, Vec<u8>)],
    from: usize,
    n: usize,
    laid: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Vec<String> {
    let cuts = every_named_step_of_a_reopen(name, opts, found, from, n, laid, None);
    assert!(cuts.len() > 10, "{name}: the reopen took {cuts:?}");
    cuts
}

/// As `every_step_of_a_reopen`, of the calls `named` takes alone where it is
/// given and of the layer's own steps where it is not (`cutfs`), whatever
/// calls of the store's other threads fall between them in one run and not in
/// the next: each of them is cut.
#[cfg(feature = "cipher")]
fn every_named_step_of_a_reopen(
    name: &str,
    opts: &Options,
    found: &[(String, Vec<u8>)],
    from: usize,
    n: usize,
    laid: &mut dyn FnMut(&Path) -> Result<(), String>,
    named: Option<fn(&str, &Path) -> bool>,
) -> Vec<String> {
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    if let Some(named) = named {
        s.count_only(Box::new(named));
    }
    lay(&d, found);
    s.restore(Mode::Drop);
    let before = s.steps();
    reopened_history(&d, opts, &s, from, n);
    let total = s.steps() - before;
    let mut cuts = Vec::new();
    let mut fails = Vec::new();
    for at in 1..=total + 1 {
        for mode in [Mode::Drop, Mode::Tear(at * 131), Mode::Tear(at * 131 + 1)] {
            s.restore(Mode::Drop);
            lay(&d, found);
            s.restore(Mode::Drop);
            s.cut_at(at);
            let (acked, done) = reopened_history(&d, opts, &s, from, n);
            let cut = s.cut_step();
            if mode == Mode::Drop {
                cuts.extend(cut.iter().map(|(_, what)| what.clone()));
            }
            s.restore(mode);
            let held = laid(&d).and_then(|()| holds_a_prefix(&d, opts, acked, done).map(|_| ()));
            if let Err(e) = held {
                fails.push(format!(
                    "{name}: cut before step {at} ({cut:?}), {mode:?}: {e}; {acked} promised"
                ));
            }
        }
        if fails.len() >= 3 {
            break;
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    assert!(fails.is_empty(), "{}", fails.join("\n"));
    cuts
}

/// A store under a cipher made and closed outside the layer, `n` commits
/// in it under `opts`: its files.
#[cfg(feature = "cipher")]
fn closed_store(name: &str, opts: &Options, n: usize) -> (PathBuf, Vec<(String, Vec<u8>)>) {
    let d = scratch(name);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0..n {
        write(&mut db, c);
        db.commit().unwrap();
        if c % 4 == 3 {
            db.seal().unwrap();
        }
    }
    drop(db);
    let files = files_of(&d);
    (d, files)
}

/// A range the deletes emptied given to the partition above it, or, where
/// it is the last, to the one below, cut before every step from the open
/// before the delete: whatever the cut, the store opens with the keys it
/// had or, once the delete's commit returned, without the deleted ones,
/// takes a commit and a flush, and then has no empty partition. In a store
/// of files, cuts are taken before the new name's link, the slot's write
/// that names it and the old name's removal.
#[test]
fn every_step_of_a_range_given_to_a_neighbour_holds_the_store() {
    let plain = [("files", base()), ("one", one(base()))];
    let coded = ciphered([("enc-files", base()), ("enc-one", one(base()))]);
    for (arm, opts) in plain.into_iter().chain(coded) {
        for last in [false, true] {
            // Each part of the store one table and one partition.
            let opts = Options {
                seal_bytes: 64 << 10,
                partition_bytes: Some(64 << 10),
                ..opts.clone()
            };
            given_ranges_cuts(&format!("give-{arm}-{last}"), &opts, last);
        }
    }
}

fn given_ranges_cuts(name: &str, opts: &Options, last: bool) {
    const N: usize = 600;
    let key = |i: usize| format!("key-{i:05}").into_bytes();
    let gone = if last { 400..N } else { 200..400 };
    let d = scratch(name);
    let found = {
        let off = Options {
            join_partitions: false,
            ..opts.clone()
        };
        let mut db = Db::create(&d, off).unwrap();
        for part in 0..3 {
            for i in part * 200..(part + 1) * 200 {
                db.append(&key(i), b"value");
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        assert_eq!(db.levels(), (3, 0), "{name}: premise");
        drop(db);
        files_of(&d)
    };
    let s = cutfs::watch(&[&d]);
    // Whether the delete's commit returned before the cut.
    let run = |s: &cutfs::Session| -> bool {
        let mut db = Db::open(&d, opts.clone()).unwrap();
        for i in gone.clone() {
            db.delete(&key(i));
        }
        db.commit().unwrap();
        let acked = !s.taken();
        db.flush().unwrap();
        let parts = db.partition_ranges();
        assert_eq!(parts.len(), 2, "{name}: premise: the range was given");
        s.cut_now();
        drop(db);
        acked
    };
    lay(&d, &found);
    s.restore(Mode::Drop);
    let before = s.steps();
    run(&s);
    let total = s.steps() - before;
    assert!(total > 10, "{name}: {total} steps");
    let mut cuts = Vec::new();
    for at in 1..=total + 1 {
        for mode in [Mode::Drop, Mode::Tear(at * 131)] {
            s.restore(Mode::Drop);
            lay(&d, &found);
            s.restore(Mode::Drop);
            s.cut_at(at);
            let acked = run(&s);
            let cut = s.cut_step();
            s.restore(mode);
            let what = format!("{name}: cut before step {at} ({cut:?}), {mode:?}");
            cuts.extend(cut.map(|c| c.1));
            let mut db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
            let held = |db: &Db| -> Vec<usize> {
                (0..N)
                    .filter(|&i| !read_vec(db, &key(i)).is_empty())
                    .collect()
            };
            let all: Vec<usize> = (0..N).collect();
            let without: Vec<usize> = all.iter().copied().filter(|i| !gone.contains(i)).collect();
            let got = held(&db);
            assert!(
                got == without || (!acked && got == all),
                "{what}: {} keys, the delete acknowledged {acked}",
                got.len()
            );
            db.append(b"key-99999", b"after");
            db.commit().unwrap();
            db.flush().unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(held(&db), got, "{what}: after a flush");
            let empty = db.partition_ranges().iter().filter(|p| p.keys == 0).count();
            assert_eq!(empty, 0, "{what}");
            drop(db);
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    eprintln!("{name}: {total} steps");
    if !opts.one_file && name.starts_with("give-files") {
        // The range given by a link of its partition's file, and the slot
        // that says so written: each with a cut before it.
        for (call, of) in [
            ("link ", "/par-"),
            ("pwrite", "/manifest"),
            ("unlink", "/par-"),
        ] {
            assert!(
                cuts.iter().any(|c| c.starts_with(call) && c.contains(of)),
                "{name}: no cut before a {call} of {of}: {cuts:?}"
            );
        }
    }
}

/// A settle that merges range after range, each due by its deletes, cut
/// before every step of the settle: whatever the cut, the store opens
/// without the deleted keys and with the rest, and a settle of it then
/// leaves no range due. Cuts are taken before the writes of its slots.
#[test]
fn every_step_of_a_settle_that_merges_what_deletes_made_due_holds_the_store() {
    let plain = [("files", base()), ("one", one(base()))];
    let coded = ciphered([("enc-files", base()), ("enc-one", one(base()))]);
    for (arm, opts) in plain.into_iter().chain(coded) {
        let opts = Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(64 << 10),
            // No range due by its count of pieces, and a merge a range.
            l0_trigger: 64,
            merge_bytes_cap: 1,
            merge_parallel: 1,
            merge_parallel_quiet: 0,
            join_partitions: false,
            ..opts
        };
        settled_cuts(&format!("dead-{arm}"), &opts);
    }
}

fn settled_cuts(name: &str, opts: &Options) {
    const N: usize = 400;
    let key = |i: usize| format!("key-{i:05}").into_bytes();
    let gone = |i: usize| !i.is_multiple_of(10);
    let d = scratch(name);
    let found = {
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for part in 0..2 {
            for i in part * 200..(part + 1) * 200 {
                db.append(&key(i), b"value");
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        assert_eq!(db.levels(), (2, 0), "{name}: premise");
        drop(db);
        files_of(&d)
    };
    let s = cutfs::watch(&[&d]);
    // Whether the deletes' commit returned before the cut, and the step the
    // settle began at.
    let run = |s: &cutfs::Session| -> (bool, usize) {
        let mut db = Db::open(&d, opts.clone()).unwrap();
        for i in (0..N).filter(|&i| gone(i)) {
            db.delete(&key(i));
        }
        db.commit().unwrap();
        let acked = !s.taken();
        let merges = db.seal_waits().merges;
        db.hold_merge_start(true);
        db.seal().unwrap();
        common::wait_for("a merge held at its start", || {
            db.stats().merges_in_flight == 1
        });
        let at = s.steps();
        db.hold_merge_start(false);
        db.settle().unwrap();
        assert_eq!(db.levels(), (2, 0), "{name}: premise: no piece left");
        let merged = db.seal_waits().merges - merges;
        assert_eq!(merged, 2, "{name}: premise: a merge a range");
        s.cut_now();
        drop(db);
        (acked, at as usize)
    };
    lay(&d, &found);
    s.restore(Mode::Drop);
    let before = s.steps();
    let (_, settle) = run(&s);
    let total = s.steps() - before;
    assert!(total > 10, "{name}: {total} steps");
    let settle = settle - before as usize;
    let mut slots = 0;
    for at in settle as u64..=total + 1 {
        for mode in [Mode::Drop, Mode::Tear(at * 131)] {
            s.restore(Mode::Drop);
            lay(&d, &found);
            s.restore(Mode::Drop);
            s.cut_at(at);
            let (acked, _) = run(&s);
            let cut = s.cut_step();
            s.restore(mode);
            let what = format!("{name}: cut before step {at} ({cut:?}), {mode:?}");
            if cut.is_some_and(|c| c.1.contains("manifest")) {
                slots += 1;
            }
            let mut db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
            let held = |db: &Db| -> Vec<usize> {
                (0..N)
                    .filter(|&i| !read_vec(db, &key(i)).is_empty())
                    .collect()
            };
            let all: Vec<usize> = (0..N).collect();
            let without: Vec<usize> = all.iter().copied().filter(|&i| !gone(i)).collect();
            let got = held(&db);
            assert!(
                got == without || (!acked && got == all),
                "{what}: {} keys, the deletes acknowledged {acked}",
                got.len()
            );
            // What the log replayed sealed, as it was before the cut.
            db.seal().unwrap_or_else(|e| panic!("{what}: {e}"));
            db.settle().unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(held(&db), got, "{what}: after a settle");
            assert_eq!(db.levels().1, 0, "{what}: a range still due");
            drop(db);
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    eprintln!("{name}: {total} steps, the settle from {settle}, {slots} cuts at a slot");
    assert!(slots > 0, "{name}: no cut before a slot of the settle's");
}

/// A store whose marker is of v0.1.0's layout has it written anew at its
/// first open (`supdb.cipher`, by a temp name, a sync, a rename and a sync
/// of the directory), after the open has decided the store is what it
/// reads. A power cut before any step of that open, or of the commits
/// after it, leaves a store that opens -- under the old marker or the new
/// -- with every commit it held and every one promised since. Held to a
/// count: cuts were taken before the temp name's write, its sync and its
/// rename.
#[test]
#[cfg(feature = "cipher")]
fn a_marker_written_anew_at_an_open_holds_the_store_at_every_cut() {
    let opts = cipher(base());
    let (fix, _) = closed_store("cut-marker-anew-made", &opts, 9);
    common::marker_as_v2(&fix, &common::Gcm::new(&[0x5a; 32]));
    let found = files_of(&fix);
    let version = |files: &[(String, Vec<u8>)]| {
        let m = &files.iter().find(|(n, _)| n == "supdb.cipher").unwrap().1;
        u32::from_le_bytes(m[8..12].try_into().unwrap())
    };
    assert_eq!(version(&found), 2, "the premise: v0.1.0's marker");
    // The premise: an open writes it anew.
    drop(Db::open(&fix, opts.clone()).unwrap());
    assert_eq!(version(&files_of(&fix)), 3, "the premise: written anew");
    let _ = std::fs::remove_dir_all(&fix);
    // A log file begun after the open is of this layout, which a build of
    // v0.1.0 would misread: none is on the device while the marker that
    // build reads still is.
    let bound = found
        .iter()
        .filter_map(|(n, _)| n.strip_prefix("wal-")?.parse::<u64>().ok())
        .max()
        .expect("the premise: a log file")
        + 1;
    let (mut anew, mut begun) = (0u64, 0u64);
    let mut laid = |d: &Path| {
        let files = files_of(d);
        let past = files
            .iter()
            .filter_map(|(n, _)| n.strip_prefix("wal-")?.parse::<u64>().ok())
            .any(|id| id >= bound);
        let v = version(&files);
        anew += u64::from(v == 3);
        begun += u64::from(past);
        if past && v != 3 {
            return Err(format!(
                "a log file past wal-{bound:08} beside a marker of version {v}"
            ));
        }
        Ok(())
    };
    let cuts = every_step_of_a_reopen("cut-marker-anew", &opts, &found, 9, 24, &mut laid);
    assert!(
        anew > 0 && begun > 0,
        "cuts that laid the marker anew, {anew}, and a log file begun after it, {begun}"
    );
    let of_marker = |call: &str, name: &str| {
        cuts.iter()
            .filter(|w| w.starts_with(call) && w.ends_with(name))
            .count()
    };
    let counts = [
        of_marker("write", "supdb.cipher.tmp"),
        of_marker("fsync", "supdb.cipher.tmp"),
        cuts.iter()
            .filter(|w| w.starts_with("rename") && w.contains("supdb.cipher"))
            .count(),
    ];
    println!(
        "cut-marker-anew: {} cuts, before the marker's write, sync and rename {counts:?}; \
         {anew} states with the marker anew, {begun} with a log file begun after it",
        cuts.len()
    );
    assert!(
        counts.iter().all(|&c| c > 0),
        "cuts before the marker's write, sync and rename: {counts:?} of {cuts:#?}"
    );
}

/// A log file with nothing in it but its header, whose link names a
/// history a power cut shortened, is begun again where the store goes on
/// (`Wal::open_append`): cut to nothing and given a header after the
/// history the walk ends at, in place. A power cut before any step of
/// that open, the two of the file's own among them, or of the commits
/// after it, leaves a store that opens with what it held and every commit
/// promised since: the file cut to nothing and no header is a log with
/// nothing in it. Held to a count: cuts were taken before the file's
/// truncation and before the write of its header.
#[cfg(feature = "cipher")]
#[test]
fn a_bare_log_file_begun_again_holds_the_store_at_every_cut() {
    let opts = Options {
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        wal_hold_bytes: 4 << 10,
        recycle_wal: false,
        direct_ingest: false,
        ..cipher(held())
    };
    // The state as the store stands with its log rotated and nothing of
    // it synced, and the power cut: each log file left its header and its
    // first page's.
    let fix = scratch("cut-bare-made");
    let mut db = Db::create(&fix, opts.clone()).unwrap();
    let logs = |d: &Path| -> Vec<String> {
        names(d)
            .into_iter()
            .filter(|n| n.starts_with("wal-"))
            .collect()
    };
    let mut c = 0;
    while logs(&fix).len() < 2 {
        assert!(c < 4000, "the premise: a rotation");
        write(&mut db, c);
        db.commit().unwrap();
        c += 1;
    }
    let mut found = files_of(&fix);
    drop(db);
    const BARE: usize = 108 + 16;
    let live = logs(&fix).pop().unwrap();
    for (n, b) in &mut found {
        if n.starts_with("wal-") {
            assert!(b.len() >= BARE, "the premise: {n} is a sealed log");
            b.truncate(BARE);
        }
    }
    // What the store holds after the cut: a prefix, which the commits of
    // the reopen go on from.
    lay(&fix, &found);
    let from = holds_a_prefix(&fix, &opts, 0, c).expect("the cut's store opens");
    let _ = std::fs::remove_dir_all(&fix);
    let cuts = every_step_of_a_reopen("cut-bare", &opts, &found, from, 24, &mut |_| Ok(()));
    let of_live = |call: &str| {
        cuts.iter()
            .filter(|w| w.starts_with(call) && w.ends_with(&live))
            .count()
    };
    let counts = [of_live("ftruncate"), of_live("write")];
    println!(
        "cut-bare: {} cuts from {from} commits held, before the bare file's truncation and \
         writes {counts:?}",
        cuts.len()
    );
    assert!(
        counts.iter().all(|&c| c > 0),
        "cuts before the bare file's truncation and its header's write: {counts:?} of {cuts:#?}"
    );
}

/// A store's files by name, as `files_of` reads them.
#[cfg(feature = "cipher")]
type Files = Vec<(String, Vec<u8>)>;

/// A store under a cipher whose live log holds a record that fails its
/// check -- its length gone, as a torn write leaves it, and its nonce one
/// no open drew, whose count names as its next the count of every later
/// life's second record -- in the middle of the commits the manifest
/// covers, with the rest of them and two past them behind it: its files,
/// laid as the device holds them, and the live log's name. Of the store
/// `holed_store` makes: `covered` commits, the first `seal_at` of them
/// sealed before the rest; the hole's record past the third.
#[cfg(feature = "cipher")]
fn holed_store(name: &str, opts: &Options, seal_at: &[usize], n: usize) -> (Files, usize, Files) {
    let d = scratch(&format!("{name}-made"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Each commit one record of the log: where it begins and ends.
    let mut records = Vec::new();
    // The manifest's slots as the first seal left them.
    let mut early = Vec::new();
    for c in 0..n {
        if seal_at.contains(&c) {
            db.seal().unwrap();
            db.settle().unwrap();
            if early.is_empty() {
                early = files_of(&d)
                    .into_iter()
                    .filter(|(n, _)| n.starts_with("manifest"))
                    .collect();
            }
        }
        let at = db.wal_durable().2;
        write(&mut db, c);
        db.commit().unwrap();
        records.push((at, db.wal_durable().2));
    }
    let log = db.wal_durable().0;
    drop(db);
    let name = log.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        name, "wal-00000000",
        "the premise: the live log is the first, not rotated under a cipher"
    );
    let mut found = files_of(&d);
    let _ = std::fs::remove_dir_all(&d);
    let bytes = &mut found.iter_mut().find(|(n, _)| *n == name).unwrap().1;
    // A record and the two around it, each whole in one page: its head is
    // its length, then its nonce, eight bytes and a count.
    let page = 4096u64;
    let one_page = |&(s, e): &(u64, u64)| s % page >= 16 && s / page == (e - 1) / page;
    let last = *seal_at.last().unwrap();
    let after = seal_at.len().checked_sub(2).map_or(0, |i| seal_at[i]);
    let i = (after.max(3)..last - 1)
        .find(|&i| records[i - 1..=i + 1].iter().all(one_page))
        .expect("the premise: three records whole in a page under the last seal");
    let word =
        |b: &[u8], at: u64| u32::from_le_bytes(b[at as usize..at as usize + 4].try_into().unwrap());
    for &(s, e) in &records[i - 1..=i + 1] {
        assert_eq!(
            u64::from(word(bytes, s)) + 4 + 12 + 16,
            e - s,
            "the premise: one record a commit"
        );
    }
    let s = records[i].0 as usize;
    bytes[s..s + 4].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
    bytes[s + 4..s + 12].copy_from_slice(&[0xa5; 8]);
    bytes[s + 12..s + 16].copy_from_slice(&0u32.to_le_bytes());
    (found, i, early)
}

/// The store `found` opened outside the layer, `n` commits made in it past
/// the `from` it holds and synced: its files after.
#[cfg(feature = "cipher")]
fn a_life_after(
    name: &str,
    opts: &Options,
    found: &[(String, Vec<u8>)],
    from: usize,
    n: usize,
) -> Vec<(String, Vec<u8>)> {
    let p = scratch(&format!("{name}-life"));
    for (f, b) in found {
        std::fs::write(p.join(f), b).unwrap();
    }
    let mut db = Db::open(&p, opts.clone()).unwrap();
    for c in from..from + n {
        write(&mut db, c);
        db.commit().unwrap();
    }
    db.sync().unwrap();
    drop(db);
    let files = files_of(&p);
    let _ = std::fs::remove_dir_all(&p);
    files
}

/// `found` laid and opened outside the layer: it holds `n` commits, those
/// behind the hole among them.
#[cfg(feature = "cipher")]
fn holds_past_the_hole(name: &str, opts: &Options, found: &[(String, Vec<u8>)], n: usize) {
    let p = scratch(&format!("{name}-premise"));
    for (f, b) in found {
        std::fs::write(p.join(f), b).unwrap();
    }
    holds_a_prefix(&p, opts, n, n).unwrap_or_else(|e| panic!("{name}: {e}"));
    let _ = std::fs::remove_dir_all(&p);
}

/// The cuts of a matrix before the calls named, each a count: writes to the
/// live log, its fdatasyncs, and writes to and fdatasyncs of a manifest
/// slot.
#[cfg(feature = "cipher")]
fn cut_counts(cuts: &[String]) -> [usize; 4] {
    let live = "/wal-";
    let of = |call: &str, name: &str| {
        cuts.iter()
            .filter(|w| w.starts_with(call) && w.contains(name))
            .count()
    };
    [
        of("write", live) + of("pwrite", live),
        of("fdatasync", live),
        of("write", "manifest") + of("pwrite", "manifest"),
        of("fdatasync", "manifest"),
    ]
}

/// A store under a cipher whose live log holds a hole in the middle of
/// the commits the manifest covers is opened: the walk begins at the place
/// the slot says, behind the hole, and the open appends after the last
/// record it reads there. A power cut before any
/// step of that open, or of the commits after it -- the life's records
/// past the hole among them, synced and not -- leaves a store that opens
/// with what it held and every commit promised since. Held to a count:
/// cuts were taken before the live log's writes and its syncs.
#[cfg(feature = "cipher")]
#[test]
fn a_reopen_past_a_hole_in_a_sealed_log_holds_the_store_at_every_cut() {
    const NAME: &str = "cut-past-a-hole";
    let opts = cipher(every(u32::MAX));
    let (found, _, _) = holed_store(NAME, &opts, &[12], 14);
    holds_past_the_hole(NAME, &opts, &found, 14);
    let cuts = every_step_of_a_reopen(NAME, &opts, &found, 14, 8, &mut |_| Ok(()));
    let counts = cut_counts(&cuts);
    println!(
        "{NAME}: {} cuts, before the live log's writes and fdatasyncs {:?}",
        cuts.len(),
        &counts[..2]
    );
    assert!(
        counts[..2].iter().all(|&c| c > 0),
        "cuts before the live log's writes and fdatasyncs: {counts:?} of {cuts:#?}"
    );
}

/// The store a life past a hole in its sealed log appended behind it and
/// synced, opened again: the walk begins at the place the slot says and
/// goes on into the records that life appended. A power cut before any step
/// of that open or of the commits after it, which tears this life's records
/// past the hole as well, leaves a store that opens with what it held and
/// every commit promised since.
#[cfg(feature = "cipher")]
#[test]
fn a_second_reopen_past_a_hole_holds_what_the_life_behind_it_synced_at_every_cut() {
    const NAME: &str = "cut-past-a-hole-again";
    let opts = cipher(every(u32::MAX));
    let (made, _, _) = holed_store(NAME, &opts, &[12], 14);
    let found = a_life_after(NAME, &opts, &made, 14, 6);
    holds_past_the_hole(NAME, &opts, &found, 20);
    let cuts = every_step_of_a_reopen(NAME, &opts, &found, 20, 8, &mut |_| Ok(()));
    let counts = cut_counts(&cuts);
    println!(
        "{NAME}: {} cuts, before the live log's writes and fdatasyncs {:?}",
        cuts.len(),
        &counts[..2]
    );
    assert!(
        counts[..2].iter().all(|&c| c > 0),
        "cuts before the live log's writes and fdatasyncs: {counts:?} of {cuts:#?}"
    );
}

/// The store a life past a hole appended behind it and synced, opened
/// again, and a seal and its publish in that life: a power cut before
/// any step of it -- the manifest slot's write, cut and torn, and its
/// fdatasync among them -- leaves a store that opens with what it held
/// and every commit promised since: the slot the open after takes is the
/// newest that checks, and its place is behind the hole. The slot is written
/// by another thread, beside the commits, so its own calls are cut once more
/// by name. Held to a count: cuts were taken before the slot's writes and the
/// fdatasync behind them, and not only before those the open makes of the
/// slots it finds.
#[cfg(feature = "cipher")]
#[test]
fn a_publish_after_a_reopen_past_a_hole_holds_the_store_at_every_cut() {
    const NAME: &str = "cut-past-a-hole-publish";
    let opts = cipher(every(u32::MAX));
    let (made, _, _) = holed_store(NAME, &opts, &[12], 14);
    let found = a_life_after(NAME, &opts, &made, 14, 6);
    SEAL_IN_REOPEN.with(|v| v.set(true));
    let mut laid = |_: &Path| Ok(());
    let cuts = every_step_of_a_reopen(NAME, &opts, &found, 20, 8, &mut laid);
    let slot = |call: &str, p: &Path| named(p, "manifest") && !call.starts_with("dropped");
    let slots = every_named_step_of_a_reopen(NAME, &opts, &found, 20, 8, &mut laid, Some(slot));
    SEAL_IN_REOPEN.with(|v| v.set(false));
    let written = |w: &String| w.starts_with("write") || w.starts_with("pwrite");
    let publish = &slots[slots.iter().position(written).unwrap_or(slots.len())..];
    let ([log, synced, ..], [.., wrote, named]) = (cut_counts(&cuts), cut_counts(publish));
    let counts = [log, synced, wrote, named];
    println!(
        "{NAME}: {} cuts and {} of the slot's alone, before the live log's writes and \
         fdatasyncs and the slot's {counts:?}",
        cuts.len(),
        slots.len()
    );
    assert!(
        counts.iter().all(|&c| c > 0),
        "cuts before the live log's writes and fdatasyncs and the slot's: {counts:?} of \
         {cuts:#?} and {slots:#?}"
    );
}

/// A store whose live log holds a hole under what its manifest covers,
/// which a life opened past, from the place its slot says, and appended
/// behind and synced, with its manifest's slots then put back, on the
/// device, to an earlier publish whose place is ahead of the hole: what
/// only damage to a synced slot leaves. From that place the walk ends at
/// the hole; the commits behind it -- the ones the later publish covered
/// and the ones the life synced -- are not cut
/// silently: the open is refused, in words that say a durable record is
/// missing, and the directory is left as it was found. And with one slot
/// damaged the open takes the other, the newest that checks, counted as a
/// fall back, and holds every commit.
#[cfg(feature = "cipher")]
#[test]
fn a_store_appended_past_a_hole_with_its_slots_put_back_is_refused() {
    const NAME: &str = "past-a-hole-slots-back";
    // No merge, which would remove the files the slot fallen back to names.
    let opts = cipher(Options {
        l0_trigger: 1 << 20,
        ..every(u32::MAX)
    });
    let (made, i, early) = holed_store(NAME, &opts, &[8, 16], 18);
    assert!(
        i >= 8 && early.len() == 2,
        "the premise: the hole above the first seal's floor, two slots from it: {i}, {}",
        early.len()
    );
    let found = a_life_after(NAME, &opts, &made, 18, 6);
    let p = scratch(&format!("{NAME}-open"));
    let lay_out = |files: &[(String, Vec<u8>)]| {
        for e in std::fs::read_dir(&p).unwrap().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        for (f, b) in files {
            std::fs::write(p.join(f), b).unwrap();
        }
    };
    // One slot damaged at a time: the other taken.
    for slot in ["manifest", "manifest.alt"] {
        let mut files = found.clone();
        let b = &mut files
            .iter_mut()
            .find(|(n, _)| n == slot)
            .expect("the premise: two slots")
            .1;
        let at = b.len() / 2;
        b[at] ^= 0x40;
        lay_out(&files);
        let db = Db::open(&p, opts.clone()).unwrap_or_else(|e| panic!("{slot} damaged: {e}"));
        assert!(
            db.slot_fell_back(),
            "{slot} damaged: the open took the other"
        );
        drop(db);
        holds_a_prefix(&p, &opts, 24, 24).unwrap_or_else(|e| panic!("{slot} damaged: {e}"));
    }
    // Both put back to the first seal's.
    let mut files: Vec<(String, Vec<u8>)> = found
        .iter()
        .filter(|(n, _)| !n.starts_with("manifest"))
        .cloned()
        .collect();
    files.extend(early.iter().cloned());
    lay_out(&files);
    let before = files_of(&p);
    let words = match Db::open(&p, opts.clone()) {
        Ok(db) => {
            drop(db);
            let held = holds_a_prefix(&p, &opts, 0, 24);
            panic!("the slots put back: the open went on, and holds {held:?}")
        }
        Err(e) => e.to_string(),
    };
    println!("{NAME}: the slots put back: {words}");
    assert!(
        words.contains("a durable record is missing")
            || words.contains("a durable commit is missing"),
        "the slots put back: {words}"
    );
    assert_eq!(
        files_of(&p),
        before,
        "the slots put back: the directory as it was found"
    );
    let _ = std::fs::remove_dir_all(&p);
}

/// A store under a cipher as a power cut leaves it past a loose rotation:
/// the first log file as its last sync left it, `k` commits in it, and the
/// file the rotation began as it stood, whose header's link is the tag of
/// a record the cut took and whose first frame lies past the gap. The
/// files, `k`, and the second log file's name.
#[cfg(feature = "cipher")]
fn ended_at_a_loose_boundary(
    name: &str,
    opts: &Options,
) -> (Vec<(String, Vec<u8>)>, usize, String) {
    let fix = scratch(name);
    let mut db = Db::create(&fix, opts.clone()).unwrap();
    // No landing moves the slot or retires a log under the state.
    db.hold_seal_durable(true);
    let logs = |d: &Path| -> Vec<String> {
        names(d)
            .into_iter()
            .filter(|n| n.starts_with("wal-"))
            .collect()
    };
    let commit = |db: &mut Db, c: usize| {
        write(db, c);
        db.commit().unwrap();
    };
    let k = 8;
    for c in 0..k {
        commit(&mut db, c);
    }
    db.sync().unwrap();
    let mut found = files_of(&fix);
    assert_eq!(logs(&fix).len(), 1, "the premise: one log file at the sync");
    let mut c = k;
    while logs(&fix).len() < 2 {
        assert!(c < 4000, "the premise: a rotation");
        commit(&mut db, c);
        c += 1;
    }
    for _ in 0..4 {
        commit(&mut db, c);
        c += 1;
    }
    let live = logs(&fix).pop().unwrap();
    let begun = std::fs::read(fix.join(&live)).unwrap();
    assert!(
        begun.len() > SEALED_BARE,
        "the premise: {live} holds records past its header"
    );
    found.push((live.clone(), begun));
    db.hold_seal_durable(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&fix);
    (found, k, live)
}

/// A sealed log file's header and its first page's.
#[cfg(feature = "cipher")]
const SEALED_BARE: usize = 108 + 16;

/// The options of the stores `ended_at_a_loose_boundary` makes: a log that
/// rotates by size with nothing of it synced but by the caller's word.
#[cfg(feature = "cipher")]
fn loose_rotations() -> Options {
    Options {
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        recycle_wal: false,
        direct_ingest: false,
        ..cipher(every(1 << 20))
    }
}

/// A log that ends at a loose boundary under a cipher -- the file before
/// the boundary lost its unsynced tail to a power cut, and the file the
/// rotation began holds frames past the gap -- is cut to its header and
/// gone on in. Its header's link is the tag of a record the device never
/// held, so the file is begun again after the history the walk ends at
/// (`Wal::open_append`), as a bare file is: what this life commits and
/// syncs in it is held to that history by the open after, and with the
/// link left as it stood that open refused the store, its synced commits
/// with it. Three lives, and then every step of the second cut: every
/// open after reads the commits the first sync covered and what a call
/// promised since. Held to a count: the file was begun again, and cuts
/// were taken before its truncation and before the write of its header.
#[test]
#[cfg(feature = "cipher")]
fn a_log_ended_at_a_loose_boundary_under_a_cipher_is_begun_again_after_what_the_walk_kept() {
    let opts = loose_rotations();
    let (found, k, live) = ended_at_a_loose_boundary("cut-ended-made", &opts);
    let head = |files: &[(String, Vec<u8>)]| -> Vec<u8> {
        let b = &files.iter().find(|(n, _)| *n == live).unwrap().1;
        // The header alone, less its first page's, which any open that
        // goes on in the file writes.
        b[..b.len().min(SEALED_BARE - 16)].to_vec()
    };
    // The second life: an open, which holds the first sync's commits and
    // none past the gap, commits of its own, a sync, and the power cut.
    let d = scratch("cut-ended-lives");
    let s = cutfs::watch(&[&d]);
    lay(&d, &found);
    s.restore(Mode::Drop);
    let mut db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(
        c_of(&db, k + 24),
        k,
        "the premise: the log ends at the boundary, at the {k} commits the sync covered"
    );
    for c in k..k + 4 {
        write(&mut db, c);
        db.commit().unwrap();
    }
    db.sync().unwrap();
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    assert_ne!(
        head(&files_of(&d)),
        head(&found),
        "the file the log ended at was begun again: its header is another"
    );
    // The third life.
    if let Err(e) = holds_a_prefix(&d, &opts, k + 4, k + 4) {
        panic!("the life after the one that went on in {live}: {e}");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    let cuts = every_step_of_a_reopen("cut-ended", &opts, &found, k, 24, &mut |_| Ok(()));
    let of_live = |call: &str| {
        cuts.iter()
            .filter(|w| w.starts_with(call) && w.ends_with(&live))
            .count()
    };
    let counts = [of_live("ftruncate"), of_live("write")];
    println!(
        "cut-ended: {} cuts from {k} commits held, before the ended file's truncation and \
         writes {counts:?}",
        cuts.len()
    );
    assert!(
        counts.iter().all(|&c| c > 0),
        "cuts before the ended file's truncation and its header's write: {counts:?} of {cuts:#?}"
    );
}

/// The same state, where the second life rotates the log before it writes
/// a record: a seal of the table the replay filled, which begins the next
/// file after the file the log ended at. That file's link is the history
/// the walk ended at too, with the seal's landing held, where the open
/// after walks both files, and with it landed, where the slot hands the
/// log on.
#[test]
#[cfg(feature = "cipher")]
fn a_log_ended_at_a_loose_boundary_under_a_cipher_and_rotated_at_once_opens_after() {
    let made = loose_rotations();
    let (found, k, live) = ended_at_a_loose_boundary("cut-ended-rot-made", &made);
    let opts = Options {
        seal_rotates_wal: true,
        ..made
    };
    for landed in [false, true] {
        let name = if landed { "landed" } else { "held" };
        let d = scratch(&format!("cut-ended-rot-{name}"));
        let s = cutfs::watch(&[&d]);
        lay(&d, &found);
        s.restore(Mode::Drop);
        let mut db = Db::open(&d, opts.clone()).unwrap();
        let rotations = db.seal_waits().wal_rotations;
        db.hold_seal_durable(!landed);
        db.seal().unwrap();
        if landed {
            db.settle().unwrap();
        }
        assert!(
            db.seal_waits().wal_rotations > rotations,
            "{name}: the premise: the seal rotated the log out of {live}"
        );
        for c in k..k + 4 {
            write(&mut db, c);
            db.commit().unwrap();
        }
        db.sync().unwrap();
        s.cut_now();
        db.hold_seal_durable(false);
        drop(db);
        s.restore(Mode::Drop);
        if let Err(e) = holds_a_prefix(&d, &opts, k + 4, k + 4) {
            panic!("{name}: the life after the one that rotated out of {live}: {e}");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store handed from one of the caller's keys to another
/// (`supdb::cipher_rewrap`) has its marker written again by a temp name, a
/// sync, a rename and a sync of the directory. Once the call has returned
/// the caller may destroy the old key, so the store opens under the new
/// one after a power cut at any time from then on; and a cut before any
/// step of the call leaves a store that opens under one key or the other,
/// with every commit it held.
#[test]
#[cfg(feature = "cipher")]
fn a_rewrap_cut_at_every_step_opens_under_one_key_and_one_that_returned_under_the_new() {
    let under = |seed: u8| Options {
        encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[seed; 32]),
            common::Gcm::new,
        )),
        ..base()
    };
    let key_of =
        |seed: u8| supdb::StoreCipher::new(common::Gcm::new(&[seed; 32]), common::Gcm::new);
    let (fix, found) = closed_store("cut-rewrap-made", &under(0x5a), 9);
    let _ = std::fs::remove_dir_all(&fix);
    let d = scratch("cut-rewrap");
    let s = cutfs::watch(&[&d]);
    lay(&d, &found);
    s.restore(Mode::Drop);
    let before = s.steps();
    supdb::cipher_rewrap(&d, &key_of(0x5a), &key_of(0x6b)).unwrap();
    let total = s.steps() - before;
    assert!(total >= 4, "the rewrap took {total} steps");
    let (mut old, mut new) = (0u64, 0u64);
    let mut fails = Vec::new();
    // A cut before each step, and one past the last, after the call
    // returned.
    for at in 1..=total + 1 {
        for mode in [Mode::Drop, Mode::Tear(at * 131), Mode::Tear(at * 131 + 1)] {
            s.restore(Mode::Drop);
            lay(&d, &found);
            s.restore(Mode::Drop);
            s.cut_at(at);
            supdb::cipher_rewrap(&d, &key_of(0x5a), &key_of(0x6b)).unwrap();
            let returned = !s.taken();
            s.cut_now();
            let cut = s.cut_step();
            s.restore(mode);
            let as_old = holds_a_prefix(&d, &under(0x5a), 9, 9);
            let as_new = holds_a_prefix(&d, &under(0x6b), 9, 9);
            old += u64::from(as_old.is_ok());
            new += u64::from(as_new.is_ok());
            match (&as_old, &as_new) {
                (Ok(_), Err(_)) if !returned => {}
                (Err(_), Ok(_)) => {}
                _ => fails.push(format!(
                    "cut before step {at} ({cut:?}), {mode:?}, the call returned: {returned}: \
                     under the old key {as_old:?}, under the new {as_new:?}"
                )),
            }
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    println!(
        "cut-rewrap: {total} steps; {old} states opened under the old key, {new} under the new"
    );
    assert!(fails.is_empty(), "{}", fails.join("\n"));
    assert!(old > 0 && new > 0, "states under each key: {old}, {new}");
}

// -- an open makes durable what it replays ----------------------------------

/// `o` with no run of ordered ingest: every commit goes to the log, and a
/// reopen has frames to replay and no run to take.
fn no_runs(o: Options) -> Options {
    Options {
        direct_ingest: false,
        ..o
    }
}

/// `o` with a held log that writes what it holds once that passes a
/// kilobyte (`Options::wal_hold_bytes`), unsynced: a kill leaves frames of
/// it in the page cache for the reopen to replay.
fn spilling(o: Options) -> Options {
    Options {
        wal_hold_bytes: 1 << 10,
        ..o
    }
}

/// The shapes of `test`, each in a process of its own: this binary run
/// again for that one test with the shape's name in the environment, where
/// the test runs `one` of it and nothing else. A crashed store's
/// descriptors are forgotten open (`Db::crash`), and a matrix of kills at
/// every step holds a thousand of them a shape: twelve shapes in this
/// process, beside the binary's other kills, stood at 19,884 of the 20,000
/// a process is given here, counted in `/proc/<pid>/fd`, and a test beside
/// them met "Too many open files".
fn each_in_a_process_of_its_own(test: &str, shapes: &[String], one: impl Fn(&str)) {
    const SHAPE: &str = "SUPDB_POWER_SHAPE";
    if let Ok(shape) = std::env::var(SHAPE) {
        assert!(shapes.contains(&shape), "{test}: no shape {shape}");
        return one(&shape);
    }
    for shape in shapes {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--nocapture", "--test-threads=1"])
            .env(SHAPE, shape)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{test}, {shape}:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // The premise: the process ran the test, and that shape of it.
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            said.contains("1 passed") && said.contains(&format!("shape {shape} held")),
            "{test}, {shape}: the process ran something else:\n{said}"
        );
    }
}

/// The shapes of a store written under a policy that promises a commit at
/// a sync, each reopened under that policy and under `Always`.
fn kill_shapes(of: &[(&str, Options)]) -> Vec<(String, Options, bool)> {
    of.iter()
        .flat_map(|(name, opts)| {
            [false, true].map(|always| {
                let name = format!("{name}{}", if always { "-always" } else { "" });
                (name, opts.clone(), always)
            })
        })
        .collect()
}

/// What an open replayed is promised once it returns. The
/// frames a killed process left are read back out of the page cache: under
/// `SyncPolicy::Always`, where a handle reads as committed only what is
/// durable, and under the others alike, the open syncs each log file it
/// replayed a frame of, and the directory, before it returns. With no run of ordered ingest to take -- the keys' order in the
/// clear, and any store under a cipher, whose runs are memory files -- a
/// power cut at every step of the reopen and of the commits after it
/// leaves a store that holds what was promised: a store written under a
/// policy that syncs nothing or holds its log, in files and in one file,
/// reopened under the same policy and under `Always`.
#[test]
fn a_reopen_past_a_kill_with_no_run_to_take_holds_what_its_policy_promised() {
    let shapes = kill_shapes(
        &[
            ("kill-log-every", no_runs(every(u32::MAX))),
            ("kill-log-held", no_runs(spilling(held()))),
            ("kill-log-one", one(no_runs(every(u32::MAX)))),
        ]
        .into_iter()
        .chain(ciphered([
            ("kill-cipher-every", every(u32::MAX)),
            ("kill-cipher-held", spilling(held())),
            ("kill-cipher-one", one(every(u32::MAX))),
        ]))
        .collect::<Vec<_>>(),
    );
    let names: Vec<String> = shapes.iter().map(|s| s.0.clone()).collect();
    each_in_a_process_of_its_own(
        "a_reopen_past_a_kill_with_no_run_to_take_holds_what_its_policy_promised",
        &names,
        |shape| {
            let (name, opts, always) = shapes.iter().find(|s| s.0 == shape).unwrap().clone();
            REOPEN_AS.with(|r| {
                *r.borrow_mut() = always.then(|| Options {
                    sync: SyncPolicy::Always,
                    ..opts.clone()
                })
            });
            let fails = every_step_past_a_kill(&name, opts, 12);
            REOPEN_AS.with(|r| *r.borrow_mut() = None);
            assert!(fails.is_empty(), "{}", fails.join("\n"));
            let replayed = REPLAYED.with(|r| r.get());
            assert!(replayed > 0, "{name}: premise: the reopen replayed commits");
            println!("shape {name} held");
        },
    );
}

/// The controls, each at a place a sync is made: the reopen's own syncs of
/// the log taken as not made, under every policy, and under one that syncs
/// at a `sync` the log's syncs after the reopen, lose what was promised at
/// a cut, in the clear and under a cipher; and where the kernel keeps the
/// log's pages, whose copy the reopen syncs, with that sync taken out too.
#[test]
fn a_reopen_past_a_kill_without_the_logs_sync_where_its_policy_puts_it_fails_the_cut() {
    let shapes = kill_shapes(
        &[("kill-log-nosync", no_runs(every(u32::MAX)))]
            .into_iter()
            .chain(ciphered([("kill-cipher-nosync", every(u32::MAX))]))
            .collect::<Vec<_>>(),
    );
    let names: Vec<String> = shapes.iter().map(|s| s.0.clone()).collect();
    each_in_a_process_of_its_own(
        "a_reopen_past_a_kill_without_the_logs_sync_where_its_policy_puts_it_fails_the_cut",
        &names,
        |shape| {
            let (name, opts, always) = shapes.iter().find(|s| s.0 == shape).unwrap().clone();
            REOPEN_AS.with(|r| {
                *r.borrow_mut() = always.then(|| Options {
                    sync: SyncPolicy::Always,
                    ..opts.clone()
                })
            });
            SETTLED_KILL.with(|k| k.set(true));
            let rule = |w: &str, p: &Path| a_log_sync(w, p) || a_log_copys_sync(w, p);
            for (after, kept) in [(false, false), (false, true), (true, false), (true, true)] {
                if after && always {
                    continue;
                }
                SKIP_AFTER.with(|a| a.set(after));
                let lost = a_promise_past_a_kill_unsynced(&name, &opts, 12, kept, rule);
                assert!(
                    lost.is_some(),
                    "{name}: the log's syncs taken out lost nothing, after the reopen: {after}, \
                     the pages kept: {kept}"
                );
            }
            REOPEN_AS.with(|r| *r.borrow_mut() = None);
            SKIP_AFTER.with(|a| a.set(false));
            SETTLED_KILL.with(|k| k.set(false));
            println!("shape {name} held");
        },
    );
}

/// This thread's id, as the layer's trail says it.
fn this_thread() -> String {
    // SAFETY: a call that reads nothing of ours.
    format!(" t{} ", unsafe { libc::gettid() })
}

/// Whether this thread is one an open made and joins.
fn an_opens_own() -> bool {
    common::panics::on().as_deref() == Some("supdb-open")
}

/// The syncs of the log's files and of the directory in `trail` that
/// this thread made: the segment work's, on its own thread, are its own.
fn log_and_dir_syncs(trail: &[String], d: &Path) -> (usize, usize) {
    log_and_dir_syncs_by(&[this_thread()], trail, d)
}

/// `log_and_dir_syncs` of the threads `by`.
fn log_and_dir_syncs_by(by: &[String], trail: &[String], d: &Path) -> (usize, usize) {
    let mine = || trail.iter().filter(|l| by.iter().any(|t| l.contains(t)));
    // The layer names a path as the kernel resolves it.
    let real = std::fs::canonicalize(d).unwrap();
    let logs = mine()
        .filter(|l| (l.contains(" fdatasync ") || l.contains(" fsync ")) && l.contains("/wal-"))
        .count();
    let dirs = mine()
        .filter(|l| l.contains(" fsync ") && l.ends_with(&*real.to_string_lossy()))
        .count();
    (logs, dirs)
}

/// The cuts of a log file in `trail` that a sync of the file is right
/// behind: an open cuts so what stands behind the last record it keeps. A
/// file of a bare header begun again is cut to nothing and owes none.
fn log_cuts_synced(trail: &[String]) -> usize {
    let of = |l: &str, call| Some(l.split_once(call)?.1.to_string());
    let cut = |w: &&[String]| {
        let cut = of(&w[0], " ftruncate ").filter(|p| p.contains("/wal-"));
        cut.is_some() && cut == of(&w[1], " fdatasync ")
    };
    trail.windows(2).filter(cut).count()
}

/// The mappings a crashed store (`Db::crash`) left of the files in `d` taken
/// away, as a dead process's go with it: an open gives back the pages of what
/// it reads, and copies and syncs a file whose pages a mapping holds
/// (`vault::drop_pages`), which is no sync of what it replays. How many
/// there were.
fn unmap_the_dead(d: &Path) -> usize {
    let under = format!("{}/", std::fs::canonicalize(d).unwrap().display());
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let theirs = maps
        .lines()
        .filter(|l| common::maps_path(l).is_some_and(|p| p.starts_with(&under)));
    theirs
        .map(|l| {
            let (a, b) = l.split(' ').next().unwrap().split_once('-').unwrap();
            let [a, b] = [a, b].map(|x| usize::from_str_radix(x, 16).unwrap());
            // SAFETY: a mapping of the crashed store's, of which nothing
            // runs and nothing is ever dropped.
            assert_eq!(unsafe { libc::munmap(a as *mut libc::c_void, b - a) }, 0);
        })
        .count()
}

/// What an open syncs of the log, counted at the libc call and read beside
/// the open's own record (`Db::open_synced_files`). After a close, which
/// left nothing to replay: nothing. After a kill that left commits in the
/// log and nothing else for the open to act on, under every policy: each
/// log file the open replayed a frame of and the directory, and nothing at
/// the first `sync` after it. Of a log longer than a page, on a thread the
/// open begins ahead of its other syncs; of a shorter one, on its own, as
/// the sync of a batch the kill came in the middle of, cut away, always is.
#[test]
fn an_open_syncs_what_it_replays_under_every_policy() {
    // The opens that began a thread for the log's syncs.
    let mut begun = 0;
    for (name, made) in [
        ("open-syncs-log", no_runs(every(u32::MAX))),
        ("open-syncs-held", no_runs(spilling(held()))),
        ("open-syncs-each", no_runs(every(1))),
        ("open-syncs-one", one(no_runs(every(u32::MAX)))),
    ]
    .into_iter()
    .chain(ciphered([("open-syncs-cipher", every(u32::MAX))]))
    {
        // With the kernel having written every page out before the life
        // ended too: the open then gives them all back and writes none
        // again, and the device's own cache is still not flushed.
        for case in 0..8 {
            let [always, out, long] = [1, 2, 4].map(|bit| case & bit != 0);
            let name = format!(
                "{name}{}{}{}",
                if always { "-always" } else { "" },
                if out { "-out" } else { "" },
                if long { "-long" } else { "" }
            );
            let more = if long { 400 } else { 8 };
            // A long life seals nothing: the kill would come inside a seal
            // or not by the machine's speed, and leave the open more to act
            // on than a log.
            let made = Options {
                seal_bytes: if long { 1 << 20 } else { made.seal_bytes },
                ..made.clone()
            };
            let reopen = if always {
                Options {
                    sync: SyncPolicy::Always,
                    ..made.clone()
                }
            } else {
                made.clone()
            };
            let d = scratch(&name);
            let s = cutfs::watch(&[&d]);
            // The threads of an open's own that synced.
            let beside = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            s.before_sync({
                let beside = beside.clone();
                std::sync::Arc::new(move |_: &str, _: &Path| {
                    if an_opens_own() {
                        beside.lock().unwrap().push(this_thread());
                    }
                })
            });
            let commits = |db: &mut Db, from: usize, n: usize| {
                for c in from..from + n {
                    write(db, c);
                    db.commit().unwrap();
                }
            };
            // The open's syncs at the call, its own thread's and those of
            // the one it began, and the log files its own record names.
            let mut open = |s: &cutfs::Session| {
                let from = s.trail().len();
                let db = Db::open(&d, reopen.clone()).unwrap();
                let trail = s.trail().split_off(from);
                let mut by = std::mem::take(&mut *beside.lock().unwrap());
                let cuts = log_cuts_synced(&trail);
                let (own, _) = log_and_dir_syncs(&trail, &d);
                begun += usize::from(!by.is_empty());
                assert!(long || by.is_empty(), "{name}: a thread for a page");
                assert!(
                    by.is_empty() || own == cuts,
                    "{name}: {own} syncs of the log beside a thread for them: {trail:?}"
                );
                by.push(this_thread());
                let (logs, dirs) = log_and_dir_syncs_by(&by, &trail, &d);
                let logs = logs - cuts;
                let said = db
                    .open_synced_files()
                    .iter()
                    .filter(|n| n.starts_with("wal-"))
                    .count();
                (db, logs, dirs, said)
            };
            let mut db = Db::create(&d, made.clone()).unwrap();
            commits(&mut db, 0, 5);
            db.close().unwrap();
            let (db, logs, dirs, said) = open(&s);
            println!("{name}: after a close, the open: {logs} of the log, {dirs} of the directory, {said} said");
            assert_eq!((logs, dirs, said), (0, 0, 0), "{name}: after a close");
            db.close().unwrap();
            // A life under the policy the store was made under, killed
            // with commits in its log.
            let mut db = Db::open(&d, made.clone()).unwrap();
            commits(&mut db, 5, more);
            db.crash();
            let left = names(&d);
            let logs = left.iter().filter(|n| n.starts_with("wal-")).count();
            assert_eq!(
                logs, 1,
                "{name}: premise: no seal took the log on: {left:?}"
            );
            let dead = unmap_the_dead(&d);
            assert!(
                dead > 0 || name.contains("cipher"),
                "{name}: premise: the killed life had its files mapped"
            );
            if out {
                for n in names(&d) {
                    use std::os::fd::AsRawFd;
                    let f = std::fs::File::open(d.join(n)).unwrap();
                    // SAFETY: an fsync of an open file, past the layer: a
                    // sync no process of the store's issued.
                    assert_eq!(unsafe { libc::syscall(libc::SYS_fsync, f.as_raw_fd()) }, 0);
                }
            }
            let from = s.trail().len();
            let (mut db, logs, dirs, said) = open(&s);
            let again = |l: &String| l.contains(" pwrite ") && l.contains("/wal-");
            assert!(
                !out || !s.trail()[from..].iter().any(again),
                "{name}: premise: no page of the log was written again"
            );
            assert!(
                c_of(&db, 5 + more) > 5,
                "{name}: premise: the open replayed commits of the killed life"
            );
            println!("{name}: after a kill, the open: {logs} of the log, {dirs} of the directory, {said} said");
            assert_eq!(logs, said, "{name}: after a kill, the open's record");
            assert!(
                logs >= 1 && dirs == 1,
                "{name}: at the open: {logs}, {dirs}"
            );
            // And nothing is owed after it.
            let from = s.trail().len();
            db.sync().unwrap();
            let owed = log_and_dir_syncs(&s.trail().split_off(from), &d);
            assert_eq!(owed, (0, 0), "{name}: a sync after the open");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    // The shapes whose log's end shows what it holds: each of four lives of
    // a store in the clear and under a cipher.
    assert!(begun >= 8, "premise: {begun} opens began a thread");
}

/// What an open syncs of a log a close left, on whichever thread: nothing,
/// where the live file holds covered commits longer than a page; and where
/// it is one recycled, whose bytes past its header are another file's, the
/// cut of those alone.
#[test]
fn an_open_after_a_close_syncs_nothing_of_the_log() {
    let mut recycled = 0;
    let mut long = 0;
    for (name, opts) in [
        ("close-syncs-log", no_runs(every(u32::MAX))),
        ("close-syncs-each", no_runs(every(1))),
        ("close-syncs-held", no_runs(spilling(held()))),
        ("close-syncs-one", one(no_runs(every(u32::MAX)))),
    ]
    .into_iter()
    .chain(ciphered([("close-syncs-cipher", every(u32::MAX))]))
    {
        for commits in [60, 150, 230, 310, 400] {
            let d = scratch(name);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            for c in 0..commits {
                write(&mut db, c);
                db.commit().unwrap();
            }
            db.close().unwrap();
            for n in names(&d).iter().filter(|n| n.starts_with("wal-")) {
                let bytes = std::fs::read(d.join(n)).unwrap();
                long += usize::from(bytes.len() > 4096);
                recycled += usize::from(!n.ends_with("-00000000") && bytes.len() > 4096);
            }
            let s = cutfs::watch(&[&d]);
            let beside = std::sync::Arc::new(std::sync::Mutex::new(vec![this_thread()]));
            s.before_sync({
                let beside = beside.clone();
                std::sync::Arc::new(move |_: &str, _: &Path| {
                    if an_opens_own() {
                        beside.lock().unwrap().push(this_thread());
                    }
                })
            });
            let db = Db::open(&d, opts.clone()).unwrap();
            let by = beside.lock().unwrap().clone();
            assert_eq!(
                log_and_dir_syncs_by(&by, &s.trail(), &d),
                (log_cuts_synced(&s.trail()), 0),
                "{name}, {commits} commits: {:?}",
                s.trail()
            );
            assert_eq!(c_of(&db, commits), commits, "{name}: every commit is read");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    println!("{long} log files past a page, {recycled} of them not the first");
    assert!(long > 0, "premise: a close left a log longer than a page");
}

/// A close with a failure waiting for the next commit answers it once its
/// flush and its settle are over: a write refused for its length, or a
/// merge's, and the two together. The power cut as it returns takes none of the
/// commits that answered `Ok`, under every policy, nor a write of a store that
/// takes each by itself. What was staged beside the refused write is dropped
/// with it, as the commit that answered it would have dropped it.
#[test]
fn a_close_past_a_waiting_failure_keeps_every_commit_at_a_power_cut() {
    let why = "a merge met a damaged segment";
    for (name, opts) in [
        ("always", base()),
        ("every", every(1000)),
        ("held", held()),
        (
            "unlogged",
            Options {
                sync: SyncPolicy::Unlogged,
                ..base()
            },
        ),
        (
            "by write",
            Options {
                sync: SyncPolicy::Unlogged,
                atomicity: supdb::Atomicity::Write,
                ..base()
            },
        ),
    ] {
        for (refused, merge) in [(true, false), (false, true), (true, true)] {
            let what = format!("{name}, a write refused: {refused}, a merge's: {merge}");
            let d = scratch("cut-close-waiting");
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.append(b"k", b"flushed");
            db.append(b"z", b"z");
            db.commit().unwrap();
            db.flush().unwrap();
            db.append(b"k", b"committed");
            db.commit().unwrap();
            db.append(b"k", b"staged");
            if merge {
                db.put_segment_work_err(why);
            }
            if refused {
                db.append(&vec![b'k'; supdb::MAX_KEY_LEN + 1], b"v");
            }
            let e = db.close().expect_err("the failure is the close's answer");
            if refused {
                assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {e}");
            }
            let told = e.to_string().matches(why).count();
            assert_eq!(told, usize::from(merge), "{what}: {e}");
            s.restore(Mode::Drop);
            let db = Db::open(&d, opts.clone()).unwrap();
            let mut want = vec![b"flushed".to_vec(), b"committed".to_vec()];
            if !refused || opts.atomicity == supdb::Atomicity::Write {
                want.push(b"staged".to_vec());
            }
            assert_eq!(read_vec(&db, b"k"), want, "{what}");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// An open that refuses the log once it has begun to sync it returns with
/// that sync over: nothing of a refused open runs in the directory.
#[test]
fn an_open_refused_in_its_replay_waits_for_the_sync_beside_it() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    // One log file, no commit of which a slot covers: an open that needs none
    // of a damaged file is right to go on.
    let opts = Options {
        seal_bytes: 1 << 20,
        ..no_runs(every(1))
    };
    let d = scratch("open-refused-waits");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0..300 {
        write(&mut db, c);
        db.commit().unwrap();
    }
    db.crash();
    // A record in the middle of the longest log file, where a later page
    // says that it was synced.
    let logs = names(&d).into_iter().filter(|n| n.starts_with("wal-"));
    let len = |n: &String| std::fs::metadata(d.join(n)).unwrap().len();
    let log = d.join(logs.max_by_key(len).unwrap());
    let mut bytes = std::fs::read(&log).unwrap();
    let at = bytes.len() / 2;
    bytes[at..at + 64].iter_mut().for_each(|b| *b ^= 0x5a);
    std::fs::write(&log, bytes).unwrap();
    let s = cutfs::watch(&[&d]);
    let (begun, over) = [(); 2]
        .map(|()| std::sync::Arc::new(AtomicU64::new(0)))
        .into();
    s.before_sync({
        let begun = begun.clone();
        let (_never, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new((_never, held));
        std::sync::Arc::new(move |w: &str, p: &Path| {
            if an_opens_own() && a_log_sync(w, p) {
                begun.fetch_add(1, SeqCst);
                // The replay comes to the damage well within this.
                let within = std::time::Duration::from_millis(200);
                let _ = held.lock().unwrap().1.recv_timeout(within);
            }
        })
    });
    s.after_sync({
        let over = over.clone();
        std::sync::Arc::new(move |w: &str, p: &Path, _: Option<i32>, _: i32| {
            if an_opens_own() && a_log_sync(w, p) {
                over.fetch_add(1, SeqCst);
            }
        })
    });
    let e = Db::open(&d, opts).err().expect("refused").to_string();
    assert!(e.contains("a page of wal-"), "{e}");
    assert!(e.contains(" says every commit below sequence "), "{e}");
    let (begun, over) = (begun.load(SeqCst), over.load(SeqCst));
    assert!(begun > 0, "premise: the open began a sync of the log");
    assert_eq!(over, begun, "each is over");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store under `opts` killed after a loose rotation, no sync of the
/// directory behind the new log file's name: the commits it made, and the
/// log file it was writing. `torn` with a batch behind the last commit that
/// the kill came in the middle of, `alone` with that file the only one.
fn killed_past_a_loose_rotation(
    name: &str,
    d: &Path,
    opts: &Options,
    torn: bool,
    alone: bool,
) -> (usize, String) {
    let logs = |d: &Path| -> Vec<String> {
        names(d)
            .into_iter()
            .filter(|n| n.starts_with("wal-") && !n.ends_with(".aside"))
            .collect()
    };
    use std::io::Write;
    let mut db = Db::create(d, opts.clone()).unwrap();
    let mut made = 0;
    let mut commit = |db: &mut Db| {
        write(db, made);
        db.commit().unwrap();
        made += 1;
        made
    };
    let mut c = 0;
    if alone {
        // The one log file of the store, as a rotation leaves the
        // file it makes: the kill, and then the file made again
        // under its name with what it held, so that its name is
        // behind no barrier and no other file stands for the
        // reopen to replay. A rotation with nothing in the file
        // before it is not to be had from a store.
        for _ in 0..4 {
            c = commit(&mut db);
        }
        let live = logs(d).pop().unwrap();
        db.crash();
        let held = std::fs::read(d.join(&live)).unwrap();
        std::fs::remove_file(d.join(&live)).unwrap();
        std::fs::write(d.join(&live), &held).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(d.join(&live))
            .unwrap()
            .write_all(&[9, 0, 0, 0, 1, 2, 3])
            .unwrap();
        return (c, live);
    }
    // No seal's landing syncs the directory behind the rotation.
    db.hold_seal_durable(true);
    let start = logs(d).pop().unwrap();
    let mut past = 0;
    while past < 3 {
        c = commit(&mut db);
        assert!(c < 4000, "{name}: premise: a rotation");
        past += usize::from(logs(d).pop().unwrap() != start);
    }
    let live = logs(d).pop().unwrap();
    db.crash();
    if torn {
        // A batch the kill came in the middle of: the open cuts
        // it off and syncs the file, which says the frames before
        // it are durable.
        std::fs::OpenOptions::new()
            .append(true)
            .open(d.join(&live))
            .unwrap()
            .write_all(&[9, 0, 0, 0, 1, 2, 3])
            .unwrap();
    }
    (c, live)
}

/// A log file or a run that stands past where the history ends is emptied
/// and synced before an open removes it, so that a removal no sync of the
/// directory covered brings back a name with nothing under it: here the
/// open's sync of the directory behind the removal fails, every later one is
/// taken as not made, and a cut after the next life's commits brings the
/// name back. With its bytes, the next open would read them as the store's
/// past, or refuse them where they begin inside the numbers the new commits
/// took.
#[test]
fn what_an_open_removes_past_the_historys_end_comes_back_empty() {
    for (name, run) in [("dead-log-back", false), ("dead-run-back", true)] {
        let opts = Options {
            recycle_wal: false,
            run_spare: false,
            direct_ingest: run,
            direct_puts: run,
            seal_bytes: if run { 256 << 10 } else { 64 << 10 },
            seal_rotates_wal: false,
            ..common::files(every(u32::MAX))
        };
        let of = if run { "direct-" } else { "wal-" };
        let k = |i: usize| format!("k{i:06}").into_bytes();
        let batch = |db: &mut Db, c: usize| {
            for i in c * 20..(c + 1) * 20 {
                db.append(&k(i), &[7; 100]);
            }
            db.commit().unwrap();
        };
        let files = |d: &Path| -> Vec<String> {
            names(d).into_iter().filter(|n| n.starts_with(of)).collect()
        };
        // Two runs, or three log files, none synced, and the first cut
        // short: the log goes on in the file after it, and the one after
        // that is dead.
        let want = if run { 2 } else { 3 };
        let made = scratch(&format!("{name}-made"));
        let mut db = Db::create(&made, opts.clone()).unwrap();
        db.hold_seal_landing(true);
        let mut n = 0;
        let mut past = 0;
        while past < 3 {
            assert!(n < 4000, "{name}: premise: {want} files");
            batch(&mut db, n);
            n += 1;
            past += usize::from(files(&made).len() == want);
        }
        db.crash();
        let mut found = files_of(&made);
        let all = files(&made);
        assert_eq!(all.len(), want, "{name}: premise: {all:?}");
        let dead = all[want - 1].clone();
        let cut = &mut found.iter_mut().find(|(f, _)| *f == all[0]).unwrap().1;
        cut.truncate(cut.len() / 2);
        let _ = std::fs::remove_dir_all(&made);

        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        lay(&d, &found);
        s.restore(Mode::Drop);
        let gone_by = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen, of_dead, mut armed) = (gone_by.clone(), dead.clone(), true);
        s.fault(Box::new(move |w, p| {
            if w == "unlink" && named(p, &of_dead) {
                seen.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let hit = armed && a_dir_sync(w, p) && seen.load(std::sync::atomic::Ordering::SeqCst);
            armed &= !hit;
            hit.then_some(libc::EIO)
        }));
        let after = gone_by.clone();
        s.skip(Box::new(move |w, p| {
            a_dir_sync(w, p) && after.load(std::sync::atomic::Ordering::SeqCst)
        }));
        let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
        assert_eq!(s.faults(), 1, "{name}: premise: {e}");
        assert!(!d.join(&dead).exists(), "{name}: premise: removed");
        let mut db = Db::open(&d, opts.clone()).unwrap();
        let holds = |db: &Db, i: usize| read_vec(db, &k(i)) == [[7; 100]];
        let kept = (0..n * 20).take_while(|&i| holds(&db, i)).count();
        assert!(kept > 0 && kept < n * 20, "{name}: premise: {kept}");
        // A key below them all, so that the commit goes to the log.
        db.append(b"a", b"after");
        db.commit().unwrap();
        db.sync().unwrap();
        s.cut_now();
        gone(db, &opts);
        s.restore(Mode::Drop);
        drop(s);
        assert_eq!(
            std::fs::metadata(d.join(&dead)).map(|m| m.len()).ok(),
            Some(0),
            "{name}: {dead} came back with nothing under it"
        );
        let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read_vec(&db, b"a"), [b"after"], "{name}: the synced commit");
        for i in 0..n * 20 {
            assert_eq!(holds(&db, i), i < kept, "{name}: key {i} of {kept} kept");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The note of a range an open took (`cov-`) is made durable, and its name,
/// before an open removes the run's temp name on its word: it may be what an
/// open killed before the note's sync left, and torn at a power cut with the
/// temp name gone it refuses the store. The kill is an open whose sync of
/// the directory behind the note fails, the note's own sync taken as not
/// made; without the mark that open leaves, as a kill leaves none, and with
/// it, where the failed sync dropped the note's name and only an entry made
/// anew reaches the device.
#[test]
fn a_ranges_note_is_durable_before_the_runs_temp_name_goes() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let opts = Options {
        direct_ingest: true,
        direct_puts: true,
        run_spare: false,
        seal_bytes: 1 << 20,
        ..common::files(base())
    };
    for marked in [false, true] {
        for seed in 0..12 {
            let tag = &format!("cov-unsynced-{marked}-{seed}");
            let d = scratch(tag);
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            for i in 0..400 {
                db.put(&key(i), &[7; 100]);
            }
            db.commit().unwrap();
            db.crash();
            let noted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (seen, mut armed) = (noted.clone(), true);
            s.fault(Box::new(move |w, p| {
                if w == "fdatasync" && named(p, "cov-") {
                    seen.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let hit =
                    armed && a_dir_sync(w, p) && seen.load(std::sync::atomic::Ordering::SeqCst);
                armed &= !hit;
                hit.then_some(libc::EIO)
            }));
            let first = noted.clone();
            s.skip(Box::new(move |w, p| {
                named(p, "cov-") && w == "fdatasync"
                    || a_dir_sync(w, p) && first.load(std::sync::atomic::Ordering::SeqCst)
            }));
            assert!(Db::open(&d, opts.clone()).is_err(), "{tag}: premise");
            assert_eq!((s.faults(), s.skipped() > 0), (1, true), "{tag}: premise");
            let has = |p: &str| names(&d).iter().any(|n| n.starts_with(p));
            assert!(has("cov-") && has("direct-"), "{tag}: {:?}", names(&d));
            assert!(d.join("dir-lost").exists(), "{tag}: the mark");
            if !marked {
                std::fs::remove_file(d.join("dir-lost")).unwrap();
            }
            s.skip(Box::new(|_, _| false));
            let mut db = Db::open(&d, opts.clone()).expect(tag);
            let anew = s
                .trail()
                .iter()
                .any(|l| l.contains(" rename ") && l.contains("/cov-"));
            assert!(!has("direct-"), "{tag}: premise: the temp name is gone");
            db.put(b"a", b"after");
            db.commit().unwrap();
            db.sync().unwrap();
            s.cut_now();
            gone(db, &opts);
            s.restore(if seed == 0 {
                Mode::Drop
            } else {
                Mode::Tear(seed)
            });
            drop(s);
            if marked && !anew {
                for n in names(&d).iter().filter(|n| n.starts_with("cov-")) {
                    std::fs::remove_file(d.join(n)).unwrap();
                }
            }
            let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert!(
                (0..400).all(|i| read_vec(&db, &key(i)) == [[7; 100]]),
                "{tag}: every commit"
            );
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// An open whose own sync of the directory fails leaves a mark that says so
/// (`dir-lost`), and the next open makes each log file's name anew before it
/// rests on a sync of the directory. The kernel answers a sync asked again
/// `Ok` with nothing written, which is said here by taking each sync of the
/// directory as not made until the log file's name is made again: without
/// the mark, the commits a later `sync` acknowledged in that file go with its
/// name at a power cut. The failure is that of the open's sync of what it
/// replayed, and with a torn batch in the one file there is, that of the
/// cut's.
#[test]
fn an_open_whose_directory_sync_failed_has_the_next_make_the_logs_names_anew() {
    for (name, torn, alone) in [
        ("open-dir-lost", false, false),
        ("open-dir-lost-torn", true, false),
        ("open-dir-lost-torn-alone", true, true),
    ] {
        let opts = Options {
            recycle_wal: false,
            run_spare: false,
            ..no_runs(every(u32::MAX))
        };
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        let (made, live) = killed_past_a_loose_rotation(name, &d, &opts, torn, alone);
        let anew = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen, mut armed) = (anew.clone(), true);
        let of_live = live.clone();
        s.fault(Box::new(move |w, p| {
            if (w == "link" || w == "rename") && named(p, &of_live) {
                seen.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if armed && a_dir_sync(w, p) {
                armed = false;
                return Some(libc::EIO);
            }
            None
        }));
        let made_anew = anew.clone();
        s.skip(Box::new(move |w, p| {
            a_dir_sync(w, p) && !made_anew.load(std::sync::atomic::Ordering::SeqCst)
        }));
        let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
        assert_eq!(s.faults(), 1, "{name}: premise, one sync failed: {e}");
        assert!(
            !anew.load(std::sync::atomic::Ordering::SeqCst),
            "{name}: premise, the open that failed made no name anew"
        );
        assert!(
            names(&d).iter().any(|n| n == "dir-lost"),
            "{name}: the open that failed says so: {:?}",
            names(&d)
        );
        let mut db = Db::open(&d, opts.clone()).unwrap();
        assert!(
            !d.join("dir-lost").exists(),
            "{name}: the mark is taken once the names are made anew"
        );
        write(&mut db, made);
        db.commit().unwrap();
        db.sync().unwrap();
        s.cut_now();
        drop(db);
        s.restore(Mode::Drop);
        holds_a_prefix(&d, &opts, made + 1, made + 1).unwrap_or_else(|e| panic!("{name}: {e}"));
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The first sync of the directory after a call `at` names fails with `EIO`,
/// and each after it is taken as not made until a file whose name begins with
/// `name` is given that name again: what the kernel does with an entry a
/// failed sync was to write, which it marks clean, so that a sync asked again
/// answers `Ok` with nothing written for it.
fn a_dir_sync_lost_after(
    s: &cutfs::Session,
    at: impl Fn(&str, &Path) -> bool + Send + 'static,
    name: &'static str,
) {
    use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
    // 0 before the call, 1 after it, 2 once the sync failed, 3 once the
    // name was made anew.
    let stage = std::sync::Arc::new(AtomicU8::new(0));
    let seen = stage.clone();
    s.fault(Box::new(move |w, p| {
        match seen.load(SeqCst) {
            0 if at(w, p) => seen.store(1, SeqCst),
            1 if a_dir_sync(w, p) => {
                seen.store(2, SeqCst);
                return Some(libc::EIO);
            }
            2 if (w == "rename" || w == "link") && named(p, name) && !p.ends_with(".guard") => {
                seen.store(3, SeqCst)
            }
            _ => {}
        }
        None
    }));
    s.skip(Box::new(move |w, p| {
        a_dir_sync(w, p) && stage.load(SeqCst) == 2
    }));
}

/// A checkpoint has one slot, and its first open makes the other. Where the
/// sync of the directory behind that fails, the open after it makes the
/// slot's name anew: the store goes on to write its newest slot there and
/// to retire the log files before it, and refused every open once a power cut
/// took the name.
#[test]
fn an_open_after_a_failed_sync_of_the_second_slots_name_makes_it_anew() {
    for (name, opts) in [("slot-dir-lost", common::files(every(u32::MAX)))]
        .into_iter()
        .chain(ciphered([(
            "slot-dir-lost-cipher",
            common::files(every(u32::MAX)),
        )]))
    {
        // A checkpoint of a store in the clear, and under a cipher, which
        // makes none, the store closed with its second slot taken away.
        let from = scratch(&format!("{name}-from"));
        let d = scratch(name);
        std::fs::remove_dir(&d).unwrap();
        let mut db = Db::create(&from, opts.clone()).unwrap();
        write(&mut db, 0);
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let clear = !name.ends_with("cipher");
        if clear {
            db.checkpoint(&d).unwrap();
        }
        db.close().unwrap();
        if !clear {
            std::fs::rename(&from, &d).unwrap();
            std::fs::remove_file(d.join("manifest")).unwrap();
            std::fs::rename(d.join("manifest.alt"), d.join("manifest")).unwrap();
        }
        assert!(!d.join("manifest.alt").exists(), "{name}: premise");
        let s = cutfs::watch(&[&d]);
        a_dir_sync_lost_after(
            &s,
            |w, p| w == "create" && named(p, "manifest.alt"),
            "manifest.alt",
        );
        let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
        assert_eq!(s.faults(), 1, "{name}: premise, one sync failed: {e}");
        assert!(d.join("dir-lost").exists(), "{name}: {:?}", names(&d));
        let mut db = Db::open(&d, opts.clone()).unwrap();
        let mut made = 1;
        while !d.join("wal-00000002").exists() {
            write(&mut db, made);
            db.commit().unwrap();
            made += 1;
        }
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(!d.join("wal-00000000").exists(), "{name}: premise, retired");
        s.cut_now();
        gone(db, &opts);
        s.restore(Mode::Drop);
        drop(s);
        holds_a_prefix(&d, &opts, made, made).unwrap_or_else(|e| panic!("{name}: {e}"));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&from);
    }
}

/// A log file the kernel keeps the pages of, another having it mapped, is
/// copied by the open and the copy given its name. Where the sync of the
/// directory behind that fails, the open after it makes the log file's own
/// name anew, whether or not a guard stands beside it: the name led past a
/// power cut to the file before the copy, and the commits made since, synced
/// and acknowledged, were not in it.
#[cfg(target_os = "linux")]
#[test]
fn an_open_after_a_failed_sync_of_a_copied_logs_name_makes_it_anew() {
    for guard in [false, true] {
        let opts = Options {
            recycle_wal: false,
            run_spare: false,
            ..no_runs(common::files(every(u32::MAX)))
        };
        let d = scratch(&format!("copied-log-dir-lost-{guard}"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        write(&mut db, 0);
        db.commit().unwrap();
        db.sync().unwrap();
        db.crash();
        let live = d.join("wal-00000000");
        if guard {
            std::fs::hard_link(&live, d.join("wal-00000000.guard")).unwrap();
        }
        let f = std::fs::File::open(&live).unwrap();
        // SAFETY: a file of the test's own, which the open copies and never
        // cuts while it is mapped.
        let map = unsafe { memmap2::Mmap::map(&f) }.unwrap();
        assert!(map.iter().any(|b| *b != 0), "premise: every page mapped");
        let s = cutfs::watch(&[&d]);
        a_dir_sync_lost_after(&s, |w, p| w == "rename" && named(p, "wal-"), "wal-");
        let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
        assert_eq!(s.faults(), 1, "{guard}: premise, one sync failed: {e}");
        assert!(d.join("dir-lost").exists(), "{guard}: {:?}", names(&d));
        drop(map);
        let mut db = Db::open(&d, opts.clone()).unwrap();
        assert!(
            !d.join("wal-00000000.guard").exists(),
            "{guard}: {:?}",
            names(&d)
        );
        write(&mut db, 1);
        db.commit().unwrap();
        db.sync().unwrap();
        s.cut_now();
        gone(db, &opts);
        s.restore(Mode::Drop);
        drop(s);
        holds_a_prefix(&d, &opts, 2, 2).unwrap_or_else(|e| panic!("{guard}: {e}"));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A sync of the directory the segment work asks for and that fails leaves
/// the mark an open's does, whoever's names it was for: a log file a
/// rotation made and no barrier had covered, whose commits an open after
/// it acknowledged and a power cut took with the name.
#[test]
fn an_open_after_the_segment_works_failed_directory_sync_makes_the_names_anew() {
    let name = "work-dir-lost";
    let opts = Options {
        recycle_wal: false,
        run_spare: false,
        ..no_runs(common::files(every(u32::MAX)))
    };
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_readable_landing(true);
    // The landing's, behind the segment's name.
    a_dir_sync_lost_after(
        &s,
        move |w, p| named(p, "seg-") && (w == "fdatasync" || w == "rename"),
        "wal-",
    );
    let mut made = 0;
    while !d.join("wal-00000001").exists() {
        write(&mut db, made);
        db.commit().unwrap();
        made += 1;
    }
    let segs = |d: &Path| {
        let of = |n: &String| n.starts_with("seg-") || n.starts_with("pcs-");
        names(d).iter().filter(|n| of(n)).count()
    };
    write(&mut db, made);
    db.commit().unwrap();
    made += 1;
    db.seal().unwrap();
    db.hold_readable_landing(false);
    common::wait_for_with(
        || db.seals_wedged(),
        || format!("{name}: the queue to stop: {:?}", s.trail()),
    );
    assert_eq!(s.faults(), 1, "{name}: premise, one sync failed");
    assert!(segs(&d) > 0, "{name}: premise: {:?}", names(&d));
    gone(db, &opts);
    assert!(d.join("dir-lost").exists(), "{name}: {:?}", names(&d));
    let mut db = Db::open(&d, opts.clone()).unwrap();
    assert!(!d.join("dir-lost").exists(), "{name}: {:?}", names(&d));
    write(&mut db, made);
    db.commit().unwrap();
    db.sync().unwrap();
    s.cut_now();
    gone(db, &opts);
    s.restore(Mode::Drop);
    drop(s);
    holds_a_prefix(&d, &opts, made + 1, made + 1).unwrap_or_else(|e| panic!("{name}: {e}"));
    let _ = std::fs::remove_dir_all(&d);
}

/// Holds a scan from every key of the first `commits` commits (`write`), and
/// from right behind each, to what those hold.
fn scans_from_every_key(db: &Db, commits: usize, what: &str) {
    let want: std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>> = written(0..commits)
        .into_iter()
        .enumerate()
        .map(|(i, v)| (key(i), v))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    assert!(want.len() > 30, "{what}: premise: {} keys", want.len());
    for k in want.keys() {
        for from in [k.clone(), [k.as_slice(), b"\0"].concat()] {
            let mut got: std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>> =
                std::collections::BTreeMap::new();
            db.scan(
                &from,
                usize::MAX,
                common::kv(&mut |k: &[u8], v: &[u8]| {
                    got.entry(k.to_vec()).or_default().push(v.to_vec())
                }),
            )
            .unwrap();
            let want: std::collections::BTreeMap<_, _> = want
                .range(from.clone()..)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert!(
                got == want,
                "{what}: a scan from {:?} answers {} keys of {}",
                String::from_utf8_lossy(&from),
                got.len(),
                want.len()
            );
        }
    }
}

/// An ordered index held in memory, its open having had no room to write it,
/// keeps its bytes where the store drops its raw form's pages behind the
/// compact one: scans of the raw form after the drop answer every key.
#[cfg(target_os = "linux")]
#[test]
fn an_ordered_index_in_memory_outlives_the_drop_of_the_raw_pages() {
    let name = "ord-memory-drop";
    let opts = Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        zpages_drop_raw: true,
        ..no_runs(common::files(base()))
    };
    let d = scratch(name);
    let mut db = Db::create(
        &d,
        Options {
            zpages: supdb::ZPages::Off,
            ..opts.clone()
        },
    )
    .unwrap();
    for c in 0..12 {
        write(&mut db, c);
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    let ords: Vec<String> = names(&d)
        .into_iter()
        .filter(|n| n.starts_with("ord-"))
        .collect();
    assert!(!ords.is_empty(), "premise: {:?}", names(&d));
    for n in &ords {
        std::fs::remove_file(d.join(n)).unwrap();
    }
    let s = cutfs::watch(&[&d]);
    s.fault(Box::new(|w, p| {
        (w.contains("write") && named(p, "ord-")).then_some(libc::ENOSPC)
    }));
    let mut db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(db.ord_rebuilt(), ords.len() as u64);
    assert!(
        !names(&d).iter().any(|n| n.starts_with("ord-")),
        "premise: none has a file: {:?}",
        names(&d)
    );
    s.fault(Box::new(|_, _| None));
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.raw_dropped >= ords.len() as u64,
        "premise: each partition's raw pages dropped: {c:?}"
    );
    db.zgate_set(0);
    scans_from_every_key(&db, 12, name);
    gone(db, &opts);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// An ordered index an open composes again and has no room to write refuses no
/// store: the open reads over the index in memory, leaves nothing of the file,
/// and the next one, with room, writes it. With the segments' keys checked at
/// the open and at their first read, whose open writes a piece's facts as
/// well. Any other failure of the write refuses the open that writes it.
/// Where it is written behind the open (`Options::ords_behind`) it is let go
/// as no room is, the commits going on, and only its failed sync is kept, and
/// told by the next commit.
#[test]
fn an_open_with_no_room_for_an_ordered_index_reads_over_one_in_memory() {
    use supdb::KeyCheck::{AtFirstRead, AtOpen};
    for (name, key_check, behind) in [
        ("ord-no-room", AtOpen, false),
        ("ord-no-room-first", AtFirstRead, false),
        ("ord-no-room-behind", AtOpen, true),
        ("ord-no-room-first-behind", AtFirstRead, true),
    ] {
        let opts = Options {
            key_check,
            ords_behind: behind,
            compact: false,
            ..no_runs(common::files(base()))
        };
        let d = scratch(name);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for c in 0..12 {
            write(&mut db, c);
            db.commit().unwrap();
        }
        db.flush().unwrap();
        db.close().unwrap();
        let ords = |d: &Path| -> Vec<String> {
            names(d)
                .into_iter()
                .filter(|n| n.starts_with("ord-"))
                .collect()
        };
        let stood = ords(&d);
        assert!(!stood.is_empty(), "{name}: premise: {:?}", names(&d));
        for n in &stood {
            std::fs::remove_file(d.join(n)).unwrap();
        }
        let s = cutfs::watch(&[&d]);
        let refuse_at = |step: &'static str, e: i32| {
            s.fault(Box::new(move |w, p| {
                (w.contains(step) && named(p, "ord-")).then_some(e)
            }));
        };
        let refuse = |e: i32| refuse_at("write", e);
        let mut n = 12;
        if behind {
            refuse(libc::EIO);
            let mut db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
            common::wait_for("none owed", || db.seal_waits().ords_owed == 0);
            assert!(s.faults() > 0, "{name}: premise: a write refused");
            assert!(!db.seals_wedged(), "{name}: kept");
            scans_from_every_key(&db, n, name);
            write(&mut db, n);
            db.commit().unwrap_or_else(|e| panic!("{name}: {e}"));
            n += 1;
            gone(db, &opts);
            assert_eq!(ords(&d), Vec::<String>::new(), "{name}: left of it");
        }
        refuse_at(if behind { "fsync" } else { "write" }, libc::EIO);
        let faults = s.faults();
        let e = match Db::open(&d, opts.clone()) {
            Err(e) => {
                assert!(!behind, "{name}: the open answers {e}");
                e
            }
            Ok(mut db) => {
                assert!(behind, "{name}: the open answers its own write");
                common::wait_for("the failure kept", || db.seals_wedged());
                assert_eq!(db.seal_waits().ords_owed, stood.len() as u64, "{name}");
                scans_from_every_key(&db, n, name);
                write(&mut db, n);
                let e = db.commit().expect_err("a commit past it");
                gone(db, &opts);
                e
            }
        };
        assert!(s.faults() > faults, "{name}: premise: {e}");
        refuse(libc::ENOSPC);
        let before = s.faults();
        let db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        common::wait_for("none owed", || db.seal_waits().ords_owed == 0);
        assert!(s.faults() > before, "{name}: premise, no room for one");
        assert!(!db.seals_wedged(), "{name}: no room is no failure");
        assert_eq!(db.ord_rebuilt(), stood.len() as u64, "{name}");
        assert_eq!(
            ords(&d),
            Vec::<String>::new(),
            "{name}: nothing is left of it"
        );
        scans_from_every_key(&db, n, name);
        gone(db, &opts);
        holds_a_prefix(&d, &opts, n, n).unwrap_or_else(|e| panic!("{name}: {e}"));
        s.fault(Box::new(|_, _| None));
        holds_a_prefix(&d, &opts, n, n).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(ords(&d), stood, "{name}: written once there is room");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An open the log refuses removes no ordered index, no form file of no
/// segment, no temp name, stray data file or retired log file first: with one
/// such file beside a log damaged below a commit a later page says was
/// durable, the directory stands as it was.
#[test]
fn an_open_the_log_refuses_leaves_the_files_of_no_segment() {
    let opts = no_runs(common::files(base()));
    for stray in [
        "ord-00009999-0000000000000001.oidx",
        "zpg-dead-00000001.zpg",
        "compact-00009999.tmp",
        "store.one",
        "spare-00009999",
    ] {
        let d = scratch("stray-refused");
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 4 << 20,
                ..opts.clone()
            },
        )
        .unwrap();
        for c in 0..200 {
            write(&mut db, c);
            db.commit().unwrap();
        }
        db.crash();
        let log = d.join("wal-00000000");
        let mut b = std::fs::read(&log).unwrap();
        assert!(b.len() > 3 * 4096, "{stray}: premise: {} bytes", b.len());
        b[4096 + 1024..4096 + 1536].fill(0);
        std::fs::write(&log, &b).unwrap();
        std::fs::write(d.join(stray), [7; 4096]).unwrap();
        let before = listing(&d);
        let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
        assert!(
            e.to_string().contains("nothing was removed"),
            "{stray}: {e}"
        );
        assert!(
            listing(&d) == before,
            "{stray}: the refused open changed the directory: {:?}",
            names(&d)
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An index bound to one piece and made of another's keys, facts and all, is
/// not read where there is no room to write the piece's own: the open reads
/// over one in memory, counted rebuilt, and the next open, with room, writes
/// it.
#[test]
fn another_pieces_index_is_not_read_where_there_is_no_room_for_the_pieces_own() {
    const BOUND: usize = 56;
    let opts = Options {
        compact: false,
        key_check: supdb::KeyCheck::AtFirstRead,
        ..common::files(common::options())
    };
    let d = std::fs::canonicalize(scratch("ord-misbound-no-room")).unwrap();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for batch in ["a", "b"] {
        for k in 0u32..1_000 {
            db.append(format!("key-{batch}-{k:05}").as_bytes(), b"v");
        }
        db.delete(format!("gone-{batch}").as_bytes());
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.close().unwrap();
    let ords = common::ord_names(&d);
    assert_eq!(ords.len(), 2, "two indexes: {ords:?}");
    let written: Vec<Vec<u8>> = ords
        .iter()
        .map(|n| std::fs::read(d.join(n)).unwrap())
        .collect();
    let mut forged = written[1].clone();
    forged[BOUND..BOUND + 8].copy_from_slice(&written[0][BOUND..BOUND + 8]);
    let body = forged.len() - 4;
    let crc = common::crc32c_from(0, &forged[..body]);
    forged[body..].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(d.join(&ords[0]), &forged).unwrap();
    let scans = |db: &Db| {
        for batch in ["a", "b"] {
            for k in (0u32..1_000).step_by(37) {
                let from = format!("key-{batch}-{k:05}");
                let mut got = Vec::new();
                db.scan(
                    from.as_bytes(),
                    1,
                    common::kv(&mut |k: &[u8], _: &[u8]| got.push(k.to_vec())),
                )
                .unwrap();
                assert_eq!(got, [from.clone().into_bytes()], "a scan from {from}");
            }
        }
    };
    let s = cutfs::watch(&[&d]);
    s.fault(Box::new(|w, p| {
        (w.contains("write") && named(p, "ord-")).then_some(libc::ENOSPC)
    }));
    let db = Db::open(&d, opts.clone()).unwrap();
    scans(&db);
    common::wait_for("none owed", || db.seal_waits().ords_owed == 0);
    assert!(s.faults() > 0, "premise: no room for one");
    assert_eq!(db.level0_facts_walked(), (1, 2), "premise: one misbound");
    assert_eq!(std::fs::read(d.join(&ords[0])).unwrap(), forged);
    assert_eq!(db.ord_rebuilt(), 1);
    scans(&db);
    drop(db);
    s.fault(Box::new(|_, _| None));
    let db = Db::open(&d, opts).unwrap();
    scans(&db);
    drop(db);
    assert_eq!(std::fs::read(d.join(&ords[0])).unwrap(), written[0]);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A sync of the directory that fails behind a cipher's marker written over
/// the one that stood leaves the mark as any does: it covers whatever names
/// the store had made as well.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_marker_written_anew_whose_directory_sync_fails_leaves_the_mark() {
    let opts = cipher(base());
    let (d, _) = closed_store("marker-dir-lost", &opts, 9);
    common::marker_as_v2(&d, &common::Gcm::new(&[0x5a; 32]));
    let s = cutfs::watch(&[&d]);
    a_dir_sync_lost_after(&s, |w, p| w == "rename" && named(p, "supdb.cipher"), "wal-");
    let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
    assert!(e.to_string().contains("was written and stands"), "{e}");
    assert!(d.join("dir-lost").exists(), "{:?}", names(&d));
    holds_a_prefix(&d, &opts, 9, 9).unwrap();
    assert!(!d.join("dir-lost").exists(), "{:?}", names(&d));
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A log file whose name no sync of the directory covered, replayed by an
/// open after a kill, is owed that sync: the first `sync` by policy that
/// answers `Ok` after the open covers the file's name as well as its
/// bytes. A store under a policy that syncs nothing rotates its log by
/// size with every seal held short of its slot
/// (`Db::hold_seal_durable`), so nothing syncs the directory behind the
/// new file -- the premise: a cut at the kill finds the file gone -- commits
/// into it and is killed; reopened, it commits, syncs, and goes on. A cut
/// at every step from that sync's return on leaves a store that holds
/// every commit before the sync. And the same with a torn batch behind the
/// file's last commit, which the open cuts off: its sync of the file there
/// covers the name too, which is all that covers it where that file is the
/// only one the open replays.
#[test]
fn a_sync_after_a_reopen_covers_the_name_of_a_log_file_no_barrier_had() {
    // A log that rotates by its size into a file made then, not one the
    // store kept ready, and no file made ahead for a run, whose making
    // syncs the directory.
    let rotating = |o: Options| Options {
        recycle_wal: false,
        run_spare: false,
        ..o
    };
    // In the clear: under a cipher a seal syncs the directory before the
    // hold, for its envelope's name, on a thread of its own, and whether
    // that falls before the rotation or after it is the scheduler's. The
    // rotation, the mark and the sync are the same code under both.
    for (name, torn, alone) in [
        ("kill-loose-name", false, false),
        ("kill-loose-name-torn", true, false),
        ("kill-loose-name-torn-alone", true, true),
    ] {
        let opts = rotating(no_runs(every(u32::MAX)));
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        let first_life = |d: &Path| killed_past_a_loose_rotation(name, d, &opts, torn, alone);
        // The life after it: a commit, a sync, three commits more.
        let second_life = |d: &Path, s: &cutfs::Session, from: usize| -> (usize, usize) {
            let mut db = Db::open(d, opts.clone()).unwrap();
            let mut c = from;
            let mut commit = |db: &mut Db| {
                write(db, c);
                db.commit().unwrap();
                c += 1;
                c
            };
            commit(&mut db);
            db.sync().unwrap();
            let acked = if s.taken() { 0 } else { c_of(&db, from + 1) };
            let mark = s.steps();
            for _ in 0..3 {
                commit(&mut db);
            }
            s.cut_now();
            drop(db);
            (acked, mark as usize)
        };
        // The premise: the kill's own cut loses the newest log's name.
        let (made, live) = first_life(&d);
        assert_eq!(
            live == "wal-00000000",
            alone,
            "{name}: premise: a rotation: {:?}",
            names(&d)
        );
        let trail = s.trail();
        s.restore(Mode::Drop);
        let lost = if alone {
            // The file under the name is the one the store was made
            // with, which held no commit.
            holds_a_prefix(&d, &opts, 0, made) == Ok(0)
        } else {
            !d.join(&live).exists()
        };
        assert!(
            lost,
            "{name}: premise: no barrier covered {live}: {:?}\n{}",
            names(&d),
            trail.join("\n")
        );
        // What the reopen holds of the killed life, and the steps the
        // second life takes past its sync.
        let wipe = |d: &Path| {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
            sync_dir(d);
        };
        wipe(&d);
        s.restore(Mode::Drop);
        first_life(&d);
        let before = s.steps() as usize;
        let (acked, mark) = second_life(&d, &s, made);
        assert_eq!(
            acked,
            made + 1,
            "{name}: premise: the reopen holds the killed life"
        );
        let total = s.steps() as usize - before;
        let past_sync = mark - before;
        // That life's cut laid, and done with.
        s.restore(Mode::Drop);
        let mut fails = Vec::new();
        for at in past_sync + 1..=total + 1 {
            wipe(&d);
            s.restore(Mode::Drop);
            first_life(&d);
            s.cut_at(at as u64);
            let (acked, _) = second_life(&d, &s, made);
            let cut = s.cut_step();
            s.restore(Mode::Drop);
            if let Err(e) = holds_a_prefix(&d, &opts, acked, made + 4) {
                fails.push(format!(
                    "{name}: cut before step {at} ({cut:?}): {e}; {acked} promised"
                ));
            }
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }
}

/// A creation makes its directory's own name durable, and the name of
/// each directory it made above it, before its first slot: at every step a
/// power cut leaves what every returned commit promised, or no store where
/// none returned. And so where the directory was standing with nothing in
/// it, which a creation killed right after it made it leaves.
#[test]
fn a_store_in_a_directory_the_creation_made_stands_after_a_cut() {
    let opts = no_runs(base());
    for made in [true, false] {
        let root = scratch(&format!("cut-made-dir-{made}"));
        let d = if made {
            root.join("above").join("store")
        } else {
            root.join("store")
        };
        let s = cutfs::watch(&[&root]);
        let life = || {
            if !made {
                std::fs::create_dir(&d).unwrap();
            }
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.put(b"k", b"v");
            db.commit().unwrap();
            let acked = !s.taken();
            db.crash();
            acked
        };
        assert!(life());
        let total = s.steps();
        assert!(total > 5, "premise: the life took {total} steps");
        s.restore(Mode::Drop);
        assert!(d.exists(), "made {made}: the store's directory is gone");
        let mut acks = 0;
        for at in 1..=total + 1 {
            for e in std::fs::read_dir(&root).unwrap().flatten() {
                std::fs::remove_dir_all(e.path()).unwrap();
            }
            sync_dir(&root);
            s.restore(Mode::Drop);
            s.cut_at(at);
            let acked = life();
            s.restore(Mode::Drop);
            acks += u32::from(acked);
            match Db::open(&d, opts.clone()) {
                Ok(db) => {
                    let n = db.count(b"k").unwrap();
                    assert!(n == 1 || !acked, "made {made}, step {at}: the commit");
                    db.crash();
                }
                Err(e) => assert!(!acked, "made {made}, step {at}: {e}"),
            }
        }
        assert!(acks > 0, "premise: a cut after the commit returned");
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A creation that makes the directories above the store's too, ended at any
/// of its calls, leaves the next one no name it cannot see is undurable: a
/// store made after it, under the same path or under one that leaves it at
/// either directory above, stands through a power cut with the commit it
/// acknowledged. What ends the creation refuses each of its calls from there
/// on, so nothing is put back, as nothing is by a process killed.
#[test]
fn a_store_made_over_a_creation_killed_on_its_way_down_stands_after_a_cut() {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use std::sync::Arc;
    let opts = no_runs(base());
    let mut left = std::collections::BTreeSet::new();
    for next in ["above/below/store", "above/below/other", "above/other"] {
        for at in 0.. {
            let root = scratch("cut-way-down");
            std::fs::create_dir_all(&root).unwrap();
            sync_dir(&root);
            let s = cutfs::watch(&[&root]);
            let calls = Arc::new(AtomicU32::new(0));
            let n = calls.clone();
            s.fault(Box::new(move |_: &str, _: &Path| {
                (n.fetch_add(1, SeqCst) >= at).then_some(libc::EIO)
            }));
            let first = Db::create(root.join("above/below/store"), opts.clone());
            let ended = calls.load(SeqCst) > at;
            s.fault(Box::new(|_: &str, _: &Path| None));
            assert_eq!(first.is_err(), ended, "{next}, call {at}");
            if !ended {
                break;
            }
            let stands = |p: &&str| root.join(p).exists();
            let there = ["above", "above/below", "above/below/store"];
            left.insert(there.iter().filter(|p| stands(p)).count());
            let d = root.join(next);
            // Ended past its first slot it left a store, which none is made
            // over.
            let mut db = match Db::create(&d, opts.clone()) {
                Err(e) if d.join("manifest").exists() => {
                    assert!(e.to_string().contains("holds a store"), "{e}");
                    break;
                }
                r => r.unwrap_or_else(|e| panic!("{next}, call {at}: made after it: {e}")),
            };
            db.put(b"k", b"v");
            db.commit().unwrap();
            s.cut_now();
            db.crash();
            s.restore(Mode::Drop);
            let db = Db::open(&d, opts.clone())
                .unwrap_or_else(|e| panic!("{next}, call {at}: after the cut: {e}"));
            assert_eq!(read_vec(&db, b"k"), [b"v".to_vec()], "{next}, call {at}");
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
    let all: Vec<usize> = left.into_iter().collect();
    assert_eq!(all, [0, 1, 2, 3], "premise: ended with each made last");
}

/// This thread without root's rights over files that their modes refuse
/// it, which a test run by root has and an owner does not.
fn without_override() {
    // SAFETY: `capget` and `capset` of this thread alone, on two words of a
    // header and six of the sets, version 3's.
    unsafe {
        let (mut head, mut sets) = ([0x2008_0522u32, 0], [0u32; 6]);
        assert_eq!(libc::syscall(libc::SYS_capget, &mut head, &mut sets), 0);
        // CAP_DAC_OVERRIDE and CAP_DAC_READ_SEARCH, of the effective set.
        sets[0] &= !0b110;
        assert_eq!(libc::syscall(libc::SYS_capset, &mut head, &sets), 0);
    }
}

/// A creation whose directory's own name cannot be synced through the
/// directory it is in: one found standing is made a store, its name its
/// caller's, where that directory may not be read or syncs none; one made
/// here is synced by its filesystem where it may not be read, and refused
/// and taken back where the sync itself is.
#[test]
fn a_creation_in_a_directory_that_cannot_be_synced_is_made_where_its_name_can_be() {
    use std::os::unix::fs::PermissionsExt;
    let made = |d: &Path| -> supdb::Result<()> {
        let mut db = Db::create(d, base())?;
        db.put(b"k", b"v");
        db.commit()?;
        db.close()
    };
    let holds = |d: &Path| {
        let db = Db::open(d, base()).unwrap();
        assert_eq!(read_vec(&db, b"k"), [b"v".to_vec()]);
    };
    for standing in [false, true] {
        let root = scratch(&format!("cut-over-unread-{standing}"));
        let d = root.join("store");
        std::fs::create_dir_all(if standing { &d } else { &root }).unwrap();
        let mode = |m| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(m));
        mode(0o300).unwrap();
        Db::trace_dir_io(&d, true);
        let r = std::thread::scope(|s| {
            let t = s.spawn(|| {
                without_override();
                let e = std::fs::read_dir(&root).map(drop).unwrap_err();
                assert_eq!(e.raw_os_error(), Some(libc::EACCES), "premise");
                made(&d)
            });
            t.join().unwrap()
        });
        mode(0o700).unwrap();
        r.unwrap();
        let synced = Db::trace_dir_io(&d, false);
        let whole = synced.iter().any(|(w, p)| *w == "syncfs" && *p == d);
        assert_eq!(whole, !standing, "the name's sync: {synced:?}");
        holds(&d);
        let _ = std::fs::remove_dir_all(&root);

        std::fs::create_dir_all(if standing { &d } else { &root }).unwrap();
        let both: [&Path; 2] = [&root, &d];
        let s = cutfs::watch(&both[..1 + usize::from(standing)]);
        let at = std::fs::canonicalize(&root).unwrap();
        s.fault(Box::new(move |w, p| {
            (w == "fsync" && p == at).then_some(libc::EINVAL)
        }));
        let r = made(&d);
        assert!(s.faults() > 0, "premise: the directory's sync failed");
        drop(s);
        if standing {
            r.unwrap();
            holds(&d);
        } else {
            let e = r.expect_err("a name made here and not synced");
            assert!(e.to_string().contains("could not be synced"), "{e}");
            assert!(!d.exists(), "taken back");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A store's first log file is named durably before a second is made, since
/// an open reads the second with the first gone as the first retired
/// (`Manifest::needs_log`): over a checkpoint, whose first open makes the
/// file and leaves its name owed, the first rotation syncs the directory
/// under a policy that had synced nothing. Held to the call and not to a
/// cut: the layer keeps a directory's names in the order they were made, and
/// a filesystem need not.
#[test]
fn the_first_rotation_of_a_checkpoints_log_syncs_its_directory() {
    let opts = no_runs(Options {
        run_spare: false,
        seal_rotates_wal: false,
        seal_bytes: 16 << 10,
        l0_trigger: 1000,
        ..common::files(every(u32::MAX))
    });
    let root = scratch("cut-first-rotation");
    let (d, c) = (root.join("store"), root.join("checkpoint"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    db.checkpoint(&c).unwrap();
    drop(db);
    let s = cutfs::watch(&[&c]);
    let mut db = Db::open(&c, opts.clone()).unwrap();
    // The seals held short of their syncs, the directory's among them.
    db.hold_seal_durable(true);
    let from = s.trail().len();
    let synced = || log_and_dir_syncs(&s.trail().split_off(from), &c).1;
    let logs = || names(&c).iter().filter(|n| n.starts_with("wal-")).count();
    let mut i = 400;
    while logs() < 2 {
        assert_eq!(synced(), 0, "premise: nothing syncs it before");
        i -= 1;
        db.put(&key(i), &[b'v'; 100]);
        db.commit().unwrap();
    }
    assert_eq!(synced(), 1, "the first file's name");
    while logs() < 3 {
        i -= 1;
        db.put(&key(i), &[b'v'; 100]);
        db.commit().unwrap();
    }
    assert_eq!(synced(), 1, "a later rotation owes it to the policy");
    db.hold_seal_durable(false);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// A log file an open makes, or finds with nothing in it, has a name no
/// barrier may have covered: the first commit an open's life acknowledges
/// covers it. The first open of a checkpoint, which holds no log; the
/// open after one killed before it wrote; and a store killed after a
/// rotation made its file and before that file's name was synced.
#[test]
fn a_commit_after_an_open_covers_the_name_of_a_log_file_that_held_nothing() {
    let opts = no_runs(Options {
        run_spare: false,
        ..common::files(base())
    });
    for case in ["checkpoint", "checkpoint-killed", "bare"] {
        let root = scratch(&format!("cut-new-log-{case}"));
        let (d, c) = (root.join("store"), root.join("checkpoint"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.put(b"b", b"before");
        db.put(b"a", b"before");
        let at = if case == "bare" {
            db.commit().unwrap();
            db.flush().unwrap();
            db.close().unwrap();
            let logs = names(&d).into_iter().filter(|n| n.starts_with("wal-"));
            for n in logs {
                let f = std::fs::OpenOptions::new().write(true).open(d.join(n));
                f.unwrap().set_len(24).unwrap();
            }
            d.clone()
        } else {
            db.checkpoint(&c).unwrap();
            drop(db);
            assert!(!names(&c).iter().any(|n| n.starts_with("wal-")), "premise");
            c.clone()
        };
        let s = cutfs::watch(&[&at]);
        if case == "checkpoint-killed" {
            Db::open(&at, opts.clone()).unwrap().crash();
        }
        if case != "checkpoint" {
            let logs: Vec<String> = names(&at)
                .into_iter()
                .filter(|n| n.starts_with("wal-"))
                .collect();
            assert_eq!(logs.len(), 1, "premise: {case}: {logs:?}");
            let log = at.join(&logs[0]);
            let held = std::fs::read(&log).unwrap();
            assert!(held.len() <= 64, "premise: {case}: a header alone");
            if case == "bare" {
                std::fs::remove_file(&log).unwrap();
                std::fs::write(&log, &held).unwrap();
            }
        }
        let mut db = Db::open(&at, opts.clone()).unwrap();
        db.put(b"zz", b"after");
        db.put(b"aa", b"after");
        db.commit().unwrap();
        s.cut_now();
        drop(db);
        s.restore(Mode::Drop);
        drop(s);
        let db = Db::open(&at, opts.clone()).unwrap();
        for (k, v) in [(b"zz", b"after"), (b"aa", b"after")] {
            assert_eq!(
                read_vec(&db, k),
                [v.to_vec()],
                "{case}: an acknowledged commit"
            );
        }
        assert_eq!(read_vec(&db, b"a"), [b"before".to_vec()], "{case}");
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Under every policy, a sync of what the open replayed that fails fails
/// the open, in words that name what it could not make durable, and
/// leaves the directory as found, but for the mark that says the
/// directory's sync failed (`dir-lost`): with nothing else for the open to
/// do, and with a name for it to sweep, which it has not swept. The log's sync
/// and the directory's, in the clear and under a cipher, over a store a
/// life under a policy that syncs nothing left.
#[test]
fn an_open_that_cannot_sync_what_it_replayed_fails_and_leaves_the_directory_as_found() {
    for (name, opts, due) in [(
        "open-sync-fails",
        no_runs(every(u32::MAX)),
        "seal-00009998.tmp",
    )]
    .into_iter()
    .chain(ciphered_with([(
        "open-sync-fails-cipher",
        every(u32::MAX),
        "supdb.cipher.tmp",
    )])) {
        for (what, words) in [
            ("log", "the open could not make durable wal-"),
            (
                "directory",
                "the open could not make durable the directory that names the log",
            ),
        ] {
            let policies = [
                SyncPolicy::Always,
                SyncPolicy::EveryN(u32::MAX),
                SyncPolicy::Explicit,
            ];
            // A log short enough for the open to sync it on its own thread,
            // and one it syncs on another.
            for (commits, planted, sync) in [(6, false), (6, true), (300, false), (300, true)]
                .into_iter()
                .flat_map(|(c, p)| policies.map(|s| (c, p, s)))
            {
                let d = scratch(name);
                let s = cutfs::watch(&[&d]);
                let mut db = Db::create(&d, opts.clone()).unwrap();
                for c in 0..commits {
                    write(&mut db, c);
                    db.commit().unwrap();
                }
                db.crash();
                if planted {
                    std::fs::write(d.join(due), b"left").unwrap();
                    // The premise: an open of a copy sweeps it.
                    let copy = scratch(&format!("{name}-copy"));
                    for (n, b) in files_of(&d) {
                        std::fs::write(copy.join(n), b).unwrap();
                    }
                    drop(Db::open(&copy, opts.clone()).unwrap());
                    assert!(!copy.join(due).exists(), "{name}: premise: {due} is swept");
                    let _ = std::fs::remove_dir_all(&copy);
                }
                let found = files_of(&d);
                let mut armed = true;
                s.fault(Box::new(move |w, p| {
                    let hit = if what == "log" {
                        a_log_sync(w, p)
                    } else {
                        a_dir_sync(w, p)
                    };
                    if armed && hit {
                        armed = false;
                        return Some(libc::EIO);
                    }
                    None
                }));
                let tag = format!(
                    "{name}, the {what}'s sync, {commits} commits, planted: {planted}, {sync:?}"
                );
                let reopen = Options {
                    sync,
                    ..opts.clone()
                };
                let e = match Db::open(&d, reopen) {
                    Ok(_) => panic!("{tag}: opened"),
                    Err(e) => e.to_string(),
                };
                assert_eq!(s.faults(), 1, "{tag}: premise, one sync failed");
                assert!(e.contains(words), "{tag}: {e}");
                let mut after = files_of(&d);
                let marked = after.len();
                after.retain(|(n, _)| n != "dir-lost");
                assert_eq!(
                    marked - after.len(),
                    usize::from(what == "directory"),
                    "{tag}: the mark"
                );
                assert!(
                    after == found,
                    "{tag}: the directory was changed: {:?} to {:?}",
                    found.iter().map(|(n, b)| (n, b.len())).collect::<Vec<_>>(),
                    after.iter().map(|(n, b)| (n, b.len())).collect::<Vec<_>>()
                );
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
}

/// A store under a cipher that a test crashed (`Db::crash`) opens again
/// in the same process, as a killed one's does in the next: nothing of
/// the crashed store runs or is registered. A store that is open still
/// refuses a second open.
#[test]
#[cfg(feature = "cipher")]
fn a_crashed_store_under_a_cipher_opens_again_in_its_process_and_a_live_one_refuses() {
    for (name, opts) in [("crash-cipher-one", one(cipher(base())))]
        .into_iter()
        .chain(ciphered([("crash-cipher", base())]))
    {
        let d = scratch(name);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..30 {
            db.append(&key(i), &val(i));
        }
        db.commit().unwrap();
        // Live: a second open is refused.
        let e = Db::open(&d, opts.clone()).err().expect("a second open");
        assert!(
            e.to_string().contains("open in this process already")
                || e.to_string().contains("is open"),
            "{name}: a second open refused as {e}"
        );
        db.crash();
        let db = Db::open(&d, opts.clone())
            .unwrap_or_else(|e| panic!("{name}: the open after a crash: {e}"));
        assert_eq!(read_vec(&db, &key(0)), vec![val(0)], "{name}");
        // And the store opened after it refuses one as any does.
        assert!(Db::open(&d, opts.clone()).is_err(), "{name}: a second open");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A directory's names and the bytes of each file in it.
fn listing(d: &Path) -> Vec<(String, Vec<u8>)> {
    names(d)
        .into_iter()
        .map(|n| {
            let b = std::fs::read(d.join(&n)).unwrap_or_default();
            (n, b)
        })
        .collect()
}

/// A store made at `d` under `opts`, a commit in it, closed.
fn store_with_a_commit(d: &Path, opts: &Options) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    db.close().unwrap();
}

fn holds_the_commit(d: &Path, opts: &Options, what: &str) {
    let db = Db::open(d, opts.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(read_vec(&db, b"k"), vec![b"v".to_vec()], "{what}");
    drop(db);
}

/// A store is created only in an empty directory or over a creation that
/// never finished: over a finished store, of files or in one file, in the
/// clear or under a cipher, the creation is refused by its words with the
/// directory as found, name for name and byte for byte, and the store
/// reads back whole; over a damaged slot and over a file of another the
/// same, and no `LOCK` is made where there was none.
#[test]
fn a_creation_over_anything_but_nothing_or_an_unfinished_creation_is_refused() {
    for (name, opts) in [("over-files", base()), ("over-one", one(base()))]
        .into_iter()
        .chain(ciphered([
            ("over-cipher", base()),
            ("over-one-cipher", one(base())),
        ]))
    {
        let d = scratch(name);
        store_with_a_commit(&d, &opts);
        let before = listing(&d);
        let e = Db::create(&d, opts.clone()).err().expect("refused");
        assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{name}: {e}");
        assert!(
            e.to_string().contains("holds a store")
                && e.to_string().contains("nothing was removed"),
            "{name}: {e}"
        );
        assert!(
            listing(&d) == before,
            "{name}: the creation changed the directory"
        );
        holds_the_commit(&d, &opts, name);
        let _ = std::fs::remove_dir_all(&d);
    }
    // A slot damaged by a flipped byte: damage, not absence.
    let d = scratch("over-damaged");
    store_with_a_commit(&d, &base());
    let mut slot = std::fs::read(d.join("manifest")).unwrap();
    let at = slot.len() / 2;
    slot[at] ^= 0x40;
    std::fs::write(d.join("manifest"), &slot).unwrap();
    let before = listing(&d);
    let e = Db::create(&d, base()).err().expect("refused");
    assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{e}");
    assert!(
        listing(&d) == before,
        "the creation changed a damaged store"
    );
    let _ = std::fs::remove_dir_all(&d);
    // A file of another: refused, and no lock made beside it.
    for (name, opts) in [("over-foreign", base())]
        .into_iter()
        .chain(ciphered([("over-foreign-cipher", base())]))
    {
        let d = scratch(name);
        std::fs::write(d.join("notes.txt"), b"mine").unwrap();
        let e = Db::create(&d, opts).err().expect("refused");
        assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{name}: {e}");
        assert!(e.to_string().contains("files of another"), "{name}: {e}");
        assert_eq!(names(&d), vec!["notes.txt"], "{name}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The slots of a store taken away leave no unfinished creation, whatever
/// says one was begun: a cipher's marker stands for a store's whole life. The
/// open and the creation are refused and the directory left as found, with
/// the log's commits in it, of files and in one file, in the clear and under a
/// cipher, before a flush and after one; and the slots put back, every commit
/// reads. The open names the log file that stands, where nothing else says
/// that a slot did.
#[test]
fn a_store_whose_slots_are_gone_is_no_unfinished_creation() {
    for (name, opts) in [("slots-gone", base()), ("slots-gone-one", one(base()))]
        .into_iter()
        .chain(ciphered([
            ("slots-gone-cipher", base()),
            ("slots-gone-one-cipher", one(base())),
        ]))
    {
        // One commit, whose records are in the log's first page alone, under a
        // page header that says nothing before it was durable; and more.
        for (commits, flushed) in [(1, false), (50, false), (50, true)] {
            let tag = format!("{name}, {commits} commits, flushed {flushed}");
            let d = scratch(name);
            let mut db = Db::create(
                &d,
                Options {
                    sync: SyncPolicy::Always,
                    seal_bytes: 4 << 20,
                    ..no_runs(opts.clone())
                },
            )
            .unwrap();
            for c in 0..commits {
                write(&mut db, c);
                db.commit().unwrap();
            }
            if flushed {
                db.flush().unwrap();
                db.close().unwrap();
            } else {
                db.crash();
            }
            let slots: Vec<(PathBuf, Vec<u8>)> = ["manifest", "manifest.alt"]
                .iter()
                .map(|n| d.join(n))
                .map(|p| (p.clone(), std::fs::read(&p).unwrap()))
                .collect();
            for (p, _) in &slots {
                std::fs::remove_file(p).unwrap();
            }
            let before = listing(&d);
            let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
            assert_ne!(e.kind(), supdb::ErrorKind::NoStore, "{tag}: {e}");
            assert!(
                e.to_string().contains("no manifest slot can be read"),
                "{tag}: {e}"
            );
            if !flushed {
                assert!(e.to_string().contains("wal-00000000"), "{tag}: {e}");
            }
            let e = Db::create(&d, opts.clone()).map(drop).unwrap_err();
            assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{tag}: {e}");
            assert!(listing(&d) == before, "{tag}: the directory changed");
            for (p, b) in &slots {
                std::fs::write(p, b).unwrap();
            }
            holds_a_prefix(&d, &opts, commits, commits).unwrap_or_else(|e| panic!("{tag}: {e}"));
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A creation refused at any step after its lock puts back what it made
/// -- the vault's marker, the data file of a store in one file, the log
/// and its spare, the creation's temp name, the first slot and the second,
/// the `LOCK` -- and answers the failure: a creation that answers it made
/// no store. Each step of a creation is failed in turn -- a file made, a
/// write, a name changed or taken, a sync -- in the clear and under a
/// cipher, of files and in one file, until one creation meets no failure:
/// the refusal says the failure, and the directory is as it was found; a
/// creation that goes on without the step makes a store that keeps what it
/// is given. (The segment work's thread, which a creation starts last, is
/// refused by `db::refused_threads`. A directory the creation made, taken back, is `tests/cipher.rs`'s: the
/// layer keeps the names in a directory it watches, not that directory's
/// own.)
#[test]
fn a_creation_failed_after_its_lock_leaves_the_directory_as_found() {
    for (name, opts) in [("lockfail", base()), ("lockfail-one", one(base()))]
        .into_iter()
        .chain(ciphered([
            ("lockfail-cipher", base()),
            ("lockfail-one-cipher", one(base())),
        ]))
    {
        let mut failed: Vec<(String, PathBuf)> = Vec::new();
        let mut went_on = std::collections::BTreeSet::new();
        let mut k = 0;
        let root = loop {
            assert!(k < 200, "{name}: a creation of more than 200 steps");
            // As the kernel resolves it: the layer's paths are, and a
            // failed step is read by its path under the root.
            let root = std::fs::canonicalize(scratch(&format!("{name}-{k}"))).unwrap();
            let d = root.join("store");
            std::fs::create_dir(&d).unwrap();
            let before = root_names(&root);
            let s = cutfs::watch(&[&root]);
            let steps = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = steps.clone();
            s.fault(Box::new(move |w: &str, p: &Path| {
                let mut v = seen.lock().unwrap();
                v.push((w.to_string(), p.to_path_buf()));
                (v.len() == k + 1).then_some(libc::EIO)
            }));
            let made = Db::create(&d, opts.clone());
            drop(s);
            let e = match made {
                Ok(db) if steps.lock().unwrap().len() <= k => {
                    // Past the creation's last step: every one was failed.
                    drop(db);
                    break root;
                }
                Ok(mut db) => {
                    let (w, p) = steps.lock().unwrap()[k].clone();
                    db.put(b"k", b"v");
                    db.commit()
                        .unwrap_or_else(|e| panic!("{name}: past {w} of {}: {e}", p.display()));
                    db.close().unwrap();
                    let db = Db::open(&d, opts.clone()).unwrap();
                    assert_eq!(read_vec(&db, b"k"), [b"v".to_vec()], "{name}: past {w}");
                    drop(db);
                    went_on.insert(w);
                    let _ = std::fs::remove_dir_all(&root);
                    k += 1;
                    continue;
                }
                Err(e) => e,
            };
            let at = steps.lock().unwrap().get(k).cloned();
            let (w, at) =
                at.unwrap_or_else(|| panic!("{name} {k}: refused with no step failed: {e}"));
            // By its path under its own root: each step has a root of its own.
            failed.push((w, at.strip_prefix(&root).unwrap_or(&at).to_path_buf()));
            assert!(
                e.to_string().contains("Input/output error")
                    && !e.to_string().contains("not all put back")
                    && !e.to_string().contains("could not be kept"),
                "{name} {k}: {e}"
            );
            assert_eq!(
                root_names(&root),
                before,
                "{name} {k}: the creation changed the directory, {:?}",
                failed.last().unwrap()
            );
            let _ = std::fs::remove_dir_all(&root);
            k += 1;
        };
        let _ = std::fs::remove_dir_all(&root);
        // The premise: the steps failed reach past the barrier -- the first
        // slot's sync, and a sync of the directory after it, which the
        // second slot's making issues.
        let d = Path::new("store");
        let slot = failed
            .iter()
            .position(|(w, p)| w.contains("sync") && *p == d.join("manifest.tmp"))
            .unwrap_or_else(|| panic!("{name}: the first slot's sync was not failed: {failed:?}"));
        assert!(
            failed[slot + 1..]
                .iter()
                .any(|(w, p)| w.contains("sync") && *p == d),
            "{name}: no directory's sync after the first slot's was failed: {failed:?}"
        );
        let of = |what: &str| failed.iter().filter(|(w, _)| w.contains(what)).count();
        assert!(
            of("rename") > 0 && of("create") > 0 && of("write") > 0,
            "{name}: a name changed, a file made and a write, each failed: {failed:?}"
        );
        // What a creation does without is its asks of the device alone.
        eprintln!("{name}: {k} steps failed, gone on past {went_on:?}");
        let synced = |f: &Path| failed.iter().any(|(w, p)| w.contains("sync") && p == f);
        if name.contains("cipher") {
            assert!(
                synced(&d.join("supdb.cipher.tmp")),
                "{name}: the marker's sync was not failed: {failed:?}"
            );
        }
        if name.contains("one") {
            assert!(
                synced(&d.join("store.one")),
                "{name}: the data file's sync was not failed: {failed:?}"
            );
        }
    }
}

/// A refused creation's put back stopped at any of its steps, by a device
/// that answers nothing more or by a power cut, leaves no store, which an
/// open says and a creation takes, or, where it had not begun, the empty
/// store the creation had made: never files an open calls damaged and a
/// creation a store.
#[test]
fn a_put_back_stopped_at_any_step_leaves_a_creation_that_never_finished() {
    for (name, opts) in [("backstop", base()), ("backstop-one", one(base()))]
        .into_iter()
        .chain(ciphered([
            ("backstop-cipher", base()),
            ("backstop-one-cipher", one(base())),
        ]))
    {
        // The steps of a creation that none fails, the last sync of which
        // is the one refused below: everything it makes stands by then.
        let refused = |own: bool| {
            let root = scratch(name);
            let d = if own {
                root.join("store")
            } else {
                root.clone()
            };
            let s = cutfs::watch(&[&root]);
            let steps = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = steps.clone();
            s.fault(Box::new(move |w: &str, _: &Path| {
                seen.lock().unwrap().push(w.to_string());
                None
            }));
            let made = Db::create(&d, opts.clone()).unwrap();
            let steps = steps.lock().unwrap().clone();
            made.crash();
            drop(s);
            let _ = std::fs::remove_dir_all(&root);
            steps.iter().rposition(|w| w.contains("sync")).unwrap()
        };
        // The directory the caller's, or the creation's own: the layer lays
        // back the names in a directory and not a directory, so no cut there.
        for (cut, own) in [(false, false), (true, false), (false, true)] {
            let refused = refused(own);
            let (mut stood, mut none) = (0, 0);
            for after in 1.. {
                assert!(after < 64, "{name}: a put back of more than 64 steps");
                let root = scratch(&format!("{name}-{cut}-{own}-{after}"));
                let d = if own {
                    root.join("store")
                } else {
                    root.clone()
                };
                let s = cutfs::watch(&[&root]);
                let mut n = 0;
                s.fault(Box::new(move |_: &str, _: &Path| {
                    n += 1;
                    (n == refused + 1 || !cut && n > refused + after).then_some(libc::EIO)
                }));
                if cut {
                    s.cut_at((refused + after) as u64);
                }
                let e = Db::create(&d, opts.clone())
                    .err()
                    .expect("the creation's sync failed");
                assert!(e.to_string().contains("Input/output error"), "{name}: {e}");
                let whole = match cut {
                    true => !s.taken(),
                    false => !e.to_string().contains("not all put back"),
                };
                if cut && !whole {
                    s.restore(Mode::Drop);
                }
                // Each group of names behind a sync of the directory, which
                // no cut of the layer shows: it keeps a directory's changes
                // in the order they were made.
                if whole && !cut {
                    let calls: Vec<String> = s
                        .trail()
                        .into_iter()
                        .skip_while(|l| !(l.contains("unlink") && l.ends_with("/manifest.alt")))
                        .collect();
                    let at = |what: &str, of: &str| {
                        calls
                            .iter()
                            .position(|l| l.contains(what) && l.ends_with(of))
                            .unwrap_or_else(|| panic!("{name}: no {what} of {of}: {calls:#?}"))
                    };
                    let slot = at("rename", "/manifest.tmp");
                    let (log, temp) =
                        (at("unlink", "/wal-00000000"), at("unlink", "/manifest.tmp"));
                    let synced = |r: std::ops::Range<usize>| {
                        let dir = format!("/{}", d.file_name().unwrap().to_str().unwrap());
                        calls[r]
                            .iter()
                            .any(|l| l.contains("fsync") && l.ends_with(&dir))
                    };
                    assert!(
                        slot < log && synced(slot..log) && synced(log..temp),
                        "{name}: {calls:#?}"
                    );
                }
                drop(s);
                let tag = format!(
                    "{name}, cut {cut}, own {own}, stopped at step {after}: {:?}",
                    if d.exists() { names(&d) } else { vec![] }
                );
                match Db::open(&d, opts.clone()) {
                    Ok(db) => {
                        assert_eq!(db.count(b"k").unwrap(), 0, "{tag}");
                        stood += 1;
                        drop(db);
                    }
                    Err(e) => {
                        assert_eq!(e.kind(), supdb::ErrorKind::NoStore, "{tag}: {e}");
                        none += 1;
                        let mut db =
                            Db::create(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
                        db.put(b"k", b"v");
                        db.commit().unwrap();
                        db.close().unwrap();
                    }
                }
                let _ = std::fs::remove_dir_all(&root);
                if whole {
                    break;
                }
            }
            println!("{name}, cut {cut}, own {own}: {stood} left the empty store, {none} no store");
            assert!(
                none > 2 && (cut || stood > 0),
                "{name}: premise: {stood}, {none}"
            );
        }
    }
}

/// A refused creation that made its directory leaves it where another
/// creation has begun in it since the `LOCK` went, and has put back all that
/// was its own.
#[test]
fn a_put_back_leaves_a_directory_another_creation_has_begun_in() {
    let root = std::fs::canonicalize(scratch("backbeside")).unwrap();
    let d = root.join("store");
    let s = cutfs::watch(&[&root]);
    s.fault(Box::new(move |w: &str, p: &Path| {
        (w.contains("sync") && p.ends_with("manifest.tmp")).then_some(libc::EIO)
    }));
    // The directory's sync once its `LOCK` is unlinked.
    let at = d.clone();
    s.before_sync(std::sync::Arc::new(move |_: &str, p: &Path| {
        if p == at && std::fs::read_dir(&at).unwrap().next().is_none() {
            std::fs::write(at.join("LOCK"), b"").unwrap();
        }
    }));
    let e = Db::create(&d, base())
        .err()
        .expect("the slot's sync failed");
    drop(s);
    assert!(!e.to_string().contains("not all put back"), "{e}");
    assert_eq!(root_names(&root), ["store", "store/LOCK"]);
    drop(Db::create(&d, base()).unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

/// A refused creation's put back, cut before each step it takes: what a
/// power cut or a death there leaves is the store the creation had made,
/// under its first slot, whole and empty, or a creation that never
/// finished, which an open reads as no store and the next creation takes.
/// The sync refused is the creation's last, so that both slots stand and
/// all that a put back removes is there.
#[test]
fn a_refused_creations_put_back_cut_at_any_step_leaves_no_store_part_way() {
    for (name, opts) in [("backcut", base()), ("backcut-one", one(base()))]
        .into_iter()
        .chain(ciphered([
            ("backcut-cipher", base()),
            ("backcut-one-cipher", one(base())),
        ]))
    {
        let d = std::fs::canonicalize(scratch(name)).unwrap();
        let syncs = |s: &cutfs::Session| {
            let t = s.trail();
            t.iter()
                .filter(|l| l.contains(" fsync ") || l.contains(" fdatasync "))
                .count()
        };
        let s = cutfs::watch(&[&d]);
        let db = Db::create(&d, opts.clone()).unwrap();
        let last = syncs(&s);
        drop((db, s));
        // One creation, its last sync refused, cut before step `at` where
        // one is asked for: the session, and the names each step changed.
        let refused = |at: Option<u64>| {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                std::fs::remove_file(e.path()).unwrap();
            }
            sync_dir(&d);
            let s = cutfs::watch(&[&d]);
            let mut n = 0;
            s.fault(Box::new(move |w: &str, _: &Path| {
                n += usize::from(w == "fsync" || w == "fdatasync");
                (n == last && w.ends_with("sync")).then_some(libc::EIO)
            }));
            if let Some(at) = at {
                s.cut_at(at);
            }
            let e = Db::create(&d, opts.clone()).err().expect("refused");
            assert!(e.to_string().contains("Input/output error"), "{name}: {e}");
            s
        };
        let s = refused(None);
        assert!(names(&d).is_empty(), "{name}: {:?}", names(&d));
        let trail: Vec<String> = s
            .trail()
            .into_iter()
            .filter(|l| l.starts_with('s'))
            .collect();
        drop(s);
        let total = trail.len() as u64;
        let removes = trail.iter().rev().skip(1);
        let back = removes
            .take_while(|l| {
                l.contains(" unlink ")
                    || l.contains(" rename ")
                    || l.contains(" fsync ") && l.ends_with(&*d.to_string_lossy())
            })
            .count() as u64;
        assert!(back >= 5, "{name}: the premise, a put back: {trail:#?}");
        let mut seen = [0u32; 2];
        for at in total - back..=total {
            for mode in std::iter::once(Mode::Drop).chain((0..12).map(|t| Mode::Tear(at * 131 + t)))
            {
                let s = refused(Some(at));
                s.restore(mode);
                drop(s);
                let left = names(&d);
                let slot = left.iter().any(|n| n == "manifest");
                seen[usize::from(slot)] += 1;
                let tag = format!("{name}: cut before step {at} of {total}, {mode:?}: {left:?}");
                match Db::open(&d, opts.clone()) {
                    Ok(db) => {
                        assert!(slot, "{tag}: a store with no slot opened");
                        assert!(read_vec(&db, b"k").is_empty(), "{tag}");
                    }
                    Err(e) => {
                        assert!(!slot, "{tag}: {e}");
                        assert_eq!(e.kind(), supdb::ErrorKind::NoStore, "{tag}: {e}");
                        let made = Db::create(&d, opts.clone());
                        drop(made.unwrap_or_else(|e| panic!("{tag}: made again: {e}")));
                    }
                }
            }
        }
        assert!(
            seen.iter().all(|&n| n > 0),
            "{name}: the premise, cuts either side of the slot: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A creation that found its directory standing, and finds it gone once it
/// comes to make its `LOCK` -- another creation had made the directory, was
/// refused, and took it back -- makes it again and is a store.
#[test]
fn a_creation_whose_directory_is_taken_back_before_its_lock_makes_it_again() {
    for (name, opts) in [("goneback", base())]
        .into_iter()
        .chain(ciphered([("goneback-cipher", base())]))
    {
        let d = scratch(name);
        let at = d.clone();
        let seamed = Options {
            create_seam: Some(supdb::CreateSeam(std::sync::Arc::new(move || {
                std::fs::remove_dir(&at).unwrap();
            }))),
            ..opts.clone()
        };
        let mut db = Db::create(&d, seamed).unwrap_or_else(|e| panic!("{name}: {e}"));
        db.append(b"k", b"v");
        db.commit().unwrap();
        db.close().unwrap();
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(read_vec(&db, b"k"), vec![b"v".to_vec()], "{name}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Every name under `root`, a directory's own beside its parent's.
fn root_names(root: &Path) -> Vec<String> {
    let mut v = Vec::new();
    for n in names(root) {
        let p = root.join(&n);
        v.push(n.clone());
        if p.is_dir() {
            v.extend(names(&p).into_iter().map(|m| format!("{n}/{m}")));
        }
    }
    v
}

/// The creation's go-ahead is read under the store's lock. A store made,
/// committed to and closed between the creation's first listing and its
/// lock is refused, and reads back whole; held open there, the creation
/// meets its lock. And over an unfinished creation, a file of another
/// that comes between the two listings is seen by the second: the
/// creation is refused and sweeps nothing.
#[test]
fn a_creation_decides_under_the_lock() {
    for (name, opts) in [("race-files", base()), ("race-one", one(base()))]
        .into_iter()
        .chain(ciphered([("race-cipher", base())]))
    {
        // Finished and closed in the window.
        let d = scratch(name);
        let inner = opts.clone();
        let at = d.clone();
        let seamed = Options {
            create_seam: Some(supdb::CreateSeam(std::sync::Arc::new(move || {
                store_with_a_commit(&at, &inner);
            }))),
            ..opts.clone()
        };
        let e = Db::create(&d, seamed).err().expect("refused");
        assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{name}: {e}");
        holds_the_commit(&d, &opts, name);
        let _ = std::fs::remove_dir_all(&d);
        // Held open in the window: the lock's refusal, and one store.
        let d = scratch(&format!("{name}-held"));
        let held: std::sync::Arc<std::sync::Mutex<Option<Db>>> = Default::default();
        let (inner, at, keep) = (opts.clone(), d.clone(), held.clone());
        let seamed = Options {
            create_seam: Some(supdb::CreateSeam(std::sync::Arc::new(move || {
                let mut db = Db::create(&at, inner.clone()).unwrap();
                db.append(b"k", b"v");
                db.commit().unwrap();
                *keep.lock().unwrap() = Some(db);
            }))),
            ..opts.clone()
        };
        let e = Db::create(&d, seamed).err().expect("refused");
        assert!(
            matches!(
                e.kind(),
                supdb::ErrorKind::Locked | supdb::ErrorKind::Exists
            ),
            "{name}: {e}"
        );
        held.lock().unwrap().take().unwrap().close().unwrap();
        holds_the_commit(&d, &opts, name);
        let _ = std::fs::remove_dir_all(&d);
    }
    // An unfinished creation with a file of another arriving in the window.
    let d = scratch("race-unfinished");
    for n in ["LOCK", "manifest.tmp", "wal-00000000"] {
        std::fs::write(d.join(n), b"").unwrap();
    }
    let at = d.clone();
    let seamed = Options {
        create_seam: Some(supdb::CreateSeam(std::sync::Arc::new(move || {
            std::fs::write(at.join("notes.txt"), b"mine").unwrap();
        }))),
        ..base()
    };
    let e = Db::create(&d, seamed).err().expect("refused");
    assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{e}");
    assert_eq!(
        names(&d),
        vec!["LOCK", "manifest.tmp", "notes.txt", "wal-00000000"],
        "the sweep took a listing from before the lock"
    );
    let _ = std::fs::remove_dir_all(&d);
    // An unfinished creation that gains another of a creation's names in
    // the window: still one, swept by the listing under the lock, the new
    // name with it.
    let d = scratch("race-unfinished-grows");
    for n in ["LOCK", "manifest.tmp", "wal-00000000"] {
        std::fs::write(d.join(n), b"").unwrap();
    }
    const LEFT: &[u8] = b"left in the window";
    let at = d.clone();
    let seamed = Options {
        create_seam: Some(supdb::CreateSeam(std::sync::Arc::new(move || {
            std::fs::write(at.join("spare-00000000"), LEFT).unwrap();
        }))),
        ..base()
    };
    let db = Db::create(&d, seamed).expect("an unfinished creation is taken again");
    drop(db);
    let left: Vec<String> = names(&d)
        .into_iter()
        .filter(|n| std::fs::read(d.join(n)).is_ok_and(|b| b == LEFT))
        .collect();
    assert!(
        left.is_empty(),
        "the sweep took a listing from before the lock: {left:?} stands"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// An open opens a store and never makes one: an empty directory and one
/// of another's files are no store, answered by their words with nothing
/// made.
#[test]
fn an_open_makes_no_store() {
    for (name, opts) in [("open-empty", base()), ("open-empty-one", one(base()))]
        .into_iter()
        .chain(ciphered([("open-empty-cipher", base())]))
    {
        let d = scratch(name);
        let e = Db::open(&d, opts.clone()).err().expect("no store");
        assert_eq!(e.kind(), supdb::ErrorKind::NoStore, "{name}: {e}");
        assert!(e.to_string().contains("no store at"), "{name}: {e}");
        assert!(
            names(&d).is_empty(),
            "{name}: the open made {:?}",
            names(&d)
        );
        std::fs::write(d.join("notes.txt"), b"mine").unwrap();
        let e = Db::open(&d, opts.clone()).err().expect("no store");
        assert_eq!(e.kind(), supdb::ErrorKind::NoStore, "{name}: {e}");
        assert!(e.to_string().contains("files of another"), "{name}: {e}");
        assert_eq!(names(&d), vec!["notes.txt"], "{name}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The history of `drain_beside_merge`: `n` commits of three appends,
/// sealed every third so that pieces gather and a merge starts, the merge
/// held once its outputs are named and before its directory's sync; then
/// the merge let go and the drain begun at once, with its slot owed: the
/// drain joins the merge, so the merge's sync and its slot fall inside
/// the drain. The commits returned before the cut, and the steps the layer
/// had taken when the merge was let go, before which nothing of either is
/// done.
fn drain_beside_merge_history(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    n: usize,
) -> (usize, usize, u64) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    db.hold_merge_sync(true);
    let mut acked = 0;
    for c in 0..n {
        write(&mut db, c);
        db.commit().unwrap();
        if !s.taken() {
            acked = c + 1;
        }
        if c % 3 == 2 {
            db.seal().unwrap();
        }
    }
    // The merge, held: waited for by its count, under a bound.
    wait_for_with(
        || db.merge_waits_at_sync(),
        || format!("premise: a merge held at its sync: {:?}", db.seal_waits()),
    );
    let from = s.steps();
    let merges = db.seal_waits().merges;
    db.hold_merge_sync(false);
    let drained = db.flush();
    assert!(
        s.taken() || drained.is_ok(),
        "the drain beside a merge failed with no cut: {drained:?}"
    );
    assert!(
        s.taken() || db.seal_waits().merges > merges,
        "premise: the merge published inside the drain"
    );
    s.cut_now();
    drop(db);
    (acked, n, from)
}

/// A torn manifest slot inside a drain with its slot owed and a merge
/// publishing behind it (the entry on a torn slot): cut at every step from
/// the drain's start to past the merge's publish, each state dropped and
/// torn, and the store reopens to every commit acknowledged, in each form
/// a store is kept in; the tears of a slot inside that window counted.
#[test]
fn a_slot_torn_inside_a_drain_beside_a_merge_reopens_to_every_acknowledged_write() {
    for (form, opts) in forms() {
        let name = format!("torn-drain-{form}");
        let d = scratch(&name);
        let s = cutfs::watch(&[&d]);
        let (_, _, from) = drain_beside_merge_history(&d, &opts, &s, 48);
        let total = s.steps();
        assert!(total > from, "{name}: the drain took no step");
        s.restore(Mode::Drop);
        let (mut torn, mut cuts) = (0u64, 0u64);
        let mut fails = Vec::new();
        for at in from + 1..=total + 1 {
            for mode in [
                Mode::Drop,
                Mode::Tear(at * 131),
                Mode::TearSlot(at * 131 + 1),
            ] {
                clear(&d);
                s.restore(Mode::Drop);
                s.cut_at(at);
                let (acked, done, _) = drain_beside_merge_history(&d, &opts, &s, 48);
                let cut = s.cut_step();
                let trail = s.trail();
                s.restore(mode);
                cuts += 1;
                torn += u64::from(
                    s.torn()
                        .iter()
                        .any(|n| n == "manifest" || n == "manifest.alt"),
                );
                if let Err(e) = holds_a_prefix(&d, &opts, acked, done) {
                    fails.push(format!(
                        "{name}: cut before step {at} ({cut:?}), {mode:?}: {e}\n  {}",
                        trail.join("\n  ")
                    ));
                }
            }
            if fails.len() >= 3 {
                break;
            }
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
        assert!(fails.is_empty(), "{}", fails.join("\n\n"));
        eprintln!("{name}: {cuts} cuts from the drain's start, {torn} with a slot torn");
        assert!(torn > 0, "{name}: premise: a slot torn inside the window");
    }
}

/// A checkpoint where a link is refused copies each file and syncs it
/// through the handle that wrote the copy (`vault::copy_synced`): with the
/// writeback of a copy's write failed (`cutfs::WbFault`), that description
/// is told and the checkpoint answers the failure, leaving no store under
/// its name. A copy closed and synced through a later open would be told
/// nothing once its last description closed, and answer `Ok` over the
/// lost bytes. Made again with nothing failed, the checkpoint opens to
/// every commit.
#[test]
fn a_checkpoints_copy_whose_sync_fails_is_answered_and_leaves_nothing() {
    let d = scratch("ckpt-copy");
    let other = scratch_in(Path::new("/dev/shm"), "ckpt");
    let dest = other.join("dest");
    let mut db = Db::create(&d, common::files(base())).unwrap();
    for i in 0..60 {
        db.append(&key(i), &val(i));
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let s = cutfs::watch(&[&other]);
    // The writeback of the first write of a segment's copy fails: the write
    // answers `Ok` and its pages are lost (`cutfs::WbFault`). The copy is
    // synced by the description that wrote it, which is told.
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let f = failed.clone();
    s.fail_writeback(Box::new(move |w, p| {
        let segment = p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(".sup"));
        (w.contains("write") || w == "copy_file_range" || w == "sendfile")
            && segment
            && f.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
    }));
    let e = db
        .checkpoint(&dest)
        .expect_err("a checkpoint whose copy's sync failed answered Ok");
    assert_eq!(e.raw_os_error(), Some(libc::EIO), "{e}");
    assert!(
        failed.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "premise: a write of a segment's copy failed its writeback"
    );
    assert!(
        !dest.exists(),
        "a failed checkpoint left a store under its name"
    );
    drop(s);
    db.checkpoint(&dest).unwrap();
    drop(db);
    let back = Db::open(&dest, common::files(base())).unwrap();
    for i in 0..60 {
        assert!(
            read_vec(&back, &key(i)).contains(&val(i)),
            "the checkpoint holds commit {i}"
        );
    }
    drop(back);
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&d);
}

/// A loose log file is synced through the description its frames were
/// written through, which a writeback error of them is told to: where the
/// rotation is refused the handle it keeps of the file, it is refused
/// whole and made again by a later commit, and the sync answers the
/// failure. Rotated without the handle, the file was opened again for its
/// sync, which answered `Ok` over every commit the device had lost.
#[test]
fn a_rotation_refused_its_files_handle_loses_no_failure_of_the_file() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let d = scratch("loose-handle");
    let opts = Options {
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        direct_ingest: false,
        ..common::files(every(u32::MAX))
    };
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, opts).unwrap();
    db.hold_seal_landing(true);
    let first = db.wal_durable().0;
    let lost = std::sync::Arc::new(AtomicU64::new(0));
    let (l, of) = (lost.clone(), first.clone());
    s.fail_writeback(Box::new(move |w, p| {
        w.contains("write") && p.ends_with(of.file_name().unwrap()) && l.fetch_add(1, SeqCst) > 9
    }));
    db.fail_next_loose_wal_handle();
    let mut refused = 0;
    let mut i = 0;
    while db.seal_waits().wal_rotations == 0 {
        db.append(&key(i), &[7; 200]);
        if let Err(e) = db.commit() {
            assert!(e.to_string().contains("was not duplicated"), "{e}");
            assert_eq!(db.wal_durable().0, first, "the log goes on in its file");
            refused += 1;
        }
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    assert_eq!(refused, 1, "the refused rotation is answered once");
    assert!(
        lost.load(SeqCst) > 9 && db.seal_waits().rotated_unsynced > 0,
        "premise: a loose file with writes the device lost"
    );
    let e = db.sync().expect_err("a sync over writes the device lost");
    assert_eq!(e.raw_os_error(), Some(libc::EIO), "{e}");
    db.crash();
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store under `EveryN(u32::MAX)` whose runs grow to tens of megabytes, and
/// a commit of `keys` further ascending keys of two hundred bytes.
#[cfg(target_os = "linux")]
fn long_runs(d: &Path) -> (Options, Db) {
    let opts = Options {
        seal_bytes: 64 << 20,
        ..common::files(every(u32::MAX))
    };
    let db = Db::create(d, opts.clone()).unwrap();
    (opts, db)
}

#[cfg(target_os = "linux")]
fn long_key(i: usize) -> Vec<u8> {
    format!("key {i:08}").into_bytes()
}

#[cfg(target_os = "linux")]
fn long_commit(db: &mut Db, n: &mut usize, keys: usize) -> supdb::Result<()> {
    for i in *n..*n + keys {
        db.append(&long_key(i), &[7; 200]);
    }
    db.commit()?;
    // A store that takes no run fills its memory for as long as a wait for
    // what a run does lasts.
    assert!(
        *n > 0 || db.run_written_and_held().is_some(),
        "premise: the commits go to a run"
    );
    *n += keys;
    Ok(())
}

/// The bytes of a block of a run's table, and of its file a run's helper
/// waits for at a time (`RUN_BACK`).
#[cfg(target_os = "linux")]
const RUN_BLOCK: u64 = 2 << 20;

/// The blocks of a run's table that lie whole below `waits` waits: the
/// first block begins behind the file's head, so the last of them ends past
/// what was waited for.
#[cfg(target_os = "linux")]
fn blocks_below(waits: u64) -> u64 {
    waits.saturating_sub(1)
}

/// A run's blocks are given up behind a writeback its helper waited for,
/// and none behind one the device refused, the first or a later one. The
/// refusal is told once, to the helper's wait, and every wait and sync
/// after it answers `Ok`: the store keeps it all the same, in the device's
/// own code, and answers it to the next commit and to every call after.
/// The refused batch is read by nothing, every record committed before is
/// still read, and a power cut then leaves a prefix.
#[test]
#[cfg(target_os = "linux")]
fn a_run_gives_up_no_block_behind_a_refused_writeback() {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    for (nth, code) in [(1, libc::EIO), (3, libc::ENOSPC)] {
        let d = scratch(&format!("run-back-{nth}"));
        let s = cutfs::watch(&[&d]);
        let (opts, mut db) = long_runs(&d);
        let waits: Arc<AtomicU64> = Arc::default();
        let made = waits.clone();
        s.fault(Box::new(move |w, p| {
            (w == "sync_file_range"
                && named(p, "direct-")
                && made.fetch_add(1, Ordering::SeqCst) + 1 == nth)
                .then_some(code)
        }));
        let mut n = 0;
        let mut told = None;
        common::wait_for("a commit answering the refused writeback", || {
            told = long_commit(&mut db, &mut n, 1000).err();
            // No further ahead of the helper than the wait it has due: past
            // `sync_ahead` it syncs in a wait's place, and gives up every
            // block that covers. It starts once two blocks are full
            // (`AlignedWriter::landed`).
            let due = db.run_written_and_held().map_or(0, |(w, _)| w / RUN_BLOCK);
            let due = if due < 2 { 0 } else { due.min(nth) };
            common::wait_for("the helper's wait", || waits.load(Ordering::SeqCst) >= due);
            // Nor than the wait that was refused, until its answer is kept.
            common::wait_for("the refusal kept", || {
                due < nth || db.run_helper_refused() != Some(false)
            });
            told.is_some()
        });
        assert!(
            db.run_device_synced().is_none_or(|(b, _)| b == 0),
            "{nth}: premise: the waits alone gave blocks up"
        );
        assert_eq!(s.faults(), 1, "{nth}: premise: the device refused once");
        let e = told.unwrap();
        assert_eq!(e.raw_os_error(), Some(code), "{nth}: {e}");
        let gone = db.stream_recycled();
        let most = blocks_below(nth - 1);
        assert!(gone <= most, "{nth}: {gone} given up, {most} waited for");
        long_commit(&mut db, &mut n, 1).expect_err("a commit after a kept failure");
        db.sync().expect_err("a sync after a kept failure");
        assert_eq!(db.stream_recycled(), gone, "{nth}: a block given up since");
        for i in (0..n).step_by(97).chain([n - 1]) {
            assert_eq!(read_vec(&db, &long_key(i)), [[7; 200]], "{nth}: key {i}");
        }
        assert!(read_vec(&db, &long_key(n)).is_empty(), "{nth}: refused");
        s.cut_now();
        db.crash();
        s.restore(Mode::Drop);
        let db = Db::open(&d, opts).unwrap();
        let there = |i| !read_vec(&db, &long_key(i)).is_empty();
        let kept = (0..n).take_while(|&i| there(i)).count();
        assert!((kept..n + 1000).all(|i| !there(i)), "{nth}: no prefix");
        db.crash();
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run finished after a refused commit hears of the pages the device
/// lost before it, though another party was told of them first: `flush` and
/// `close` answer the error, or what they answered `Ok` for is there after a
/// power cut.
#[test]
fn a_run_finished_after_a_refused_commit_answers_for_pages_lost_before_it() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let mut wrong = Vec::new();
    for (one_file, close) in [(false, false), (false, true), (true, false), (true, true)] {
        let tag = format!("one file {one_file}, close {close}");
        let d = scratch(&format!("run-refused-lost-{one_file}-{close}"));
        // No merge, which would write the lost pages again from the cache.
        let opts = Options {
            one_file,
            sync: SyncPolicy::EveryN(u32::MAX),
            partition_bytes: Some(1 << 30),
            seal_bytes: 64 << 20,
            ..common::options()
        };
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..40 {
            db.append(&key(i), &[7; 200]);
            db.commit().unwrap();
        }
        // Another party's sync of the run fails, and it alone is told.
        s.fault(Box::new(|w, p| {
            (w == "fdatasync" && named(p, "direct-")).then_some(libc::EIO)
        }));
        let run = names(&d)
            .into_iter()
            .map(|n| d.join(n))
            .find(|p| named(p, "direct-") && std::fs::metadata(p).unwrap().len() > 0)
            .expect("premise: a run");
        let other = std::fs::File::open(run).unwrap();
        other.sync_data().expect_err("premise: another is told");
        drop(other);
        // The next commit's write is refused.
        let mut armed = true;
        s.fault(Box::new(move |w, p| {
            let hit = armed && w.contains("write") && named(p, "direct-");
            armed &= !hit;
            hit.then_some(libc::ENOSPC)
        }));
        db.append(&key(40), &[7; 200]);
        db.commit().expect_err("premise: the refused write");
        s.fault(Box::new(|_, _| None));
        let answer = if close {
            let answer = db.close();
            s.cut_now();
            answer
        } else {
            let answer = db.flush().and_then(|()| db.sync());
            s.cut_now();
            db.crash();
            answer
        };
        s.restore(Mode::Drop);
        drop(s);
        if answer.is_ok() {
            match Db::open(&d, opts) {
                Err(e) => wrong.push(format!("{tag}: answered Ok, then: {e}")),
                Ok(db) => {
                    let there = |&i: &usize| read_vec(&db, &key(i)) == [[7; 200]];
                    let kept = (0..40).filter(there).count();
                    if kept < 40 {
                        wrong.push(format!("{tag}: answered Ok, {kept} of 40 there"));
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    assert_eq!(wrong, [""; 0]);
}

/// Where a wait for a range says nothing of the bytes -- an overlay mount,
/// whose files answer it `0` with nothing written, or a system without the
/// call -- a sync says it, and no block is given up but behind one. The
/// helper makes the one sync in the wait's place and then one for each
/// `sync_ahead`, not one for each wait, and nothing is refused.
#[test]
#[cfg(target_os = "linux")]
fn a_runs_blocks_go_behind_a_sync_where_no_wait_for_a_range_is_believed() {
    for (tag, code) in [
        ("overlay", None),
        ("nosys", Some(libc::ENOSYS)),
        ("inval", Some(libc::EINVAL)),
    ] {
        let d = scratch(&format!("run-norange-{tag}"));
        let s = cutfs::watch(&[&d]);
        let (opts, mut db) = long_runs(&d);
        match code {
            None => s.overlay(),
            Some(e) => s.fault(Box::new(move |w, p| {
                (w == "sync_file_range" && named(p, "direct-")).then_some(e)
            })),
        }
        let mut n = 0;
        common::wait_for("a block given up", || {
            long_commit(&mut db, &mut n, 1000).unwrap();
            db.stream_recycled() > 0
        });
        while db.run_written_and_held().unwrap().0 < 20 << 20 {
            long_commit(&mut db, &mut n, 1000).unwrap();
            let gone = db.stream_recycled() * RUN_BLOCK;
            let (synced, _) = db.run_device_synced().unwrap();
            assert!(gone <= synced, "{tag}: {gone} given up, {synced} synced");
        }
        let (_, syncs) = db.run_device_synced().unwrap();
        assert!((1..=3).contains(&syncs), "{tag}: {syncs} syncs");
        db.sync().unwrap();
        s.cut_now();
        db.crash();
        s.restore(Mode::Drop);
        let db = Db::open(&d, opts).unwrap();
        for i in (0..n).step_by(97).chain([n - 1]) {
            assert_eq!(read_vec(&db, &long_key(i)), [[7; 200]], "{tag}: key {i}");
        }
        db.crash();
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run's helper makes the sync its bytes are due for ahead of a wait for
/// a range: on a device no faster than the writer a wait is due at every
/// turn, and the sync would be left to the run's close. The third wait is
/// held until the writer is past `sync_ahead`, and the call after it is the
/// sync. Each wait covers the bytes it was made of (`RUN_BLOCK`) and gives up
/// no block past them, whatever has landed.
#[test]
#[cfg(target_os = "linux")]
fn a_runs_helper_syncs_by_its_bytes_whatever_waits_are_due() {
    use std::sync::{mpsc, Arc, Mutex};
    let d = scratch("run-back-turn");
    let s = cutfs::watch(&[&d]);
    let (_, mut db) = long_runs(&d);
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let (go, held) = mpsc::channel::<()>();
    let (c, held) = (calls.clone(), Mutex::new(held));
    s.before_sync(Arc::new(move |w, p| {
        if named(p, "direct-") && (w == "sync_file_range" || w == "fdatasync") {
            let made = {
                let mut c = c.lock().unwrap();
                c.push(w.to_string());
                c.len()
            };
            if made <= 3 {
                let wait = std::time::Duration::from_secs(50);
                let _ = held.lock().unwrap().recv_timeout(wait);
            }
        }
    }));
    let mut n = 0;
    let mut grow = |db: &mut Db, to: u64| {
        while db.run_written_and_held().is_none_or(|(w, _)| w < to) {
            long_commit(db, &mut n, 1000).unwrap();
        }
    };
    let made = |n: usize| {
        common::wait_for("the helper's next call", || {
            calls.lock().unwrap().len() >= n
        });
    };
    // Short of `sync_ahead`, so that what is due is a wait.
    grow(&mut db, 6 << 20);
    made(1);
    (0..2).for_each(|_| go.send(()).unwrap());
    made(3);
    let to = db.run_written_and_held().unwrap().0 + 1;
    grow(&mut db, to);
    assert_eq!(db.stream_recycled(), blocks_below(2), "two waits were made");
    grow(&mut db, 12 << 20);
    go.send(()).unwrap();
    made(4);
    assert_eq!(
        calls.lock().unwrap()[2..4],
        ["sync_file_range", "fdatasync"],
        "the sync is due by the bytes"
    );
    db.crash();
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A checkpoint that returned is durable under its name: on the layer's
/// trail its slot is written and synced under the temp name, that
/// directory is synced behind it, renamed, and the parent synced behind
/// the rename, last of everything. And a cut at every step of it, dropped
/// and torn, finds the name absent or the checkpoint whole, and whole once
/// the call has returned.
#[test]
fn a_checkpoint_cut_at_every_step_is_absent_or_whole_and_whole_once_it_returned() {
    for (form, opts) in [("files", common::files(base())), ("one", one(base()))] {
        let root = scratch(&format!("ckpt-cut-{form}"));
        let store = root.join("store");
        let dest = root.join("ckpt");
        let mut db = Db::create(&store, opts.clone()).unwrap();
        for i in 0..60 {
            db.append(&key(i), &val(i));
            db.commit().unwrap();
        }
        db.flush().unwrap();
        db.settle().unwrap();
        // Every form file built, where the store has them: a checkpoint's
        // steps are the files there are.
        db.zpages_settle().unwrap();
        let want: Vec<Vec<Vec<u8>>> = (0..37).map(|k| read_vec(&db, &key(k))).collect();
        assert_eq!(want.iter().flatten().count(), 60, "premise: every value");
        let real = std::fs::canonicalize(&root).unwrap();
        let (tmp, named) = (real.join("ckpt.checkpoint-tmp"), real.join("ckpt"));

        // The checkpoint's own steps: what the store's threads do beside it
        // falls under the root too, and moves no cut.
        let own = {
            let (tmp, named, real) = (tmp.clone(), named.clone(), real.clone());
            move |_: &str, p: &Path| p.starts_with(&tmp) || p.starts_with(&named) || p == real
        };
        let s = cutfs::watch(&[&root]);
        s.count_only(Box::new(own.clone()));
        db.checkpoint(&dest).unwrap();
        let total = s.steps();
        let whole_trail = s.trail();
        let beside: Vec<&String> = whole_trail.iter().filter(|l| l.starts_with('-')).collect();
        if !beside.is_empty() {
            eprintln!("{form}: calls of the store at rest beside its checkpoint: {beside:#?}");
        }
        let steps: Vec<(String, PathBuf)> = whole_trail
            .iter()
            .filter(|l| l.starts_with('s'))
            .map(|l| {
                let mut w = l.splitn(4, ' ').skip(2);
                (w.next().unwrap().into(), w.next().unwrap().into())
            })
            .collect();
        let mut from = 0;
        for (what, p) in [
            ("write", tmp.join("manifest")),
            ("fdatasync", tmp.join("manifest")),
            ("fsync", tmp.clone()),
            ("rename", named.clone()),
            ("fsync", real.clone()),
        ] {
            let at = steps[from..]
                .iter()
                .position(|(w, q)| w.ends_with(what) && *q == p)
                .unwrap_or_else(|| panic!("{form}: no {what} of {p:?} past {from}: {steps:?}"));
            from += at + 1;
        }
        assert!(
            !steps[from..]
                .iter()
                .any(|(_, p)| p.starts_with(&tmp) || p.starts_with(&named)),
            "{form}: the checkpoint did something after its parent's sync: {steps:?}"
        );
        drop(s);

        let whole = |ck: &Path| -> bool {
            let ck = Db::open(ck, opts.clone())
                .unwrap_or_else(|e| panic!("{form}: the checkpoint does not open: {e}"));
            (0..37).map(|k| read_vec(&ck, &key(k))).collect::<Vec<_>>() == want
        };
        let mut absent = 0;
        for at in 1..=total + 1 {
            for mode in [Mode::Drop, Mode::Tear(at * 131), Mode::Tear(at * 131 + 1)] {
                std::fs::remove_dir_all(&dest).unwrap();
                sync_dir(&root);
                // The store stays open beside the state laid, which is
                // read under a name of its own.
                let s = cutfs::watch(&[&root]);
                s.count_only(Box::new(own.clone()));
                s.cut_at(at);
                db.checkpoint(&dest).unwrap();
                let returned = !s.taken();
                assert_eq!(
                    returned,
                    at > total,
                    "{form}: {total} steps, cut at {at}; the first checkpoint's {whole_trail:#?}, \
                     this one's {:#?}",
                    s.trail()
                );
                s.cut_now();
                let laid = scratch(&format!("ckpt-laid-{form}"));
                s.restore_into(mode, &laid);
                drop(s);
                let ck = laid.join("ckpt");
                if ck.exists() {
                    assert!(whole(&ck), "{form}: cut before step {at}, {mode:?}");
                } else {
                    assert!(!returned, "{form}: {mode:?}: gone after its return");
                    absent += 1;
                }
                let _ = std::fs::remove_dir_all(&laid);
            }
        }
        assert!(absent > 0, "{form}: premise: a cut before the name");
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A checkpoint that fails, at its manifest or at its rename, leaves
/// nothing under either name, and the next one to the same place is made.
#[test]
fn a_checkpoint_that_fails_leaves_neither_name() {
    let root = scratch("ckfail");
    std::fs::create_dir_all(&root).unwrap();
    let (d, c) = (root.join("store"), root.join("copy"));
    let s = cutfs::watch(&[&root]);
    let mut db = Db::create(&d, base()).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    for (what, prefix) in [("write", "manifest"), ("rename", "copy")] {
        let before = s.faults();
        let mut armed = true;
        s.fault(Box::new(move |w, p| {
            let copys = p.components().any(|c| {
                let c = c.as_os_str().to_string_lossy();
                c.starts_with("copy")
            });
            if armed && w.contains(what) && copys && named(p, prefix) {
                armed = false;
                return Some(libc::ENOSPC);
            }
            None
        }));
        let e = db.checkpoint(&c).expect_err(what);
        assert_eq!(s.faults(), before + 1, "premise: the {what} failed");
        assert!(e.to_string().contains("No space left"), "{what}: {e}");
        assert_eq!(names(&root), ["store"], "after a failed {what}");
    }
    db.checkpoint(&c).unwrap();
    assert_eq!(names(&root), ["copy", "store"]);
    let ck = Db::open(&c, base()).unwrap();
    assert_eq!(read_vec(&ck, b"k"), vec![b"v".to_vec()]);
    drop((ck, db, s));
    let _ = std::fs::remove_dir_all(&root);
}

/// A checkpoint whose name cannot be made durable is answered as failed
/// and taken back, so the caller's next to the same path is made; and the
/// store it is of goes on.
#[test]
fn a_checkpoint_whose_parents_sync_fails_is_taken_back() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let root = scratch("cut-checkpoint-parent");
    let (d, c) = (root.join("store"), root.join("checkpoint"));
    std::fs::create_dir(&d).unwrap();
    let s = cutfs::watch(&[&root, &d]);
    let mut db = Db::create(&d, base()).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    let asked = std::sync::Arc::new(AtomicU64::new(0));
    let (n, at, to) = (asked.clone(), root.clone(), c.clone());
    s.fault(Box::new(move |w: &str, p: &Path| {
        // The one after the rename.
        (w == "fsync" && p == at && to.exists() && n.fetch_add(1, Ordering::SeqCst) == 0)
            .then_some(libc::EIO)
    }));
    // The checkpoint held by its `LOCK` at both of its last syncs: of the
    // directory it is built in, and of the parent's with its name made.
    let held = std::sync::Arc::new(AtomicU64::new(0));
    let (n, at, to) = (held.clone(), root.clone(), c.clone());
    s.before_sync(std::sync::Arc::new(move |w: &str, p: &Path| {
        let named = p == at && to.exists();
        if w == "fsync" && (named || p.ends_with("checkpoint.checkpoint-tmp")) {
            let of = if named { to.as_path() } else { p };
            let lock = std::fs::File::open(of.join("LOCK")).unwrap();
            assert!(lock.try_lock().is_err(), "{} is not held", of.display());
            n.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let e = db.checkpoint(&c).unwrap_err();
    assert_eq!(e.raw_os_error(), Some(libc::EIO), "{e}");
    assert_eq!(asked.load(Ordering::SeqCst), 1, "premise: the sync failed");
    assert_eq!(held.load(Ordering::SeqCst), 2, "premise: both syncs seen");
    assert_eq!(names(&root), ["store"], "the checkpoint was left");
    db.append(b"k2", b"v2");
    db.commit().unwrap();
    db.checkpoint(&c).unwrap();
    drop(db);
    drop(s);
    let ck = Db::open(&c, base()).unwrap();
    assert_eq!(read_vec(&ck, b"k2"), [b"v2".to_vec()]);
    drop(ck);
    let _ = std::fs::remove_dir_all(&root);
}

/// And where it cannot be taken back either, the answer says that the
/// directory stands, which the caller's next checkpoint there is refused for.
#[test]
fn a_checkpoint_that_cannot_be_taken_back_says_it_stands() {
    let root = scratch("cut-checkpoint-stands");
    let (d, c) = (root.join("store"), root.join("checkpoint"));
    std::fs::create_dir(&d).unwrap();
    let s = cutfs::watch(&[&root, &d]);
    let mut db = Db::create(&d, base()).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    let (at, to) = (root.clone(), c.clone());
    s.fault(Box::new(move |w: &str, p: &Path| {
        // The parent's sync, and the rename back.
        let last = w == "fsync" && p == at || w == "rename" && p == to;
        (last && to.exists()).then_some(libc::EIO)
    }));
    let e = db.checkpoint(&c).unwrap_err();
    assert_eq!(
        s.faults(),
        2,
        "premise: the sync and the rename back failed"
    );
    assert_eq!(names(&root), ["checkpoint", "store"], "premise: it stands");
    assert!(e.to_string().contains("could not be taken back"), "{e}");
    assert!(e.to_string().contains(&*c.to_string_lossy()), "{e}");
    drop((db, s));
    let ck = Db::open(&c, base()).unwrap();
    assert_eq!(read_vec(&ck, b"k"), [b"v".to_vec()]);
    drop(ck);
    let _ = std::fs::remove_dir_all(&root);
}

/// Two parties sync a run's file -- the writer, for a commit its policy
/// owes, and the segment work, at the run's close -- and each is told of a
/// writeback error by its own description: here the close's fsync takes
/// the error first and is held with that answer before it returns, and the
/// writer's due sync of the same file then runs. The writer must not
/// acknowledge over what the close's failed sync lost: either its commit
/// answers the failure, or the store reopens with every commit a sync
/// acknowledged.
#[test]
fn a_writers_sync_after_the_closes_failed_sync_of_one_run_acknowledges_nothing_lost() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    use std::sync::Arc;
    let d = scratch("close-first-failure");
    let opts = common::files(every(3));
    let s = cutfs::watch(&[&d]);
    // SAFETY: gettid reads this thread's id.
    let writer = unsafe { libc::syscall(libc::SYS_gettid) };
    let (failed, held, release, writer_syncs) = (
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    );
    {
        let failed = failed.clone();
        s.fault(Box::new(move |w, p| {
            // SAFETY: as above.
            let other = unsafe { libc::syscall(libc::SYS_gettid) } != writer;
            if other && w == "fsync" && named(p, "direct-") && failed.fetch_add(1, SeqCst) == 0 {
                return Some(libc::EIO);
            }
            None
        }));
        let (held, release) = (held.clone(), release.clone());
        s.after_sync(Arc::new(
            move |_w: &str, p: &Path, e: Option<i32>, _fd: libc::c_int| {
                if e == Some(libc::EIO) && named(p, "direct-") && held.fetch_add(1, SeqCst) == 0 {
                    let t = std::time::Instant::now();
                    while !release.load(SeqCst) && t.elapsed() < std::time::Duration::from_secs(30)
                    {
                        std::thread::yield_now();
                    }
                }
            },
        ));
        let writer_syncs = writer_syncs.clone();
        s.before_sync(Arc::new(move |w: &str, p: &Path| {
            // SAFETY: as above.
            let mine = unsafe { libc::syscall(libc::SYS_gettid) } == writer;
            if mine && w == "fdatasync" && named(p, "direct-") {
                writer_syncs.fetch_add(1, SeqCst);
            }
        }));
    }
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // A run of ordered ingest, its one commit left unsynced by the policy,
    // closed loose and handed to the segment work.
    db.append(b"r0001", b"run");
    db.commit().unwrap();
    db.seal().unwrap();
    let t = std::time::Instant::now();
    while held.load(SeqCst) == 0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(30),
            "premise: the close's fsync of the run's file failed and held: failed {}",
            failed.load(SeqCst)
        );
        std::thread::yield_now();
    }
    // The writer's commits until its policy's sync is due: it covers the
    // loose run.
    // The commit whose sync covers the loose run is the one the policy's
    // sync falls due at: the commits before it acknowledge nothing durable.
    let at = writer_syncs.load(SeqCst);
    let mut acked = Vec::new();
    for c in 0..3 {
        db.append(format!("a{c:04}").as_bytes(), b"after");
        let before = writer_syncs.load(SeqCst);
        let r = db.commit();
        if writer_syncs.load(SeqCst) > before {
            acked.push(r.is_ok());
        }
    }
    let synced_run = writer_syncs.load(SeqCst) > at;
    release.store(true, SeqCst);
    let flushed = db.flush();
    assert!(flushed.is_err(), "the flush after the failure answered Ok");
    assert!(
        synced_run,
        "premise: the writer's due sync covered the run's file"
    );
    // How the writer was told: its own open of the run's file, taken when
    // the file was made (`vault::Watch`), owed the error by the close's.
    let trail = s.trail();
    let owed = trail.iter().filter(|l| l.contains("is owed errno")).count();
    assert_eq!(
        acked,
        [false],
        "the due commit after the close's failure: {trail:#?}"
    );
    assert_eq!(owed, 1, "the writer's sync was owed the close's error");
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    drop(s);
    let back = Db::open(&d, opts).unwrap();
    let run_held = !read_vec(&back, b"r0001").is_empty();
    drop(back);
    let _ = std::fs::remove_dir_all(&d);
    assert!(
        !acked.iter().any(|&a| a) || run_held,
        "the writer acknowledged a sync of the run's file after the close's sync had \
         failed on the same description, and the reopen lacks the run's commit"
    );
}

/// A drain's run: the writer's presync of the run's records goes through
/// the run's own open of its file (`Db::run_watch`), beside the seal
/// thread's fsync through the run writer's description. In the order where
/// the seal's fsync takes a writeback error first, held with that answer
/// before it returns, the presync then runs and is told the error itself
/// -- owed it once on its own description -- and the drain answers the
/// failure, and the store reopens with every commit a sync acknowledged.
#[test]
fn a_drains_presync_after_its_seals_failed_sync_answers_the_failure() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    use std::sync::Arc;
    let d = scratch("drain-presync-second");
    let opts = common::files(every(3));
    let s = cutfs::watch(&[&d]);
    // SAFETY: gettid reads this thread's id.
    let writer = unsafe { libc::syscall(libc::SYS_gettid) };
    let (failed, held, release, presyncs, presync_waited) = (
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicBool::new(true)),
    );
    {
        let failed = failed.clone();
        s.fault(Box::new(move |w, p| {
            // SAFETY: as above.
            let other = unsafe { libc::syscall(libc::SYS_gettid) } != writer;
            if other && w == "fsync" && named(p, "direct-") && failed.fetch_add(1, SeqCst) == 0 {
                return Some(libc::EIO);
            }
            None
        }));
        let (held_a, release_a) = (held.clone(), release.clone());
        s.after_sync(Arc::new(
            move |_w: &str, p: &Path, e: Option<i32>, _fd: libc::c_int| {
                if e == Some(libc::EIO) && named(p, "direct-") && held_a.fetch_add(1, SeqCst) == 0 {
                    let t = std::time::Instant::now();
                    while !release_a.load(SeqCst)
                        && t.elapsed() < std::time::Duration::from_secs(30)
                    {
                        std::thread::yield_now();
                    }
                }
            },
        ));
        let (held, presyncs, waited) = (held.clone(), presyncs.clone(), presync_waited.clone());
        s.before_sync(Arc::new(move |w: &str, p: &Path| {
            // SAFETY: as above.
            let mine = unsafe { libc::syscall(libc::SYS_gettid) } == writer;
            if mine && w == "fdatasync" && named(p, "direct-") && presyncs.fetch_add(1, SeqCst) == 0
            {
                // The presync waits for the seal's failed fsync to be held.
                let t = std::time::Instant::now();
                while held.load(SeqCst) == 0 && t.elapsed() < std::time::Duration::from_secs(30) {
                    std::thread::yield_now();
                }
                waited.store(held.load(SeqCst) > 0, SeqCst);
            }
        }));
    }
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"r0001", b"run");
    db.commit().unwrap();
    db.append(b"r0002", b"run");
    db.commit().unwrap();
    // The drain: its run's presync on this thread, the seal's fsync on the
    // seal thread. The seal's own answer is let go once the presync has
    // been answered.
    let release2 = release.clone();
    let presyncs2 = presyncs.clone();
    let releaser = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        while presyncs2.load(SeqCst) == 0 && t.elapsed() < std::time::Duration::from_secs(30) {
            std::thread::yield_now();
        }
        release2.store(true, SeqCst);
    });
    let flushed = db.flush();
    releaser.join().unwrap();
    release.store(true, SeqCst);
    let trail = s.trail();
    assert!(
        presyncs.load(SeqCst) > 0 && presync_waited.load(SeqCst),
        "premise: the presync ran after the seal's failed fsync was held: {trail:#?}"
    );
    // The presync syncs through the run's own open of its file, taken at
    // the file's making (`Db::run_watch`): a description of its own, owed
    // the seal's error once, which it answers.
    assert_eq!(
        trail.iter().filter(|l| l.contains("is owed errno")).count(),
        1,
        "the presync, on a description of its own, was owed the seal's error: {trail:#?}"
    );
    assert!(
        flushed.is_err(),
        "the drain answered Ok over its seal's failed sync: {trail:#?}"
    );
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    drop(s);
    // Nothing was acknowledged past the policy's window: under `EveryN(3)`
    // the two commits promised nothing, and the drain failed. The reopen
    // holds a prefix.
    let back = Db::open(&d, opts).unwrap();
    let one = read_vec(&back, b"r0001").len();
    let two = read_vec(&back, b"r0002").len();
    assert!(two <= one, "the reopen holds no prefix: {one} {two}");
    drop(back);
    let _ = std::fs::remove_dir_all(&d);
}

/// Keys three a commit in order, `n` commits: a run of ordered ingest.
fn ordered_commits(db: &mut Db, from: usize, to: usize) -> supdb::Result<()> {
    for c in from..to {
        for i in c * 3..(c + 1) * 3 {
            db.append(format!("o{i:05}").as_bytes(), &val(i));
        }
        db.commit()?;
    }
    Ok(())
}

/// The commits of `ordered_commits` the store at `d` holds, no hole before
/// the last: how many.
fn ordered_held(d: &Path, opts: &Options, most: usize) -> Result<usize, String> {
    let db = Db::open(d, opts.clone()).map_err(|e| format!("open: {e}"))?;
    let got: Vec<Vec<Vec<u8>>> = (0..most * 3)
        .map(|i| read_vec(&db, format!("o{i:05}").as_bytes()))
        .collect();
    drop(db);
    let held = got.iter().take_while(|v| !v.is_empty()).count();
    let whole = held % 3 == 0
        && got.iter().enumerate().all(|(i, v)| match i < held {
            true => *v == [val(i)],
            false => v.is_empty(),
        });
    match whole {
        true => Ok(held / 3),
        false => Err(format!(
            "no prefix of whole commits: {:?}",
            got.iter().map(|v| v.len()).collect::<Vec<_>>()
        )),
    }
}

/// The commits a run holds as its flush is asked for.
const RUN: usize = 12;

/// A flush that closed a run no commit's policy had synced is answered on
/// the writer's own sync of the run's records, and on a barrier of the
/// directory where the run's name stands behind none
/// (`Db::drain_run_covered`), with nothing of its segment synced: a power
/// cut at the answer, the seal's thread held before its first sync, loses
/// no commit. The controls: the same cut with either taken as not made
/// loses the run.
#[test]
fn a_flush_answered_on_its_runs_own_sync_loses_nothing_at_a_cut() {
    use std::sync::{Arc, Mutex};
    for spare in [true, false] {
        for skipped in ["", "the run's sync", "the barrier"] {
            if spare && skipped == "the barrier" {
                continue;
            }
            let modes = std::iter::once(Mode::Drop).chain((0..6).map(Mode::Tear));
            for mode in modes.take(if skipped.is_empty() { 7 } else { 1 }) {
                let tag = format!("drain-own-sync-{spare}-{skipped}-{mode:?}");
                let opts = Options {
                    run_spare: spare,
                    ..common::files(every(1 << 20))
                };
                let d = scratch(&format!("drain-own-sync-{spare}-{}", skipped.len()));
                let s = cutfs::watch(&[&d]);
                let mut db = Db::create(&d, opts.clone()).unwrap();
                ordered_commits(&mut db, 0, RUN).unwrap();
                db.hold_seal_sync(true);
                // A flush that waits for the held seal ends, and red.
                let _end = db.release_seal_after(std::time::Duration::from_secs(20));
                // The syncs that returned before the answer, the segment
                // work's of the directory among them: it makes none before
                // the ask, which the seal's names wait for.
                let made = Arc::new(Mutex::new(Vec::new()));
                let seen = made.clone();
                s.after_sync(Arc::new(move |w: &str, p: &Path, e, _| {
                    let what = match (a_dir_sync(w, p), named(p, "direct-")) {
                        (true, _) => "dir",
                        (_, true) if w == "fdatasync" => "run",
                        _ => "other",
                    };
                    seen.lock().unwrap().push((what, e));
                }));
                match skipped {
                    "" => {}
                    "the barrier" => s.skip(Box::new(a_dir_sync)),
                    _ => s.skip(Box::new(|w, p| w == "fdatasync" && named(p, "direct-"))),
                }
                let flushed = db.flush();
                let made = made.lock().unwrap().clone();
                s.cut_now();
                let early = db.seal_waits().drains_early;
                db.hold_seal_sync(false);
                gone(db, &opts);
                assert!(flushed.is_ok(), "{tag}: {flushed:?}");
                assert_eq!(early, 1, "{tag}: answered early");
                let want: &[(&str, Option<i32>)] = match spare {
                    true => &[("run", None)],
                    false => &[("run", None), ("dir", None)],
                };
                assert!(
                    made.starts_with(want),
                    "{tag}: answered before its own syncs returned: {made:?}"
                );
                s.restore(mode);
                drop(s);
                let held = ordered_held(&d, &opts, RUN).unwrap_or_else(|e| panic!("{tag}: {e}"));
                match skipped {
                    "" => assert_eq!(held, RUN, "{tag}: an answered commit is gone"),
                    _ => assert!(held < RUN, "{tag}: the control lost nothing"),
                }
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
}

/// Every step of such a flush and of what follows it cut, dropped and torn:
/// the run's close, its landings behind the answer, and the commits after
/// it, which a sync promises. Each reopen holds every commit a call that
/// returned before the cut promised. In files, with a barrier of the run's
/// own, in one file, and under `Always`, whose flush is answered over the
/// same files.
#[test]
fn every_step_of_a_flush_answered_on_its_runs_own_sync_reopens_to_what_it_promised() {
    let own = |o: Options| Options {
        run_spare: false,
        ..o
    };
    for (name, opts) in [
        ("drain-own-steps", common::files(every(1 << 20))),
        ("drain-own-steps-named", own(common::files(every(1 << 20)))),
        ("drain-own-steps-one", one(every(1 << 20))),
        ("drain-own-steps-always", common::files(base())),
    ] {
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        // The commits promised before the cut, and the step the flush was
        // asked at.
        let run = |at: Option<u64>| -> (usize, u64) {
            clear(&d);
            s.restore(Mode::Drop);
            if let Some(at) = at {
                s.cut_at(at);
            }
            let mut acked = 0;
            let mut db = Db::create(&d, opts.clone()).unwrap();
            ordered_commits(&mut db, 0, RUN).unwrap();
            // The seal still in flight as the flush asks: beside other tests
            // it may be on the device by then, and the flush answered so.
            db.hold_seal_sync(true);
            // A flush that waits for the held seal ends, and red: the first,
            // since the thread keeps the store's memory till then.
            let _end = at
                .is_none()
                .then(|| db.release_seal_after(std::time::Duration::from_secs(20)));
            let from = s.steps();
            db.flush().unwrap();
            if !s.taken() {
                acked = RUN;
            }
            db.hold_seal_sync(false);
            assert_eq!(db.seal_waits().drains_early, 1, "{name}: answered early");
            ordered_commits(&mut db, RUN, RUN + 3).unwrap();
            db.sync().unwrap();
            if !s.taken() {
                acked = RUN + 3;
            }
            db.settle().unwrap();
            s.cut_now();
            gone(db, &opts);
            (acked, from)
        };
        let (_, from) = run(None);
        let total = s.steps();
        s.restore(Mode::Drop);
        assert!(total > from + 5, "{name}: premise: {from} to {total}");
        for at in from..=total + 1 {
            for mode in [Mode::Drop, Mode::Tear(at * 131), Mode::Tear(at * 131 + 1)] {
                let (acked, _) = run(Some(at));
                let cut = s.cut_step();
                s.restore(mode);
                let held = ordered_held(&d, &opts, RUN + 3);
                assert!(
                    held.as_ref().is_ok_and(|&h| h >= acked),
                    "{name}: cut before step {at} ({cut:?}), {mode:?}: {held:?} of {acked} \
                     promised\n  {}",
                    s.trail().join("\n  ")
                );
            }
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Each sync a flush answered on its run's own sync leaves behind the
/// answer, failed by its file's name -- the segment's, its index's, the
/// directory's, the slot's: the flush had answered `Ok`, the failure is
/// kept and answered by the calls after it, and a reopen past a power cut
/// holds every commit. The run's file stands under its temp name until a slot
/// on the device names its segment, which the index is written behind: past
/// that slot its commits are the segment's, and the index stays owed.
#[test]
fn a_sync_that_fails_behind_a_flush_answered_on_its_runs_own_sync_loses_nothing() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use std::sync::Arc;
    let opts = common::files(every(1 << 20));
    for turn in ["direct-", "ord-", "directory", "manifest"] {
        let d = scratch("drain-own-fails");
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        ordered_commits(&mut db, 0, RUN).unwrap();
        db.hold_seal_sync(true);
        let _end = db.release_seal_after(std::time::Duration::from_secs(20));
        // The first sync of that file by another thread than the writer, from
        // the writer's presync on.
        // SAFETY: gettid reads this thread's id.
        let writer = unsafe { libc::syscall(libc::SYS_gettid) };
        let hit = Arc::new(AtomicU64::new(0));
        let h = hit.clone();
        s.fault(Box::new(move |w, p| {
            // SAFETY: as above.
            let other = unsafe { libc::syscall(libc::SYS_gettid) } != writer;
            let it = match turn {
                "directory" => a_dir_sync(w, p),
                name => w.ends_with("sync") && named(p, name),
            };
            (other && it && h.fetch_add(1, SeqCst) == 0).then_some(libc::EIO)
        }));
        let flushed = db.flush();
        let early = db.seal_waits().drains_early;
        db.hold_seal_sync(false);
        assert!(flushed.is_ok(), "{turn}: {flushed:?}");
        assert_eq!(early, 1, "{turn}: answered early");
        let settled = db.settle();
        assert!(hit.load(SeqCst) > 0, "{turn}: premise: its sync failed");
        assert!(settled.is_err(), "{turn}: the settle after it");
        assert!(db.flush().is_err(), "{turn}: the flush after it");
        db.append(b"p", b"p");
        assert!(db.commit().is_err(), "{turn}: the commit after it");
        assert!(db.sync().is_err(), "{turn}: the sync after it");
        if turn == "ord-" {
            assert_eq!(db.seal_waits().ords_owed, 1, "{turn}: owed still");
            let named = names(&d).iter().any(|n| n.ends_with(".oidx"));
            assert!(!named, "{turn}: {:?}", names(&d));
        } else {
            assert!(
                names(&d).iter().any(|n| n.starts_with("direct-")
                    && std::fs::metadata(d.join(n)).is_ok_and(|m| m.len() > 0)),
                "{turn}: the run's file is gone: {:?}",
                names(&d)
            );
        }
        let trail = s.trail();
        s.cut_now();
        gone(db, &opts);
        s.restore(Mode::Drop);
        drop(s);
        let held = ordered_held(&d, &opts, RUN);
        assert_eq!(held, Ok(RUN), "{turn}: {trail:#?}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What such a flush answers on, failed: the records' sync, and the
/// barrier of the run's name with the guard's behind it, are the flush's
/// answer and every call's after it, with no early answer given; a barrier
/// the guard makes good is not a failure, and a cut at the answer loses
/// nothing.
#[test]
fn a_flush_whose_runs_own_sync_or_barrier_fails_is_not_answered_ok() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use std::sync::Arc;
    for (what, run, dirs) in [("run", 1, 0), ("guarded", 0, 1), ("barrier", 0, 2)] {
        let opts = Options {
            run_spare: false,
            ..common::files(every(1 << 20))
        };
        let d = scratch(&format!("drain-own-refused-{what}"));
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        ordered_commits(&mut db, 0, RUN).unwrap();
        db.hold_seal_sync(true);
        let _end = db.release_seal_after(std::time::Duration::from_secs(20));
        // SAFETY: gettid reads this thread's id.
        let writer = unsafe { libc::syscall(libc::SYS_gettid) };
        let left = Arc::new([AtomicU64::new(run), AtomicU64::new(dirs)]);
        let l = left.clone();
        s.fault(Box::new(move |w, p| {
            // SAFETY: as above.
            let mine = unsafe { libc::syscall(libc::SYS_gettid) } == writer;
            let i = match (a_dir_sync(w, p), w == "fdatasync" && named(p, "direct-")) {
                (true, _) => 1,
                (_, true) => 0,
                _ => return None,
            };
            let take = |n: &AtomicU64| n.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok();
            (mine && take(&l[i])).then_some(libc::EIO)
        }));
        let flushed = db.flush();
        let early = db.seal_waits().drains_early;
        // An answer is cut where it stands, before the seal is let go.
        if flushed.is_ok() {
            s.cut_now();
        }
        db.hold_seal_sync(false);
        if what == "guarded" {
            assert!(flushed.is_ok(), "{what}: {flushed:?}");
            assert_eq!(early, 1, "{what}");
        } else {
            assert!(flushed.is_err(), "{what}: answered Ok");
            assert_eq!(early, 0, "{what}: answered early");
            assert!(db.flush().is_err(), "{what}: the flush after it");
            assert!(db.sync().is_err(), "{what}: the sync after it");
            assert!(db.settle().is_err(), "{what}: the settle after it");
        }
        assert!(
            left.iter().all(|n| n.load(SeqCst) == 0),
            "{what}: premise: each failure was met"
        );
        s.cut_now();
        gone(db, &opts);
        s.restore(Mode::Drop);
        drop(s);
        let held = ordered_held(&d, &opts, RUN).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(
            what != "guarded" || held == RUN,
            "{what}: {held} of {RUN} commits"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A drain that is answered behind its landings whatever the run's file
/// holds -- a checkpoint's, and one whose seal is a piece over a partition
/// the store has -- pays no barrier for its run's name, which its landing's
/// own carries.
#[test]
fn a_drain_answered_behind_its_landings_pays_no_barrier_for_its_runs_name() {
    let opts = Options {
        run_spare: false,
        ..common::files(every(1 << 20))
    };
    let d = scratch("drain-own-no-barrier");
    let paid = |db: &Db| {
        let w = db.seal_waits();
        (w.run_names, w.drains_early)
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    ordered_commits(&mut db, 0, RUN).unwrap();
    let to = d.with_file_name("drain-own-no-barrier-checkpoint");
    let _ = std::fs::remove_dir_all(&to);
    db.checkpoint(&to).unwrap();
    assert_eq!(paid(&db), (0, 0), "the checkpoint's drain");
    // Keys above the partition the checkpoint left: a run, and a piece.
    ordered_commits(&mut db, RUN, 2 * RUN).unwrap();
    db.flush().unwrap();
    assert_eq!(paid(&db), (0, 0), "the drain of a piece");
    drop(db);
    for (at, held) in [(&to, RUN), (&d, 2 * RUN)] {
        assert_eq!(ordered_held(at, &opts, 2 * RUN), Ok(held));
        let _ = std::fs::remove_dir_all(at);
    }
}

/// A log file a size rotation closed is synced by the next due sync through
/// the description that wrote it: a writeback error recorded on the file
/// before the rotation, told to no one (`cutfs::WbFault`), is told to that
/// description, and the due commit answers it. A description opened after
/// the file's last one closed would be told nothing (the kernel may drop
/// the inode and its error with it) and acknowledge frames the device lost.
/// The failed frame is the commit that rotates the file, the last write it
/// takes, so no later frame writes its pages again: a fresh open's sync
/// acknowledges it, and the cut loses it -- the reopen refuses the gap the
/// lost record leaves -- where the description that wrote it is told.
#[test]
fn a_loose_log_is_synced_through_the_description_that_wrote_it() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::Arc;
    let d = scratch("loose-log-own-open");
    let opts = common::files(every(5));
    let s = cutfs::watch(&[&d]);
    let armed = Arc::new(AtomicBool::new(false));
    let fired = Arc::new(AtomicBool::new(false));
    {
        let (armed, fired) = (armed.clone(), fired.clone());
        s.fail_writeback(Box::new(move |w, p| {
            let hit = w.contains("write") && named(p, "wal-") && armed.swap(false, SeqCst);
            if hit {
                fired.store(true, SeqCst);
            }
            hit
        }));
    }
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Keys below the store's greatest, so that the commits are the log's
    // and not a run's.
    db.append(b"zzzz", b"top");
    db.commit().unwrap();
    db.sync().unwrap();
    let rotations = db.seal_waits().wal_rotations;
    // No seal made durable before the cut: the log is the frames' only
    // copy on the device.
    db.hold_seal_durable(true);
    // The commit that rotates the log by its size, its frame's writeback
    // failed: the last write the closed file takes, so no later frame
    // writes its pages again.
    armed.store(true, SeqCst);
    db.append(b"b-lost", &[b'b'; 8 << 10]);
    db.commit().unwrap();
    assert!(fired.load(SeqCst), "premise: the frame's writeback failed");
    assert_eq!(
        db.seal_waits().wal_rotations,
        rotations + 1,
        "premise: the commit whose writeback failed rotated the log"
    );
    // The commits until the policy's sync is due, which covers the loose
    // file: the first that syncs answers the error, or every one is
    // acknowledged.
    let mut answered = Vec::new();
    for k in 0..5 {
        db.append(format!("c{k:04}").as_bytes(), b"after");
        answered.push(db.commit().is_ok());
    }
    let acknowledged = answered.iter().all(|&a| a) && db.sync().is_ok();
    s.cut_now();
    drop(db);
    s.restore(Mode::Drop);
    drop(s);
    // The commit lost: absent from the reopened store, or the open refusing
    // a log whose durable records it cannot find.
    let (lost, reopened) = match Db::open(&d, opts) {
        Ok(back) => {
            let lost = read_vec(&back, b"b-lost").is_empty();
            drop(back);
            (lost, "opened".to_string())
        }
        Err(e) => (true, format!("refused: {e}")),
    };
    let _ = std::fs::remove_dir_all(&d);
    assert!(
        !(acknowledged && lost),
        "every commit and the sync after were acknowledged over a frame whose writeback failed \
         before its file rotated, and the reopen lacks it ({reopened}): answers {answered:?}"
    );
    assert!(
        !acknowledged,
        "the due sync of the loose file answered Ok over its failed writeback: {answered:?}"
    );
}

// -- the count `EveryN` keeps, across a process's death ---------------------

/// The key of a life's record `i`: for the log, below every key before
/// it, which no run of ordered ingest takes; for a run, above them.
fn lives_key(ordered: bool, i: usize) -> Vec<u8> {
    if ordered {
        format!("o{i:04}").into_bytes()
    } else {
        format!("w{:04}", 9999 - i).into_bytes()
    }
}

/// What a history of lives under `EveryN(n)` left at one cut.
struct LivesCut {
    /// The commits lost: those that returned before the cut and are not
    /// in the store reopened after it.
    lost: usize,
    /// The syncs of a file of the log each open after a death made, by
    /// the layer's trail.
    open_log_syncs: usize,
    /// The file steps of the last life's commits, one list a commit.
    steps: Vec<Vec<String>>,
}

/// Lives of a store under `EveryN(n)`, `lives[k]` commits in life `k`,
/// each of `records` records, in the log or (`ordered`) in a run of
/// ordered ingest; every life but the last ended by a drop, as a process's death
/// leaves it, and the last by a power cut after its last commit returned,
/// which keeps what a sync covered and nothing else. The store reopened
/// holds a prefix of the commits.
fn lives_cut(name: &str, n: u32, lives: &[usize], ordered: bool, records: usize) -> LivesCut {
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        // A history for the log keeps its first key there too, which is
        // above every key of an empty store.
        direct_puts: ordered,
        ..every(n)
    };
    let total: usize = lives.iter().sum();
    let mut i = 0;
    let mut open_log_syncs = 0;
    let mut steps = Vec::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for (k, &commits) in lives.iter().enumerate() {
        if k > 0 {
            drop(db);
            let at = s.trail().len();
            db = Db::open(&d, opts.clone()).unwrap();
            open_log_syncs += s.trail()[at..]
                .iter()
                .filter(|l| l.contains("sync ") && l.contains("/wal-"))
                .count();
        }
        steps.clear();
        for _ in 0..commits {
            let at = s.trail().len();
            for j in 0..records {
                let key = lives_key(ordered, i * records + j);
                if ordered {
                    db.append(&key, b"v");
                } else {
                    db.put(&key, b"v");
                }
            }
            db.commit().unwrap();
            steps.push(s.trail()[at..].to_vec());
            i += 1;
        }
    }
    assert_eq!(i, total);
    s.cut_now();
    gone(db, &opts);
    s.restore(Mode::Drop);
    let db = Db::open(&d, opts.clone()).unwrap();
    // A commit is there whole or not at all.
    let held: Vec<bool> = (0..total)
        .map(|i| {
            let there = (0..records)
                .filter(|j| !read_vec(&db, &lives_key(ordered, i * records + j)).is_empty())
                .count();
            assert!(
                there == 0 || there == records,
                "{name}: lives {lives:?}: commit {i} is there in part, {there} of {records}"
            );
            there == records
        })
        .collect();
    let kept = held.iter().take_while(|&&h| h).count();
    assert!(
        held[kept..].iter().all(|&h| !h),
        "{name}: lives {lives:?}: the store reopened holds no prefix of the commits: {held:?}"
    );
    gone(db, &opts);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    LivesCut {
        lost: total - kept,
        open_log_syncs,
        steps,
    }
}

/// `EveryN(n)` bounds a loss at n batches, and a process's death between
/// two of the policy's syncs does not move the bound: an open syncs the
/// commits it replays out of the page cache, so a cut at any commit loses
/// only commits of the life it is in, and no more than the bound.
///
/// Every history is cut after each of its commits. A run of ordered
/// ingest is the other file a commit can be in: the open that finds one
/// makes it durable, and the log before it first.
/// The count is of commits and not of their records: a history whose
/// commits hold three records each syncs where one of single records
/// does, and no sooner.
#[test]
fn every_n_bounds_a_loss_at_n_batches_across_a_processs_death() {
    const N: u32 = 8;
    let n = N as usize;
    let mut replaying_opens = 0;
    for (name, full, ordered, records) in [
        ("lives-7-7", vec![7, 7], false, 1),
        ("lives-1-7", vec![1, 7], false, 1),
        ("lives-3x5", vec![3; 5], false, 1),
        ("lives-7x4", vec![7; 4], false, 1),
        ("lives-7-7-of-3", vec![7, 7], false, 3),
        ("lives-3x5-of-3", vec![3; 5], false, 3),
        ("lives-run-7-7", vec![7, 7], true, 1),
        ("lives-run-3x5", vec![3; 5], true, 1),
    ] {
        let total: usize = full.iter().sum();
        let mut worst = 0;
        for cut in 1..=total {
            // The lives up to the commit the cut comes after.
            let mut lives = Vec::new();
            let mut left = cut;
            for &c in &full {
                if left == 0 {
                    break;
                }
                lives.push(c.min(left));
                left -= c.min(left);
            }
            let got = lives_cut(name, N, &lives, ordered, records);
            assert!(
                got.lost <= n,
                "{name}: lives {lives:?} under EveryN({N}), cut after commit {cut}: \
                 {} commits lost, more than the {n} the policy bounds a loss at",
                got.lost
            );
            worst = worst.max(got.lost);
            if !ordered {
                assert_eq!(
                    got.open_log_syncs,
                    lives.len() - 1,
                    "{name}: every open synced the one file of the log"
                );
                replaying_opens += lives.len() - 1;
                // The count, kept here as the store keeps it: an open
                // starts it again, and so does the commit that brings it
                // to n. The loss is the commits since the last sync of
                // either, and that sync reaches the file they are in.
                let mut unsynced = 0;
                let mut synced_last = false;
                for &c in &lives {
                    unsynced = 0;
                    for _ in 0..c {
                        unsynced += 1;
                        synced_last = unsynced >= n;
                        if synced_last {
                            unsynced = 0;
                        }
                    }
                }
                assert_eq!(
                    got.lost, unsynced,
                    "{name}: lives {lives:?}: the commits lost, and the count's"
                );
                let last = got.steps.last().expect("a commit");
                assert_eq!(
                    last.iter()
                        .any(|l| l.contains("fdatasync ") && l.ends_with("/wal-00000000")),
                    synced_last,
                    "{name}: lives {lives:?}: commit {cut}'s sync of wal-00000000: {last:?}"
                );
            }
        }
        // Nothing synced sooner than the policy says: a cut before the
        // n-th commit loses every commit of its life's.
        let longest = full.iter().copied().max().unwrap().min(n - 1);
        assert!(
            ordered || worst == longest,
            "{name}: the worst loss over the cuts is {worst}, and the policy's is {longest}"
        );
        eprintln!(
            "{name}: EveryN({N}), lives {full:?}: the worst loss over {total} cuts is {worst}"
        );
    }
    assert!(replaying_opens > 0, "premise: an open replayed commits");
    // The controls, one life: seven commits and a cut lose seven, with no
    // sync an open's count could have brought forward, and the eighth
    // syncs them.
    assert_eq!(lives_cut("lives-7", N, &[7], false, 1).lost, 7);
    assert_eq!(lives_cut("lives-8", N, &[8], false, 1).lost, 0);
}

/// The open after one whose own sync of the log failed: the pages that sync
/// lost are in the page cache still and read back clean, and a sync of them
/// answers `Ok` with nothing written. The second open takes the log from the
/// device, so what it answers with, and what its headers name durable, stands
/// after a cut, and the open after the cut is not refused for a commit no
/// device took. Under every policy, in every form, with a header written
/// after the second open, and whether or not the lost pages were given back.
#[test]
fn an_open_after_an_opens_own_failed_sync_names_only_what_the_device_holds() {
    let policies = [
        SyncPolicy::Always,
        SyncPolicy::EveryN(u32::MAX),
        SyncPolicy::Explicit,
    ];
    for (form, o) in forms() {
        for (kept, sync) in [false, true]
            .into_iter()
            .flat_map(|k| policies.map(|s| (k, s)))
        {
            let tag = format!("{form}, {sync:?}, kept: {kept}");
            let d = scratch(&format!("open-lost-{form}"));
            let life = Options {
                sync: SyncPolicy::EveryN(u32::MAX),
                // No seal takes the log the open after this life syncs.
                seal_bytes: 64 << 20,
                ..no_runs(o.clone())
            };
            let opts = Options {
                sync,
                seal_bytes: o.seal_bytes,
                ..life.clone()
            };
            // A batch is longer than two pages of the log.
            let k = |b: usize, j: usize| format!("b{b}-{j:04}").into_bytes();
            let batch = |db: &mut Db, b: usize| {
                for j in (0..100).rev() {
                    db.put(&k(b, j), &[b as u8; 100]);
                }
                db.commit().unwrap();
            };
            let has = |db: &Db, b: usize| {
                let n = (0..100).filter(|&j| read_vec(db, &k(b, j)) == [[b as u8; 100]]);
                n.count()
            };
            let s = cutfs::watch(&[&d]);
            let mut db = Db::create(&d, life).unwrap();
            batch(&mut db, 0);
            db.sync().unwrap();
            batch(&mut db, 1);
            db.crash();
            let mut armed = true;
            s.fault(Box::new(move |w, p| {
                (a_log_sync(w, p) && std::mem::take(&mut armed)).then_some(libc::EIO)
            }));
            Db::open(&d, opts.clone())
                .map(|_| ())
                .expect_err("the device's error is answered");
            assert_eq!(s.faults(), 1, "{tag}: premise, one sync failed");
            if kept {
                s.keep_pages();
            }
            let mut db =
                Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: the second: {e}"));
            assert_eq!(has(&db, 0), 100, "{tag}: what a sync had covered");
            let second = has(&db, 1);
            assert!([0, 100].contains(&second), "{tag}: {second}");
            batch(&mut db, 2);
            db.sync().unwrap();
            batch(&mut db, 3);
            db.sync().unwrap();
            s.cut_now();
            gone(db, &opts);
            s.restore(Mode::Drop);
            drop(s);
            let db = Db::open(&d, opts.clone())
                .unwrap_or_else(|e| panic!("{tag}: the open after the cut: {e}"));
            let got = [0, 1, 2, 3].map(|b| has(&db, b));
            assert_eq!(got, [100, second, 100, 100], "{tag}: what was answered");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A sync that has made the log's header say a run's end (`Wal::chain`) and
/// whose write of the held batches is then refused and put back leaves pages
/// before it that no sync covered, under a first page that names more than
/// they do. The open after a kill takes none of them for synced: what it
/// answers, and what it syncs behind that, is there after a power cut.
#[test]
fn pages_before_a_refused_sync_of_a_log_begun_behind_a_run_are_asked_back() {
    for (form, o) in [("files", common::files(base())), ("one", one(base()))] {
        let d = scratch("chain-refused");
        let opts = Options {
            sync: SyncPolicy::Explicit,
            direct_ingest: true,
            direct_puts: true,
            wal_hold_bytes: 8 << 10,
            seal_bytes: 64 << 20,
            ..o
        };
        // Twenty in order, a run; then keys below it, which the log takes.
        let key = |i: usize| match i {
            0..20 => format!("m{i:04}").into_bytes(),
            _ => format!("k{:04}", 9999 - i).into_bytes(),
        };
        let value = |i: usize| vec![(i % 250) as u8 + 1; 200];
        let put = |db: &mut Db, from: usize, to: usize| {
            for i in from..to {
                db.put(&key(i), &value(i));
                db.commit().unwrap();
            }
        };
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..2u8 {
            db.put(&[b'a', i], b"early");
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
        }
        db.hold_seal_landing(true);
        put(&mut db, 0, 65);
        // One write of held batches past the first page lost.
        let mut left = 1;
        s.fail_writeback(Box::new(move |w, p| {
            let hit = left > 0 && w.contains("write") && named(p, "wal-");
            left -= usize::from(hit);
            hit
        }));
        put(&mut db, 65, 165);
        s.fail_writeback(Box::new(|_, _| false));
        db.fail_next_wal_write(0);
        db.sync().expect_err("the refused write");
        assert!(!db.fail_no_wal_write(), "{form}: premise: it was refused");
        put(&mut db, 165, 365);
        let log = names(&d)
            .into_iter()
            .rfind(|n| n.starts_with("wal-"))
            .unwrap();
        let told = std::fs::File::open(d.join(log)).unwrap().sync_data();
        told.expect_err("premise: somebody is told");
        assert!(!s.lost_and_read().is_empty(), "{form}: premise: pages lost");
        db.crash();
        let mut db = Db::open(&d, opts.clone()).unwrap();
        let answered: Vec<usize> = (0..365)
            .filter(|&i| read_vec(&db, &key(i)) == [value(i)])
            .collect();
        assert!(answered.len() >= 20, "{form}: premise: the run's");
        for i in 400..405 {
            db.put(&key(i), &value(i));
            db.commit().unwrap();
        }
        db.sync().unwrap();
        s.cut_now();
        db.crash();
        s.restore(Mode::Drop);
        drop(s);
        let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{form}: {e}"));
        for i in answered.into_iter().chain(400..405) {
            assert_eq!(read_vec(&db, &key(i)), [value(i)], "{form}: key {i}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A disk with no room but what a merge's files a crash left hold: the open
/// frees it, once the segments its slot names check out, before it writes
/// anything, a run's finish and an ordered index made again among it.
#[test]
fn an_open_frees_what_no_slot_names_before_it_needs_room() {
    for (run, lost) in [(false, false), (true, false), (false, true)] {
        let tag = format!("run {run}, dir-lost {lost}");
        let d = scratch("no-room");
        let opts = Options {
            sync: SyncPolicy::Always,
            l0_trigger: 1000,
            seal_bytes: 4 << 20,
            publish_in_background: false,
            direct_ingest: run,
            direct_puts: run,
            ..common::files(base())
        };
        let key = |i: usize| format!("k{i:06}").into_bytes();
        let segs = |d: &Path| -> Vec<String> {
            let seg = |n: &String| n.ends_with(".sup");
            names(d).into_iter().filter(seg).collect()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for part in 0..2 {
            for i in (0..200).rev() {
                db.put(&key(i * 2 + part), &[7; 100]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        let inputs: Vec<(String, Vec<u8>)> = segs(&d)
            .into_iter()
            .map(|n| (n.clone(), std::fs::read(d.join(n)).unwrap()))
            .collect();
        db.close().unwrap();
        let mut db = Db::open(
            &d,
            Options {
                l0_trigger: 1,
                ..opts.clone()
            },
        )
        .unwrap();
        db.put(&key(0), &[7; 100]);
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.close().unwrap();
        let mut db = Db::open(&d, opts.clone()).unwrap();
        // A run above every key, killed before it closes.
        for i in 400..440 {
            db.put(&key(i), &[7; 100]);
            if i % 20 == 19 {
                db.commit().unwrap();
            }
        }
        db.crash();
        let outputs = segs(&d);
        let left = d.join(&inputs[0].0);
        assert!(!outputs.contains(&inputs[0].0), "{tag}: premise: merged");
        for (n, b) in &inputs {
            std::fs::write(d.join(n), b).unwrap();
        }
        let of = if run { "direct-" } else { "ord-" };
        if !run {
            for n in names(&d).iter().filter(|n| n.starts_with(of)) {
                std::fs::remove_file(d.join(n)).unwrap();
            }
        }
        // An ordered index and a form file of no segment take room as well.
        let left = [
            left,
            d.join("ord-00009999-0000000000000001.oidx"),
            d.join("zpg-dead-00000001.zpg"),
        ];
        for p in &left[1..] {
            std::fs::write(p, [7; 4096]).unwrap();
        }
        // With the mark of a failed directory sync, the slots are copied
        // ahead of the rest: what makes room for those is the temp name.
        let (of, left) = match lost {
            false => (of, left),
            true => {
                std::fs::write(d.join("dir-lost"), []).unwrap();
                let temp = d.join("compact-00009999.tmp");
                std::fs::write(&temp, [7; 4096]).unwrap();
                ("seal-held.tmp", [temp.clone(), temp.clone(), temp])
            }
        };
        let s = cutfs::watch(&[&d]);
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (seen, orphans) = (asked.clone(), left.clone());
        s.fault(Box::new(move |w: &str, p: &Path| {
            let hit = w.contains("write") && named(p, of);
            seen.fetch_add(u32::from(hit), std::sync::atomic::Ordering::SeqCst);
            (hit && orphans.iter().any(|p| p.exists())).then_some(libc::ENOSPC)
        }));
        let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
        let writes = asked.load(std::sync::atomic::Ordering::SeqCst);
        assert!(writes > 0, "{tag}: premise: the open writes one");
        assert!(left.iter().all(|p| !p.exists()), "{tag}");
        for i in 0..440 {
            assert_eq!(read_vec(&db, &key(i)), [[7; 100]], "{tag}: {i}");
        }
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Under a cipher too, a disk whose room is in an envelope's temp name a
/// crash left has it freed before the open copies the slots that `dir-lost`
/// asks for.
#[test]
#[cfg(feature = "cipher")]
fn an_open_under_a_cipher_frees_an_envelopes_temp_name_before_it_needs_room() {
    let d = scratch("no-room-cipher");
    let opts = cipher(common::files(base()));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.put(b"sealed", b"1");
    db.commit().unwrap();
    db.flush().unwrap();
    // The slot that names the segment written.
    db.settle().unwrap();
    db.put(b"logged", b"2");
    db.commit().unwrap();
    db.crash();
    let temp = d.join(format!("x-{}.tmp", "ab".repeat(16)));
    std::fs::write(&temp, [7; 4096]).unwrap();
    std::fs::write(d.join("dir-lost"), []).unwrap();
    let envelope = |n: &String| n.starts_with("x-") && !n.ends_with(".tmp");
    let had: Vec<String> = names(&d).into_iter().filter(envelope).collect();
    assert!(!had.is_empty(), "premise: an envelope");
    let s = cutfs::watch(&[&d]);
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let (seen, left) = (asked.clone(), temp.clone());
    s.fault(Box::new(move |w: &str, p: &Path| {
        let hit = w.contains("write") && named(p, "x-held.tmp");
        seen.fetch_add(u32::from(hit), std::sync::atomic::Ordering::SeqCst);
        (hit && left.exists()).then_some(libc::ENOSPC)
    }));
    let db = Db::open(&d, opts).unwrap();
    let writes = asked.load(std::sync::atomic::Ordering::SeqCst);
    assert!(writes > 0, "premise: the open copies the slots");
    assert!(!temp.exists());
    let now = names(&d);
    assert!(had.iter().all(|n| now.contains(n)), "{had:?} of {now:?}");
    assert_eq!(db.cipher_counts().unwrap().swept, 1, "the temp name");
    assert_eq!(read_vec(&db, b"sealed"), [b"1".to_vec()]);
    assert_eq!(read_vec(&db, b"logged"), [b"2".to_vec()]);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Every step of an open that needs room, over a disk that has none but
/// what one file of nobody's holds: a temp name of each kind, a retired log
/// file, a form file put by to be removed, a data file no slot speaks of, and
/// under a cipher an envelope's and the marker's temp names. Each write and
/// each file made is refused while it stands, and every open answers with
/// every key: the copy of a log whose pages the kernel keeps, the copies the
/// mark of a lost directory sync asks for, the slot written over one
/// of an older release, the second slot made, a run's finish, a log set
/// aside, and an ordered index made again. The retired log file and the data file wait for
/// the directory's own barrier, and so for the copies and the second slot.
#[test]
fn an_open_has_the_room_of_every_file_of_nobodys_at_every_step() {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use std::sync::Arc;
    let clear = common::files(Options {
        seal_bytes: 4 << 20,
        l0_trigger: 1000,
        publish_in_background: false,
        direct_ingest: false,
        direct_puts: false,
        ..base()
    });
    let forms = [("files", clear.clone())]
        .into_iter()
        .chain(ciphered([("cipher", clear)]));
    // Each step, and the part of a name it writes: a store in the clear's,
    // and one's under a cipher, which keeps an index made again in memory,
    // takes no run and sets no log aside.
    let steps = [
        ("kept", "seal-held.tmp", Some("x-held.tmp")),
        ("dir-lost", "seal-held.tmp", Some("x-held.tmp")),
        ("older", "manifest", None),
        ("one-slot", "manifest.alt", Some("manifest.alt")),
        ("index", "ord-", None),
        ("run", "cov-", None),
        ("aside", ".aside", None),
    ];
    let key = |i: usize| format!("k{i:06}").into_bytes();
    for (form, o) in forms {
        let sealed = form == "cipher";
        let envelope = format!("x-{}.tmp", "ab".repeat(16));
        let left: Vec<&str> = match sealed {
            false => vec![
                "compact-00009999.tmp",
                "seal-00009999.tmp",
                "ord-00009999-0000000000000001.oidx.tmp",
                "zpg-00009999-0000000000000001.zpg.tmp",
                "zpg-dead-00000001.zpg",
                "spare-00009999",
                "store.one",
            ],
            true => vec![&envelope, "supdb.cipher.tmp", "spare-00009999"],
        };
        for (step, clear, cipher) in steps {
            let Some(of) = (if sealed { cipher } else { Some(clear) }) else {
                continue;
            };
            let run = step == "run";
            let o = Options {
                direct_ingest: run,
                direct_puts: run,
                ..o.clone()
            };
            let made = scratch("room-made");
            let mut db = Db::create(&made, o.clone()).unwrap();
            // A log set aside is of one page.
            let keys = if step == "aside" { 220..240 } else { 0..240 };
            for i in (keys.start..200).rev() {
                db.put(&key(i), &[7; 100]);
            }
            db.commit().unwrap();
            if step != "aside" {
                db.flush().unwrap();
                db.settle().unwrap();
            }
            for i in keys.start.max(200)..240 {
                db.put(&key(i), &[7; 100]);
                if i % 20 == 19 {
                    db.commit().unwrap();
                }
            }
            db.crash();
            let files: Vec<(String, Vec<u8>)> = listing(&made);
            let settles = ["kept", "dir-lost", "one-slot"].contains(&step);
            for left in &left {
                if settles && (left.starts_with("spare-") || *left == "store.one") {
                    continue;
                }
                let tag = format!("{form}: {step} beside {left}");
                let d = scratch("room");
                std::fs::create_dir_all(&d).unwrap();
                for (n, b) in &files {
                    std::fs::write(d.join(n), b).unwrap();
                }
                match step {
                    "dir-lost" => std::fs::write(d.join("dir-lost"), []).unwrap(),
                    "one-slot" => std::fs::remove_file(d.join("manifest.alt")).unwrap(),
                    "older" => {
                        let slots = ["manifest", "manifest.alt"].map(|n| d.join(n));
                        let [a, b] = slots.each_ref().map(|p| std::fs::read(p).unwrap());
                        let seq = |b: &[u8]| common::plain_slot(b).unwrap().seq;
                        let (newest, older) = match seq(&a) > seq(&b) {
                            true => (a, &slots[1]),
                            false => (b, &slots[0]),
                        };
                        let v3 = common::manifest_v3_of(&newest, seq(&newest) + 1);
                        std::fs::write(older, v3).unwrap();
                    }
                    "index" => {
                        let index = |n: &&String| n.starts_with("ord-");
                        for n in names(&d).iter().filter(index) {
                            std::fs::remove_file(d.join(n)).unwrap();
                        }
                    }
                    "aside" => {
                        let log = d.join("wal-00000000");
                        let mut b = std::fs::read(&log).unwrap();
                        b[..512].fill(0);
                        std::fs::write(&log, b).unwrap();
                    }
                    _ => {}
                }
                let there = d.join(left);
                std::fs::write(&there, [7; 4096]).unwrap();
                let s = cutfs::watch(&[&d]);
                if step == "kept" {
                    s.keep_pages();
                }
                let asked = Arc::new(AtomicU32::new(0));
                let (seen, stands) = (asked.clone(), there.clone());
                s.fault(Box::new(move |w: &str, p: &Path| {
                    let room = w.contains("write") || w == "create" && !named(p, "LOCK");
                    let of = p.file_name().unwrap().to_string_lossy().contains(of);
                    seen.fetch_add(u32::from(room && of), SeqCst);
                    (room && stands.exists()).then_some(libc::ENOSPC)
                }));
                let db = Db::open(&d, o.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
                assert!(asked.load(SeqCst) > 0, "{tag}: premise: the step is taken");
                // An index refused its room is no refusal of the open's.
                assert_eq!(s.faults(), 0, "{tag}: a write before it went");
                assert!(!there.exists(), "{tag}");
                if step != "aside" {
                    for i in 0..240 {
                        assert_eq!(read_vec(&db, &key(i)), [[7; 100]], "{tag}: {i}");
                    }
                }
                drop(db);
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
            }
            let _ = std::fs::remove_dir_all(&made);
        }
    }
}

/// Where the system refuses hard links a run's segment is a copy of its file,
/// and a kill between the slot that names the copy and the file's removal
/// leaves both. An open that finds the copy's keys damaged is refused with
/// the run's file, the one whole copy, as it was, whether the keys are
/// checked at the open or at their first read; the copy taken from it again,
/// every key reads.
#[test]
fn an_open_refused_for_a_runs_damaged_copy_leaves_the_runs_file() {
    use supdb::KeyCheck::{AtFirstRead, AtOpen};
    for key_check in [AtOpen, AtFirstRead] {
        let tag = format!("{key_check:?}");
        let d = scratch("run-copy-damaged");
        let opts = Options {
            sync: SyncPolicy::Always,
            direct_ingest: true,
            direct_puts: true,
            compact: false,
            key_check,
            seal_bytes: 4 << 20,
            ..common::files(base())
        };
        let s = cutfs::watch(&[&d]);
        s.fault(Box::new(|w, _| (w == "link").then_some(libc::EPERM)));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let key = |i: usize| format!("k{i:06}").into_bytes();
        for i in 0..200 {
            db.put(&key(i), &[7; 100]);
            if i % 20 == 19 {
                db.commit().unwrap();
            }
        }
        let run = names(&d)
            .into_iter()
            .find(|n| n.starts_with("direct-") && std::fs::metadata(d.join(n)).unwrap().len() > 0)
            .expect("premise: a run");
        let kept = d.with_extension("kept");
        // The file under a second name, so the bytes its close writes too.
        std::fs::hard_link(d.join(&run), &kept).unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.crash();
        assert!(!d.join(&run).exists(), "{tag}: premise: retired");
        std::fs::copy(&kept, d.join(&run)).unwrap();
        std::fs::remove_file(&kept).unwrap();
        let segs: Vec<String> = names(&d)
            .into_iter()
            .filter(|n| n.ends_with(".sup"))
            .collect();
        assert_eq!(segs.len(), 1, "{tag}: premise: {segs:?}");
        let copy = d.join(&segs[0]);
        let whole = std::fs::read(&copy).unwrap();
        let mut bad = whole.clone();
        let at = whole.windows(7).rposition(|w| w == key(57)).unwrap();
        bad[at + 6] ^= 1;
        std::fs::write(&copy, &bad).unwrap();
        let before = std::fs::read(d.join(&run)).unwrap();
        let e = Db::open(&d, opts.clone()).map(drop).unwrap_err();
        assert!(e.to_string().contains("segment"), "{tag}: {e}");
        let after = std::fs::read(d.join(&run));
        assert!(after.is_ok_and(|b| b == before), "{tag}: the run's file");
        std::fs::write(&copy, &whole).unwrap();
        let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
        assert!(!d.join(&run).exists(), "{tag}: the premise: it goes");
        for i in 0..200 {
            assert_eq!(read_vec(&db, &key(i)), [[7; 100]], "{tag}: {i}");
        }
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run whose last bytes are gone, its file ending at any place about the
/// end of what a sync covered, before it, at it and past it, in the pages
/// the last marker's word parts: the open answers with every commit whose
/// marker the file holds and with no part of another, and what it answers
/// stands past a cut.
#[test]
fn a_run_cut_before_at_and_past_its_last_syncs_end_is_read_to_its_last_marker() {
    const PER: usize = 20;
    let key = |i: usize, j: usize| format!("k{i:06}-{j:02}").into_bytes();
    for (form, o) in forms() {
        // A run under a cipher is memory until it closes.
        if form.contains("cipher") {
            continue;
        }
        let opts = Options {
            sync: SyncPolicy::EveryN(1 << 30),
            direct_ingest: true,
            direct_puts: true,
            seal_bytes: 4 << 20,
            ..o
        };
        let d = scratch("run-cut");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut ends = Vec::new();
        for i in 0..30 {
            for j in 0..PER {
                db.put(&key(i, j), &[i as u8 + 1; 75]);
            }
            db.commit().unwrap();
            if i == 19 || i == 29 {
                db.sync().unwrap();
                let run = names(&d).into_iter().find(|n| n.starts_with("direct-"));
                let bytes = std::fs::read(d.join(run.expect("a run"))).unwrap();
                ends.push(bytes.iter().rposition(|&b| b != 0).unwrap() + 1);
            }
        }
        db.crash();
        let [mid, end] = ends[..] else { panic!() };
        assert!(end > mid + 8192, "{form}: premise: pages behind the mark");
        for at in (mid - 26..mid + 30).chain([mid - 5000, mid + 4096, mid + 8192, end]) {
            let tag = format!("{form} cut at {at} of {mid} and {end}");
            let e = scratch("run-cut-at");
            let s = cutfs::watch(&[&e]);
            std::fs::create_dir_all(&e).unwrap();
            for n in names(&d) {
                let mut b = std::fs::read(d.join(&n)).unwrap();
                if n.starts_with("direct-0") && !b.is_empty() && b.len() >= at {
                    b.truncate(at);
                }
                std::fs::write(e.join(&n), b).unwrap();
            }
            let has = |db: &Db| -> usize {
                let whole: Vec<bool> = (0..30)
                    .map(|i| {
                        let held = (0..PER)
                            .filter(|&j| read_vec(db, &key(i, j)) == [[i as u8 + 1; 75]])
                            .count();
                        assert!([0, PER].contains(&held), "{tag}: whole or gone");
                        held > 0
                    })
                    .collect();
                let n = whole.iter().take_while(|&&b| b).count();
                assert!(whole[n..].iter().all(|&b| !b), "{tag}: {whole:?}");
                n
            };
            let db = Db::open(&e, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            let n = has(&db);
            db.close().unwrap();
            s.cut_now();
            s.restore(Mode::Drop);
            let db = Db::open(&e, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert_eq!(has(&db), n, "{tag}: past the cut");
            drop(db);
            // The marker's own last bytes may be zeroes: past them is sure.
            match at as i64 - mid as i64 {
                -4095..0 => assert_eq!(n, 19, "{tag}"),
                ..0 => assert!(n < 19, "{tag}: {n}"),
                0..24 => assert!([19, 20].contains(&n), "{tag}: {n}"),
                24..4096 => assert_eq!(n, 20, "{tag}"),
                _ => assert!(n > 20, "{tag}: {n}"),
            }
            drop(s);
            let _ = std::fs::remove_dir_all(&e);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

// -- ordered indexes written behind their landings --------------------------

/// Where the write of an index owed (`Options::ords_behind`) stands as a
/// life ends: none of it made; its bytes under the temp name and not synced;
/// synced under that name; and under its own, which no sync of the directory
/// has covered.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Behind {
    Unwritten,
    Written,
    Synced,
    Named,
}

/// What the index owed is of: a table's seal, an ordered run's, a merge's
/// output over the seal's, which is never written then, and a seal no flush
/// asked for, whose index the store writes once it rests.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Owes {
    Table,
    Run,
    Merge,
    Rest,
}

const OWES: [Owes; 4] = [Owes::Table, Owes::Run, Owes::Merge, Owes::Rest];

impl Owes {
    fn opts(self, sync: SyncPolicy) -> Options {
        Options {
            sync,
            direct_puts: self == Owes::Run,
            direct_ingest: self == Owes::Run,
            compact: self == Owes::Merge,
            seal_bytes: 64 << 10,
            partition_bytes: Some(64 << 10),
            // Past what a seal alone begins, so that the merge is the
            // flush's own, which it waits for.
            l0_trigger: 8,
            ..common::files(base())
        }
    }

    /// A store of `RUN` commits whose last landing owes its index, asked for
    /// once `ahead` has set what the write behind it is to meet.
    fn store(self, d: &Path, opts: &Options, ahead: impl FnOnce(&Db)) -> Db {
        let mut db = Db::create(d, opts.clone()).unwrap();
        // The merge's: a partition, with its index, whose range the rest
        // reaches into by a delete of a key that never was.
        let from = match self {
            Owes::Merge => {
                ordered_commits(&mut db, 0, RUN / 2).unwrap();
                db.flush().unwrap();
                db.settle().unwrap();
                db.delete(b"o00000!");
                RUN / 2
            }
            _ => 0,
        };
        assert_eq!(db.seal_waits().ords_owed, 0, "{self:?}: premise");
        ordered_commits(&mut db, from, RUN).unwrap();
        ahead(&db);
        match self {
            Owes::Rest => db.seal().unwrap(),
            _ => db.flush().unwrap(),
        }
        db
    }
}

/// The store at `d`, left with an index short, opened: every whole commit it
/// holds read and scanned to from every key, before and after the index is
/// written, and by the open after that, which composes none. How many
/// commits, and the indexes the first open composed.
fn owed_and_reopened(d: &Path, opts: &Options, most: usize, tag: &str) -> (usize, u64) {
    let mut db = Db::open(d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
    let rebuilt = db.ord_rebuilt();
    let all = |db: &Db, when: &str| -> usize {
        let key = |i: usize| format!("o{i:05}").into_bytes();
        let mut held = 0;
        while held < most * 3 && read_vec(db, &key(held)) == [val(held)] {
            held += 1;
        }
        assert_eq!(held % 3, 0, "{tag}: {when}: a commit in part: {held} keys");
        for i in 0..most * 3 {
            let mut got = Vec::new();
            let mut take = |k: &[u8], v: &[u8]| got.push((k.to_vec(), v.to_vec()));
            db.scan(&key(i), usize::MAX, common::kv(&mut take)).unwrap();
            let want: Vec<_> = (i..held).map(|i| (key(i), val(i))).collect();
            assert!(got == want, "{tag}: {when}: the scan from key {i}");
        }
        held / 3
    };
    let held = all(&db, "reopened");
    db.settle().unwrap_or_else(|e| panic!("{tag}: {e}"));
    assert_eq!(db.seal_waits().ords_owed, 0, "{tag}: settled");
    assert_eq!(all(&db, "its index written"), held, "{tag}");
    db.close().unwrap_or_else(|e| panic!("{tag}: {e}"));
    let db = Db::open(d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
    assert_eq!(db.ord_rebuilt(), 0, "{tag}: composed twice");
    assert_eq!(all(&db, "reopened again"), held, "{tag}");
    drop(db);
    (held, rebuilt)
}

/// Whether a slot's sync, begun since the last segment took its name, says
/// so. It has returned once the thread that makes it, the segment work's, is
/// seen past it: at the write of an index, which is behind it.
fn slot_behind_the_segment(s: &cutfs::Session) -> bool {
    let trail = s.trail();
    let last = |f: &dyn Fn(&str) -> bool| trail.iter().rposition(|l| f(l));
    // A run's file takes the name by a link beside its own.
    let names = |l: &str| l.contains(" rename ") || l.contains(" link ");
    let named = last(&|l| names(l) && l.ends_with(".sup"));
    let slot = last(&|l| l.contains("sync ") && l.contains("/manifest"));
    named.is_some() && slot > named
}

/// The wait until `slot_behind_the_segment`.
fn slot_waited(s: &cutfs::Session) {
    common::wait_for_with(
        || slot_behind_the_segment(s),
        || format!("the slot behind the segment: {:#?}", s.trail()),
    );
}

/// The write of an index owed parked at `at`, and the wait until it stands
/// there with the segment named by a slot on the device.
fn parked(s: &cutfs::Session, db: &Db, at: Behind) -> (common::Go, impl Fn(&Db, &cutfs::Session)) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let go = common::Go::default();
    let there = std::sync::Arc::new(AtomicBool::new(false));
    let was = db.seal_waits();
    let index = |w: &str, p: &Path| w == "fsync" && named(p, "ord-");
    let (g, t) = (go.0.clone(), there.clone());
    let park = move || {
        t.store(true, SeqCst);
        common::wait_for("the hold lifted", || g.load(SeqCst));
    };
    match at {
        Behind::Unwritten => db.hold_ords_behind(true),
        Behind::Written => s.before_sync(std::sync::Arc::new(move |w: &str, p: &Path| {
            if index(w, p) {
                park();
            }
        })),
        Behind::Synced => s.after_sync(std::sync::Arc::new(move |w: &str, p: &Path, _, _| {
            if index(w, p) {
                park();
            }
        })),
        Behind::Named => {}
    }
    let wait = move |db: &Db, s: &cutfs::Session| {
        common::wait_for("the index's write to stand there", || match at {
            Behind::Unwritten => db.seal_waits().ords_held > was.ords_held,
            Behind::Named => db.seal_waits().ords_behind > was.ords_behind,
            _ => there.load(SeqCst),
        });
        slot_waited(s);
    };
    (go, wait)
}

/// A power cut, and the process's death, at each place the write of an
/// ordered index behind its landing can stand, commits taken since: every
/// commit a call promised is there, the open composes the index the device
/// has not, and the one after it composes none.
#[test]
#[cfg(target_os = "linux")]
fn a_life_that_ends_before_an_owed_index_is_written_loses_nothing() {
    let policies = [
        SyncPolicy::Always,
        SyncPolicy::EveryN(5),
        SyncPolicy::EveryN(u32::MAX),
        SyncPolicy::Explicit,
    ];
    let ways = OWES.iter().flat_map(|o| policies.map(|p| (*o, p)));
    use supdb::KeyCheck::{AtFirstRead, AtOpen};
    for ((owes, sync), key_check) in ways.flat_map(|w| [AtOpen, AtFirstRead].map(|k| (w, k))) {
        // How an open checks its keys, for the output whose inputs are gone.
        if key_check == AtFirstRead && owes != Owes::Merge {
            continue;
        }
        for at in [
            Behind::Unwritten,
            Behind::Written,
            Behind::Synced,
            Behind::Named,
        ] {
            // Each waits out the second its write comes after: one policy to
            // a place.
            if owes == Owes::Rest && sync != policies[at as usize] {
                continue;
            }
            for end in [
                End::Cut(Mode::Drop),
                End::Cut(Mode::Tear(7)),
                End::Cut(Mode::Tear(8)),
                End::Kill,
            ] {
                let tag = format!("{owes:?}, {sync:?}, {key_check:?}, {at:?}, {end:?}");
                let opts = Options {
                    key_check,
                    ..owes.opts(sync)
                };
                let d = scratch("ords-owed-ends");
                let s = cutfs::watch(&[&d]);
                let (mut hold, mut before) = (None, Vec::new());
                let mut db = owes.store(&d, &opts, |db| {
                    hold = Some(parked(&s, db, at));
                    before = names(&d);
                });
                let (go, wait) = hold.unwrap();
                wait(&db, &s);
                if owes == Owes::Merge {
                    assert_eq!(db.seal_waits().ords_unwritten, 1, "{tag}: premise");
                    // The segments merged, which the slot no longer names.
                    let input = |n: &String| {
                        n.ends_with(".sup") && (n.starts_with("pcs-") || before.contains(n))
                    };
                    common::wait_for("the inputs gone", || !names(&d).iter().any(input));
                }
                ordered_commits(&mut db, RUN, RUN + 3).unwrap();
                s.cut_now();
                go.lift();
                db.hold_ords_behind(false);
                gone(db, &opts);
                match end {
                    End::Cut(mode) => drop(s.restore(mode)),
                    End::Kill => s.kill(),
                }
                // The index owed, and none a cut brought back the name of.
                let named = names(&d)
                    .iter()
                    .any(|n| n.ends_with(".oidx") && !before.contains(n));
                let promised = match (sync, end) {
                    (SyncPolicy::Always, _) => RUN + 3,
                    // Its frames are in the process until a sync.
                    (SyncPolicy::Explicit, _) | (_, End::Cut(_)) => RUN,
                    (_, End::Kill) => RUN + 3,
                };
                let (held, rebuilt) = owed_and_reopened(&d, &opts, RUN + 3, &tag);
                assert!(held >= promised, "{tag}: {held} of {promised} promised");
                assert_eq!(rebuilt, u64::from(!named), "{tag}: composed");
                if at != Behind::Named {
                    assert!(!named, "{tag}: premise: named ahead of its sync");
                } else if end == End::Kill {
                    assert!(named, "{tag}: premise: named");
                }
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
}

/// A file under an index's own name that is no index -- short, zeroed, or
/// empty, as a device or an older release may leave one -- is read by no
/// open, and stands until the one the open composed takes its name: a life
/// that ends before that leaves it for the next, which does the same.
#[test]
#[cfg(target_os = "linux")]
fn a_damaged_index_is_composed_again_by_each_open_until_one_is_written() {
    use supdb::KeyCheck::{AtFirstRead, AtOpen};
    type Spoil = fn(&mut Vec<u8>);
    let spoil: [(&str, Spoil); 4] = [
        ("empty", |b| b.clear()),
        ("short", |b| b.truncate(b.len() / 2)),
        ("zeroed", |b| b.fill(0)),
        ("zeroed behind its head", |b| b[64..].fill(0)),
    ];
    for (what, spoil) in spoil {
        for (key_check, at) in [AtOpen, AtFirstRead]
            .into_iter()
            .flat_map(|k| [Behind::Written, Behind::Synced].map(|a| (k, a)))
        {
            let tag = format!("{what}, {key_check:?}, {at:?}");
            let opts = Options {
                key_check,
                ..Owes::Table.opts(SyncPolicy::Always)
            };
            let d = scratch("ords-owed-spoilt");
            let s = cutfs::watch(&[&d]);
            Owes::Table.store(&d, &opts, |_| ()).close().unwrap();
            let ords = common::ord_names(&d);
            assert_eq!(ords.len(), 1, "{tag}: premise: {ords:?}");
            let mut bytes = std::fs::read(d.join(&ords[0])).unwrap();
            spoil(&mut bytes);
            std::fs::write(d.join(&ords[0]), &bytes).unwrap();
            for life in 0..2 {
                let there = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let go = common::Go::default();
                let park = {
                    let (there, go) = (there.clone(), go.0.clone());
                    move |w: &str, p: &Path| {
                        if w == "fsync" && named(p, "ord-") {
                            there.store(true, std::sync::atomic::Ordering::SeqCst);
                            common::wait_for("the hold lifted", || {
                                go.load(std::sync::atomic::Ordering::SeqCst)
                            });
                        }
                    }
                };
                match at {
                    Behind::Written => s.before_sync(std::sync::Arc::new(park)),
                    _ => s.after_sync(std::sync::Arc::new(move |w: &str, p: &Path, _, _| {
                        park(w, p)
                    })),
                }
                let db = Db::open(&d, opts.clone()).unwrap();
                assert_eq!(db.ord_rebuilt(), 1, "{tag}, life {life}: composed");
                common::wait_for("the index's write", || {
                    there.load(std::sync::atomic::Ordering::SeqCst)
                });
                for i in 0..RUN * 3 {
                    let k = format!("o{i:05}");
                    assert_eq!(read_vec(&db, k.as_bytes()), [val(i)], "{tag}: {k}");
                }
                s.cut_now();
                go.lift();
                gone(db, &opts);
                s.kill();
                let left = std::fs::read(d.join(&ords[0])).unwrap();
                assert!(left == bytes, "{tag}, life {life}: the file it was");
            }
            s.before_sync(std::sync::Arc::new(|_: &str, _: &Path| ()));
            s.after_sync(std::sync::Arc::new(|_: &str, _: &Path, _, _| ()));
            let (held, rebuilt) = owed_and_reopened(&d, &opts, RUN, &tag);
            assert_eq!((held, rebuilt), (RUN, 1), "{tag}");
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Each step of the write behind a landing refused -- the file's making, its
/// bytes, their sync and the name -- whatever the index is of: the calls that
/// had answered `Ok` stand, every one after the failure says what failed, reads
/// go on from memory, nothing is written past it, by the close either, and the
/// next open holds every commit and composes the index. A full device's refusal
/// of its bytes, and any step but the sync of a merge's, which the store can do
/// without, leaves it in memory with nobody told, the commits going on.
#[test]
#[cfg(target_os = "linux")]
fn a_refused_step_of_an_owed_index_is_told_by_every_call_after_it() {
    type Call = (&'static str, fn(&mut Db) -> supdb::Result<()>);
    let calls: [Call; 6] = [
        ("commit", |db| {
            db.append(b"p", b"p");
            db.commit()
        }),
        ("sync", |db| db.sync()),
        ("flush", |db| db.flush()),
        ("settle", |db| db.settle()),
        ("seal", |db| db.seal()),
        ("checkpoint", |db| {
            db.checkpoint(common::scratch_name("ords-refused-to"))
        }),
    ];
    let steps = [
        ("create", libc::EMFILE),
        ("write", libc::EIO),
        ("write", libc::ENOSPC),
        ("fsync", libc::EIO),
        ("fsync", libc::ENOSPC),
        ("rename", libc::EIO),
    ];
    for (n, (owes, (step, code))) in OWES.iter().flat_map(|o| steps.map(|s| (*o, s))).enumerate() {
        let no_room = step == "write" && code == libc::ENOSPC;
        let let_go = no_room || owes == Owes::Merge && step != "fsync";
        for closes in [false, true] {
            // Each waits out a second.
            if owes == Owes::Rest && closes != (n % 2 == 0) {
                continue;
            }
            let tag = format!("{owes:?}, {step} refused with {code}, closed {closes}");
            let opts = Options {
                key_check: match closes == (n % 2 == 0) {
                    true => supdb::KeyCheck::AtOpen,
                    false => supdb::KeyCheck::AtFirstRead,
                },
                ..owes.opts(SyncPolicy::Always)
            };
            let d = scratch("ords-owed-refused");
            let s = cutfs::watch(&[&d]);
            let mut db = owes.store(&d, &opts, |db| {
                db.hold_ords_behind(true);
                s.fault(Box::new(move |w, p| {
                    let it = match step {
                        "write" => writes_to(w),
                        _ => w == step,
                    };
                    (it && named(p, "ord-")).then_some(code)
                }));
            });
            ordered_commits(&mut db, RUN, RUN + 1).unwrap();
            db.hold_ords_behind(false);
            let reads = |db: &Db| {
                for i in 0..(RUN + 1) * 3 {
                    let k = format!("o{i:05}");
                    assert_eq!(read_vec(db, k.as_bytes()), [val(i)], "{tag}: {k}");
                    let mut first = None;
                    let mut take = |k: &[u8], _: &[u8]| first = Some(k.to_vec());
                    db.scan(k.as_bytes(), 1, common::kv(&mut take)).unwrap();
                    assert_eq!(first, Some(k.clone().into_bytes()), "{tag}: the scan");
                }
            };
            if let_go {
                common::wait_for("the index let go", || {
                    s.faults() > 0 && db.seal_waits().ords_owed == 0
                });
                assert_eq!(s.faults(), 1, "{tag}: premise: one refused, once");
                assert!(!db.seals_wedged(), "{tag}: kept");
                assert_eq!(db.stats().merges_put_off, 0, "{tag}: put off");
                // The room part of one took is the store's again.
                let part = |n: &String| n.starts_with("ord-") && n.ends_with(".tmp");
                let left: Vec<String> = names(&d).into_iter().filter(part).collect();
                assert!(left.is_empty(), "{tag}: {left:?} left of it");
                s.fault(Box::new(|_, _| None));
                reads(&db);
                ordered_commits(&mut db, RUN + 1, RUN + 2).unwrap();
                db.sync().unwrap_or_else(|e| panic!("{tag}: {e}"));
                if closes {
                    // What the close wrote stands: its own index's name
                    // waits for a sync of the directory.
                    db.close().unwrap_or_else(|e| panic!("{tag}: {e}"));
                    s.cut_now();
                    s.kill();
                } else {
                    s.cut_now();
                    gone(db, &opts);
                    s.restore(Mode::Drop);
                }
                let (held, rebuilt) = owed_and_reopened(&d, &opts, RUN + 2, &tag);
                assert_eq!((held, rebuilt), (RUN + 2, 1), "{tag}");
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
                continue;
            }
            common::wait_for("the failure kept", || db.seals_wedged());
            assert_eq!(s.faults(), 1, "{tag}: premise: one refused, once");
            s.fault(Box::new(|_, _| None));
            let from = s.trail().len();
            let says = |what: &str, r: supdb::Result<()>| {
                let e = r
                    .err()
                    .unwrap_or_else(|| panic!("{tag}: {what} answers Ok"));
                let e = e.to_string();
                assert!(e.contains("until it is reopened"), "{tag}: {what}: {e}");
                assert!(e.contains("an ordered index"), "{tag}: {what}: {e}");
                assert!(!common::scratch_name("ords-refused-to").exists(), "{tag}");
            };
            for (what, call) in calls.iter().cycle().skip(n % calls.len()).take(calls.len()) {
                says(what, call(&mut db));
            }
            assert_eq!(db.seal_waits().ords_owed, 1, "{tag}: in memory still");
            reads(&db);
            if closes {
                says("close", db.close());
            } else {
                s.cut_now();
                gone(db, &opts);
            }
            let past: Vec<String> = s
                .trail()
                .split_off(from)
                .into_iter()
                .filter(|l| l.contains("/ord-") || l.contains("/manifest"))
                .collect();
            assert!(past.is_empty(), "{tag}: past the failure: {past:#?}");
            s.restore(Mode::Drop);
            let (held, rebuilt) = owed_and_reopened(&d, &opts, RUN + 1, &tag);
            assert_eq!((held, rebuilt), (RUN + 1, 1), "{tag}");
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A power cut before each step from a seal on: the landing, the flush and
/// what it merges, a checkpoint, which has every index written first, the
/// commits after it and the settle. Every commit a call promised is there,
/// and the checkpoint of a history nothing cut composes no index.
#[test]
#[cfg(target_os = "linux")]
fn a_cut_at_each_step_of_a_checkpoint_over_owed_indexes_loses_nothing() {
    for (owes, sync) in [
        (Owes::Table, SyncPolicy::Always),
        (Owes::Run, SyncPolicy::EveryN(5)),
        (Owes::Merge, SyncPolicy::Explicit),
        (Owes::Merge, SyncPolicy::Always),
    ] {
        let tag = format!("{owes:?}, {sync:?}");
        let opts = owes.opts(sync);
        let always = matches!(sync, SyncPolicy::Always);
        let d = scratch("ords-owed-ckpt");
        let to = common::scratch_name("ords-owed-ckpt-to");
        let s = cutfs::watch(&[&d]);
        let run = |at: Option<u64>| -> (usize, u64) {
            clear(&d);
            let _ = std::fs::remove_dir_all(&to);
            s.restore(Mode::Drop);
            if let Some(at) = at {
                s.cut_at(at);
            }
            let mut acked = 0;
            let mut from = 0;
            let mut told = |c: usize| {
                if !s.taken() {
                    acked = c;
                }
            };
            let mut db = owes.store(&d, &opts, |_| from = s.steps());
            told(RUN);
            ordered_commits(&mut db, RUN, RUN + 2).unwrap();
            if always {
                told(RUN + 2);
            }
            db.checkpoint(&to).unwrap();
            told(RUN + 2);
            ordered_commits(&mut db, RUN + 2, RUN + 4).unwrap();
            if always {
                told(RUN + 4);
            }
            db.flush().unwrap();
            told(RUN + 4);
            db.settle().unwrap();
            s.cut_now();
            gone(db, &opts);
            (acked, from)
        };
        let (_, from) = run(None);
        let total = s.steps();
        s.restore(Mode::Drop);
        let (held, rebuilt) = owed_and_reopened(&to, &opts, RUN + 2, &tag);
        assert_eq!((held, rebuilt), (RUN + 2, 0), "{tag}: the checkpoint");
        assert!(total > from + 20, "{tag}: premise: {from} to {total}");
        let mut composed = 0;
        for at in from..=total + 1 {
            for mode in [Mode::Drop, Mode::Tear(at * 131)] {
                let (acked, _) = run(Some(at));
                let tag = format!("{tag}, cut before step {at}, {mode:?}");
                s.restore(mode);
                let (held, rebuilt) = owed_and_reopened(&d, &opts, RUN + 4, &tag);
                assert!(held >= acked, "{tag}: {held} of {acked} promised");
                composed += rebuilt;
            }
        }
        assert!(composed > 0, "{tag}: premise: an index a cut came before");
        drop(s);
        for d in [&d, &to] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// A checkpoint of a store that let an index go, with no room to write it, is
/// made without it, and its own open composes it.
#[test]
#[cfg(target_os = "linux")]
fn a_checkpoint_goes_without_an_index_that_was_let_go() {
    for owes in OWES {
        let tag = format!("{owes:?}");
        let opts = owes.opts(SyncPolicy::Always);
        let d = scratch("ords-let-go-ckpt");
        let to = common::scratch_name("ords-let-go-ckpt-to");
        let s = cutfs::watch(&[&d]);
        let mut db = owes.store(&d, &opts, |db| {
            db.hold_ords_behind(true);
            s.fault(Box::new(|w, p| {
                (writes_to(w) && named(p, "ord-")).then_some(libc::ENOSPC)
            }));
        });
        db.hold_ords_behind(false);
        common::wait_for("the index let go", || {
            s.faults() > 0 && db.seal_waits().ords_owed == 0
        });
        s.fault(Box::new(|_, _| None));
        db.checkpoint(&to).unwrap_or_else(|e| panic!("{tag}: {e}"));
        db.close().unwrap_or_else(|e| panic!("{tag}: {e}"));
        let (held, rebuilt) = owed_and_reopened(&to, &opts, RUN, &tag);
        assert_eq!((held, rebuilt), (RUN, 1), "{tag}: the checkpoint");
        drop(s);
        for d in [&d, &to] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// A checkpoint made while a merge runs that nobody waits for, which keeps
/// the indexes owed from their write (`Maint::ords_look`), writes them
/// first: its own open composes none.
#[test]
#[cfg(target_os = "linux")]
fn a_checkpoint_beside_a_merge_has_every_index_owed() {
    let opts = Options {
        partition_on_flush: false,
        l0_trigger: 2,
        ..Owes::Merge.opts(SyncPolicy::Always)
    };
    let d = scratch("ords-owed-merge");
    let to = common::scratch_name("ords-owed-merge-to");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_merge_start(true);
    // Each over the range of the one before it, so that they are merged.
    for from in [0, RUN / 2] {
        db.delete(b"o00000!");
        ordered_commits(&mut db, from, from + RUN / 2).unwrap();
        // The second's is owed until the checkpoint, however long this takes.
        db.hold_ords_behind(from > 0);
        db.flush().unwrap();
    }
    common::wait_for("the merge begun", || db.in_flight().1);
    let owed = db.seal_waits().ords_owed;
    assert!(owed > 0, "premise: an index owed beside the merge");
    db.hold_ords_behind(false);
    db.checkpoint(&to).unwrap();
    assert!(db.in_flight().1, "premise: the merge held through it");
    db.hold_merge_start(false);
    db.settle().unwrap();
    drop(db);
    let (held, rebuilt) = owed_and_reopened(&to, &opts, RUN, "the checkpoint");
    assert_eq!((held, rebuilt), (RUN, 0));
    for d in [&d, &to] {
        let _ = std::fs::remove_dir_all(d);
    }
}

// -- ordered runs held for a whole write piece, at random ------------------

/// What a seed of these histories draws from.
struct Draws(u64);

impl Draws {
    fn new(seed: u64) -> Draws {
        let mut g = Draws(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..8 {
            g.next();
        }
        g
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }

    fn of<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u64) as usize]
    }
}

/// A store of these histories: one whose ordered runs hold their commits for a
/// whole write piece (`Options::held_runs_whole`).
struct Held {
    opts: Options,
    piece: u64,
    /// The longest value it is given, and the records of a commit: some of a
    /// piece, more of it, or one and a half.
    most: u64,
    batch: [u64; 3],
}

impl Held {
    fn of(sync: SyncPolicy, g: &mut Draws) -> Held {
        let piece = g.of(&[4 << 10, 64 << 10, 64 << 10, 2 << 20]);
        let mut opts = Options {
            sync,
            one_file: g.below(3) == 0,
            direct_puts: true,
            inline_bytes: 8192,
            wal_hold_bytes: g.of(&[4 << 20, 64 << 20]),
            seal_bytes: (piece as usize * g.of(&[1, 8, 32, 128]) / 2).min(4 << 20),
            ..common::options()
        };
        opts.segment.sync_ahead = g.of(&[2 * piece, 8 << 20]);
        // Of two mebibytes where the default of one is asked for.
        if piece < 1 << 20 {
            opts.segment.write_piece = piece as usize;
        }
        let most = g.of(&[0, 30, 400, 8000]);
        let most = if piece < 1 << 20 { most } else { 8000 };
        let batch = [piece / 16, piece / 4, piece + piece / 2];
        let batch = batch.map(|bytes| 1 + bytes.min(1 << 20) / (most / 2 + 20));
        Held {
            opts,
            piece,
            most,
            batch,
        }
    }

    /// The value the write `n` of a history gives `key`: another for each key
    /// and each write.
    fn value(&self, key: &[u8], n: u64) -> Vec<u8> {
        let mut g = Draws::new(n << 32 | u64::from(common::crc32c_from(0, key)));
        let len = g.below(self.most + 1) as usize;
        let mut v = Vec::with_capacity(len + 8);
        while v.len() < len {
            v.extend_from_slice(&g.next().to_le_bytes());
        }
        v.truncate(len);
        v
    }
}

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let o = &self.opts;
        write!(
            f,
            "{:?}, in one file {}, pieces of {}, a seal at {}, values of {} at most",
            o.sync, o.one_file, self.piece, o.seal_bytes, self.most
        )
    }
}

/// What the device does to the files of ordered runs in one life.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Device {
    Takes,
    Full,
    FailsSyncs,
    /// Behind writes that answered (`Session::fail_writeback`).
    LosesWrites,
}

/// The session's device from here on, and the failures it has made: `most` of
/// them, from its `first` chance to.
fn meets(
    s: &cutfs::Session,
    device: Device,
    mut first: u64,
    most: u64,
) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
    use std::sync::atomic::Ordering::SeqCst;
    let made = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let count = made.clone();
    let mut fails = move |p: &Path| {
        if !named(p, "direct-") {
            return false;
        }
        first = first.saturating_sub(1);
        let now = first == 0 && count.load(SeqCst) < most;
        count.fetch_add(u64::from(now), SeqCst);
        now
    };
    s.fault(Box::new(|_, _| None));
    s.fail_writeback(Box::new(|_, _| false));
    match device {
        Device::Takes => {}
        Device::Full => s.fault(Box::new(move |w, p| {
            (writes_to(w) && fails(p)).then_some(libc::ENOSPC)
        })),
        Device::FailsSyncs => s.fault(Box::new(move |w, p| {
            (w == "fdatasync" && fails(p)).then_some(libc::EIO)
        })),
        Device::LosesWrites => s.fail_writeback(Box::new(move |w, p| writes_to(w) && fails(p))),
    }
    made
}

/// What these histories met, by which each test is held to what it is for.
#[derive(Debug, Default)]
struct Met {
    /// The commits behind which a run had two whole pieces or more, on its
    /// file or left to its thread, and more in memory for the next.
    pieces: u64,
    /// The writes of handles.
    beside: u64,
    /// The device's failures, the calls of the store that answered an error,
    /// and of those the ones that answered one it keeps.
    failures: u64,
    errors: u64,
    kept: u64,
    /// The steps that found a run cut at its last commit (`Db::table_handed`).
    cut: u64,
    /// The lives a cut or a kill ended, and the ones short, as they were
    /// opened, of what the life had made.
    ended: u64,
    short: u64,
}

impl Met {
    /// Whether the call answered `Ok`, as every call does where the device
    /// takes what it is given.
    fn took(&mut self, r: supdb::Result<()>, device: Device, tag: &str) -> bool {
        let Err(e) = r else { return true };
        assert!(device != Device::Takes, "{tag}: {e}");
        self.errors += 1;
        self.kept += u64::from(e.kind() == supdb::ErrorKind::Kept);
        false
    }

    fn commit(&mut self, db: &mut Db, piece: u64) -> supdb::Result<()> {
        let r = db.commit();
        let past = |(written, held)| held > 0 && written + held > 2 * piece;
        self.pieces += u64::from(db.run_written_and_held().is_some_and(past));
        r
    }

    /// A life ended, its store gone: a cut laid as it is drawn, or what the
    /// process's death leaves (`Session::kill`), but where the layer keeps a
    /// failure of the life's, `lossy`, with the file it was of.
    fn end(&mut self, s: &cutfs::Session, lossy: &mut bool, g: &mut Draws) -> End {
        self.ended += 1;
        let end = match g.below(4) {
            0 => End::Cut(Mode::Drop),
            1 if !*lossy => End::Kill,
            _ => End::Cut(Mode::Tear(g.next())),
        };
        match end {
            End::Cut(mode) => drop(s.restore(mode)),
            End::Kill => s.kill(),
        }
        *lossy = false;
        end
    }
}

/// Every record of the store, in order.
fn all_of(db: &Db, tag: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut got = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        common::kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap_or_else(|e| panic!("{tag}: a scan: {e}"));
    got
}

/// A commit's keys, each with the number of the write its value is drawn by.
type Batch = Vec<(Vec<u8>, u64)>;

/// The store holds the first of `commits`, each whole, `promised` of them or
/// more; `commits` cut to those.
fn holds_the_first(db: &Db, held: &Held, commits: &mut Vec<Batch>, promised: usize, tag: &str) {
    let got = all_of(db, tag);
    let (mut k, mut n) = (0, 0);
    while k < commits.len() && n < got.len() {
        n += commits[k].len();
        k += 1;
    }
    let of = commits.len();
    assert_eq!(got.len(), n, "{tag}: the end of commit {k} of {of}");
    assert!(k >= promised, "{tag}: {k} of {promised} commits promised");
    commits.truncate(k);
    let mut want: Vec<_> = commits.iter().flatten().collect();
    want.sort();
    for ((key, v), (of, n)) in got.iter().zip(want) {
        assert_eq!(key, of, "{tag}");
        assert!(*v == held.value(key, *n), "{tag}: the value of {key:?}");
    }
}

/// Four lives of a store whose one writer commits in key order and now and then
/// below the keys before, which ends the run, syncs, flushes and drops a batch,
/// on a device that refuses its runs in most lives. Each ends in the store's
/// drop or its close, and most with a cut before a step of theirs or of the
/// life's (`Met::end`), and the next opens what is there.
fn lives_of_held_runs(seed: u64, met: &mut Met) {
    let mut g = Draws::new(seed);
    let sync = g.of(&[
        SyncPolicy::Explicit,
        SyncPolicy::Explicit,
        SyncPolicy::Unlogged,
    ]);
    let held = Held::of(sync, &mut g);
    let d = scratch("held-lives");
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, held.opts.clone()).unwrap();
    let mut commits: Vec<Batch> = Vec::new();
    let (mut promised, mut writes, mut lossy) = (0, 0, false);
    for life in 0..4 {
        let device = g.of(&[
            Device::Takes,
            Device::Takes,
            Device::Full,
            Device::Full,
            Device::FailsSyncs,
            Device::LosesWrites,
        ]);
        lossy |= matches!(device, Device::FailsSyncs | Device::LosesWrites);
        let failures = meets(&s, device, 1 + g.below(6), 1 + g.below(4));
        let steps = 3 + g.below(28);
        let cut_in = (g.below(4) > 0).then(|| g.below(steps));
        let tag = format!("seed {seed}, life {life}: {held}: {device:?}");
        for step in 0..steps {
            if cut_in == Some(step) {
                s.cut_at(s.steps() + 1 + g.below(14));
            }
            let what = g.below(100);
            let r = match what {
                0..=82 => {
                    let low = (72..=77).contains(&what);
                    let head = if low { 'a' } else { 'k' };
                    let of = |(k, _): &&(Vec<u8>, u64)| k[0] == head as u8;
                    let from = commits.iter().flatten().filter(of).count() as u64;
                    let n = g.of(&held.batch);
                    writes += 1;
                    let mut batch = Batch::new();
                    for i in from..from + if low { n.min(40) } else { n } {
                        let i = if low { 999_999_999 - i } else { i };
                        let key = format!("{head}{i:09}").into_bytes();
                        db.put(&key, &held.value(&key, writes));
                        batch.push((key, writes));
                    }
                    if what > 77 {
                        db.rollback()
                    } else {
                        let r = met.commit(&mut db, held.piece);
                        if r.is_ok() {
                            commits.push(batch);
                        }
                        r
                    }
                }
                83..=96 => {
                    let r = if what < 94 { db.sync() } else { db.flush() };
                    if r.is_ok() && !s.taken() {
                        promised = commits.len();
                    }
                    r
                }
                _ => {
                    // The helper's pieces on the file, each whole.
                    db.run_pieces_written();
                    Ok(())
                }
            };
            let took = met.took(r, device, &format!("{tag}: step {step}"));
            if s.taken() || !took && g.below(3) == 0 {
                break;
            }
        }
        let closed = g.below(3) == 0;
        if !closed {
            drop(db);
        } else if met.took(db.close(), device, &format!("{tag}: the close")) && !s.taken() {
            promised = commits.len();
        }
        let failures = failures.load(std::sync::atomic::Ordering::SeqCst);
        met.failures += failures;
        let end = cut_in.map(|_| met.end(&s, &mut lossy, &mut g));
        meets(&s, Device::Takes, 0, 0);
        let tag = format!("{tag}: closed {closed}, {end:?}");
        // A log or its run's file has every commit of a store that was dropped,
        // where the device took them.
        if end.is_none() && failures == 0 && sync == SyncPolicy::Explicit {
            promised = commits.len();
        }
        db = Db::open(&d, held.opts.clone()).unwrap_or_else(|e| panic!("{tag}: the open: {e}"));
        let made = commits.len();
        holds_the_first(&db, &held, &mut commits, promised, &tag);
        met.short += u64::from(commits.len() < made);
        if g.below(2) == 0 {
            db.sync().unwrap_or_else(|e| panic!("{tag}: a sync: {e}"));
            promised = commits.len();
        }
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// An ordered run whose commits wait for a whole write piece
/// (`Options::held_runs_whole`), however it ends and its store does, and
/// whatever of it the device refuses: what the next open finds is the first
/// commits made, each whole and as it was written, and every one a `sync`, a
/// flush or a close that answered `Ok` covered is among them.
#[test]
fn a_run_held_for_whole_pieces_reopens_to_its_first_commits_however_it_ends() {
    let mut met = Met::default();
    for seed in 0..40 {
        lives_of_held_runs(seed, &mut met);
    }
    eprintln!("{met:?}");
    let all = [met.pieces, met.failures, met.errors, met.kept, met.short];
    assert!(!all.contains(&0), "premise: {met:?}");
}

/// Three lives of a store, under any policy, whose writer commits in key order
/// and now and then below the keys before, syncs, flushes and drops batches, on a
/// disk that fills and has room again. On the full disk no whole run is ended,
/// whose seal the disk would refuse; a run a refused commit has cut is asked for
/// by every call. With room every call answers `Ok`, but one: what the store was
/// refused behind a commit on the full disk is the next commit's answer. Each
/// life ends as the lives above do.
fn lives_on_a_disk_that_fills(seed: u64, met: &mut Met) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let mut g = Draws::new(seed);
    let sync = g.of(&[
        SyncPolicy::Always,
        SyncPolicy::EveryN(3),
        SyncPolicy::Explicit,
        SyncPolicy::Unlogged,
    ]);
    let mut held = Held::of(sync, &mut g);
    // No run ends for its length, or for its share of the store, whose seal a
    // full disk refuses, which the store keeps.
    (held.opts.seal_bytes, held.opts.seal_max_pct) = (128 << 20, 0);
    let d = scratch("full-lives");
    let s = cutfs::watch(&[&d]);
    let disk = std::sync::Arc::new(AtomicBool::new(false));
    let mut db = Db::create(&d, held.opts.clone()).unwrap();
    let mut commits: Vec<Batch> = Vec::new();
    let (mut promised, mut writes) = (0, 0);
    for life in 0..3 {
        full_while(&s, &disk, true);
        let steps = 8 + g.below(30);
        let cut_in = (g.below(4) > 0).then(|| g.below(steps));
        let tag = format!("seed {seed}, life {life}: {held}");
        let mut behind = false;
        for step in 0..steps {
            let tag = format!("{tag}: step {step}");
            if cut_in == Some(step) {
                s.cut_at(s.steps() + 1 + g.below(14));
            }
            if disk.load(SeqCst) {
                disk.store(g.below(4) > 0, SeqCst);
            } else if g.below(5) == 0 {
                // A seal in flight has the room it was handed in.
                db.settle().unwrap_or_else(|e| panic!("{tag}: {e}"));
                disk.store(true, SeqCst);
            }
            let (full, cut) = (disk.load(SeqCst), db.table_handed());
            met.cut += u64::from(cut);
            let what = g.below(100);
            let r = match what {
                0..=82 if what < 72 || cut || !full => {
                    let low = (72..=76).contains(&what);
                    let head = if low { 'a' } else { 'k' };
                    let of = |(k, _): &&(Vec<u8>, u64)| k[0] == head as u8;
                    let from = commits.iter().flatten().filter(of).count() as u64;
                    let n = g.of(&held.batch);
                    writes += 1;
                    let mut batch = Batch::new();
                    for i in from..from + if low { n.min(40) } else { n } {
                        let i = if low { 999_999_999 - i } else { i };
                        let key = format!("{head}{i:09}").into_bytes();
                        db.put(&key, &held.value(&key, writes));
                        batch.push((key, writes));
                    }
                    if what > 76 {
                        db.rollback()
                    } else {
                        let r = met.commit(&mut db, held.piece);
                        if r.is_ok() {
                            commits.push(batch);
                            if sync == SyncPolicy::Always && !s.taken() {
                                promised = commits.len();
                            }
                        }
                        r
                    }
                }
                83..=99 if what < 93 && sync != SyncPolicy::Unlogged || cut || !full => {
                    let r = if what < 93 { db.sync() } else { db.flush() };
                    if r.is_ok() && !s.taken() {
                        promised = commits.len();
                    }
                    r
                }
                _ => db.commit(),
            };
            assert!(r.is_ok() || full || behind, "{tag}: with room: {r:?}");
            behind = full || behind && r.is_ok() && what > 76;
            met.errors += u64::from(!kept_by_nothing(r, &tag));
            if g.below(3) == 0 {
                let all = commits.len();
                holds_the_first(&db, &held, &mut commits, all, &tag);
            }
            if s.taken() {
                break;
            }
        }
        // Room for the close, and for half of the drops.
        let closed = g.below(3) == 0;
        let full = disk.load(SeqCst) && !closed && g.below(2) == 0;
        disk.store(full, SeqCst);
        if closed {
            db.close()
                .unwrap_or_else(|e| panic!("{tag}: the close: {e}"));
        } else {
            drop(db);
        }
        let taken = s.taken();
        let end = cut_in.map(|_| met.end(&s, &mut false, &mut g));
        disk.store(false, SeqCst);
        let tag = format!("{tag}: closed {closed}, full {full}, {end:?}");
        // What the store wrote stands where no power is cut behind it: each
        // commit as it returned, or what a held log's drop had room for.
        let stands = match sync {
            SyncPolicy::Always | SyncPolicy::EveryN(_) => true,
            SyncPolicy::Explicit => !full,
            SyncPolicy::Unlogged => false,
        };
        if !taken && (closed || stands && matches!(end, None | Some(End::Kill))) {
            promised = commits.len();
        }
        db = Db::open(&d, held.opts.clone()).unwrap_or_else(|e| panic!("{tag}: the open: {e}"));
        let made = commits.len();
        holds_the_first(&db, &held, &mut commits, promised, &tag);
        met.short += u64::from(commits.len() < made);
        db.sync().unwrap_or_else(|e| panic!("{tag}: a sync: {e}"));
        promised = commits.len();
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store on a disk that fills and has room again, under every policy: what it
/// is refused it keeps none of, it holds its commits and nothing else at every
/// step, and what the next open finds is the first commits made, each whole, and
/// every one that was promised among them.
#[test]
fn a_store_on_a_disk_that_fills_and_empties_keeps_no_refusal_and_reopens_to_its_commits() {
    let mut met = Met::default();
    for seed in 0..60 {
        lives_on_a_disk_that_fills(seed, &mut met);
    }
    eprintln!("{met:?}");
    let all = [met.errors, met.cut, met.ended, met.short];
    assert!(!all.contains(&0), "premise: {met:?}");
}

/// A write a store that takes each by itself took: the `i`th key of its writer,
/// the life its value is drawn by, and what the count every writer moves stood
/// at as its call began and as it returned.
#[derive(Clone, Copy)]
struct Made {
    i: u64,
    life: u64,
    began: u64,
    back: u64,
}

/// The `i`th key of writer `who`: zero is the store's own, whose keys lie above
/// every handle's.
fn key_of(who: usize, i: u64) -> Vec<u8> {
    format!("{}{i:09}", ['w', 'a', 'b'][who]).into_bytes()
}

/// The key a writer of these writes writes next.
fn next_of(w: &[Made]) -> u64 {
    w.last().map_or(0, |m| m.i + 1)
}

/// The store holds every write that had returned by some moment, no earlier
/// than `promised`, and none that began after it: of each writer's the first,
/// as they were made; `wrote` cut to those.
fn holds_a_moment(db: &Db, held: &Held, wrote: &mut [Vec<Made>], promised: u64, tag: &str) {
    let got = all_of(db, tag);
    let (mut all, mut began, mut lost) = (0, 0, u64::MAX);
    for (who, w) in wrote.iter_mut().enumerate() {
        let of = |(k, _): &&(Vec<u8>, Vec<u8>)| k[0] == key_of(who, 0)[0];
        let mut n = 0;
        for (k, v) in got.iter().filter(of) {
            let Some(m) = w.get(n) else {
                panic!("{tag}: writer {who}: {k:?} past its {n} writes");
            };
            let key = key_of(who, m.i);
            assert_eq!(*k, key, "{tag}: writer {who}: write {n} of {}", w.len());
            assert!(*v == held.value(&key, m.life), "{tag}: writer {who}: {k:?}");
            n += 1;
        }
        let sure = w.partition_point(|m| m.back < promised);
        assert!(n >= sure, "{tag}: writer {who}: {n} of {sure} promised");
        all += n;
        began = w[..n].last().map_or(began, |m| began.max(m.began));
        lost = w.get(n).map_or(lost, |m| lost.min(m.back));
        w.truncate(n);
    }
    assert_eq!(all, got.len(), "{tag}: a key nobody wrote");
    assert!(
        began <= lost,
        "{tag}: a write begun at {began} stands, and one that returned at {lost} does not"
    );
}

/// What a handle writes beside its store's writer: as many writes in a row as
/// each of `asks` says, and each again until the store has taken it
/// (`Reader::put`), to the last of them, to `stop`, or to one the device fails.
fn bursts(
    r: &Reader,
    held: &Held,
    (who, from, life): (usize, u64, u64),
    asks: &std::sync::mpsc::Receiver<u64>,
    clock: &std::sync::atomic::AtomicU64,
    stop: &std::sync::atomic::AtomicBool,
    device: Device,
) -> Vec<Made> {
    use std::sync::atomic::Ordering::SeqCst;
    let mut made = Vec::new();
    for (_, i) in asks.iter().flat_map(|n| 0..n).zip(from..) {
        let key = key_of(who, i);
        let value = held.value(&key, life);
        loop {
            if stop.load(SeqCst) {
                return made;
            }
            let began = clock.load(SeqCst);
            match r.put(&key, &value) {
                Ok(true) => {
                    let back = clock.fetch_add(1, SeqCst);
                    made.push(Made {
                        i,
                        life,
                        began,
                        back,
                    });
                    break;
                }
                Ok(false) => std::thread::yield_now(),
                Err(e) => {
                    assert!(device != Device::Takes, "writer {who}: {e}");
                    return made;
                }
            }
        }
    }
    made
}

/// Three lives of a store that takes each write by itself, whose writer writes
/// in key order, and two handles below it now and then, which ends the run
/// (`lives_of_held_runs`).
fn lives_beside_handles(seed: u64, devices: &[Device], met: &mut Met) {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let mut g = Draws::new(seed);
    let mut held = Held::of(SyncPolicy::Unlogged, &mut g);
    held.opts.atomicity = supdb::Atomicity::Write;
    let d = scratch("held-beside");
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, held.opts.clone()).unwrap();
    let clock = AtomicU64::new(0);
    let mut wrote: [Vec<Made>; 3] = Default::default();
    let (mut promised, mut lossy) = (0, false);
    for life in 0..3 {
        let device = g.of(devices);
        lossy |= matches!(device, Device::FailsSyncs | Device::LosesWrites);
        let failures = meets(&s, device, 1 + g.below(6), g.of(&[1, 2, u64::MAX]));
        let steps = 5 + g.below(28);
        let cut_in = (g.below(4) > 0).then(|| g.below(steps));
        let tag = format!("seed {seed}, life {life}: {held}: {device:?}");
        let handles = [db.reader().unwrap(), db.reader().unwrap()];
        std::thread::scope(|sc| {
            let stop = common::Go::default();
            let (mut asks, mut beside) = (Vec::new(), Vec::new());
            for (r, who) in handles.into_iter().zip(1..) {
                let of = (who, next_of(&wrote[who]), life);
                let (ask, asked) = std::sync::mpsc::channel();
                asks.push(ask);
                let (held, clock, stop) = (&held, &clock, stop.0.clone());
                beside.push(sc.spawn(move || bursts(&r, held, of, &asked, clock, &stop, device)));
            }
            let mut failed = false;
            for step in 0..steps {
                if cut_in == Some(step) {
                    s.cut_at(s.steps() + 1 + g.below(14));
                }
                if g.below(4) == 0 {
                    // To a handle that has ended, where the device failed it.
                    let _ = g.of(&[&asks[0], &asks[1]]).send(1 + g.below(40));
                }
                let stood = wrote[0].len();
                let r = match g.below(100) {
                    0..=84 => {
                        let from = next_of(&wrote[0]);
                        for i in from..from + g.of(&held.batch) {
                            let key = key_of(0, i);
                            let value = held.value(&key, life);
                            let began = clock.load(SeqCst);
                            db.put(&key, &value);
                            let back = clock.fetch_add(1, SeqCst);
                            wrote[0].push(Made {
                                i,
                                life,
                                began,
                                back,
                            });
                        }
                        met.commit(&mut db, held.piece)
                    }
                    what => {
                        let before = clock.load(SeqCst);
                        let r = if what < 95 { db.sync() } else { db.flush() };
                        if r.is_ok() && !s.taken() {
                            promised = before;
                        }
                        r
                    }
                };
                let took = met.took(r, device, &format!("{tag}: step {step}"));
                if !took {
                    // Of a write the store did not take, or of more of them.
                    let step = wrote[0].split_off(stood);
                    let taken = |m: &Made| !read_vec(&db, &key_of(0, m.i)).is_empty();
                    wrote[0].extend(step.into_iter().filter(taken));
                }
                failed |= !took;
                if s.taken() || failed && g.below(3) == 0 {
                    break;
                }
            }
            stop.lift();
            drop(asks);
            for (h, w) in beside.into_iter().zip(&mut wrote[1..]) {
                let made = h.join().unwrap();
                met.beside += made.len() as u64;
                w.extend(made);
            }
        });
        let live = format!("{tag}: live");
        holds_a_moment(&db, &held, &mut wrote, u64::MAX, &live);
        let closed = g.below(3) == 0;
        if !closed {
            drop(db);
        } else if met.took(db.close(), device, &format!("{tag}: the close")) && !s.taken() {
            promised = clock.load(SeqCst);
        }
        met.failures += failures.load(SeqCst);
        let end = cut_in.map(|_| met.end(&s, &mut lossy, &mut g));
        meets(&s, Device::Takes, 0, 0);
        let tag = format!("{tag}: closed {closed}, {end:?}");
        db = Db::open(&d, held.opts.clone()).unwrap_or_else(|e| panic!("{tag}: the open: {e}"));
        let made: usize = wrote.iter().map(Vec::len).sum();
        holds_a_moment(&db, &held, &mut wrote, promised, &tag);
        met.short += u64::from(wrote.iter().map(Vec::len).sum::<usize>() < made);
        if g.below(2) == 0 {
            db.sync().unwrap_or_else(|e| panic!("{tag}: a sync: {e}"));
            promised = clock.load(SeqCst);
        }
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The run of a store that takes each write by itself (`Atomicity::Write`),
/// held for whole pieces and ended by the writes of other handles: what the
/// next open finds is what had returned by one moment, whoever wrote it, and
/// every write before a `sync`, a flush or a close that answered `Ok`.
#[test]
fn a_held_run_beside_handles_that_write_reopens_to_one_moment_of_them_all() {
    let mut met = Met::default();
    for seed in 0..16 {
        lives_beside_handles(seed, &[Device::Takes], &mut met);
    }
    eprintln!("{met:?}");
    assert_eq!((met.failures, met.errors), (0, 0), "{met:?}");
    let all = [met.pieces, met.beside, met.ended, met.short];
    assert!(!all.contains(&0), "premise: {met:?}");
}

/// The same of a store whose device refuses its run's file some of what it is
/// given: every write the store took is there for its readers, whatever it
/// answers after, and what the next open finds is one moment of them all.
#[test]
fn a_held_run_its_device_refuses_beside_handles_reopens_to_one_moment_of_them_all() {
    let mut met = Met::default();
    for seed in 0..24 {
        let devices = [
            Device::Takes,
            Device::Full,
            Device::FailsSyncs,
            Device::LosesWrites,
        ];
        lives_beside_handles(seed, &devices, &mut met);
    }
    eprintln!("{met:?}");
    let all = [met.pieces, met.beside, met.failures, met.kept, met.short];
    assert!(!all.contains(&0), "premise: {met:?}");
}

/// A close whose settle ends in a failure the store keeps tells, in its answer,
/// of what the segment work left while the settle waited for it: no call is left
/// that would.
#[test]
fn a_close_ended_by_a_kept_settle_tells_of_what_came_while_it_waited() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let d = scratch("close-kept-settle");
    let s = cutfs::watch(&[&d]);
    let o = Options {
        publish_in_background: true,
        ..common::options()
    };
    let mut db = Db::create(&d, o).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    let h = db.reader().unwrap();
    // The slot of the seal's segment fails to sync, once what the segment work
    // leaves below has been left.
    let posted = std::sync::Arc::new(AtomicBool::new(false));
    let now = posted.clone();
    s.fault(Box::new(move |w, p| {
        let slot = now.load(SeqCst) && w.contains("sync") && named(p, "manifest");
        slot.then_some(libc::EIO)
    }));
    // The flush is answered with its segment not yet durable, and the settle
    // is the first to wait for the seal's thread.
    let joins = db.seal_joins_begun();
    h.hold_seal_durable_from_handle(true);
    let why = "a failure while it settled";
    let poster = std::thread::spawn(move || {
        common::wait_for("the seal's join", || h.seal_joins_begun() > joins);
        h.put_segment_work_err(why);
        posted.store(true, SeqCst);
        h.hold_seal_durable_from_handle(false);
    });
    let e = db.close().expect_err("the slot's sync failed");
    poster.join().unwrap();
    assert_eq!(e.kind(), supdb::ErrorKind::Kept, "premise: {e}");
    assert!(e.to_string().contains(why), "{e}");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit that answers for a write the store did not take, over a run that is
/// to be closed, asks nothing of the device: the close is the next write's to
/// try, or the next commit's, and a handle that waits for a table waits with
/// them.
#[test]
fn a_commit_that_answers_a_refusal_tries_no_close() {
    for waits in [false, true] {
        let tag = format!("a refusal answered over a run to close, a handle waits: {waits}");
        let d = scratch("full-answer-asks");
        let s = cutfs::watch(&[&d]);
        let (mut db, _load, _full) = run_to_close(&d, &s, &tag);
        let h = db.reader().unwrap();
        if waits {
            assert!(!h.put(b"zz", b"1").unwrap(), "{tag}: premise: refused");
        }
        let failed = s.faults();
        db.delete(&Load::key(0, 0));
        assert!(s.faults() > failed, "{tag}: premise: the write tries");
        let (failed, asked) = (s.faults(), s.steps());
        let e = db.commit().expect_err("the delete's refusal");
        assert!(e.to_string().contains(NOT_TAKEN), "{tag}: {e}");
        assert_eq!(s.faults(), failed, "{tag}: the commit tries");
        assert_eq!(s.steps(), asked, "{tag}: the commit asks the device");
        assert!(db.table_handed(), "{tag}: the run waits");
        drop((h, db));
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A commit that answers a failure other than the close's, a merge's here, over a
/// run that is to be closed tries the close once. Refused it, the commit looks at
/// nothing more, and tells nobody: the next makes the same try, and with the room
/// for it closes the run and gives a handle that waits its table.
#[test]
fn a_commit_that_answers_a_merge_tries_a_held_runs_close_once() {
    use std::sync::atomic::Ordering::SeqCst;
    let tag = "a merge's failure answered over a run to close";
    let d = scratch("full-answer-tries");
    let s = cutfs::watch(&[&d]);
    let (mut db, _load, full) = run_to_close(&d, &s, tag);
    let h = db.reader().unwrap();
    assert!(!h.put(b"zz", b"1").unwrap(), "{tag}: premise: refused");
    db.put_segment_work_err("a merge's");
    let failed = s.faults();
    let e = db.commit().expect_err("the merge's");
    assert!(e.to_string().contains("a merge's"), "{tag}: {e}");
    assert!(s.faults() > failed, "{tag}: the commit tries the close");
    assert!(db.table_handed(), "{tag}: the run waits");
    full.store(false, SeqCst);
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the refusal is told: {e}"));
    assert!(h.put(b"zz", b"1").unwrap(), "{tag}: the handle's table");
    drop((h, db));
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run that has come to a seal's size by a commit that answers for a write the
/// store did not take is held for the next write or commit to close: the commit
/// that answers asks nothing of the device.
#[test]
fn a_commit_that_answers_a_refusal_holds_a_due_run_and_asks_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    const SEAL: usize = 256 << 10;
    let tag = "a run due behind a refusal";
    let d = scratch("full-answer-holds");
    let s = cutfs::watch(&[&d]);
    let mut opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: supdb::Atomicity::Write,
        direct_puts: true,
        seal_bytes: SEAL,
        ..common::options()
    };
    opts.segment.write_piece = 4 << 10;
    let mut db = Db::create(&d, opts).unwrap();
    let mut load = Load::of(1_000);
    let full = std::sync::Arc::new(AtomicBool::new(false));
    full_while(&s, &full, false);
    assert!(single_writes(&mut load, &mut db, None, tag), "{tag}");
    let mut n = 0u32;
    while db.live_table_bytes() < SEAL {
        db.put(format!("z{n:08}").as_bytes(), &val(n as usize));
        n += 1;
    }
    db.run_pieces_written();
    assert!(db.run_attends().is_some(), "{tag}: premise: a run");
    assert!(!db.table_handed(), "{tag}: premise: not yet held");
    db.append(&vec![b'k'; supdb::MAX_KEY_LEN + 1], b"v");
    full.store(true, SeqCst);
    let (failed, asked) = (s.faults(), s.steps());
    let e = db.commit().expect_err("the write too long");
    assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{tag}: {e}");
    assert!(db.table_handed(), "{tag}: the run is held");
    assert_eq!(s.faults(), failed, "{tag}: the commit tries the close");
    assert_eq!(s.steps(), asked, "{tag}: the commit asks the device");
    full.store(false, SeqCst);
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: nothing waits: {e}"));
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Where the store commits batches, a run that the seal at its size was refused
/// the close of is held from no write: the writes of the next batch are staged
/// and read as any are, and the commit behind them answers the device.
#[test]
fn a_batch_behind_a_seal_refused_its_run_is_staged_and_read() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    const SEAL: usize = 64 << 10;
    let tag = "a batch behind a close refused";
    let d = scratch("full-batch-close");
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        seal_bytes: SEAL,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let full = std::sync::Arc::new(AtomicBool::new(false));
    full_while(&s, &full, false);
    let mut n = 0u32;
    let mut batch = |db: &mut Db| {
        let first = format!("k{n:08}");
        for _ in 0..100 {
            db.append(format!("k{n:08}").as_bytes(), &val(n as usize));
            n += 1;
        }
        first
    };
    batch(&mut db);
    db.commit().unwrap();
    let one = db.live_table_bytes();
    while db.live_table_bytes() < SEAL - one {
        batch(&mut db);
        db.commit().unwrap();
    }
    batch(&mut db);
    assert!(db.live_table_bytes() >= SEAL, "{tag}: premise: due");
    full.store(true, SeqCst);
    let failed = s.faults();
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the batch is committed: {e}"));
    assert!(s.faults() > failed, "{tag}: premise: the close refused");
    assert!(
        db.run_attends().is_some(),
        "{tag}: premise: the run is open"
    );
    let first = batch(&mut db);
    assert_eq!(
        db.count(first.as_bytes()).unwrap(),
        1,
        "{tag}: a write of the next batch"
    );
    let e = db.commit().expect_err("what the seal met");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
    assert!(!e.to_string().contains(NOT_TAKEN), "{tag}: {e}");
    full.store(false, SeqCst);
    let first = batch(&mut db);
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: with room again: {e}"));
    assert_eq!(db.count(first.as_bytes()).unwrap(), 1, "{tag}");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Where each write stands by itself, a run refused a commit's write may be
/// refused its close too, whatever it has taken since: the call that closes it
/// asks for the room of the whole close first (`Db::run_close_asks`), and on a
/// disk with room for the run's tail and not for the index behind it answers
/// the device's error, the store keeping none.
#[test]
fn a_refused_commit_of_single_writes_has_its_close_ask_for_room() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let tag = "single writes, refused";
    let d = scratch("full-single-close");
    let s = cutfs::watch(&[&d]);
    // Too little held for a run to wait for a whole piece: each commit writes.
    let mut opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: supdb::Atomicity::Write,
        direct_puts: true,
        compact: false,
        adaptive_shape: false,
        wal_hold_bytes: 64 << 10,
        ..common::files(common::options())
    };
    opts.segment.write_piece = 1 << 20;
    let room = std::sync::Arc::new(AtomicU64::new(u64::MAX));
    let (of, has) = (d.clone(), room.clone());
    s.fault(Box::new(move |w, _| {
        let full = || bytes_under(&of) + cutfs::grows() > has.load(SeqCst);
        (asks_room(w) && full()).then_some(libc::ENOSPC)
    }));
    let mut db = Db::create(&d, opts).unwrap();
    let mut load = Load::of(1_000);
    for _ in 0..25 {
        assert!(single_writes(&mut load, &mut db, None, tag), "{tag}");
    }
    assert!(db.run_written_and_held().is_some(), "premise: a run");
    room.store(bytes_under(&d), SeqCst);
    for j in 0..load.keys {
        db.put(&Load::key(load.next, j), &val(load.next * 7 + j));
    }
    assert!(!kept_by_nothing(db.commit(), tag), "premise: refused");
    load.made.push(load.next);
    load.next += 1;
    // The tail and more, and not the index of 26,000 keys, some 650 KB.
    room.store(bytes_under(&d) + (300 << 10), SeqCst);
    let closed = db.flush();
    assert!(!kept_by_nothing(closed, tag), "no room for the whole close");
    assert!(
        db.run_written_and_held().is_some(),
        "the run was closed with no room for its index"
    );
    room.store(u64::MAX, SeqCst);
    assert!(single_writes(&mut load, &mut db, None, tag), "with room");
    db.flush().expect("a flush with room");
    assert_eq!(load.held_by(&db, tag), load.made.len(), "{tag}");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of one file a segment in the clear whose run holds its commits.
fn holding(d: &Path) -> (Db, Load, Options) {
    let mut opts = Options {
        sync: SyncPolicy::Unlogged,
        direct_puts: true,
        compact: false,
        adaptive_shape: false,
        ..common::files(common::options())
    };
    opts.segment.write_piece = 4 << 10;
    let db = Db::create(d, opts.clone()).unwrap();
    (db, Load::of(20), opts)
}

/// `db` given a run that its thread was refused a write of, which no call was
/// told of since the writer then made it. `also` is asked of every call of the
/// session's from here, ahead of that.
fn refused_by_its_thread(
    db: &mut Db,
    s: &cutfs::Session,
    load: &mut Load,
    opts: &Options,
    mut also: impl FnMut(&str, &Path) -> Option<i32> + Send + 'static,
) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let refused = std::sync::Arc::new(AtomicBool::new(false));
    let once = refused.clone();
    s.fault(Box::new(move |w, p| {
        if let Some(e) = also(w, p) {
            return Some(e);
        }
        let helps = common::panics::on().as_deref() == Some("supdb-helper");
        (asks_room(w) && helps && !once.swap(true, SeqCst)).then_some(libc::ENOSPC)
    }));
    while !refused.load(SeqCst) {
        load.commit(db, s, opts.sync).unwrap();
        assert!(load.next < 1_000, "premise: a thread refused");
    }
    load.commit(db, s, opts.sync).unwrap();
    assert!(db.run_written_and_held().is_some(), "premise: a run");
}

/// A write that ends a refused run has the seals in flight and what is owed of
/// those that landed written before it asks the disk for the room of the close
/// (`Db::seals_land`), so that none of it goes into that room.
#[cfg(target_os = "linux")]
#[test]
fn a_write_that_ends_a_refused_run_asks_for_room_behind_what_is_owed() {
    let d = scratch("full-ends-owed");
    let s = cutfs::watch(&[&d]);
    let (mut db, mut load, opts) = holding(&d);
    load.commit(&mut db, &s, opts.sync).unwrap();
    db.hold_ords_behind(true);
    db.seal().unwrap();
    wait_for_with(
        || db.in_flight() == (false, false),
        || "the seal landed".to_string(),
    );
    assert_eq!(db.seal_waits().ords_owed, 1, "premise: an index owed");
    refused_by_its_thread(&mut db, &s, &mut load, &opts, |_, _| None);
    assert_eq!(db.seal_waits().ords_owed, 1, "premise: owed still");
    db.hold_ords_behind(false);
    let from = s.trail().len();
    db.delete(b"a");
    db.commit().unwrap();
    assert!(
        db.run_written_and_held().is_none(),
        "premise: the run ended"
    );
    let trail = s.trail().split_off(from);
    let first = |name: &str| {
        let of = |l: &String| l.contains(" create") && l.contains(name);
        trail.iter().position(of)
    };
    let asked = first("held.tmp").expect("premise: room asked");
    let index = first("ord-").expect("premise: the owed index written");
    assert!(
        index < asked,
        "the index owed is written ahead of the ask: at {index}, the ask at {asked}"
    );
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of one file a segment in the clear, each commit synced, its runs'
/// commits of twenty keys, with `sealed` runs handed to seals that wait at their
/// landing until five seconds from now at the most, and a run open behind them.
fn behind_held_seals(d: &Path, s: &cutfs::Session, sealed: usize) -> (Db, Load, Options) {
    let opts = Options {
        direct_puts: true,
        compact: false,
        adaptive_shape: false,
        ..common::files(common::options())
    };
    let mut db = Db::create(d, opts.clone()).unwrap();
    let mut load = Load::of(20);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    db.hold_seal_landing_until(until);
    for _ in 0..sealed {
        load.commit(&mut db, s, opts.sync).unwrap();
        db.seal().unwrap();
    }
    assert_eq!(db.frozen_tables(), sealed, "premise: tables not landed");
    load.commit(&mut db, s, opts.sync).unwrap();
    assert!(db.run_written_and_held().is_some(), "premise: a run");
    (db, load, opts)
}

/// The next write to a run's file refused with `EIO`, an error that is not for
/// want of room.
fn fail_a_run_write(s: &cutfs::Session) {
    let mut armed = true;
    s.fault(Box::new(move |w, p| {
        let now = armed && writes_to(w) && named(p, "direct-");
        armed &= !now;
        now.then_some(libc::EIO)
    }));
}

/// A commit refused by an error that is not for want of room closes its run at
/// the last commit without waiting for the seals in flight, which take nothing
/// it lacks (`Db::close_cut_run`); behind a full frozen list it waits for the
/// room its table needs there, and no more (`Db::run_has_room`).
#[test]
fn a_commit_refused_for_other_than_room_waits_for_no_seal_it_need_not() {
    for sealed in [1, 3] {
        let tag = format!("{sealed} seals held");
        let d = scratch("full-eio-held");
        let s = cutfs::watch(&[&d]);
        let (mut db, mut load, opts) = behind_held_seals(&d, &s, sealed);
        fail_a_run_write(&s);
        let e = load.commit(&mut db, &s, opts.sync).expect_err("refused");
        assert_eq!(e.raw_os_error(), Some(libc::EIO), "{tag}: {e}");
        assert!(db.run_written_and_held().is_none(), "{tag}: closed");
        if sealed == 1 {
            let waited = db.seal_landing_hold_expired();
            assert!(!waited, "{tag}: the commit waited for the seal held");
        }
        db.hold_seal_landing(false);
        load.commit(&mut db, &s, opts.sync).unwrap();
        db.settle().unwrap();
        assert_eq!(load.held_by(&db, &tag), load.made.len(), "{tag}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A failure of the segment work's met while a refused run's close waits for the
/// seals in flight is the next commit's answer, and is not lost (`Db::owe`).
#[test]
fn a_close_of_a_refused_run_owes_the_segment_works_error_it_meets() {
    let d = scratch("full-owes");
    let s = cutfs::watch(&[&d]);
    let (mut db, mut load, opts) = holding(&d);
    refused_by_its_thread(&mut db, &s, &mut load, &opts, |_, _| None);
    let cause = "a test's error of the segment work";
    db.put_segment_work_err(cause);
    db.delete(b"a");
    assert!(
        db.run_written_and_held().is_none(),
        "premise: the run ended"
    );
    let e = db
        .commit()
        .expect_err("the commit answers the segment work's error");
    assert!(e.to_string().contains(cause), "{e}");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A call that closes a refused run with a batch staged, a rollback that drops
/// the batch or a write that ends the run with it, returns once the run's seal
/// has landed (`Db::seals_land`): nothing of the store's writes into the room
/// the close asked for ahead of that seal.
#[test]
fn a_call_that_closes_a_refused_run_waits_for_its_seal() {
    type Call = fn(&mut Db) -> supdb::Result<()>;
    let calls: [(&str, Call); 2] = [
        ("a rollback", |db| {
            db.put(b"z", b"dropped");
            db.rollback()
        }),
        ("a write below the run", |db| {
            db.delete(b"a");
            Ok(())
        }),
    ];
    for (what, call) in calls {
        let d = scratch("full-seal-waited");
        let s = cutfs::watch(&[&d]);
        let (mut db, mut load, opts) = holding(&d);
        refused_by_its_thread(&mut db, &s, &mut load, &opts, |_, _| None);
        // The seal waits at its landing, until half a second from now.
        let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
        db.hold_seal_landing_until(until);
        call(&mut db).unwrap();
        assert!(
            db.run_written_and_held().is_none(),
            "{what}: premise: closed"
        );
        let flying = db.in_flight().0;
        assert!(!flying, "{what}: returned with the run's seal in flight");
        db.hold_seal_landing(false);
        db.commit().unwrap();
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A write that ends a run behind a full frozen list, with the seal queue
/// stopped so that no room is to come, is answered by the failure the store
/// keeps (`Db::run_has_room`).
#[test]
fn a_write_that_ends_a_run_behind_a_stopped_full_queue_answers() {
    let d = scratch("full-stopped");
    let s = cutfs::watch(&[&d]);
    let (mut db, _, _) = behind_held_seals(&d, &s, 3);
    db.fail_next_landing();
    db.hold_seal_landing(false);
    wait_for_with(|| db.seals_wedged(), || "the failed landing".to_string());
    assert_eq!(db.frozen_tables(), 3, "premise: the list full");
    // On a thread of its own, which a call that never answers keeps.
    let (done, answered) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        db.delete(b"a");
        let _ = done.send(db.commit().map_err(|e| e.kind()));
        drop(db);
    });
    let answer = answered
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the write that ends the run, and its commit, answer");
    assert_eq!(answer, Err(supdb::ErrorKind::Kept));
    writer.join().unwrap();
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal that fails while a refused run's close waits for it is the answer of
/// the call that closes the run (`Db::seals_land`), a `seal` and a `flush`
/// alike.
#[test]
fn a_seal_that_fails_under_a_refused_runs_close_is_the_calls_answer() {
    type Call = fn(&mut Db) -> supdb::Result<()>;
    let calls: [(&str, Call); 2] = [("a seal", Db::seal), ("a flush", Db::flush)];
    for (what, call) in calls {
        let d = scratch("full-seal-fails");
        let s = cutfs::watch(&[&d]);
        let (mut db, mut load, opts) = holding(&d);
        // A seal that waits ahead of its syncs, and will fail one.
        load.commit(&mut db, &s, opts.sync).unwrap();
        db.hold_seal_sync(true);
        db.seal().unwrap();
        db.fail_next_seal_sync();
        refused_by_its_thread(&mut db, &s, &mut load, &opts, |_, _| None);
        assert!(db.in_flight().0, "{what}: premise: the seal in flight");
        // Let go once the call is waiting for it.
        let release = db.release_seal_after(std::time::Duration::from_millis(300));
        let answer = call(&mut db);
        release.join().unwrap();
        let e = answer.expect_err("the call whose wait met the failed seal");
        assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{what}: {e}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Asking whether the filesystem links a run's file to its segment leaves no
/// name behind, and a link refused for a reason of the moment is not taken to
/// say that the filesystem has none (`vault::takes_links`): the run is linked.
#[test]
fn asking_for_a_link_leaves_no_name_and_one_refusal_costs_no_links() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    for refuse in [false, true] {
        let tag = format!("the first link refused: {refuse}");
        let d = scratch("full-probe");
        let s = cutfs::watch(&[&d]);
        let (mut db, mut load, opts) = holding(&d);
        let links = std::sync::Arc::new(AtomicUsize::new(0));
        let linked = links.clone();
        refused_by_its_thread(&mut db, &s, &mut load, &opts, move |w, _| {
            let first = w == "link" && linked.fetch_add(1, SeqCst) == 0;
            (first && refuse).then_some(libc::EIO)
        });
        assert_eq!(links.load(SeqCst), 0, "{tag}: premise: nothing linked yet");
        db.seal().unwrap();
        db.settle().unwrap();
        let left: Vec<String> = names(&d)
            .into_iter()
            .filter(|n| n.starts_with("compact-"))
            .collect();
        assert!(
            left.is_empty(),
            "{tag}: a name left by the asking: {left:?}"
        );
        let asked = links.load(SeqCst);
        assert!(
            asked >= 2,
            "{tag}: the run is linked to its segment, not copied: {asked} links asked"
        );
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The room a refused run's close asks for is asked for with bytes that do not
/// fold to nothing (`vault::room_for`): a filesystem that compresses gives a
/// file of zeros no room of the kind the close will take.
#[test]
fn the_room_a_close_asks_for_is_asked_with_bytes_that_do_not_compress() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let d = scratch("full-bytes");
    let s = cutfs::watch(&[&d]);
    let (mut db, mut load, opts) = holding(&d);
    // Of the file the room was asked with, as it is removed: its length and
    // how many of its bytes are zero.
    let (len, zeros) = (
        std::sync::Arc::new(AtomicUsize::new(0)),
        std::sync::Arc::new(AtomicUsize::new(0)),
    );
    let (seen_len, seen_zeros) = (len.clone(), zeros.clone());
    refused_by_its_thread(&mut db, &s, &mut load, &opts, move |w, p| {
        if w.starts_with("unlink") && named(p, "seal-held") {
            let bytes = std::fs::read(p).unwrap();
            seen_len.fetch_add(bytes.len(), SeqCst);
            seen_zeros.fetch_add(bytes.iter().filter(|&&b| b == 0).count(), SeqCst);
        }
        None
    });
    db.seal().unwrap();
    let (len, zeros) = (len.load(SeqCst), zeros.load(SeqCst));
    assert!(len > 32 << 10, "premise: room asked with {len} bytes");
    assert!(
        zeros < len / 16,
        "{zeros} zero bytes of the {len} asked with"
    );
    db.settle().unwrap();
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The same of a long run under a cipher, whose file is one of memory and whose
/// segment is its envelope: the ask has the envelope's tags, and in a store of
/// one file the boundary the envelope is laid on (`Db::run_close_writes`). On a
/// disk with just what was asked the seal is made and nothing is kept.
#[cfg(all(feature = "cipher", target_os = "linux"))]
#[test]
fn a_run_under_a_cipher_takes_no_more_than_its_close_asked_for() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    // Values of 16,000 bytes: tags enough to tell of in 65 MB, and a boundary
    // in a megabyte.
    for (one_file, commits, keys) in [(false, 64, 64), (true, 8, 8)] {
        let tag = format!("one file: {one_file}");
        let d = scratch("full-asked-cipher");
        let s = cutfs::watch(&[&d]);
        let mut opts = cipher(Options {
            direct_puts: true,
            compact: false,
            adaptive_shape: false,
            inline_bytes: 32 << 10,
            seal_bytes: 1 << 30,
            ..common::files(common::options())
        });
        opts.segment.write_piece = 4 << 20;
        opts.one_file = one_file;
        let armed = std::sync::Arc::new(AtomicBool::new(false));
        let (on, of) = (armed.clone(), d.clone());
        let (mut left, mut asked, mut has) = (1, 0, None);
        s.fault(Box::new(move |w, p| {
            if !asks_room(w) || !on.load(SeqCst) {
                return None;
            }
            let refuses = left > 0 && !named(p, "ord-");
            left -= i32::from(refuses);
            let grows = cutfs::grows();
            if !refuses && p.to_string_lossy().ends_with("held.tmp") {
                asked += grows;
            } else if !refuses && asked > 0 {
                let now = bytes_under(&of);
                let has = *has.get_or_insert(now + asked);
                return (now + grows > has).then_some(libc::ENOSPC);
            }
            refuses.then_some(libc::ENOSPC)
        }));
        let mut db = Db::create(&d, opts).unwrap();
        let mut n = 0;
        let mut batch = |db: &mut Db| {
            for _ in 0..keys {
                n += 1;
                db.put(format!("k{n:012}").as_bytes(), &vec![7; 16_000]);
            }
            db.commit()
        };
        for _ in 0..commits {
            batch(&mut db).unwrap();
        }
        armed.store(true, SeqCst);
        assert!(!kept_by_nothing(batch(&mut db), &tag), "{tag}: refused");
        assert!(db.run_written_and_held().is_none(), "{tag}: closed");
        db.settle()
            .unwrap_or_else(|e| panic!("{tag}: the seal, in what was asked: {e}"));
        armed.store(false, SeqCst);
        batch(&mut db).unwrap_or_else(|e| panic!("{tag}: with room: {e}"));
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A write that ends a refused run of a store that has kept a failure waits for
/// no seal (`Db::seals_land`): no room is asked for under one, and no commit
/// writes into any.
#[test]
fn a_write_that_ends_a_run_under_a_kept_failure_waits_for_no_seal() {
    let d = scratch("full-kept-ends");
    let s = cutfs::watch(&[&d]);
    let (mut db, mut load, opts) = behind_held_seals(&d, &s, 0);
    s.fault(Box::new(|w, p| {
        (w == "fdatasync" && named(p, "direct-")).then_some(libc::EIO)
    }));
    let e = load.commit(&mut db, &s, opts.sync);
    assert!(e.is_err(), "premise: a failed sync, kept");
    assert!(db.run_written_and_held().is_some(), "premise: a run");
    db.delete(b"a");
    assert!(
        db.run_written_and_held().is_none(),
        "premise: the run ended"
    );
    assert!(db.in_flight().0, "premise: its seal held");
    let waited = db.seal_landing_hold_expired();
    assert!(!waited, "the write waited for the seal held");
    db.hold_seal_landing(false);
    let e = db.commit().expect_err("the kept failure");
    assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{e}");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}
