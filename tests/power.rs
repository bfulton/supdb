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

use common::vf;
use cutfs::Mode;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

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

#[test]
fn a_file_no_sync_covered_is_lost_and_one_synced_with_its_name_is_kept() {
    use std::io::Write;
    let d = dir("cut-layer-basic");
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
    let d = dir("cut-layer-names");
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

#[test]
fn a_cut_at_a_step_is_taken_before_its_call() {
    use std::io::Write;
    let d = dir("cut-layer-step");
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
    let d = dir("cut-layer-tear");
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

/// The batches a history dropped after a put overwrote in place.
static IN_PLACE_DROPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A history of `n` commits of three appends each under `opts`, with a
/// seal, a flush or a sync every few: the count of commits that a call
/// which returned before the cut promised, and the count that returned at
/// all.
fn history(d: &Path, opts: &Options, s: &cutfs::Session, n: usize) -> (usize, usize) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    let every = matches!(opts.sync, SyncPolicy::Always);
    let mut acked = 0;
    let mut done = 0;
    for c in 0..n {
        // Under `put_in_place`, a batch that overwrites the committed value
        // of `pin` where it lies, dropped, before every other commit: the
        // live table made again from the log (`Db::rollback`).
        if opts.put_in_place {
            if c % 2 == 1 {
                let at = db.puts_in_place();
                db.put(b"pin", format!("drop{c:04}").as_bytes());
                if db.puts_in_place() > at {
                    IN_PLACE_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if db.rollback().is_err() {
                    break;
                }
            }
            db.put(b"pin", format!("pin-{c:04}").as_bytes());
        }
        for j in 0..3 {
            let i = c * 3 + j;
            db.append(&key(i), &val(i));
        }
        if db.commit().is_err() {
            break;
        }
        done += 1;
        if every && !s.taken() {
            acked = done;
        }
        let r = match c % 7 {
            3 => db.seal().map(|()| false),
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
    // The cut where none came during the history, with the store alive.
    s.cut_now();
    gone(db, opts);
    (acked, done)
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
/// its own, of one length across keys.
fn holds_a_prefix(
    d: &Path,
    opts: &Options,
    at_least: usize,
    at_most: usize,
) -> Result<usize, String> {
    holds_a_prefix_but(d, opts, at_least, at_most, &[])
}

/// `holds_a_prefix`, with the commits `refused` answered as writes the
/// store did not take (`Db::commit`): none of their values in any prefix.
fn holds_a_prefix_but(
    d: &Path,
    opts: &Options,
    at_least: usize,
    at_most: usize,
    refused: &[usize],
) -> Result<usize, String> {
    let db = match Db::open(d, opts.clone()) {
        Ok(db) => db,
        // A cut inside the creation, which never returned: no store, said
        // so, and the creation takes the directory again.
        Err(e) if at_least == 0 && e.kind() == std::io::ErrorKind::NotFound => {
            if !e.to_string().contains("no store at") {
                return Err(format!("open: {e}"));
            }
            let db = Db::create(d, opts.clone()).map_err(|e| format!("create again: {e}"))?;
            let held: usize = (0..37).map(|k| read_vec(&db, &key(k)).len()).sum();
            gone(db, opts);
            if held != 0 {
                return Err(format!("a store made again holds {held} values"));
            }
            return Ok(0);
        }
        Err(e) => return Err(format!("open: {e}")),
    };
    let got: Vec<Vec<Vec<u8>>> = (0..37).map(|k| read_vec(&db, &key(k))).collect();
    if db.ord_rebuilt() > 0 {
        let at = LAID.with(|l| l.get());
        ORD_REBUILT.with(|c| {
            let mut v = c.get();
            v[at] += 1;
            c.set(v);
        });
    }
    for k in at_least..=at_most {
        let mut want: Vec<Vec<Vec<u8>>> = vec![Vec::new(); 37];
        for i in (0..k * 3).filter(|i| !refused.contains(&(i / 3))) {
            want[i % 37].push(val(i));
        }
        if want == got {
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
        "the store holds {total} values, no prefix of {at_least} to {at_most} commits: {}",
        held.join(" ")
    ))
}

thread_local! {
    /// The reopens of this thread whose open rebuilt an ordered index
    /// (`Db::ord_rebuilt`), by how the cut was laid: dropped, then torn.
    static ORD_REBUILT: std::cell::Cell<[u64; 2]> = const { std::cell::Cell::new([0; 2]) };
    /// How the cut being read was laid, an index into `ORD_REBUILT`.
    static LAID: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The names of runs' files the cuts of this thread laid without.
    static LOST_RUNS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The commits the last reopen past a kill held (`killed_history`).
    static REPLAYED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The options the life after a kill opens under, where they are not
    /// the ones the store was made under (`killed_history`).
    static REOPEN_AS: std::cell::RefCell<Option<Options>> = const { std::cell::RefCell::new(None) };
    /// Whether a control's skip names syncs after the reopen past a kill,
    /// and not the reopen's own (`killed_history`).
    static SKIP_AFTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Every step of a history cut, each state dropped and torn, and every
/// reopen a prefix of what was committed that holds every commit that
/// returned before the cut.
fn every_step(name: &str, opts: Options, n: usize, tears: u64) {
    every_step_but(name, opts, n, tears, None);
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
    let d = dir(name);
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
    let most = std::env::var("CUT_FAILS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    for at in from..=total + 1 {
        for mode in std::iter::once(Mode::Drop).chain((0..tears).map(|t| Mode::Tear(at * 131 + t)))
        {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
            sync_dir(&d);
            s.restore(Mode::Drop);
            if let Some(f) = skip {
                s.skip(Box::new(move |w: &str, p: &Path| f(w, p)));
            }
            s.cut_at(at);
            let (acked, done) = history(&d, &opts, &s, n);
            let cut = s.cut_step();
            let trail = s.trail();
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
            let kept = dir(&format!("{name}-laid"));
            for n in names(&d) {
                std::fs::copy(d.join(&n), kept.join(&n)).unwrap();
            }
            if let Err(e) = holds_a_prefix(&d, &opts, acked, done) {
                let to = d.with_file_name(format!(
                    "{}-fail{}",
                    d.file_name().unwrap().to_string_lossy(),
                    fails.len()
                ));
                let _ = std::fs::remove_dir_all(&to);
                std::fs::rename(&kept, &to).unwrap();
                fails.push(format!(
                    "cut before step {at} ({cut:?}), {mode:?}: {e}; {acked} commits returned before it\n  laid: {}\n  {}",
                    laid.join("; "),
                    trail.join("\n  ")
                ));
                if fails.len() >= most {
                    break;
                }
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

fn base() -> Options {
    Options {
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        sync: SyncPolicy::Always,
        ..common::options()
    }
}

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
    // An ordered index is renamed unsynced (`Options::ord_durable` off):
    // reopens whose open rebuilt one, from a cut dropped and from one torn
    // by sector, are among those that answered right.
    let now = ORD_REBUILT.with(|c| c.get());
    assert!(
        now[0] > at[0] && now[1] > at[1],
        "premise: an index rebuilt after a dropped cut and after a torn one: {at:?} to {now:?}"
    );
}

#[test]
fn every_step_under_every_n_reopens_to_what_a_sync_promised() {
    every_step("cut-every", every(3), 24, 2);
}

#[test]
fn every_step_of_a_held_log_reopens_to_what_a_sync_promised() {
    every_step("cut-held", held(), 24, 2);
}

/// A held log under `put_in_place`, a batch that overwrote in place
/// dropped before every other commit (ROADMAP, "A batch that overwrote in
/// place cannot be dropped"): the drop writes nothing, and a cut at every
/// step, in the clear and under a cipher, reopens to what a sync promised.
#[test]
fn every_step_of_a_held_log_dropping_what_it_overwrote_in_place_reopens_to_what_a_sync_promised() {
    let in_place = |o: Options| Options {
        put_in_place: true,
        scan_block_cache: false,
        upkeep: supdb::Upkeep::Inline,
        ..o
    };
    let at = IN_PLACE_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    every_step("cut-in-place", in_place(held()), 24, 2);
    assert!(
        IN_PLACE_DROPS.load(std::sync::atomic::Ordering::Relaxed) > at,
        "premise: a dropped batch overwrote in place"
    );
    every_step("cut-in-place-cipher", in_place(cipher(held())), 24, 1);
}

#[test]
fn every_step_under_a_cipher_reopens_to_what_returned() {
    every_step("cut-cipher", cipher(base()), 24, 2);
    every_step("cut-cipher-held", cipher(held()), 24, 1);
}

/// Under a cipher, a sync every few commits, beside `Always` and a held
/// log.
#[test]
fn every_step_under_a_cipher_by_count_reopens_to_what_a_sync_promised() {
    every_step("cut-cipher-every", cipher(every(3)), 24, 1);
}

#[test]
fn every_step_in_one_file_reopens_to_what_returned() {
    every_step("cut-one", one(base()), 24, 2);
    every_step("cut-one-held", one(held()), 24, 1);
}

#[test]
fn every_step_in_one_file_under_a_cipher_reopens_to_what_returned() {
    every_step("cut-one-cipher", one(cipher(base())), 24, 2);
}

/// The control: the log's syncs taken as not made, and the same history
/// reopens without what its commits were promised.
#[test]
fn the_log_without_its_sync_fails_the_cut() {
    let fails = every_step_but(
        "cut-no-wal-sync",
        base(),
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
        "a log never synced lost nothing a cut can see"
    );
}

/// The control: the directory's syncs taken as not made, and the names a
/// seal and a run's close made are lost.
#[test]
fn the_directory_without_its_sync_fails_the_cut() {
    let fails = every_step_but(
        "cut-no-dir-sync",
        base(),
        24,
        0,
        Some(|w, p| w == "fsync" && std::fs::metadata(p).is_ok_and(|m| m.is_dir())),
    );
    assert!(
        !fails.is_empty(),
        "a directory never synced lost nothing a cut can see"
    );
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
        ("create-order-cipher", cipher(base())),
    ] {
        let d = dir(name);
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
                for e in std::fs::read_dir(&d).unwrap().flatten() {
                    let _ = std::fs::remove_file(e.path());
                }
                sync_dir(&d);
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
                        e.kind() == std::io::ErrorKind::NotFound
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

/// A form file in a store of files is named only once its bytes are
/// synced: on the layer's trail every rename of a form file's temp name
/// comes after a sync of that temp name since it was made, on its build's
/// thread, and the store has built at least one.
#[test]
fn a_form_file_is_named_only_after_its_bytes_are_synced() {
    let d = dir("form-synced");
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
    let t = std::time::Instant::now();
    while db.zpage_counts().builds == 0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(60),
            "premise: a form file built: {:?}",
            db.zpage_counts()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        db.settle().unwrap();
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
        (
            "cut-create-cipher",
            cipher(base()),
            vec!["LOCK", "supdb.cipher", "manifest.tmp"],
        ),
    ] {
        let d = dir(name);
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
            assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "{name}: {e}");
            assert!(e.to_string().contains("LOCK is held"), "{name}: {e}");
            assert_eq!(names(&d), before, "{name}: the open changed the directory");
        }
        let e = Db::open(&d, opts.clone()).err().expect("no store");
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{name}: {e}");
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
    let d = dir("cut-create-foreign");
    for n in ["LOCK", "manifest.tmp", "notes.txt"] {
        std::fs::write(d.join(n), b"").unwrap();
    }
    let e = Db::create(&d, cipher(base())).err().expect("refused");
    assert!(e.to_string().contains("empty directory"), "{e}");
    assert!(names(&d).iter().any(|n| n == "notes.txt"));
    let _ = std::fs::remove_dir_all(&d);
}

// -- the items on devices --------------------------------------------------

/// What a failure is kept as (`SyncPolicy`): a failed sync of the log or of
/// a run is answered by every commit, sync and flush after it; a seal's by
/// every flush, while the commits go on into the log as their policy makes
/// them durable.
#[derive(Clone, Copy, PartialEq)]
enum Kept {
    Everything,
    Flushes,
}

/// A history under `opts` whose calls `fault` fails as a device would:
/// the commits a returned call promised, the commits that may stand (each
/// that returned, and the first that failed), each answer after the first
/// failure that the failure's `Kept` says is an error and was not, and the
/// commits refused where the failure is kept for flushes alone: a commit
/// that meets the segment work's error is refused, its writes not taken
/// (`Db::commit`), and the commits after it go on.
fn faulted_history(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    n: usize,
    kept: Kept,
    fault: cutfs::Fault,
) -> (usize, usize, Vec<String>, Vec<usize>) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    s.fault(fault);
    let always = matches!(opts.sync, SyncPolicy::Always);
    let (mut acked, mut done) = (0, 0);
    let mut wrong: Vec<String> = Vec::new();
    let mut failed = false;
    let mut stopped = false;
    let mut refused = Vec::new();
    for c in 0..n {
        for j in 0..3 {
            let i = c * 3 + j;
            db.append(&key(i), &val(i));
        }
        match db.commit() {
            Ok(()) if failed && kept == Kept::Everything => {
                wrong.push(format!("commit {c} answered Ok after the failure"));
            }
            Ok(()) if !stopped => {
                done = c + 1;
                if always {
                    acked = done;
                }
            }
            Ok(()) => {}
            Err(_) if kept == Kept::Flushes && !stopped => {
                refused.push(c);
                failed = true;
            }
            Err(_) => {
                if !stopped {
                    done = c + 1;
                }
                failed = true;
                stopped = true;
            }
        }
        let call = match c % 7 {
            3 => Some(("seal", db.seal(), false)),
            5 => Some(("flush", db.flush(), true)),
            6 => Some(("sync", db.sync(), true)),
            _ => None,
        };
        if let Some((what, r, promises)) = call {
            match r {
                Ok(()) if failed && (kept == Kept::Everything || what == "flush") => {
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
    if failed {
        if db.flush().is_ok() {
            wrong.push("the last flush answered Ok after the failure".into());
        }
        if kept == Kept::Everything && db.sync().is_ok() {
            wrong.push("the last sync answered Ok after the failure".into());
        }
    }
    s.cut_now();
    drop(db);
    (acked, done, wrong, refused)
}

/// Each call the rule names failed in turn, the k-th for each k up to the
/// count a history makes, and for each: every later call its `Kept` names
/// answers the failure, and the store reopens, dropped and torn, to a
/// prefix of what was committed that holds everything a call promised.
fn every_failed(name: &str, opts: Options, n: usize, kept: Kept, hits: fn(&str, &Path) -> bool) {
    every_failed_beside(name, opts, n, kept, hits, None);
}

/// `every_failed`, with the syncs `park` names held at their tickets
/// (`cutfs::Session::before_ticket`) until the failure is made, for at most
/// fifty milliseconds: a sync of another description beside the failed one
/// then comes after it, and is owed its error. The count of syncs answered
/// so.
fn every_failed_beside(
    name: &str,
    opts: Options,
    n: usize,
    kept: Kept,
    hits: fn(&str, &Path) -> bool,
    park: Option<fn(&str, &Path) -> bool>,
) -> u64 {
    let made = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut owed = 0;
    let d = dir(name);
    let s = cutfs::watch(&[&d]);
    // The count of the calls the rule names.
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let count = seen.clone();
    s.fault(Box::new(move |w, p| {
        if hits(w, p) {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        None
    }));
    history(&d, &opts, &s, n);
    let total = seen.load(std::sync::atomic::Ordering::Relaxed);
    assert!(total > 0, "{name}: the history made none of the calls");
    s.restore(Mode::Drop);
    if let Some(park) = park {
        let made = made.clone();
        s.before_ticket(std::sync::Arc::new(move |w: &str, p: &Path| {
            if park(w, p) {
                let t = std::time::Instant::now();
                while !made.load(std::sync::atomic::Ordering::Acquire)
                    && t.elapsed() < std::time::Duration::from_millis(50)
                {
                    std::thread::yield_now();
                }
            }
        }));
    }
    let mut fails = Vec::new();
    let mut answered = 0;
    for k in 1..=total {
        for mode in [Mode::Drop, Mode::Tear(k * 977)] {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
            sync_dir(&d);
            s.restore(Mode::Drop);
            made.store(false, std::sync::atomic::Ordering::Release);
            let made = made.clone();
            let mut left = k;
            let (acked, done, wrong, refused) = faulted_history(
                &d,
                &opts,
                &s,
                n,
                kept,
                Box::new(move |w, p| {
                    // Inside the layer's hook, which must not unwind.
                    if left > 0 && hits(w, p) {
                        left -= 1;
                        if left == 0 {
                            made.store(true, std::sync::atomic::Ordering::Release);
                            return Some(libc::EIO);
                        }
                    }
                    None
                }),
            );
            answered += u64::from(s.faults() > 0);
            let trail = s.trail();
            owed += trail.iter().filter(|l| l.contains("is owed errno")).count() as u64;
            if !wrong.is_empty() {
                fails.push(format!("{name}, failure {k}: {wrong:?}"));
            }
            LAID.with(|l| l.set(usize::from(mode != Mode::Drop)));
            s.restore(mode);
            if let Err(e) = holds_a_prefix_but(&d, &opts, acked, done, &refused) {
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
    assert!(answered > 0, "{name}: no failure was made");
    owed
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
        let d = dir(&format!("full-{tag}"));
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
        assert_eq!(e.kind(), std::io::ErrorKind::StorageFull, "{tag}: {e}");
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

/// The layer's own litmus: a sync of one description beside a failed sync
/// of another description of the same file is before the failure on both
/// counts or after it on both. Parked at its ticket while the other fails,
/// the sync is owed the error; one that returns is one whose bytes a cut
/// keeps -- never the bytes lost with no error answered.
#[test]
fn a_sync_beside_another_descriptions_failure_is_before_it_or_after_it_on_both_counts() {
    use std::os::unix::fs::FileExt;
    let d = dir("layer-owed-race");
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
    every_failed("fail-wal-always", base(), 24, Kept::Everything, wal);
    every_failed("fail-wal-every", every(3), 24, Kept::Everything, wal);
    every_failed("fail-wal-held", held(), 24, Kept::Everything, wal);
}

/// The same of a run of ordered ingest's file, by its writer and by its
/// helper thread.
#[test]
fn a_failed_sync_of_a_run_is_kept_and_the_store_reopens_to_what_returned() {
    let run = |w: &str, p: &Path| w == "fdatasync" && named(p, "direct-");
    every_failed("fail-run-always", base(), 24, Kept::Everything, run);
    every_failed("fail-run-every", every(3), 24, Kept::Everything, run);
}

/// The same with the run's helper's sync of its file parked until the
/// writer's has failed, so that the helper comes after the failure: it is
/// owed the error, and the close it was for is kept as failed.
#[test]
fn a_failed_sync_of_a_run_beside_its_helpers_sync_is_kept_and_the_store_reopens_to_what_returned() {
    let run = |w: &str, p: &Path| w == "fdatasync" && named(p, "direct-");
    let helper = |w: &str, p: &Path| w == "fsync" && named(p, "direct-");
    let mut owed = 0;
    for (name, opts) in [
        // A store of files: kept in one file, a run is an extent of the
        // store's data file, with no file and no helper's sync of its own.
        ("fail-run-beside-always", common::files(base())),
        ("fail-run-beside-every", common::files(every(3))),
    ] {
        owed += every_failed_beside(name, opts, 24, Kept::Everything, run, Some(helper));
    }
    assert!(
        owed > 0,
        "premise: a helper's sync was owed the writer's error"
    );
}

/// A seal's failed fsync (ROADMAP, "A seal's failed sync held on a
/// device"): of its segment or of the directory after its landing.
#[test]
fn a_failed_sync_of_a_seal_is_kept_and_the_store_reopens_to_what_returned() {
    // A store of files: kept in one file, a seal's segment is no file of
    // its own to fail the sync of.
    every_failed(
        "fail-seal",
        common::files(base()),
        24,
        Kept::Flushes,
        |w, p| {
            w == "fsync"
                && (named(p, "seal-") || named(p, "pcs-") || named(p, "seg-") || named(p, "par-"))
        },
    );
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
    let dirs = trail
        .iter()
        .filter(|l| l.contains(" fsync ") && l.ends_with(&*d.to_string_lossy()))
        .cloned()
        .collect();
    (file, dirs)
}

/// A reopen with nothing to replay makes no fdatasync of the log's files
/// or a run's (ROADMAP, "A reopen with nothing replayed held to no
/// fdatasync at the syscall"), counted at the libc call the engine's every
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
        let d = dir(name);
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for c in 0..5 {
            for j in 0..3 {
                db.append(&key(c * 3 + j), &val(c * 3 + j));
            }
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
/// replayed is promised once it returns: an open makes durable what stands
/// before it first, and under a policy that promises a commit at a sync
/// alone, the commits it replayed are promised there. `open_dir` is the
/// flag a control's rule reads, set while the reopen runs, or after it.
fn killed_history(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    n: usize,
    open_dir: &std::sync::atomic::AtomicBool,
) -> (usize, usize) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    let mut acked = 0;
    for c in 0..n {
        for j in 0..3 {
            db.append(&key(c * 3 + j), &val(c * 3 + j));
        }
        db.commit().unwrap();
        if c % 4 == 3 {
            db.seal().unwrap();
        }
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
    // What a policy promises of the commits an open replayed: under
    // `Always`, that they are durable once the open returns; under the
    // others, what it promises of any commit, the next sync.
    let always = matches!(opts.sync, SyncPolicy::Always);
    // What the reopen holds is what the kill left it: every commit, but
    // for a held log's, whose batches the process held unwritten are gone
    // with it. The history goes on from there.
    let held = (0..n)
        .take_while(|&c| read_vec(&db, &key(c * 3)).contains(&val(c * 3)))
        .count();
    REPLAYED.with(|r| r.set(held));
    let mut done = held;
    if always && !s.taken() {
        acked = done;
    }
    for c in held..held + n {
        for j in 0..3 {
            db.append(&key(c * 3 + j), &val(c * 3 + j));
        }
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

/// Every step of a history past a kill cut, dropped and torn: every open
/// reads what was acknowledged, the reopen's replay among it. Under a
/// skip, the syncs it names during the reopen are taken as not made: the
/// failures, for the control.
fn every_step_past_a_kill(
    name: &str,
    opts: Options,
    n: usize,
    skip: Option<fn(&str, &Path) -> bool>,
) -> Vec<String> {
    let d = dir(name);
    let s = cutfs::watch(&[&d]);
    let open_dir = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(rule) = skip {
        let flag = open_dir.clone();
        s.skip(Box::new(move |w, p| {
            flag.load(std::sync::atomic::Ordering::SeqCst) && rule(w, p)
        }));
    }
    killed_history(&d, &opts, &s, n, &open_dir);
    let total = s.steps();
    s.restore(Mode::Drop);
    let mut fails = Vec::new();
    for at in 1..=total + 1 {
        for mode in [Mode::Drop, Mode::Tear(at * 31)] {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
            sync_dir(&d);
            s.restore(Mode::Drop);
            if let Some(rule) = skip {
                let flag = open_dir.clone();
                s.skip(Box::new(move |w, p| {
                    flag.load(std::sync::atomic::Ordering::SeqCst) && rule(w, p)
                }));
            }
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
        let fails = every_step_past_a_kill(name, opts, 12, None);
        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }
}

/// An open that adopts a seal's pending segments (`Options::manifest_pending`)
/// syncs each and the directory before a slot names them durable (ROADMAP,
/// "The open's directory fsync held on a device"): every step past it
/// reopens whole, and with the open's directory syncs taken as not made,
/// the cut finds the names it adopted lost.
#[test]
fn the_opens_directory_sync_holds_what_it_adopted() {
    // A store of files: one kept in one file refuses the pending names.
    let pending = common::files(Options {
        manifest_pending: true,
        ..every(u32::MAX)
    });
    let fails = every_step_past_a_kill("kill-pending", pending.clone(), 12, None);
    assert!(fails.is_empty(), "{}", fails.join("\n"));
    let fails = every_step_past_a_kill("kill-pending-nodir", pending, 12, Some(a_dir_sync));
    assert!(
        !fails.is_empty(),
        "the open's directory sync taken out lost nothing"
    );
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
        ("spare-life-cipher", cipher(every(64))),
        ("spare-life-one", one(every(64))),
        ("spare-life-one-cipher", cipher(one(every(64)))),
    ] {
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
        let to = dir(&format!("{name}-{to}"));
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
    let start = dir(name);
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
    for k in 0..37 {
        assert_eq!(
            read_vec(&r, &key(k)),
            want[k],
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
            let to = dir(&format!("{name}-{to}"));
            for n in names(from) {
                std::fs::copy(from.join(&n), to.join(&n)).unwrap();
            }
            to
        };
        // Life 0: a few commits, synced; crashed.
        let start = dir(name);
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
        let mut j = 8;
        while logs(&a).len() < 3 {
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
        db.crash();
        let later: Vec<String> = logs(&a)
            .into_iter()
            .filter(|n| !life0.join(n).exists())
            .collect();
        assert_eq!(later.len(), 2, "{name}: {:?}", names(&a));
        // The cut's state: life 0's log, whose tail life A wrote lost, and
        // life A's two logs after it: the first begins past a gap under a
        // loose boundary, where the log ends, and the second lies past the
        // end of history.
        let state = copy(&life0, "state");
        for n in &later {
            std::fs::copy(a.join(n), state.join(n)).unwrap();
        }
        // Life 1 from that state, cut at each of its steps: the open
        // removes the log past the end, and commits of its own go past that
        // log's first sequence, synced. No reopen holds a value of life A's
        // or refuses, and once the sync returned it holds every commit.
        let d = dir(&format!("{name}-cut"));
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
                    names(&d).contains(&later[0]) && !names(&d).contains(&later[1]),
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
            for k in 0..37 {
                let got = read_vec(&r, &key(k));
                assert!(
                    got.iter().all(|v| v[0] != b'L'),
                    "{name}: cut at {cut:?}: key {k} holds a value of life A"
                );
                if acked {
                    assert_eq!(got, every[k], "{name}: cut at {cut:?}: key {k}");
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
        for j in 0..3 {
            db.append(&key(c * 3 + j), &val(c * 3 + j));
        }
        db.commit().unwrap();
        done += 1;
        if every && !s.taken() {
            acked = done;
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
fn every_step_of_a_reopen(
    name: &str,
    opts: &Options,
    found: &[(String, Vec<u8>)],
    from: usize,
    n: usize,
    laid: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Vec<String> {
    let d = dir(name);
    let s = cutfs::watch(&[&d]);
    lay(&d, found);
    s.restore(Mode::Drop);
    let before = s.steps();
    reopened_history(&d, opts, &s, from, n);
    let total = s.steps() - before;
    assert!(total > 10, "{name}: the reopen took {total} steps");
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
fn closed_store(name: &str, opts: &Options, n: usize) -> (PathBuf, Vec<(String, Vec<u8>)>) {
    let d = dir(name);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0..n {
        for j in 0..3 {
            db.append(&key(c * 3 + j), &val(c * 3 + j));
        }
        db.commit().unwrap();
        if c % 4 == 3 {
            db.seal().unwrap();
        }
    }
    drop(db);
    let files = files_of(&d);
    (d, files)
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
    let fix = dir("cut-bare-made");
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
        for j in 0..3 {
            db.append(&key(c * 3 + j), &val(c * 3 + j));
        }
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

/// A store handed from one of the caller's keys to another
/// (`supdb::cipher_rewrap`) has its marker written again by a temp name, a
/// sync, a rename and a sync of the directory. Once the call has returned
/// the caller may destroy the old key, so the store opens under the new
/// one after a power cut at any time from then on; and a cut before any
/// step of the call leaves a store that opens under one key or the other,
/// with every commit it held.
#[test]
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
    let d = dir("cut-rewrap");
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

/// What an open replayed is promised as the policy promises a commit. The
/// frames a killed process left are read back out of the page cache: under
/// `SyncPolicy::Always`, where a handle reads as committed only what is
/// durable, the open syncs each log file it replayed a frame of, and the
/// directory, before it returns; under the others the first sync by policy
/// does. With no run of ordered ingest to take -- the keys' order in the
/// clear, and any store under a cipher, whose runs are memory files -- a
/// power cut at every step of the reopen and of the commits after it
/// leaves a store that holds what was promised: a store written under a
/// policy that syncs nothing or holds its log, in files and in one file,
/// reopened under the same policy and under `Always`.
#[test]
fn a_reopen_past_a_kill_with_no_run_to_take_holds_what_its_policy_promised() {
    let shapes = kill_shapes(&[
        ("kill-log-every", no_runs(every(u32::MAX))),
        ("kill-log-held", no_runs(spilling(held()))),
        ("kill-log-one", one(no_runs(every(u32::MAX)))),
        ("kill-cipher-every", cipher(every(u32::MAX))),
        ("kill-cipher-held", cipher(spilling(held()))),
        ("kill-cipher-one", one(cipher(every(u32::MAX)))),
    ]);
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
            let fails = every_step_past_a_kill(&name, opts, 12, None);
            REOPEN_AS.with(|r| *r.borrow_mut() = None);
            assert!(fails.is_empty(), "{}", fails.join("\n"));
            let replayed = REPLAYED.with(|r| r.get());
            assert!(replayed > 0, "{name}: premise: the reopen replayed commits");
            println!("shape {name} held");
        },
    );
}

/// The controls, each at the place the policy puts the sync: under
/// `Always` the reopen's own syncs of the log taken as not made, and under
/// a policy that syncs at a `sync` the log's syncs after the reopen, lose
/// what was promised at a cut, in the clear and under a cipher.
#[test]
fn a_reopen_past_a_kill_without_the_logs_sync_where_its_policy_puts_it_fails_the_cut() {
    let shapes = kill_shapes(&[
        ("kill-log-nosync", no_runs(every(u32::MAX))),
        ("kill-cipher-nosync", cipher(every(u32::MAX))),
    ]);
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
            SKIP_AFTER.with(|a| a.set(!always));
            let fails = every_step_past_a_kill(&name, opts, 12, Some(a_log_sync));
            REOPEN_AS.with(|r| *r.borrow_mut() = None);
            SKIP_AFTER.with(|a| a.set(false));
            assert!(
                !fails.is_empty(),
                "{name}: the log's sync taken out lost nothing"
            );
            println!("shape {name} held");
        },
    );
}

/// The syncs of the log's files and of the directory in `trail` that
/// this thread made: the segment work's, on its own thread, are its own.
fn log_and_dir_syncs(trail: &[String], d: &Path) -> (usize, usize) {
    // SAFETY: a call that reads nothing of ours.
    let me = format!(" t{} ", unsafe { libc::gettid() });
    let mine = || trail.iter().filter(|l| l.contains(&me));
    let logs = mine()
        .filter(|l| (l.contains(" fdatasync ") || l.contains(" fsync ")) && l.contains("/wal-"))
        .count();
    let dirs = mine()
        .filter(|l| l.contains(" fsync ") && l.ends_with(&*d.to_string_lossy()))
        .count();
    (logs, dirs)
}

/// What an open syncs of the log, and what the first sync by policy after
/// it does, counted at the libc call and read beside the open's own record
/// (`Db::open_synced_files`). After a close, which left nothing to replay:
/// nothing. After a kill that left commits in the log and nothing else for
/// the open to act on: under `SyncPolicy::Always` each log file the open
/// replayed a frame of and the directory, at the open; under a policy
/// that promises a commit at a sync, nothing at the open, each replayed
/// file and the directory once at the first `sync`, and nothing at the
/// second.
#[test]
fn an_open_syncs_what_it_replays_where_its_policy_does_and_the_first_sync_where_not() {
    for (name, made) in [
        ("open-syncs-log", no_runs(every(u32::MAX))),
        ("open-syncs-held", no_runs(spilling(held()))),
        ("open-syncs-one", one(no_runs(every(u32::MAX)))),
        ("open-syncs-cipher", cipher(every(u32::MAX))),
    ] {
        for always in [false, true] {
            let name = format!("{name}{}", if always { "-always" } else { "" });
            let reopen = if always {
                Options {
                    sync: SyncPolicy::Always,
                    ..made.clone()
                }
            } else {
                made.clone()
            };
            let d = dir(&name);
            let s = cutfs::watch(&[&d]);
            let commits = |db: &mut Db, from: usize, n: usize| {
                for c in from..from + n {
                    for j in 0..3 {
                        db.append(&key(c * 3 + j), &val(c * 3 + j));
                    }
                    db.commit().unwrap();
                }
            };
            // The open's syncs at the call, and the log files its own
            // record names.
            let open = |s: &cutfs::Session| {
                let from = s.trail().len();
                let db = Db::open(&d, reopen.clone()).unwrap();
                let (logs, dirs) = log_and_dir_syncs(&s.trail().split_off(from), &d);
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
            commits(&mut db, 5, 40);
            db.crash();
            let (mut db, logs, dirs, said) = open(&s);
            assert!(
                c_of(&db, 45) > 5,
                "{name}: premise: the open replayed commits of the killed life"
            );
            println!("{name}: after a kill, the open: {logs} of the log, {dirs} of the directory, {said} said");
            assert_eq!(logs, said, "{name}: after a kill, the open's record");
            if always {
                assert!(
                    logs >= 1 && dirs == 1,
                    "{name}: at the open: {logs}, {dirs}"
                );
                // And nothing is owed after it.
                let from = s.trail().len();
                db.sync().unwrap();
                let owed = log_and_dir_syncs(&s.trail().split_off(from), &d);
                assert_eq!(owed, (0, 0), "{name}: a sync after the open");
            } else {
                assert_eq!((logs, dirs), (0, 0), "{name}: at the open");
                let sync = |db: &mut Db| {
                    let from = s.trail().len();
                    db.sync().unwrap();
                    log_and_dir_syncs(&s.trail().split_off(from), &d)
                };
                let (logs, dirs) = sync(&mut db);
                println!("{name}: the first sync: {logs} of the log, {dirs} of the directory");
                assert!(
                    logs >= 1 && dirs == 1,
                    "{name}: the first sync: {logs}, {dirs}"
                );
                let (logs, dirs) = sync(&mut db);
                println!("{name}: the second sync: {logs} of the log, {dirs} of the directory");
                assert_eq!((logs, dirs), (0, 0), "{name}: the second sync");
            }
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A log file whose name no sync of the directory covered, replayed by an
/// open after a kill, is owed that sync: the first `sync` by policy that
/// answers `Ok` after the open covers the file's name as well as its
/// bytes. A store under a policy that syncs nothing rotates its log by
/// size with every seal held short of its syncs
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
        let d = dir(name);
        let s = cutfs::watch(&[&d]);
        let logs = |d: &Path| -> Vec<String> {
            names(d)
                .into_iter()
                .filter(|n| n.starts_with("wal-") && !n.ends_with(".aside"))
                .collect()
        };
        // The life killed after a loose rotation: the commits it made, and
        // the log file it was writing.
        let first_life = |d: &Path| {
            use std::io::Write;
            let mut db = Db::create(d, opts.clone()).unwrap();
            let mut made = 0;
            let mut commit = |db: &mut Db| {
                for j in 0..3 {
                    db.append(&key(made * 3 + j), &val(made * 3 + j));
                }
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
        };
        // The life after it: a commit, a sync, three commits more.
        let second_life = |d: &Path, s: &cutfs::Session, from: usize| -> (usize, usize) {
            let mut db = Db::open(d, opts.clone()).unwrap();
            let mut c = from;
            let mut commit = |db: &mut Db| {
                for j in 0..3 {
                    db.append(&key(c * 3 + j), &val(c * 3 + j));
                }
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

/// The commits of the history the store holds, each whole, up to `most`.
fn c_of(db: &Db, most: usize) -> usize {
    (0..most)
        .take_while(|&c| read_vec(db, &key(c * 3)).contains(&val(c * 3)))
        .count()
}

/// Under `SyncPolicy::Always`, a sync of what the open replayed that fails
/// fails the open, in words that name what it could not make durable, and
/// leaves the directory as found: with nothing else for the open to do,
/// and with a name for it to sweep, which it has not swept. The log's sync
/// and the directory's, in the clear and under a cipher, over a store a
/// life under a policy that syncs nothing left.
#[test]
fn an_open_that_cannot_sync_what_it_replayed_fails_and_leaves_the_directory_as_found() {
    for (name, opts, due) in [
        (
            "open-sync-fails",
            no_runs(every(u32::MAX)),
            "seal-00009998.tmp",
        ),
        (
            "open-sync-fails-cipher",
            cipher(every(u32::MAX)),
            "supdb.cipher.tmp",
        ),
    ] {
        for (what, words) in [
            ("log", "the open could not make durable wal-"),
            (
                "directory",
                "the open could not make durable the directory that names the log",
            ),
        ] {
            for planted in [false, true] {
                let d = dir(name);
                let s = cutfs::watch(&[&d]);
                let mut db = Db::create(&d, opts.clone()).unwrap();
                for c in 0..6 {
                    for j in 0..3 {
                        db.append(&key(c * 3 + j), &val(c * 3 + j));
                    }
                    db.commit().unwrap();
                }
                db.crash();
                if planted {
                    std::fs::write(d.join(due), b"left").unwrap();
                    // The premise: an open of a copy sweeps it.
                    let copy = dir(&format!("{name}-copy"));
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
                let tag = format!("{name}, the {what}'s sync, planted: {planted}");
                let always = Options {
                    sync: SyncPolicy::Always,
                    ..opts.clone()
                };
                let e = match Db::open(&d, always) {
                    Ok(_) => panic!("{tag}: opened"),
                    Err(e) => e.to_string(),
                };
                assert_eq!(s.faults(), 1, "{tag}: premise, one sync failed");
                assert!(e.contains(words), "{tag}: {e}");
                let after = files_of(&d);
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
fn a_crashed_store_under_a_cipher_opens_again_in_its_process_and_a_live_one_refuses() {
    for (name, opts) in [
        ("crash-cipher", cipher(base())),
        ("crash-cipher-one", one(cipher(base()))),
    ] {
        let d = dir(name);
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
