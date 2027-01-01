//! What the integration tests share.
//!
//! Every test binary that names this module compiles the whole of it and
//! uses a part, so each item is dead in some binary; the allowance is for
//! that and nothing else.
#![allow(dead_code)]

// The library's own unit tests have these two as well.
#[path = "../../src/db/tests/beside.rs"]
pub mod beside;
#[path = "../../src/db/tests/panics.rs"]
pub mod panics;

/// A scratch directory of the caller's own, emptied and made:
/// `$TMPDIR/supdb-next-<name>.<n>-<pid>`, where `n` counts the asks of the
/// process, so no two asks share one, whatever names they give, and no two
/// processes do. The one helper of the tests: no test file makes its own
/// (tests/source.rs holds it).
pub fn scratch(name: &str) -> std::path::PathBuf {
    let d = scratch_name(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("a scratch directory");
    d
}

/// A scratch place's path, unique as `scratch`'s, with nothing made there:
/// for a test that hands the path to what makes it.
pub fn scratch_name(name: &str) -> std::path::PathBuf {
    scratch_name_in(&std::env::temp_dir(), name)
}

/// The names in the temp directory of this process's scratch places whose
/// name holds `name`, and of what a test put beside them.
#[allow(dead_code)]
pub fn scratch_left(name: &str) -> Vec<String> {
    let pid = format!("-{}", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .expect("the temp directory")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(name) && n.contains(&pid))
        .collect()
}

/// `scratch` under another root than the temp directory (`/dev/shm`, for
/// a tmpfs): emptied and made.
pub fn scratch_in(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    let d = scratch_name_in(root, name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("a scratch directory");
    d
}

/// `scratch_name` under another root than the temp directory.
pub fn scratch_name_in(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    static ASKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = ASKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    root.join(format!("supdb-next-{name}.{n}-{}", std::process::id()))
}

/// How long a wait waits before it fails: an event a test causes comes in
/// well under it, whatever the load beside it.
pub const WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Waits until `count` stands past `base`, and returns the count it read;
/// fails the test with `what` if it does not within `WAIT`. `base` is the
/// count read before the event was caused, and is passed, so that the wait
/// is for the event's own mark: a count read only after the event stands
/// where the event left it, and a wait past it never ends.
pub fn wait_past(what: &str, base: u64, mut count: impl FnMut() -> u64) -> u64 {
    let seen = std::cell::Cell::new(base);
    wait_for_with(
        || {
            seen.set(count());
            seen.get() > base
        },
        || {
            format!(
                "{what}: the count stands at {}, not past {base}",
                seen.get()
            )
        },
    );
    seen.get()
}

/// Waits until `done` holds, and fails the test with `what` if it does not
/// within `WAIT`: for a state a seam holds, or a count reaching a mark the
/// test fixed before it caused the event. An event's count that moves from
/// wherever it stood is waited for by `wait_past`, with its baseline.
pub fn wait_for(what: &str, done: impl FnMut() -> bool) {
    wait_for_with(done, || what.to_string());
}

/// `wait_for`, with the failure's words made at the failure: for a wait
/// that says what it saw.
pub fn wait_for_with(mut done: impl FnMut() -> bool, what: impl FnOnce() -> String) {
    let t = std::time::Instant::now();
    while !done() {
        if t.elapsed() > WAIT {
            panic!("waited {WAIT:?} for: {}", what());
        }
        // The one sleep of a wait (tests/data/sleeps.txt): it paces the
        // reads of the count, and decides nothing.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// What lifts a hold of the layer's, by its drop too: a test that fails with
/// the hold standing lets go of the thread it parked, whose wait would else
/// run out inside the layer, where a panic ends the whole binary.
#[allow(dead_code)]
#[derive(Default)]
pub struct Go(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

#[allow(dead_code)]
impl Go {
    pub fn lift(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for Go {
    fn drop(&mut self) {
        self.lift();
    }
}

/// A scan's callback as a trait object. `scan` and `read_all` are generic
/// over the callback, so every closure handed to one compiles its own copy
/// of the engine's whole read path into the test binary: `tests/db.rs` held
/// a thousand copies of `read_exts` and as many of `values_at`, and its
/// compile was nine tenths of the test group's. A `&mut dyn FnMut` is one
/// type, so every call site that hands one over shares one copy.
pub fn kv(f: &mut dyn FnMut(&[u8], &[u8])) -> &mut dyn FnMut(&[u8], &[u8]) {
    f
}

/// Every read by range of `r` asked for no key, from before every key,
/// from `mid` and from past them all, and one from inside a scan's
/// callback: each answers that it read none and hands none over.
#[allow(dead_code)]
pub fn scans_of_no_key(r: &supdb::Reader, mid: &[u8], what: &str) {
    let none = |k: &[u8], _: &[u8]| panic!("{what}: handed {k:?}");
    for from in [b"".as_slice(), mid, &[0xff; 4]] {
        assert_eq!(r.scan(from, 0, kv(&mut { none })).unwrap(), 0, "{what}");
        let n = r.scan_range(from, &[0xff; 5], 0, kv(&mut { none }));
        assert_eq!(n.unwrap(), 0, "{what}: a range");
        let n = r.scan_prefix(from, 0, kv(&mut { none }));
        assert_eq!(n.unwrap(), 0, "{what}: a prefix");
        assert!(r.cursor(from, 0).next_value().unwrap().is_none(), "{what}");
    }
    let mut inside = 0;
    let mut nested = |_: &[u8], _: &[u8]| {
        inside += 1;
        assert_eq!(r.scan(b"", 0, kv(&mut { none })).unwrap(), 0, "{what}");
    };
    assert_eq!(r.scan(b"", 1, kv(&mut nested)).unwrap(), 1, "{what}");
    assert!(inside > 0, "{what}: premise: a scan inside a scan");
}

/// A point read's callback as a trait object, as `kv` is a scan's.
pub fn vf(f: &mut dyn FnMut(&[u8])) -> &mut dyn FnMut(&[u8]) {
    f
}

/// The switch that runs the tests which hold a store's answers whatever form
/// serves it with the stride form forced: `SUPDB_TEST_STRIDE=1`, read here
/// and nowhere else. Off, the default, it changes nothing and the gate runs
/// the tests as they are written. The stride form is asked for only by a
/// build of a form file, and those run only where the compact form is
/// forced, so a switch that set `ZStride::Forced` alone would leave every
/// test that names no form in the controller's FITS, raw, with the stride
/// code never reached; so where a test forces the compact form the switch
/// adds the stride form beside it (`with_stride`), and where a test names
/// no form it starts from the compact form forced as well (`options`).
pub fn stride_switch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SUPDB_TEST_STRIDE").is_ok_and(|v| v == "1"))
}

/// `o` with the form a build of a form file asks for named: the stride form
/// under the switch (`stride_switch`), and the block form without it,
/// whichever the engine ships. For a test that forces the compact form
/// itself, at the site where it does: such a test is written against the
/// block form's files, counts and codings, and the switch is what runs it
/// over the stride form.
pub fn with_stride(mut o: supdb::Options) -> supdb::Options {
    o.zpages_stride = if stride_switch() {
        supdb::ZStride::Forced
    } else {
        supdb::ZStride::Off
    };
    o
}

/// The memory the tests' stores are told they have
/// (`Options::memory_budget`), whatever the machine has.
#[allow(dead_code)]
pub const ROOM: u64 = 8 << 30;

/// The options a test builds on in place of `Options::default()`: the
/// default, and under the switch (`stride_switch`) the compact form forced
/// (`ZPages::Always`) with its floor lowered, since the floor declines every
/// partition a test can afford to write, and the stride form asked for. A
/// test that names a form keeps it: the switch moves what a test builds on
/// and nothing it says, so a field a test sets is the test's.
///
/// The memory is stated (`ROOM`), room for every table a test freezes. Sized
/// by a machine or a group with little of it, a writer waited for room in the
/// frozen list behind landings the test itself held, and never came back. The
/// stores of the kills, the checkpoints, the leaks, the shared tables and
/// the older release build on `machine_options`, where a store reads its
/// machine as a user's does.
///
/// `direct_puts` is off: a test that puts keys in order to have them in the
/// live table and the log has them there. A test of the puts that are
/// ordered ingest, the differential fuzz, the kills and the power cuts
/// name the default's.
pub fn options() -> supdb::Options {
    let o = supdb::Options {
        one_file: one_file_switch(),
        direct_puts: false,
        memory_budget: Some(ROOM),
        ..defaults()
    };
    if !stride_switch() {
        return o;
    }
    with_stride(supdb::Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..o
    })
}

/// `o` with the machine's refaults stated, and none: room to build the forms
/// a commit files into, for a test that says what a commit files, builds or
/// converts. Read from a machine short of page cache, a neighbour's refaults
/// take the room and a commit files nothing.
#[allow(dead_code)]
pub fn room_to_build(o: supdb::Options) -> supdb::Options {
    let inject = supdb::ZInject::new();
    inject.set_refault_rate(0.0);
    supdb::Options {
        zpages_inject: Some(std::sync::Arc::new(inject)),
        ..o
    }
}

/// `options`, with the memory read from the machine and not stated, as a
/// store opened with the defaults reads it: for a test that holds no
/// landing, whose store has to come through on whatever room it finds.
#[allow(dead_code)]
pub fn machine_options() -> supdb::Options {
    supdb::Options {
        memory_budget: None,
        ..options()
    }
}

/// Whether an open can tell the pages of a file the kernel would not give
/// back, which it can on Linux alone. Anywhere else it takes every file as
/// held: it writes each again and syncs it before it trusts one, and walks
/// its log ahead of the replay, as it does wherever it is to write.
#[allow(dead_code)]
pub const PAGES_COUNTED: bool = cfg!(target_os = "linux");

/// Whether the tests' stores are kept in one file (`Options::one_file`):
/// `SUPDB_TEST_ONEFILE=1`, read once. The option is off in the engine, so
/// a run of the tests under the switch is the one run that takes every
/// seal, merge, form build and open of theirs through the store's data
/// file. A test that is about the files a store of files keeps in its
/// directory -- their names, their bytes, a link to one -- names that
/// store (`files`).
pub fn one_file_switch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SUPDB_TEST_ONEFILE").is_ok_and(|v| v == "1"))
}

/// Whether the tests' stores leave their segments' key sections to be
/// checked as they are read (`KeyCheck::AtFirstRead`):
/// `SUPDB_TEST_FIRST_READ=1`, read once. The engine's default checks them
/// at the open, so a run of the tests under the switch is the one run that
/// opens every store of theirs through the checks and has its segment work
/// return the segments to the plain mapping while the test reads. A test
/// that is about when the check is made names it.
pub fn first_read_switch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SUPDB_TEST_FIRST_READ").is_ok_and(|v| v == "1"))
}

/// The engine's defaults, and under the switch (`first_read_switch`) the
/// key sections checked as they are read: what a test that builds its
/// options on no other helper of this module builds on.
#[allow(dead_code)]
pub fn defaults() -> supdb::Options {
    let d = supdb::Options::default();
    supdb::Options {
        key_check: if first_read_switch() {
            supdb::KeyCheck::AtFirstRead
        } else {
            d.key_check
        },
        ..d
    }
}

/// Whether `o` is a store under a cipher (`Encryption::Cipher`): never,
/// in a build of the library without the `cipher` feature, which has no
/// such variant.
#[allow(dead_code)]
pub fn is_cipher(o: &supdb::Options) -> bool {
    #[cfg(feature = "cipher")]
    return matches!(o.encryption, supdb::Encryption::Cipher(_));
    #[cfg(not(feature = "cipher"))]
    {
        let _ = o;
        false
    }
}

/// `o` as a store of files, whatever the switch says: for a test of the
/// directory's own files.
#[allow(dead_code)]
pub fn files(o: supdb::Options) -> supdb::Options {
    supdb::Options {
        one_file: false,
        ..o
    }
}

/// What the log does in the middle life of `lives_in_a_log`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MidLife {
    Commits,
    /// Rotated, the seal held where it was at the kill: two files whose
    /// commits no slot covers.
    Rotates,
    /// Sealed twice and settled, so that the file it goes on in was
    /// recycled from the one before.
    Recycles,
}

/// `lives` lives of a store, each opened, committed to `each` times, every
/// commit synced by its policy or by a `sync` after it, and left without a
/// close: dropped, or killed
/// (`kill`), its directory put back as it stood at the last commit. Then
/// one bit is flipped in the middle of each commit's record in turn, the
/// last commit's aside: each open is refused, since a page header names
/// the commit.
pub fn lives_in_a_log(
    name: &str,
    opts: &dyn Fn() -> supdb::Options,
    (lives, each): (u32, u32),
    kill: bool,
    mid: MidLife,
) {
    use supdb::Db;
    assert!(kill || mid != MidLife::Rotates, "a drop lands the seal");
    let d = scratch(name);
    let copy = |d: &std::path::Path| -> Vec<(std::path::PathBuf, Vec<u8>)> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .map(|p| (p.clone(), std::fs::read(p).unwrap()))
            .collect()
    };
    let back = |files: &[(std::path::PathBuf, Vec<u8>)]| {
        for e in std::fs::read_dir(&d).unwrap() {
            std::fs::remove_file(e.unwrap().path()).unwrap();
        }
        for (p, b) in files {
            std::fs::write(p, b).unwrap();
        }
    };
    // The commits no slot covers: each one's log file and the middle of
    // what it wrote there.
    let mut at: Vec<(std::path::PathBuf, u64)> = Vec::new();
    let mut n = 0u32;
    for life in 0..lives {
        let mut db = if life == 0 {
            Db::create(&d, opts()).unwrap()
        } else {
            Db::open(&d, opts()).unwrap()
        };
        let mut commit = |db: &mut Db, at: &mut Vec<_>| {
            let (_, _, from) = db.wal_durable();
            db.put(format!("k{n:04}").as_bytes(), b"value");
            db.commit().unwrap();
            if !matches!(opts().sync, supdb::SyncPolicy::Always) {
                db.sync().unwrap();
            }
            let (path, synced, to) = db.wal_durable();
            assert_eq!(synced, to, "premise: every commit synced");
            at.push((path, (from + to) / 2));
            n += 1;
        };
        for _ in 0..each {
            commit(&mut db, &mut at);
        }
        if life == lives / 2 {
            match mid {
                MidLife::Commits => {}
                MidLife::Rotates => {
                    db.hold_seal_landing(true);
                    db.seal().unwrap();
                    commit(&mut db, &mut at);
                    assert_ne!(at[at.len() - 2].0, at[at.len() - 1].0, "premise: rotated");
                }
                MidLife::Recycles => {
                    let inode = |db: &Db| {
                        use std::os::unix::fs::MetadataExt;
                        std::fs::metadata(db.wal_durable().0).unwrap().ino()
                    };
                    let first = inode(&db);
                    for _ in 0..2 {
                        db.seal().unwrap();
                        db.settle().unwrap();
                        at.clear();
                        commit(&mut db, &mut at);
                    }
                    assert_eq!(inode(&db), first, "premise: a file recycled");
                }
            }
        }
        if kill {
            let files = copy(&d);
            db.hold_seal_landing(false);
            db.crash();
            back(&files);
        } else {
            drop(db);
        }
    }
    let good = copy(&d);
    let mut lost = Vec::new();
    for (i, (path, at)) in at.iter().enumerate().take(at.len() - 1) {
        back(&good);
        let mut log = std::fs::read(path).unwrap();
        log[*at as usize] ^= 1;
        std::fs::write(path, &log).unwrap();
        if let Ok(db) = Db::open(&d, opts()) {
            let held = (0..n)
                .filter(|k| db.count(format!("k{k:04}").as_bytes()).unwrap() == 1)
                .count();
            lost.push((i, held));
            db.crash();
        }
    }
    assert!(
        lost.is_empty(),
        "{name}: of {n} commits, opened with a flip in the i-th's record holding: {lost:?}"
    );
    back(&good);
    let db = Db::open(&d, opts()).unwrap();
    for k in 0..n {
        assert_eq!(db.count(format!("k{k:04}").as_bytes()).unwrap(), 1, "{k}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A segment file without the part of it that is a function of when it was
/// written.
///
/// The superblock records `SystemTime::now()` in seconds as its third field,
/// and the FNV-1a over the fields that follows it covers that second, in each
/// of the two slots. So two writes of identical input differ in eighteen-odd
/// bytes whenever they straddle a tick, and comparing whole files is a test
/// that passes on a fast machine and fails on a slow one -- which is what it
/// did: green here, red on the macOS runner, on the arm of a loop where
/// nothing about the setting under test touches a byte.
///
/// Everything else is compared, including the superblock's offsets, which are
/// what a mis-applied setting would actually move. Only a segment has the
/// superblock; the caller hands this nothing else.
pub fn without_the_clock(bytes: &[u8]) -> Vec<u8> {
    const SLOT: usize = 512;
    const TS: usize = 16;
    const FNV: usize = 136;
    let mut out = bytes.to_vec();
    for slot in [0, SLOT] {
        for at in [slot + TS, slot + FNV] {
            out[at..at + 8].fill(0);
        }
    }
    out
}

/// `without_the_clock`, and what a run's writer draws as well: the seed
/// its note carries (both copies, at 2048 and 3072, and their CRCs) and
/// the CRC each of its markers takes from it. Two runs of the same writes
/// in two lives are the same bytes but those.
pub fn without_the_draws(bytes: &[u8]) -> Vec<u8> {
    let mut out = without_the_clock(bytes);
    for at in [2048usize, 3072] {
        if out.len() >= at + 32 {
            out[at + 16..at + 32].fill(0);
        }
    }
    let mut q = 4096;
    while q + 24 <= out.len() {
        if out[q..q + 4] == [0, 0, 0, 0] && &out[q + 4..q + 8] == b"SUPE" {
            out[q + 8..q + 12].fill(0);
            q += 24;
        } else {
            q += 1;
        }
    }
    out
}

/// The names of a store's files, wherever it keeps them: the directory's
/// own, and for a store in one file that is open there the names its
/// data file holds (`Db::one_names`). A store in one file that is closed
/// has only the directory's, which is its log, its slots and its runs: a
/// test that reads a closed store's segments by name is a test of a
/// store of files (`files`).
pub fn store_names(d: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.extend(supdb::Db::one_names(d));
    v.sort();
    v.dedup();
    v
}

/// The bytes of a store's file at `p`: the directory's own, or for a
/// store in one file that is open there, the file its data file keeps
/// under that name (`Db::one_read`). For a test that reads a file a store
/// wrote -- a form file's fence, a trailer -- and changes nothing of it.
pub fn store_file(p: impl AsRef<std::path::Path>) -> Vec<u8> {
    let p = p.as_ref();
    match std::fs::read(p) {
        Ok(b) => b,
        Err(e) => {
            let name = p.file_name().unwrap().to_string_lossy();
            supdb::Db::one_read(p.parent().unwrap(), &name)
                .unwrap_or_else(|| panic!("{}: {e}", p.display()))
        }
    }
}

/// Every file of the store at `d` as a path under it (`store_names`): the
/// directory's own and, for a store in one file that is open there, each
/// file its data file keeps, under the name the store has it by, which is
/// no file of the directory's. A test that goes on to ask something of
/// such a path asks it where the bytes lie (`store_place`, `store_len`,
/// `store_file`, `cached_pages`); one that opens, removes or changes a
/// file by its path is a test of a store of files (`files`), and fails on
/// the path here where a listing of the directory would have found
/// nothing and passed.
#[allow(dead_code)]
pub fn store_paths(d: impl AsRef<std::path::Path>) -> Vec<std::path::PathBuf> {
    let d = d.as_ref();
    store_names(d).into_iter().map(|n| d.join(n)).collect()
}

/// Where the bytes of a store's file at `p` lie: the file to open, and the
/// offset and the length in it. A file of the directory's own is itself,
/// from its start; a file of a store in one file that is open there is a
/// range of the store's data file (`Db::one_place`).
#[allow(dead_code)]
pub fn store_place(p: impl AsRef<std::path::Path>) -> (std::path::PathBuf, u64, u64) {
    let p = p.as_ref();
    place_of(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn place_of(p: &std::path::Path) -> std::io::Result<(std::path::PathBuf, u64, u64)> {
    match std::fs::metadata(p) {
        Ok(m) => Ok((p.to_path_buf(), 0, m.len())),
        Err(e) => {
            let dir = p.parent().unwrap();
            let name = p.file_name().unwrap().to_string_lossy();
            let (at, len) = supdb::Db::one_place(dir, &name).ok_or(e)?;
            Ok((dir.join("store.one"), at, len))
        }
    }
}

/// Whether `p` is a name a file is written under before it has its own
/// (`.tmp`). A store that runs renames or removes such a file whenever its
/// writer is done, so one listed and then not there is no fault; a file
/// under a name of its own is looked for by a test that knows why it stays.
fn temp_name(p: &std::path::Path) -> bool {
    p.extension().is_some_and(|x| x == "tmp")
}

/// `store_place` of each of `paths`, listed from a store that may be
/// running, the temporary names gone since left out.
#[allow(dead_code)]
pub fn store_places(
    paths: &[std::path::PathBuf],
) -> Vec<(std::path::PathBuf, (std::path::PathBuf, u64, u64))> {
    paths
        .iter()
        .filter_map(|p| {
            place_of(p)
                .map_err(|e| assert!(temp_name(p), "{}: {e}", p.display()))
                .ok()
                .map(|at| (p.clone(), at))
        })
        .collect()
}

/// The files of the directory `from` copied into `to`, made anew: of a
/// store that may be running, with the temporary names gone since they were
/// listed left out.
#[allow(dead_code)]
pub fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    copy_dir_with(from, to, |_| true)
}

/// `copy_dir` of the names `take` says, each asked once the directory has
/// been listed and before its file is opened.
#[allow(dead_code)]
pub fn copy_dir_with(
    from: &std::path::Path,
    to: &std::path::Path,
    mut take: impl FnMut(&std::path::Path) -> bool,
) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    let listed: Vec<_> = std::fs::read_dir(from)
        .unwrap()
        .map(|e| e.unwrap())
        .collect();
    for e in listed {
        let p = e.path();
        if !e.file_type().unwrap().is_file() || !take(&p) {
            continue;
        }
        if let Err(err) = std::fs::copy(&p, to.join(e.file_name())) {
            let gone = err.kind() == std::io::ErrorKind::NotFound && temp_name(&p);
            assert!(gone, "copying {}: {err}", p.display());
        }
    }
}

/// The length of a store's file at `p`, wherever it lies (`store_place`).
#[allow(dead_code)]
pub fn store_len(p: impl AsRef<std::path::Path>) -> u64 {
    store_place(p).2
}

/// The store's segments by name, in name order (`store_names`).
pub fn seg_names(d: &std::path::Path) -> Vec<String> {
    let mut v = store_names(d);
    v.retain(|n| n.ends_with(".sup"));
    v
}

/// The store's ordered indexes by name, in name order (`store_names`).
pub fn ord_names(d: &std::path::Path) -> Vec<String> {
    let mut v = store_names(d);
    v.retain(|n| n.starts_with("ord-"));
    v
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
        .collect()
}

/// The live partitions' fences, from their names: `(lo, hi)`, an open
/// fence empty, in key order.
pub fn partition_fences(d: &std::path::Path) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    let mut v: Vec<(Vec<u8>, Option<Vec<u8>>)> = seg_names(d)
        .iter()
        .filter(|n| n.starts_with("par-"))
        .map(|n| {
            let stem = n.trim_end_matches(".sup");
            let f: Vec<&str> = stem.split('-').collect();
            let hi = if f[4].is_empty() {
                None
            } else {
                Some(unhex(f[4]))
            };
            (unhex(f[3]), hi)
        })
        .collect();
    v.sort();
    v
}

/// The mappings this process holds of form files under `dir`, as
/// `/proc/self/maps` names them: a renamed file shows under its new name,
/// an unlinked one with ` (deleted)`. One line a mapping, deduplicated by
/// the file the line names, since a mapping may be split into several.
/// The name is the whole of the line after its five fixed fields, so a
/// path with a space in it -- a `TMPDIR` with one -- and the ` (deleted)`
/// suffix are kept; the sixth token alone was neither, and an unlinked
/// file read as the live one under the same name.
#[cfg(target_os = "linux")]
pub fn zpg_mappings(dir: &std::path::Path) -> Vec<String> {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let prefix = dir.join("zpg-");
    let prefix = prefix.to_string_lossy();
    let mut v: Vec<String> = maps
        .lines()
        .filter_map(maps_path)
        .filter(|p| p.starts_with(&*prefix))
        .map(str::to_owned)
        .collect();
    v.sort();
    v.dedup();
    v
}

/// `zpg_mappings` with the inode each mapping is of, read from its line's
/// fifth field: a mapped file renamed to a dead name and unlinked is still
/// the inode it was under its live name, which is how a test names the
/// files it began with among every retired one a pin holds.
#[cfg(target_os = "linux")]
pub fn zpg_mapped_inodes(dir: &std::path::Path) -> Vec<(u64, String)> {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let prefix = dir.join("zpg-");
    let prefix = prefix.to_string_lossy();
    let mut v: Vec<(u64, String)> = maps
        .lines()
        .filter_map(|line| {
            let path = maps_path(line)?;
            let ino = line.split_whitespace().nth(4)?.parse().ok()?;
            path.starts_with(&*prefix).then(|| (ino, path.to_owned()))
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The path a `/proc/self/maps` line names: everything after its address,
/// permissions, offset, device and inode, the padding before it trimmed;
/// none for an anonymous mapping.
#[cfg(target_os = "linux")]
pub fn maps_path(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        rest = rest.trim_start();
        rest = &rest[rest.find(char::is_whitespace)?..];
    }
    Some(rest.trim_start()).filter(|p| !p.is_empty())
}

/// A dead arena's shape: a thread takes `bytes` in pieces of a megabyte,
/// touches every page, frees them all and exits, leaving the pages resident
/// in free chunks of its arena -- the shape the seal and build threads leave
/// in the suite. One allocation past the dynamic mmap threshold's start and
/// under its cap, freed first, raises the threshold to its size and the trim
/// threshold to twice it, so the pieces come from the thread's heap and
/// nothing glibc does at the frees gives the heap back. A keeper of two
/// megabytes allocated after the pieces is returned to the caller alive:
/// glibc carves from its bins before its top, so the keeper comes from the
/// top exactly when the last pieces did and lies above them, and the freed
/// pieces are a bin chunk a trim reaches, not the heap's top, which a trim
/// shrinks only past the trim threshold. The caller drops the keeper when
/// its reading is done.
pub fn dead_arena(bytes: usize) -> Vec<u8> {
    std::thread::spawn(move || {
        {
            let mut raise = vec![0u8; 24 << 20];
            raise[0] = 1;
            std::hint::black_box(&raise);
        }
        let mut held: Vec<Vec<u8>> = Vec::with_capacity(bytes >> 20);
        for _ in 0..bytes >> 20 {
            held.push(vec![1u8; 1 << 20]);
        }
        let keeper = vec![1u8; 2 << 20];
        std::hint::black_box(&held);
        keeper
    })
    .join()
    .unwrap()
}

/// Whether each live mapping of this process whose path contains `needle` is
/// advised `MADV_RANDOM`, as the kernel says it (`rr` in `VmFlags`): the
/// mapping is the only thing that can be asked, and a store's own record of
/// what it last asked of it is a claim the kernel does not have to share. A
/// mapping of a file that was unlinked (`(deleted)`) is a retired segment's,
/// held until the last reader that could have it leaves, and is nobody's to
/// advise any more.
#[cfg(target_os = "linux")]
pub fn mappings_advised_random(needle: &str) -> Vec<(String, bool)> {
    let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut out = Vec::new();
    let mut path: Option<String> = None;
    for line in smaps.lines() {
        let first = line.split_whitespace().next().unwrap_or("");
        if let Some(flags) = line.strip_prefix("VmFlags:") {
            if let Some(p) = path.take() {
                out.push((p, flags.split_whitespace().any(|f| f == "rr")));
            }
        } else if first.contains('-') && first.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            // A mapping's first line: range, permissions, offset, device,
            // inode and the path, if it has one.
            let mut f = line.split_whitespace().skip(5);
            let deleted = line.ends_with("(deleted)");
            path = f
                .next()
                .filter(|p| p.contains(needle) && !deleted)
                .map(str::to_string);
        }
    }
    out
}

/// `mappings_advised_random` with each mapping's offset in its file: for a
/// store kept in one file, whose every file is a mapping of a range of the
/// data file and is told from the others by where it begins.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub fn mappings_at(needle: &str) -> Vec<(String, u64, bool)> {
    let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut out = Vec::new();
    let mut at: Option<(String, u64)> = None;
    for line in smaps.lines() {
        let first = line.split_whitespace().next().unwrap_or("");
        if let Some(flags) = line.strip_prefix("VmFlags:") {
            if let Some((p, off)) = at.take() {
                out.push((p, off, flags.split_whitespace().any(|f| f == "rr")));
            }
        } else if first.contains('-') && first.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            let f: Vec<&str> = line.split_whitespace().collect();
            let deleted = line.ends_with("(deleted)");
            at = match (f.get(2), f.get(5)) {
                (Some(off), Some(p)) if p.contains(needle) && !deleted => {
                    Some((p.to_string(), u64::from_str_radix(off, 16).unwrap()))
                }
                _ => None,
            };
        }
    }
    out
}

/// How many pages of `[off, off + len)` of the store's file at `path` the
/// page cache holds, wherever the file lies (`store_place`): `mincore` over
/// a mapping of the file's own that touches nothing.
#[cfg(target_os = "linux")]
pub fn cached_pages(path: impl AsRef<std::path::Path>, off: usize, len: usize) -> usize {
    use std::os::unix::io::AsRawFd;
    let path = path.as_ref();
    let (file, at, _) = store_place(path);
    let off = off + at as usize;
    let f = std::fs::File::open(&file).unwrap();
    let size = f.metadata().unwrap().len() as usize;
    // SAFETY: a read-only shared mapping of the whole file, advised over a
    // range inside it, and unmapped before it returns; nothing reads it.
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        let base = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_SHARED,
            f.as_raw_fd(),
            0,
        );
        assert_ne!(base, libc::MAP_FAILED, "mapping {}", path.display());
        let (first, last) = (off / page, (off + len).div_ceil(page));
        let mut vec = vec![0u8; last - first];
        let r = libc::mincore(
            (base as usize + first * page) as *mut libc::c_void,
            (last - first) * page,
            vec.as_mut_ptr().cast(),
        );
        let err = std::io::Error::last_os_error();
        libc::munmap(base, size);
        assert_eq!(r, 0, "mincore: {err}");
        vec.iter().filter(|b| **b & 1 != 0).count()
    }
}

