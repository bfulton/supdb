//! What a store leaves resident of the memory it has freed: no more than a
//! stride (`Options::forms_trim_bytes`) once it is quiet, the second time as
//! the first, and what its close leaves.
//!
//! What is resident beyond the allocator's use is the process's, and so are
//! the arenas that threads which ended leave to the next, so each test runs
//! in a process of its own (`in_a_process_of_its_own`).

mod common;
use common::{dead_arena, kv, scratch, wait_for_with, wait_past};
use supdb::{Db, Options, Reader};

/// Whether this is the process `test` has to itself. In any other, this
/// binary is run again for that test alone, and its answer is the test's.
fn in_a_process_of_its_own(test: &str) -> bool {
    const ALONE: &str = "SUPDB_TEST_TRIMS_ALONE";
    if std::env::var_os(ALONE).is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--test-threads=1", "--nocapture"])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{test} in a process of its own: {text}"
    );
    false
}

const MB: usize = 1 << 20;

fn beyond() -> usize {
    Db::resident_beyond_use().unwrap()
}

/// What a thread left above what it freed stays to the end of the process:
/// freed, it would join both to its arena's top, which no trim gives back,
/// and the threads of the tests after this one would leave it resident. It
/// is written whole, since memory in use that is not resident hides as much
/// that is and is not in use (`Db::resident_beyond_use`).
fn stays<T>(keeper: T) {
    // Seen, or the compiler leaves out an allocation nothing reads.
    std::mem::forget(std::hint::black_box(keeper));
}

/// `keys` keys written, flushed and written again, for a scan's forms to be
/// copies of the live table's.
fn written_twice(db: &mut Db, keys: u32) {
    for v in [1u8, 2] {
        for i in 0..keys {
            db.put(&i.to_be_bytes(), &[v; 100]);
        }
        db.commit().unwrap();
        if v == 1 {
            db.flush().unwrap();
        }
    }
}

