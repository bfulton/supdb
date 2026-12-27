//! A store in a process near the kernel's limit of mappings
//! (`vm.max_map_count`). Each case runs in a process of its own, which makes
//! mappings of no access until as many as it says are left, so the limit is
//! the system's and nothing of the system's is changed.
#![cfg(all(target_os = "linux", not(supdb_emulated)))]

use supdb::{Db, Options};

mod common;

/// What the child of a test is to do; without it the child does nothing.
const CHILD: &str = "SUPDB_TEST_MAPS";

fn held() -> usize {
    std::fs::read_to_string("/proc/self/maps")
        .unwrap()
        .lines()
        .count()
}

/// Mappings made until `left` more are all the kernel would make: pages by
/// turns of two protections, which it keeps apart.
fn leave(left: usize) {
    let limit = std::fs::read_to_string("/proc/sys/vm/max_map_count").unwrap();
    let limit: usize = limit.trim().parse().unwrap();
    let page = 4096 * 16;
    // SAFETY: a new mapping of no access that nothing reads, kept for the
    // process's life.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            limit * page,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    assert_ne!(p, libc::MAP_FAILED);
    // Each split makes two of one, till there are that many or the kernel
    // makes no more.
    let most = (limit - left - held()) / 2;
    for i in 0..most {
        // SAFETY: a page of the mapping above.
        let rc = unsafe { libc::mprotect(p.byte_add((2 * i + 1) * page), page, libc::PROT_READ) };
        if rc != 0 {
            break;
        }
    }
    let have = held();
    // The harness's own threads make a few of theirs meanwhile.
    assert!(
        (limit - left).abs_diff(have) <= 4,
        "the premise: {have} of {limit} held, {left} to be left"
    );
}

const NAME: &str = "a_store_a_process_near_its_limit_wrote_opens_in_another_with_as_little_room";
const PARTS: u64 = 200;

fn opts() -> Options {
    Options {
        partition_bytes: Some(2 << 10),
        ..common::options()
    }
}

fn key(i: u64) -> Vec<u8> {
    format!("key{i:08}").into_bytes()
}

/// A round of writes over every partition's range, committed.
fn round(db: &mut Db, r: u64) -> supdb::Result<()> {
    for i in 0..PARTS * 4 {
        db.put(&key(i * 100 + r), &[r as u8; 300]);
    }
    db.commit()
}

/// What a child is told: to open the store at a path with some mappings left,
/// and to write to it or to count its keys.
fn child(what: &str) {
    let of: Vec<&str> = what.split(' ').collect();
    match of[1].parse().unwrap() {
        0 => {}
        left => leave(left),
    }
    let before = held();
    let mut db = match Db::open(of[2], opts()) {
        Ok(db) => db,
        Err(e) => return println!("\nrefused {e}\ndone"),
    };
    println!("\nrest {}", held() - before);
    if of[0] == "write" {
        for r in 10..12 {
            if round(&mut db, r).is_ok() {
                println!("\nrounds {}", r + 1);
            }
            println!("\nflush {:?}", db.flush().map_err(|e| e.kind()));
        }
    }
    let mut n = 0;
    db.scan(b"", usize::MAX, common::kv(&mut |_, _| n += 1))
        .unwrap();
    println!("\nkeys {n}\ndone");
}

/// The last thing the child said behind `what`.
fn said<'a>(text: &'a str, what: &str) -> Option<&'a str> {
    let last = text.rsplit_once(&format!("\n{what} "))?.1;
    last.lines().next()
}

/// Whether the child came to its end. One a thread was started in as the last
/// mapping went is ended by the standard library, which has no other answer
/// where that thread's signal stack is refused.
fn ended(out: &std::process::Output, text: &str) -> bool {
    let stack = text.contains("alternative stack");
    assert!(
        text.contains("\ndone\n") || stack,
        "{:?}: {text}",
        out.status
    );
    !stack
}