/// What the page cache holds of the store's file at `path`, wherever the
/// file lies (`store_place`), by the kernel's own count (`cachestat`,
/// syscall 451, Linux 6.5 on): its pages, and of them the dirty ones and
/// those under writeback, which a drop leaves. Through a descriptor of the
/// caller's own, mapping nothing. `None` where the kernel has no such call
/// (before 6.5, and under an emulator or valgrind that does not know it).
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub fn cache_held(path: impl AsRef<std::path::Path>) -> Option<[u64; 3]> {
    use std::os::unix::io::AsRawFd;
    let path = path.as_ref();
    let (file, at, len) = store_place(path);
    let f = std::fs::File::open(&file).unwrap();
    let range = [at, len];
    let mut st = [0u64; 5];
    // SAFETY: the call reads the range's two words and writes the five of
    // the stat, both live here, over a descriptor this holds.
    let rc = unsafe {
        libc::syscall(
            451,
            f.as_raw_fd(),
            range.as_ptr(),
            st.as_mut_ptr(),
            0 as libc::c_uint,
        )
    };
    let err = std::io::Error::last_os_error();
    if rc != 0 && err.raw_os_error() == Some(libc::ENOSYS) {
        return None;
    }
    assert_eq!(rc, 0, "cachestat {}: {err}", path.display());
    Some([st[0], st[1], st[2]])
}

