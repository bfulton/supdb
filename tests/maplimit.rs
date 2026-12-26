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
fn leave(left: usize) -> (*mut libc::c_void, usize) {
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
    (p, limit * page)
}

/// This binary's `test` run again as its own child, to do `what`.
fn child(test: &str, what: String) -> std::process::Output {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads", "1"])
        .env(CHILD, what)
        .output()
        .unwrap()
}

const PARTS: u64 = 400;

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

/// The number a child said behind `what`.
fn said(said: &str, what: &str) -> usize {
    let n = said.split_once(what).unwrap().1.lines().next();
    n.unwrap().parse().unwrap()
}

/// Every key a store of `rounds` rounds has, and no other.
fn whole(db: &Db, rounds: u64) {
    let mut n = 0;
    db.scan(b"", usize::MAX, common::kv(&mut |_, _| n += 1))
        .unwrap();
    assert_eq!(n, PARTS * 4 * rounds, "the store's keys");
}

/// A process near its limit opens a store and writes over every one of its
/// ranges. The flush goes through where the process has room for the store at
/// rest and half of that again, and whatever it answered with less,
/// the next process with as little opens the store with every write in it.
#[test]
fn a_store_a_process_near_its_limit_wrote_opens_in_another_with_as_little_room() {
    let name = "a_store_a_process_near_its_limit_wrote_opens_in_another_with_as_little_room";
    if let Ok(what) = std::env::var(CHILD) {
        let of: Vec<&str> = what.split(' ').collect();
        let left: usize = of[1].parse().unwrap();
        if left > 0 {
            let (p, len) = leave(left);
            if of[0] == "after" {
                Db::open(of[2], opts()).unwrap().close().unwrap();
                // SAFETY: the mapping `leave` made, which nothing reads.
                assert_eq!(unsafe { libc::munmap(p, len) }, 0);
            }
        }
        // Stores that have come and gone since are no part of the count, and
        // the next count is due within some four thousand files.
        for _ in 0..if of[0] != "write" { 20 } else { 0 } {
            Db::open(of[2], opts()).unwrap().close().unwrap();
        }
        let before = held();
        let mut db = Db::open(of[2], opts()).unwrap_or_else(|e| panic!("opens: {e}"));
        println!("at rest {}", held() - before);
        if of[0] == "write" {
            let mut rounds = 10;
            for r in 10..12 {
                rounds += u64::from(round(&mut db, r).is_ok());
                println!("flush {:?}", db.flush().map_err(|e| e.kind()));
            }
            println!("rounds {rounds}");
            whole(&db, rounds);
        } else {
            whole(&db, of[3].parse().unwrap());
        }
        println!("closed {:?}", db.close().map_err(|e| e.kind()));
        println!("done");
        return;
    }
    let d = common::scratch("maplimit");
    let mut db = Db::create(&d, opts()).unwrap();
    (0..10).for_each(|r| {
        round(&mut db, r).unwrap();
        db.flush().unwrap();
    });
    db.close().unwrap();
    let run = |what: &str, left: usize, at: &std::path::Path, rounds: u64| {
        let out = child(name, format!("{what} {left} {} {rounds}", at.display()));
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        let ok = out.status.success() && text.contains("\ndone\n");
        assert!(ok, "{what} with {left} left: {:?}: {text}", out.status);
        text.into_owned()
    };
    let rest = said(&run("open", 0, &d, 10), "at rest ");
    assert!(rest > 300, "the premise: {rest} mappings at rest");
    // With room for three of the store short of three quarters of the limit,
    // every file is mapped, however many went before.
    let limit = std::fs::read_to_string("/proc/sys/vm/max_map_count").unwrap();
    let quarter = limit.trim().parse::<usize>().unwrap() / 4;
    let again = run("reopen", quarter + 3 * rest, &d, 10);
    assert!(
        said(&again, "at rest ") + 20 > rest,
        "{rest} at rest: {again}"
    );
    // A seal's pieces are one more mapping a range where they are landed and
    // two where they are opened, beside the two of the store at rest.
    let mut least = usize::MAX;
    // And where the process has given back what brought it near.
    let after = run("after", rest * 175 / 100, &d, 10);
    assert!(
        said(&after, "at rest ") + 20 > rest,
        "{rest} at rest: {after}"
    );
    for pct in [115, 155, 165, 175, 185] {
        let left = rest * pct / 100;
        let at = common::scratch(&format!("maplimit-{pct}"));
        for f in std::fs::read_dir(&d).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), at.join(f.file_name())).unwrap();
        }
        let wrote = run("write", left, &at, 10);
        let rounds = said(&wrote, "rounds ") as u64;
        least = least.min(said(&run("open", left, &at, rounds), "at rest "));
        assert!(
            pct < 155 || !wrote.contains("Err"),
            "refused with {left} left of {rest} at rest: {wrote}"
        );
        let _ = std::fs::remove_dir_all(&at);
    }
    assert!(
        least < rest,
        "the premise: {least} mapped, {rest} with room"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A thread the store starts with a handful of mappings left is refused as
/// an error, and never ends the process.
#[test]
fn a_thread_started_with_no_room_for_its_signal_stack_is_an_error() {
    let name = "a_thread_started_with_no_room_for_its_signal_stack_is_an_error";
    if let Ok(what) = std::env::var(CHILD) {
        let of: Vec<&str> = what.split(' ').collect();
        let mut db = Db::create(of[1], common::options()).unwrap();
        db.put(b"a key", b"a value");
        db.commit().unwrap();
        leave(of[0].parse().unwrap());
        // The seal's thread is the first the store starts.
        println!("flush {:?}", db.flush().map_err(|e| e.to_string()));
        println!("done");
        return;
    }
    let mut refused = 0;
    for left in 1..13 {
        let d = common::scratch("maplimit-thread");
        let out = child(name, format!("{left} {}", d.display()));
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        assert!(
            text.contains("\ndone\n"),
            "{left} left: {:?}: {text}",
            out.status
        );
        refused += usize::from(text.contains("starting the thread supdb-"));
        let _ = std::fs::remove_dir_all(&d);
    }
    assert!(refused > 0, "the premise: a thread refused");
}