/// A process with room for the store at rest and some of it again opens the
/// store and writes over every one of its ranges. Whatever its flushes
/// answered, the next process with as little room opens the store with every
/// write in it. And an open there is no room for is refused where it first
/// is, with no ordered index composed again for want of a mapping.
#[test]
fn a_store_a_process_near_its_limit_wrote_opens_in_another_with_as_little_room() {
    if let Ok(what) = std::env::var(CHILD) {
        return child(&what);
    }
    let d = common::scratch("maplimit");
    let mut db = Db::create(&d, opts()).unwrap();
    for r in 0..10 {
        round(&mut db, r).unwrap();
        db.flush().unwrap();
    }
    db.close().unwrap();
    let run = |what: &str, left: usize, at: &std::path::Path| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture", "--test-threads", "1"])
            .env(CHILD, format!("{what} {left} {}", at.display()))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        (text.into_owned(), out)
    };
    let (text, _) = run("open", 0, &d);
    let rest: usize = said(&text, "rest").expect(&text).parse().unwrap();
    assert!(rest > 300, "the premise: {rest} mappings at rest");
    let (mut refused, mut landed) = (0, 0);
    for pct in [130, 145, 160, 175, 190, 210, 400] {
        let left = rest * pct / 100;
        let at = common::scratch(&format!("maplimit-{pct}"));
        for f in std::fs::read_dir(&d).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), at.join(f.file_name())).unwrap();
        }
        let (wrote, out) = run("write", left, &at);
        ended(&out, &wrote);
        refused += usize::from(wrote.contains("\nflush Err"));
        landed += usize::from(!wrote.contains("\nflush Err"));
        let rounds: u64 = said(&wrote, "rounds").map_or(10, |n| n.parse().unwrap());
        let (text, out) = run("open", left, &at);
        let _ = std::fs::remove_dir_all(&at);
        if ended(&out, &text) {
            let keys = said(&text, "keys").map(|n| n.parse::<u64>().unwrap());
            assert!(
                keys >= Some(PARTS * 4 * rounds),
                "{left} left of {rest} at rest: wrote {wrote}\nopened {text}"
            );
        }
    }
    assert!(refused > 0 && landed > 0, "the premise: a flush of each");
    let mut composed = 0;
    for left in (rest / 2..rest / 2 + 8).chain(rest - 80..rest - 72) {
        let (text, out) = run("open", left, &d);
        if ended(&out, &text) {
            let why = said(&text, "refused").expect("the premise: no room for it");
            assert!(why.contains("Cannot allocate memory"), "{why}");
            assert!(!why.contains("rebuilt"), "{left} left: {why}");
            composed += usize::from(why.contains("ord-"));
        }
    }
    assert!(composed > 0, "the premise: an index's mapping refused");
    let _ = std::fs::remove_dir_all(&d);
}

const START: &str = "a_thread_the_kernel_has_no_mappings_for_is_refused_and_ends_no_process";

/// The threads of this process, one just started among them.
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// A create and a commit in a process with from almost no mappings left to
/// all they take answer: no thread of the store's is started where the kernel
/// has none for its signal stack, which the standard library ends the process
/// for. The store does without the thread.
#[test]
fn a_thread_the_kernel_has_no_mappings_for_is_refused_and_ends_no_process() {
    if let Ok(what) = std::env::var(CHILD) {
        let (left, at) = what.split_once(' ').unwrap();
        leave(left.parse().unwrap());
        let made = Db::create(at, Options::default()).and_then(|mut db| {
            db.put(b"k", b"v");
            let r = db.commit();
            println!("\nthreads {}", threads());
            r
        });
        return println!("\nanswered {made:?}\ndone");
    }
    let each = |left: usize| {
        let at = common::scratch(&format!("maplimit-start-{left}"));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([START, "--exact", "--nocapture", "--test-threads", "1"])
            .env(CHILD, format!("{left} {}", at.display()))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        let _ = std::fs::remove_dir_all(&at);
        assert!(
            text.contains("\ndone\n"),
            "{left} left: {}: {text}",
            out.status
        );
        said(&text, "threads").map(|n| n.parse::<usize>().unwrap())
    };
    // From where libc's own heap can grow no more, which ends any program, to
    // where all of it is made.
    let threads: Vec<_> = (10..40).map(each).collect();
    let made = threads.iter().flatten();
    let (least, most) = (made.clone().min(), made.max());
    assert!(least < most, "the premise: a thread refused: {threads:?}");
    println!("the threads, by the mappings left: {threads:?}");
}