/// Every page of the store's file at `path` read in, wherever it lies
/// (`store_place`), so that none is on its way when this returns: a page an
/// ask (`WILLNEED`) has begun to read is absent to `mincore` and is left by a
/// drop, and comes in after both. A read of the page waits for it. By a
/// descriptor of its own advised for reads far apart, so that nothing beside
/// the file is read ahead, and a page at a time, so that the cache holds
/// none it brings in as one with a neighbour's.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub fn reads_landed(path: impl AsRef<std::path::Path>) {
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;
    let (file, at, len) = store_place(path);
    let f = std::fs::File::open(file).unwrap();
    // SAFETY: a hint on an open descriptor.
    let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM) };
    assert_eq!(rc, 0, "fadvise");
    let (mut buf, mut at, end) = ([0u8; 4096], at, at + len);
    while at < end {
        let want = buf.len().min((end - at) as usize);
        match f.read_at(&mut buf[..want], at).unwrap() {
            0 => break,
            n => at += n as u64,
        }
    }
}

/// The store's file at `path` written back and waited for, wherever it
/// lies (`store_place`): `sync_file_range` with both waits through a
/// descriptor of the caller's own, which waits out a writeback in flight,
/// starts one for each dirty page and waits for it, and flushes no device.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub fn written_back(path: impl AsRef<std::path::Path>) {
    use std::os::unix::io::AsRawFd;
    let path = path.as_ref();
    let (file, at, len) = store_place(path);
    let f = std::fs::File::open(&file).unwrap();
    // SAFETY: a writeback over a range of a file this holds open; no
    // memory of ours is read or written.
    let rc = unsafe {
        libc::sync_file_range(
            f.as_raw_fd(),
            at as libc::off64_t,
            len as libc::off64_t,
            libc::SYNC_FILE_RANGE_WAIT_BEFORE
                | libc::SYNC_FILE_RANGE_WRITE
                | libc::SYNC_FILE_RANGE_WAIT_AFTER,
        )
    };
    let err = std::io::Error::last_os_error();
    assert_eq!(rc, 0, "sync_file_range {}: {err}", path.display());
}