/// Handles of a store under the default options, each on a thread of its
/// own, build tens of megabytes of forms and drop them, round after round:
/// the pages they leave in the dead threads' arenas go back each time. The
/// allocator's count of free bytes stands as high after the first trim as
/// before it, so a trim that waited for that to rise would make the first
/// and no other.
#[test]
fn what_dropped_handles_free_goes_back_every_time() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("what_dropped_handles_free_goes_back_every_time") {
        return;
    }
    let stride = 4 * MB;
    let dir = scratch("trims-handles");
    let mut db = Db::create(
        &dir,
        Options {
            forms_trim_bytes: stride,
            // Every value stays in the live table, for the handles' forms
            // to be copies of.
            seal_bytes: 256 << 20,
            ..common::options()
        },
    )
    .unwrap();
    let keys = 60_000u32;
    written_twice(&mut db, keys);
    // The allocator's threshold for a mapping of its own raised past the
    // keepers' two megabytes.
    drop(dead_arena(MB));
    Db::trim_now();
    let base = beyond();
    for round in 0..4 {
        // Every other round the trim's thread is held until the last handle
        // has gone, and there what the round frees is read.
        db.hold_trim(round % 2 == 1);
        let all = &std::sync::Barrier::new(4);
        // Each thread leaves an allocation above its forms, so that they are
        // free inside its arena and not at the top, which goes by itself.
        std::thread::scope(|s| {
            for _ in 0..4 {
                let r = db.reader().unwrap();
                s.spawn(move || {
                    let mut n = 0;
                    r.scan(
                        b"",
                        usize::MAX,
                        kv(&mut |_, v| {
                            assert_eq!(v[0], 2);
                            n += 1;
                        }),
                    )
                    .unwrap();
                    assert_eq!(n, keys);
                    // Each handle's forms beside the others'.
                    all.wait();
                    let keeper = vec![1u8; 2 * MB];
                    stays(keeper);
                    drop(r);
                });
            }
        });
        if round % 2 == 1 {
            let freed = beyond();
            assert!(
                freed > base + 4 * stride,
                "premise: round {round} freed too little: {base} -> {freed}"
            );
            db.hold_trim(false);
        }
        let now = std::cell::Cell::new(0);
        wait_for_with(
            || {
                now.set(beyond());
                now.get() <= base + 2 * stride
            },
            || {
                format!(
                    "round {round}: {} bytes stand beyond use, {base} before, {} trims",
                    now.get(),
                    db.stats().reader.forms_trims
                )
            },
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A close gives back what its store freed, past a stride, and the next
/// one too.
#[test]
fn a_close_gives_back_what_its_store_freed() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("a_close_gives_back_what_its_store_freed") {
        return;
    }
    // The allocator's threshold for a mapping of its own raised past the
    // keepers' two megabytes.
    drop(dead_arena(MB));
    for round in 0..3 {
        let (dir, mut db) = closing_store();
        let keys = 40_000;
        written_twice(&mut db, keys);
        Db::trim_now();
        let base = beyond();
        let (handles, keepers): (Vec<_>, Vec<_>) = built(&db, keys).into_iter().unzip();
        drop(handles);
        let open = beyond();
        assert!(
            open > base + 24 * MB,
            "premise: round {round}: {base} -> {open}"
        );
        assert_eq!(db.stats().reader.forms_trims, 0, "premise: no trim before");
        drop(db);
        let closed = beyond();
        assert!(
            closed + 16 * MB < open,
            "round {round}: {open} before the close and {closed} after"
        );
        stays(keepers);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A close leaves the program's own free memory where it is: giving it back
/// takes the lock of every arena, for as long as the program's heap is
/// large, for a store that held next to nothing.
#[test]
fn a_close_leaves_what_the_program_freed() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("a_close_leaves_what_the_program_freed") {
        return;
    }
    let (dir, mut db) = closing_store();
    written_twice(&mut db, 100);
    let keeper = dead_arena(64 * MB);
    let open = beyond();
    assert!(open > 48 * MB, "premise: {open}");
    drop(db);
    let closed = beyond();
    assert!(
        closed + 16 * MB > open,
        "{open} before the close and {closed} after"
    );
    Db::trim_now();
    stays(keeper);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store with no thread to give anything back before its close does.
fn closing_store() -> (std::path::PathBuf, Db) {
    let dir = scratch("trims-close");
    let db = Db::create(
        &dir,
        Options {
            upkeep: supdb::Upkeep::Inline,
            publish_in_background: false,
            forms_trim_bytes: 4 * MB,
            seal_bytes: 256 << 20,
            ..common::options()
        },
    )
    .unwrap();
    (dir, db)
}

/// Handles with the forms of a store of `keys` keys, each built on a thread
/// of its own that leaves an allocation above them, so that they are free
/// inside its arena when they go and not at the top, which goes by itself.
fn built(db: &Db, keys: u32) -> Vec<(Reader, Vec<u8>)> {
    let all = std::sync::Barrier::new(8);
    std::thread::scope(|s| {
        let all = &all;
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let r = db.reader().unwrap();
                s.spawn(move || {
                    let mut n = 0;
                    r.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
                    assert_eq!(n, keys);
                    // Each handle's forms beside the others'.
                    all.wait();
                    let keeper = vec![1u8; 2 * MB];
                    (r, keeper)
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

/// A store with no clock for its segment work's sleep but the look at what
/// is resident.
fn quiet_store(name: &str, stride: usize) -> (std::path::PathBuf, Db) {
    let dir = scratch(name);
    let db = Db::create(
        &dir,
        Options {
            forms_trim_bytes: stride,
            zpages: supdb::ZPages::Off,
            forms_fit_when_short: false,
            merge_plan_idle: false,
            // What a store at work lets stand is by the memory there is
            // (`Trim::least`): 128 MiB of this, more than any test here frees.
            memory_budget: Some(8 << 30),
            ..common::options()
        },
    )
    .unwrap();
    (dir, db)
}

fn goes_back_to(most: usize, what: &str) {
    let now = std::cell::Cell::new(0);
    wait_for_with(
        || {
            now.set(beyond());
            now.get() <= most
        },
        || {
            format!(
                "{what}: {} bytes stand beyond use, {most} at most",
                now.get()
            )
        },
    );
}

/// Scans go on beside a store with no writer, so the segment work's looks
/// before it sleeps find the caches moving, a store at work, which lets more
/// stand. The clock brings it back until it has seen the store stand, and
/// then what handles freed before them goes back, and the clock goes.
#[test]
fn what_stood_beside_scans_goes_back_once_they_end() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("what_stood_beside_scans_goes_back_once_they_end") {
        return;
    }
    let stride = 4 * MB;
    let (dir, mut db) = quiet_store("trims-scans", stride);
    let keys = 60_000u32;
    written_twice(&mut db, keys);
    // The allocator's threshold for a mapping of its own raised past the
    // keepers' two megabytes.
    drop(dead_arena(MB));
    let (handles, keepers): (Vec<_>, Vec<_>) = built(&db, keys).into_iter().unzip();
    let mut readers = vec![db.reader().unwrap()];
    Db::trim_now();
    let base = beyond();
    let before = readers[0].idle_counts();
    drop(handles);
    let freed = beyond();
    assert!(freed > base + 2 * stride, "premise: {base} -> {freed}");
    let mut turn = 0u32;
    wait_for_with(
        || {
            // A handle more every twenty turns of the wait, a turn a
            // millisecond, each with the forms of a few keys.
            turn += 1;
            if turn.is_multiple_of(20) {
                let r = db.reader().unwrap();
                let mut n = 0;
                r.scan(b"", 200, kv(&mut |_, _| n += 1)).unwrap();
                assert_eq!(n, 200);
                readers.push(r);
            }
            let c = readers[0].idle_counts();
            c.sleeps + c.clock_sleeps > before.sleeps + before.clock_sleeps + 1
        },
        || format!("two sleeps beside the scans: {before:?}"),
    );
    goes_back_to(base + 2 * stride, "what the handles freed");
    wait_for_with(
        || readers[0].idle_counts().sleeps > before.sleeps,
        || format!("a sleep with no deadline: {:?}", readers[0].idle_counts()),
    );
    stays(keepers);
    drop((readers, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store that held next to nothing leaves the program's own free memory
/// where it is while it runs, as its close does.
#[test]
fn a_store_that_held_little_trims_nothing_of_the_programs() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("a_store_that_held_little_trims_nothing_of_the_programs") {
        return;
    }
    let (dir, mut db) = quiet_store("trims-host", 4 * MB);
    let keeper = dead_arena(64 * MB);
    let open = beyond();
    assert!(open > 48 * MB, "premise: {open}");
    written_twice(&mut db, 100);
    let r = db.reader().unwrap();
    wait_for_with(
        || r.idle_counts().sleeps > 0,
        || format!("a sleep with no deadline: {:?}", r.idle_counts()),
    );
    let asked = r.idle_counts().trim_wants;
    let stands = beyond();
    assert!(
        asked == 0 && stands + 16 * MB > open,
        "{open} before the store and {stands} beside it, {asked} asks of the trim thread"
    );
    Db::trim_now();
    stays(keeper);
    drop((r, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// While a cursor holds something retired the segment work looks again at
/// the floor, and at what is resident once a second all the same.
#[test]
fn looks_at_the_floor_ask_no_trim_each() {
    if !in_a_process_of_its_own("looks_at_the_floor_ask_no_trim_each") {
        return;
    }
    let (dir, mut db) = quiet_store("trims-floor", 4 * MB);
    written_twice(&mut db, 4_000);
    let (r, h) = (db.reader().unwrap(), db.reader().unwrap());
    let mut c = h.cursor(b"", usize::MAX);
    assert!(c.next_value().unwrap().is_some());
    db.flush().unwrap();
    let floor = |n: u64| {
        let from = r.idle_counts();
        wait_for_with(
            || r.idle_counts().floor_looks >= from.floor_looks + n,
            || format!("{n} looks at the floor: {:?}", r.idle_counts()),
        );
    };
    floor(1);
    let (t, from) = (std::time::Instant::now(), r.idle_counts());
    floor(50);
    let asks = r.idle_counts().trim_asks - from.trim_asks;
    let most = t.elapsed().as_secs() + 1;
    assert!(asks <= most, "{asks} asks, {most} at most");
    drop(c);
    drop((r, h));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Handles that go one after another are not held at once: a close beside
/// them leaves the program's memory where it is.
#[test]
fn handles_in_turn_are_counted_one_at_a_time() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("handles_in_turn_are_counted_one_at_a_time") {
        return;
    }
    let (dir, mut db) = closing_store();
    let keys = 2_000;
    written_twice(&mut db, keys);
    let mut held = 0;
    for _ in 0..40 {
        let r = db.reader().unwrap();
        let mut n = 0;
        r.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
        assert_eq!(n, keys);
        held += r.block_cache_bytes();
    }
    assert!(held > 8 * MB, "premise: {held} bytes over the handles");
    let keeper = dead_arena(64 * MB);
    let open = beyond();
    drop(db);
    let closed = beyond();
    assert!(
        closed + 16 * MB > open,
        "{open} before the close and {closed} after"
    );
    Db::trim_now();
    stays(keeper);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Handles that go wake a store asleep, and a store on its way to a sleep,
/// past its last look, looks again for those that go then.
#[test]
fn what_handles_free_beside_a_sleep_goes_back() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("what_handles_free_beside_a_sleep_goes_back") {
        return;
    }
    let stride = 4 * MB;
    let (dir, mut db) = quiet_store("trims-asleep", stride);
    let keys = 60_000u32;
    written_twice(&mut db, keys);
    // The allocator's threshold for a mapping of its own raised past the
    // keepers' two megabytes.
    drop(dead_arena(MB));
    let r = db.reader().unwrap();
    let before = r.idle_counts();
    let [asleep, falling] = [(); 2].map(|_| built(&db, keys));
    wait_for_with(
        || r.idle_counts().sleeps > before.sleeps,
        || format!("a sleep with no deadline: {:?}", r.idle_counts()),
    );
    // Drops the handles with the trim's thread held, and waits for a trim
    // begun after they went.
    let leave = |db: &Db, handles: Vec<(Reader, Vec<u8>)>, what: &str| {
        db.hold_trim(true);
        let trims = db.stats().reader.forms_trims;
        Db::trim_now();
        let base = beyond();
        let (handles, keepers): (Vec<_>, Vec<_>) = handles.into_iter().unzip();
        drop(handles);
        let freed = beyond();
        assert!(
            freed > base + 2 * stride,
            "premise: {what}: the handles freed too little: {base} -> {freed}"
        );
        db.hold_idle_sleep(false);
        db.hold_trim(false);
        wait_for_with(
            || db.stats().reader.forms_trims > trims,
            || format!("a trim once handles went from {what}"),
        );
        stays(keepers);
    };
    leave(&db, asleep, "a store asleep");
    // The look after the flush finds the store moved and keeps the clock,
    // which would find the handles too; the one after it does not.
    let at = r.idle_counts();
    db.hold_idle_sleep(true);
    db.put(b"wake", b"");
    db.flush().unwrap();
    wait_for_with(
        || r.idle_counts().held > at.held,
        || "the first look at a store at rest".into(),
    );
    db.hold_idle_sleep(false);
    wait_for_with(
        || r.idle_counts().clock_sleeps > at.clock_sleeps,
        || "a sleep of the clock's".into(),
    );
    db.hold_idle_sleep(true);
    wait_for_with(
        || r.idle_counts().held > at.held + 1,
        || format!("the look after the clock's sleep: {:?}", r.idle_counts()),
    );
    leave(&db, falling, "a store falling asleep");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store whose cache holds a few blocks' forms, scanned whole `scans`
/// times by its writer: each scan builds the forms of every block and sheds
/// all but the last few, some hundreds of kilobytes.
fn shedding_store(name: &str, fit: bool, stride: usize, scans: u32) -> (std::path::PathBuf, Db) {
    let dir = scratch(name);
    let mut db = Db::create(
        &dir,
        Options {
            partition_bytes: Some(32 << 10),
            scan_block_cache: true,
            scan_cache_ahead: false,
            scan_cache_bytes: 8 << 10,
            // The writer builds and sheds, and no thread beside it.
            upkeep: supdb::Upkeep::Inline,
            forms_to_fit: fit,
            forms_trim_bytes: stride,
            ..common::options()
        },
    )
    .unwrap();
    let keys = 6_000u32;
    written_twice(&mut db, keys);
    for _ in 0..scans {
        let mut n = 0;
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |_, v| {
                assert_eq!(v[0], 2);
                n += 1;
            }),
        )
        .unwrap();
        assert_eq!(n, keys);
    }
    (dir, db)
}

/// What a cache that sheds forms asks of the allocator
/// (`Options::forms_trim_bytes`). Kept to fit, a stride's worth of forms
/// freed asks for a look, whatever the store holds at once. With a stride of
/// zero, or one past what was freed, nothing asks. Not kept to fit, the
/// segment work's look asks (`Maint::trim_ask`), and for no store that holds
/// less than a stride: so of the first the frees alone ask.
///
/// A trim is made where more is free than a store at work lets stand
/// (`Trim::least`, 128 MiB of the memory these tests state): a dead arena
/// holds that much and more.
#[test]
fn a_cache_that_sheds_forms_gives_the_allocator_back_its_pages() {
    if !Db::trim_supported() {
        return;
    }
    if !in_a_process_of_its_own("a_cache_that_sheds_forms_gives_the_allocator_back_its_pages") {
        return;
    }
    let keeper = dead_arena(192 * MB);
    let open = beyond();
    assert!(open > 160 * MB, "premise: {open} beyond use");
    let wants = |db: &Db| db.idle_counts().trim_wants;
    let trims = |db: &Db| db.stats().reader.forms_trims;

    // Those that ask for nothing, while there is a trim's worth to find.
    for (what, fit, stride) in [
        ("a stride of zero", true, 0),
        ("a stride past what is freed", true, 1 << 30),
        ("a store that holds less than a stride", false, MB),
    ] {
        let (dir, db) = shedding_store("trims-shed-none", fit, stride, 40);
        // An absence: an ask is a flag the thread clears, and no count of
        // the asks made stands beside it, so the time one would take to be
        // taken up is waited out.
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert_eq!(
            (db.forms_trims_begun(), trims(&db)),
            (0, 0),
            "{what} asks for nothing"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    let (dir, db) = shedding_store("trims-shed-fit", true, MB, 40);
    wait_past("the trim the frees asked for", 0, || trims(&db));
    assert_eq!(wants(&db), 0, "premise: the segment work asked for none");
    let left = beyond();
    assert!(
        left + 128 * MB < open,
        "{open} before the trim, {left} after"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);

    // Not kept to fit, the segment work asks, for a stride the store holds.
    let (dir, db) = shedding_store("trims-shed-loose", false, 1, 1);
    wait_past("the trim the segment work's look asked for", 0, || {
        trims(&db)
    });
    assert!(wants(&db) > 0, "asked by the segment work");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    stays(keeper);
}