use ring::aead::{Aad, LessSafeKey, Nonce, Tag, UnboundKey, AES_256_GCM};

/// Which calls a filter refuses.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub enum Calls {
    All(libc::c_long),
    /// `mmap` of a file, shared: a store's own memory is mapped still.
    SharedMaps,
    /// `madvise` with this advice.
    Advice(libc::c_int),
}

/// From here on `calls` made by this thread, and by the threads it starts,
/// answer `code`.
#[cfg(target_os = "linux")]
pub fn refuse(calls: Calls, code: i32) {
    const LOAD: u16 = 0x20; // the word of the call's record at `k`
    const EQ: u16 = 0x15;
    const ANY_BIT: u16 = 0x45;
    const ANSWER: u16 = 0x06;
    let op = |code, k, jt, jf| libc::sock_filter { code, jt, jf, k };
    let refused = op(ANSWER, 0x0005_0000 | code as u32, 0, 0);
    let served = op(ANSWER, 0x7fff_0000, 0, 0);
    // The record: the call's number at 0, its arguments from 16, eight
    // bytes each.
    let mut p = match calls {
        Calls::All(nr) => vec![op(LOAD, 0, 0, 0), op(EQ, nr as u32, 0, 1), refused, served],
        Calls::SharedMaps => vec![
            op(LOAD, 0, 0, 0),
            op(EQ, libc::SYS_mmap as u32, 0, 5),
            op(LOAD, 16 + 8 * 4, 0, 0),
            op(EQ, u32::MAX, 3, 0),
            op(LOAD, 16 + 8 * 3, 0, 0),
            op(ANY_BIT, libc::MAP_SHARED as u32, 0, 1),
            refused,
            served,
        ],
        Calls::Advice(advice) => vec![
            op(LOAD, 0, 0, 0),
            op(EQ, libc::SYS_madvise as u32, 0, 3),
            op(LOAD, 16 + 8 * 2, 0, 0),
            op(EQ, advice as u32, 0, 1),
            refused,
            served,
        ],
    };
    let prog = libc::sock_fprog {
        len: p.len() as u16,
        filter: p.as_mut_ptr(),
    };
    // SAFETY: the two calls read `prog` and the instructions it points at,
    // which stand while they run, and change what this thread may ask.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        let r = libc::syscall(libc::SYS_seccomp, 1, 0, &prog);
        assert_eq!(r, 0, "seccomp: {}", std::io::Error::last_os_error());
    }
}

/// `f` on a thread whose `calls` answer `code`.
#[cfg(target_os = "linux")]
pub fn under<T: Send>(calls: Calls, code: i32, f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| {
        s.spawn(|| {
            refuse(calls, code);
            f()
        })
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

/// AES-256-GCM, `ring`'s, as the hook takes it: the whole of what a caller
/// writes.
pub struct Gcm(LessSafeKey);

impl Gcm {
    pub fn new(key: &[u8; 32]) -> Gcm {
        Gcm(LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, key).expect("a 32-byte key"),
        ))
    }
}

impl supdb::crypt::Aead for Gcm {
    fn encrypt(
        &self,
        nonce: &[u8; supdb::crypt::NONCE],
        aad: &[u8],
        buf: &mut [u8],
    ) -> [u8; supdb::crypt::TAG] {
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce, Aad::from(aad), buf)
            .expect("a chunk is far under the cipher's limit");
        tag.as_ref().try_into().expect("a sixteen-byte tag")
    }
    fn decrypt(
        &self,
        nonce: &[u8; supdb::crypt::NONCE],
        aad: &[u8],
        buf: &mut [u8],
        tag: &[u8; supdb::crypt::TAG],
    ) -> bool {
        let nonce = Nonce::assume_unique_for_key(*nonce);
        self.0
            .open_in_place_separate_tag(nonce, Aad::from(aad), Tag::from(*tag), buf, 0..)
            .is_ok()
    }
}

/// CRC32C (Castagnoli) resumed from `seed`, as the manifest's header
/// carries it over its sequence and body, for a slot a test writes by hand.
pub fn crc32c_from(seed: u32, data: &[u8]) -> u32 {
    let mut crc = !seed;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A plain manifest slot as a test reads it: its version (2, 3 or 4),
/// publish sequence, covered sequence, its names with their pending flags,
/// and the body's bytes behind the names (the format word and what follows
/// it), as they are.
pub struct PlainSlot {
    pub version: u8,
    pub seq: u64,
    pub covered: u64,
    pub names: Vec<(String, bool)>,
    pub tail: Vec<u8>,
}

/// `bytes` as a plain slot of version 2, 3 or 4, read as far as its body
/// holds; `None` for anything else -- an empty slot, a sealed one, a body
/// cut short, which a slot read while the engine writes it may be. The
/// header: an eight-byte magic, the version byte, the sequence, the
/// body's length and its CRC; the body: the covered sequence, a count, and
/// the names -- in version 2 a u16 length and the bytes, in version 3 a
/// flag byte after those, and in version 4 a kind byte (the pending flag
/// its high bit) and either a u32 length and the bytes (kind 0) or a
/// partition's or a piece's fields (kinds 1 and 2): id, sequence and its
/// fences, each the u16 bytes it shares with the fence before, a u32 count
/// and the rest, the upper fence behind a byte that says whether it is
/// there.
pub fn plain_slot(bytes: &[u8]) -> Option<PlainSlot> {
    if bytes.len() < 25 || &bytes[..8] != b"SUPDBMAN" || !matches!(bytes[8], 2..=4) {
        return None;
    }
    let version = bytes[8];
    let seq = u64::from_le_bytes(bytes[9..17].try_into().unwrap());
    let len = u32::from_le_bytes(bytes[17..21].try_into().unwrap()) as usize;
    let body = bytes.get(25..25 + len)?;
    let covered = u64::from_le_bytes(body.get(..8)?.try_into().unwrap());
    let n = u32::from_le_bytes(body.get(8..12)?.try_into().unwrap()) as usize;
    let mut p = 12usize;
    let mut take = |k: usize| -> Option<&[u8]> {
        let b = body.get(p..p + k)?;
        p += k;
        Some(b)
    };
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let mut names = Vec::new();
    let mut prev: Vec<u8> = Vec::new();
    for _ in 0..n {
        if version < 4 {
            let l = u16::from_le_bytes(take(2)?.try_into().unwrap()) as usize;
            let name = String::from_utf8(take(l)?.to_vec()).ok()?;
            let pending = version == 3 && take(1)?[0] & 1 != 0;
            names.push((name, pending));
            continue;
        }
        let k = take(1)?[0];
        let name = match k & 0x7f {
            0 => {
                let l = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
                String::from_utf8(take(l)?.to_vec()).ok()?
            }
            kind @ (1 | 2) => {
                let id = u64::from_le_bytes(take(8)?.try_into().unwrap());
                let fseq = u64::from_le_bytes(take(8)?.try_into().unwrap());
                let mut fence =
                    |take: &mut dyn FnMut(usize) -> Option<Vec<u8>>| -> Option<Vec<u8>> {
                        let shared = u16::from_le_bytes(take(2)?.try_into().unwrap()) as usize;
                        let rest = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
                        let mut f = prev.get(..shared)?.to_vec();
                        f.extend_from_slice(&take(rest)?);
                        prev.clone_from(&f);
                        Some(f)
                    };
                let mut owned = |k: usize| take(k).map(<[u8]>::to_vec);
                let lo = fence(&mut owned)?;
                let hi = match owned(1)?[0] {
                    0 => None,
                    1 => Some(fence(&mut owned)?),
                    _ => return None,
                };
                let head = if kind == 2 { "pcs" } else { "par" };
                format!(
                    "{head}-{id:08}-{fseq:016}-{}-{}.sup",
                    hex(&lo),
                    hi.as_deref().map(hex).unwrap_or_default()
                )
            }
            _ => return None,
        };
        names.push((name, k & 0x80 != 0));
    }
    let tail = body[p..].to_vec();
    Some(PlainSlot {
        version,
        seq,
        covered,
        names,
        tail,
    })
}

/// A plain slot's bytes: `slot` in a version-4 body, each name written
/// whole (kind 0), which a release reads as it reads any, under `slot`'s
/// sequence and a checksum made again.
pub fn plain_slot_bytes(slot: &PlainSlot) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&slot.covered.to_le_bytes());
    body.extend_from_slice(&(slot.names.len() as u32).to_le_bytes());
    for (name, pending) in &slot.names {
        body.push(if *pending { 0x80 } else { 0 });
        body.extend_from_slice(&(name.len() as u32).to_le_bytes());
        body.extend_from_slice(name.as_bytes());
    }
    body.extend_from_slice(&slot.tail);
    let crc = crc32c_from(crc32c_from(0, &slot.seq.to_le_bytes()), &body);
    let mut out = b"SUPDBMAN\x04".to_vec();
    out.extend_from_slice(&slot.seq.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// A plain manifest's covered sequence and names as the slot of `seq` a
/// writer of store format 2 (v0.1.0) would have written: the layout-3
/// header (magic `SUPDBMAN\x03`, sequence, body length, CRC over the
/// sequence and the body), then the covered sequence, a count, per name a
/// u16 length, the bytes and a flags byte, and the format word, 2.
pub fn manifest_v3_of(slot: &[u8], seq: u64) -> Vec<u8> {
    let read = plain_slot(slot).expect("a plain manifest");
    let mut body = Vec::new();
    body.extend_from_slice(&read.covered.to_le_bytes());
    body.extend_from_slice(&(read.names.len() as u32).to_le_bytes());
    for (name, pending) in &read.names {
        body.extend_from_slice(&(name.len() as u16).to_le_bytes());
        body.extend_from_slice(name.as_bytes());
        body.push(u8::from(*pending));
    }
    body.extend_from_slice(&2u32.to_le_bytes());
    let crc = crc32c_from(crc32c_from(0, &seq.to_le_bytes()), &body);
    let mut v3 = Vec::new();
    v3.extend_from_slice(b"SUPDBMAN\x03");
    v3.extend_from_slice(&seq.to_le_bytes());
    v3.extend_from_slice(&(body.len() as u32).to_le_bytes());
    v3.extend_from_slice(&crc.to_le_bytes());
    v3.extend_from_slice(&body);
    v3
}

/// Whether `name` in `d` is a run's temp file: `direct-*.tmp` with
/// something in it. An empty one is the spare a store makes ahead of its
/// next run (`Options::run_spare`), which the open removes and no run
/// has written.
#[allow(dead_code)]
pub fn is_run_file(d: &std::path::Path, name: &str) -> bool {
    name.starts_with("direct-")
        && name.ends_with(".tmp")
        && std::fs::metadata(d.join(name)).is_ok_and(|m| m.len() > 0)
}

/// The end of a forked child, by `_exit`: none of what the parent runs at its
/// exit is run in its copy. The counts of a coverage build are written at an
/// exit too, so the child writes its own first, and what it alone reaches
/// reads as reached (`supdb_cover`, scripts/cover.sh).
///
/// # Safety
/// The caller is a child this process forked, on the thread that forked it.
#[cfg(unix)]
#[allow(dead_code)] // of the binaries that fork alone
pub unsafe fn leave_child(code: i32) -> ! {
    #[cfg(supdb_cover)]
    {
        extern "C" {
            fn __llvm_profile_write_file() -> i32;
        }
        // SAFETY: the profiler runtime's own call, of this process's counts.
        let wrote = unsafe { __llvm_profile_write_file() };
        assert_eq!(wrote, 0, "a forked child's counts were not written");
    }
    // SAFETY: the caller's.
    unsafe { libc::_exit(code) }
}

/// A watchdog's exit: the message on the process's own stderr, past the
/// harness's capture, then the exit. The harness captures what a test's
/// threads print, a watchdog's thread among them, so a watchdog that
/// printed through `eprintln!` and exited left the whole binary ending with
/// code 101 after a hundred and sixty-six tests, no failure named and no
/// summary -- the dev binary under the whole file's load, where a window
/// a minute holds in the checked profile runs several times longer.
pub fn watchdog_exit(what: &str) -> ! {
    use std::io::Write;
    let said = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/stderr")
        .and_then(|mut e| writeln!(e, "watchdog: {what}"));
    if said.is_err() {
        eprintln!("watchdog: {what}");
    }
    std::process::exit(101);
}

/// Exits the process unless dropped within a minute: for a test whose
/// failure is a wait that never returns, so it reports itself rather
/// than hanging. Dropped as the waits end, or by the unwind of a failure
/// in them, so an assertion reports itself and not the watchdog. A test of
/// many waits, whose whole length is the disk's to say, beats as they end
/// (`beat`), so that the minute is of one wait and not of them all.
pub struct Watchdog {
    done: Option<std::sync::mpsc::Sender<()>>,
    watch: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    pub fn arm(what: &'static str) -> Watchdog {
        Watchdog::arm_for(60, what)
    }

    /// `arm` with a bound of `secs`, for a test of a few small writes.
    pub fn arm_for(secs: u64, what: &'static str) -> Watchdog {
        let (done, rx) = std::sync::mpsc::channel::<()>();
        let watch = std::thread::spawn(move || {
            // A beat begins the bound again, and the drop's hang-up ends the
            // wait; the bound with neither ends the process.
            loop {
                match rx.recv_timeout(std::time::Duration::from_secs(secs)) {
                    Ok(()) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => watchdog_exit(what),
                }
            }
        });
        Watchdog {
            done: Some(done),
            watch: Some(watch),
        }
    }

    /// The bound begun again, from any thread of the test: a wait has ended
    /// and the next begins.
    pub fn beat(&self) {
        let done = self.done.as_ref().expect("only the drop takes it");
        done.send(()).expect("the watch outlives the test");
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        drop(self.done.take());
        if let Some(w) = self.watch.take() {
            let _ = w.join();
        }
    }
}

/// A log file's bytes read back as its stream, with the place in the file of
/// each byte of it: a paged log (the kind byte's `0x10`) holds a 16-byte
/// header at the start of every 4096-byte page, in page 0 past the file's
/// own header, and its frames or sealed records are laid around them; an
/// unpaged log is its stream as it stands. The stream begins with the
/// file's own header, as the walk reads it, so that a test that parses a
/// log's records parses them at the offsets an unpaged log has.
pub fn log_stream(file: &[u8]) -> (Vec<u8>, Vec<usize>) {
    const PAGE: usize = 4096;
    const PAGE_HEAD: usize = 16;
    let paged = file.len() >= 8 && file[7] & 0x10 != 0;
    if !paged {
        return (file.to_vec(), (0..file.len()).collect());
    }
    // A sealed header of this layout, with its link, of v0.1.0's, or a
    // plain one.
    let head = if file.starts_with(b"SUPDBWF") {
        108
    } else if file.starts_with(b"SUPDBWE") {
        76
    } else {
        8
    };
    let mut out = file[..head.min(file.len())].to_vec();
    let mut at: Vec<usize> = (0..out.len()).collect();
    let mut f = head + PAGE_HEAD;
    while f < file.len() {
        let e = ((f / PAGE + 1) * PAGE).min(file.len());
        out.extend_from_slice(&file[f..e]);
        at.extend(f..e);
        f = e + PAGE_HEAD;
    }
    (out, at)
}

/// A log file whose stream (`log_stream`) is `stream`, laid back into the
/// pages of `file` -- the file `log_stream` read, of which `stream` is a
/// changed copy of the same length: each byte of the stream at its place,
/// every page header kept.
pub fn log_unstream(file: &[u8], stream: &[u8]) -> Vec<u8> {
    let (_, at) = log_stream(file);
    assert_eq!(at.len(), stream.len(), "a stream of the file's own length");
    let mut out = file.to_vec();
    for (i, &f) in at.iter().enumerate() {
        out[f] = stream[i];
    }
    out
}

/// The premise of a test that reads what the kernel keeps in the page
/// cache: nothing outside it drops or reclaims the cache while it runs.
/// A drop between a build and the residency read fails a "kept cached"
/// check and passes a "dropped" check that then tests nothing; the cost
/// count drops the whole cache between its runs, and a test beside it read
/// records the builds had left cached as gone. The witness is a file of the
/// test's own, written, synced and read whole into the cache at the
/// fixture, so its pages are clean, as the records are: a drop or a reclaim
/// from outside takes them, and `holds`, called beside each read of the
/// cache, then fails the test by its premise rather than by the check. A
/// test that does not ask by hand has the witness its scratch directory
/// made (`witness_here`), which a failure of any check of its names.
#[cfg(target_os = "linux")]
pub struct Witness {
    path: std::path::PathBuf,
    pages: usize,
    /// Whether the panic hook found the pages gone and said so
    /// (`witness_here`): the hook's own test reads it.
    pub named: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(target_os = "linux")]
impl Witness {
    pub fn new(name: &str) -> Witness {
        use std::io::{Read, Write};
        let pages = 64usize;
        let path = scratch_name(&format!("witness-{name}"));
        let mut f = std::fs::File::create(&path).unwrap();
        let bytes: Vec<u8> = (0..pages * 4096).map(|i| (i % 251) as u8).collect();
        f.write_all(&bytes).unwrap();
        f.sync_all().unwrap();
        drop(f);
        let mut back = Vec::new();
        std::fs::File::open(&path)
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, bytes);
        let w = Witness {
            path,
            pages,
            named: Default::default(),
        };
        w.holds("the witness read in at the fixture");
        w
    }

    /// How many of the witness's pages the cache holds, for the panic hook:
    /// nothing where the kernel would not say, and no panic on any path.
    pub fn cached_quietly(&self) -> Option<usize> {
        use std::os::unix::io::AsRawFd;
        let f = std::fs::File::open(&self.path).ok()?;
        let len = self.pages * 4096;
        // SAFETY: a read-only shared mapping of the witness's own file,
        // asked about and unmapped before this returns; nothing reads it.
        unsafe {
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let base = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                f.as_raw_fd(),
                0,
            );
            if base == libc::MAP_FAILED {
                return None;
            }
            let mut vec = vec![0u8; len.div_ceil(page)];
            let r = libc::mincore(base, len, vec.as_mut_ptr().cast());
            libc::munmap(base, len);
            (r == 0).then(|| vec.iter().filter(|b| *b & 1 != 0).count() * page / 4096)
        }
    }

    /// The premise said after a failure's own words, where the witness's
    /// pages are not all in the cache: the panic hook's (`witness_here`).
    fn name_where_gone(&self) {
        let Some(n) = self.cached_quietly() else {
            return;
        };
        if n < self.pages {
            self.named.store(true, std::sync::atomic::Ordering::Relaxed);
            eprintln!(
                "the premise of this test's readings of the page cache, that nothing outside the \
                 test drops the page cache while it runs, does not hold: {n} of its witness's {} \
                 pages are cached",
                self.pages
            );
        }
    }

    /// The witness's pages put out of the cache, as a drop from outside
    /// puts them: for the hook's own test.
    pub fn evict(&self) {
        use std::os::unix::io::AsRawFd;
        let f = std::fs::File::open(&self.path).unwrap();
        // SAFETY: a hint on an open descriptor.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        assert_eq!(rc, 0, "fadvise");
    }

    /// The witness's pages all still in the page cache, by the kernel's
    /// count: else the page cache was dropped or reclaimed from outside
    /// since the fixture, and the test's reading of it proves nothing.
    pub fn holds(&self, what: &str) {
        let n = cached_pages(&self.path, 0, self.pages * 4096);
        assert_eq!(
            n, self.pages,
            "{what}: the premise, that nothing outside the test drops the page cache while it runs, \
             does not hold: {n} of the witness's {} pages are cached",
            self.pages
        );
    }
}

#[cfg(target_os = "linux")]
impl Drop for Witness {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(target_os = "linux")]
thread_local! {
    /// The witness of the test running on this thread (`witness_here`).
    static TEST_WITNESS: std::cell::RefCell<Option<Witness>> =
        const { std::cell::RefCell::new(None) };
}

/// The test on this thread given a witness (`Witness`) at its fixture: a
/// new one at each call, so that each store's readings stand beside a
/// witness made before the store was. And, once a process, the panic hook
/// that reads it: a test that fails with its witness's pages gone says so
/// after the failure's own words.
///
/// `tests/zpages.rs` calls it where a test makes its scratch directory:
/// half its tests read what the kernel keeps in the page cache or wait for
/// it to bring pages in, through the controller they drive where not
/// themselves, and two asked a witness by hand. With the cache dropped after
/// a `sync` every second through three runs of the `test` group, five more
/// failed by a check alone: builds ahead that never came, their records
/// gone; the wait for pages the hot-raw policy asked for, twice; a rewarm
/// over files read back whole; a warm of a file just built. A failure's
/// words then say what the test saw, and this line whose doing it was.
#[cfg(target_os = "linux")]
pub fn witness_here(name: &str) {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            before(info);
            // A panic in a hook ends the process: a thread with no witness,
            // or one being replaced, says nothing.
            let _ = TEST_WITNESS.try_with(|w| {
                if let Ok(w) = w.try_borrow() {
                    if let Some(w) = w.as_ref() {
                        w.name_where_gone();
                    }
                }
            });
        }));
    });
    let w = Witness::new(&format!("of-{name}"));
    TEST_WITNESS.with(|t| *t.borrow_mut() = Some(w));
}

/// The witness `witness_here` made on this thread, lent: for the hook's own
/// test.
#[cfg(target_os = "linux")]
pub fn with_witness_here<R>(f: impl FnOnce(&Witness) -> R) -> R {
    TEST_WITNESS.with(|w| f(w.borrow().as_ref().expect("a witness made on this thread")))
}

/// The store's key out of a marker of this layout, unwrapped by the
/// cipher `master` was made with: what a test writes a marker of v0.1.0's
/// form around.
#[allow(dead_code)]
pub fn store_key_of(dir: &std::path::Path, master: &Gcm) -> [u8; 32] {
    let m = std::fs::read(dir.join("supdb.cipher")).unwrap();
    assert_eq!(u32::from_le_bytes(m[8..12].try_into().unwrap()), 3);
    let len = u32::from_le_bytes(m[48..52].try_into().unwrap()) as usize;
    let mut key = [0u8; 32];
    assert!(supdb::crypt::KeyWrap::unwrap(master, &m[52..52 + len], &m[..48], &mut key).unwrap());
    key
}

/// The store's marker written as v0.1.0 wrote one, version 2, its key
/// wrapped under `master` with the first forty bytes as the context.
#[allow(dead_code)]
pub fn marker_as_v2(dir: &std::path::Path, master: &Gcm) {
    let key = store_key_of(dir, master);
    let m = std::fs::read(dir.join("supdb.cipher")).unwrap();
    let mut head = m[..40].to_vec();
    head[8..12].copy_from_slice(&2u32.to_le_bytes());
    let wrap = supdb::crypt::KeyWrap::wrap(master, &key, &head).unwrap();
    assert_eq!(wrap.len(), 60, "v0.1.0's wrap");
    std::fs::write(dir.join("supdb.cipher"), [head, wrap].concat()).unwrap();
}

/// A source that cannot lend (`supdb::Bytes::read_at` alone): the
/// browser's shape, the second of the three readers a test holds against
/// one another (`Blob` mapped, `Blob` over this, `SparseBlob`).
pub struct Copying(pub Vec<u8>);

impl supdb::Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        let end = off as usize + dst.len();
        if end > self.0.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short",
            ));
        }
        dst.copy_from_slice(&self.0[off as usize..end]);
        Ok(())
    }
}

/// `make`'s read made on a thread and once more by the drop of a local the
/// thread made before its first read, when every local a read made after it
/// is gone: both are to answer true. In a process of its own, the test
/// `test` of this binary run again, since a panic in the drop of a thread's
/// local ends the process.
pub fn a_read_at_the_threads_end(test: &str, make: impl FnOnce() -> Box<dyn Fn() -> bool + Send>) {
    const CHILD: &str = "SUPDB_READ_AT_EXIT";
    struct Last(Box<dyn Fn() -> bool + Send>);
    impl Drop for Last {
        fn drop(&mut self) {
            eprintln!("the read at the end: {}", (self.0)());
        }
    }
    thread_local! {
        static LAST: std::cell::RefCell<Option<Last>> = const { std::cell::RefCell::new(None) };
    }
    if std::env::var_os(CHILD).is_some_and(|t| t == *test) {
        let read = make();
        let first = std::thread::spawn(move || {
            LAST.with(|l| *l.borrow_mut() = Some(Last(read)));
            LAST.with(|l| (l.borrow().as_ref().unwrap().0)())
        })
        .join()
        .unwrap();
        std::process::exit(if first { 0 } else { 3 });
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--test-threads", "1", "--nocapture"])
        .env(CHILD, test)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && err.contains("the read at the end: true"),
        "{test}: {:?}: {err}",
        out.status
    );
}
