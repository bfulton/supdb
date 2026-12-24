use super::dirty::{set_look, At};
use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

thread_local! {
    static STEPS: Cell<u64> = const { Cell::new(0) };
}

/// A step along a chain of a table, this thread's (`MemTable::chunk_prev`).
pub(super) fn stepped() {
    STEPS.with(|s| s.set(s.get() + 1));
}

pub(super) fn steps_of<T>(f: impl FnOnce() -> T) -> (u64, T) {
    let was = STEPS.with(Cell::get);
    let r = f();
    (STEPS.with(Cell::get) - was, r)
}

fn store(name: &str) -> (std::path::PathBuf, Db) {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let db = Db::create(&d, opts).unwrap();
    (d, db)
}

/// The steps a count of a key takes do not move with its values, for the
/// writer and for a handle: of a key only appended to, of one a put began,
/// in a store that holds a tombstone and in one that holds none, from the
/// live table and from a frozen one.
#[test]
fn a_count_takes_as_many_steps_at_any_number_of_values() {
    let at = |n: u64| {
        let (d, mut db) = store(&format!("count-steps-{n}"));
        for _ in 0..n {
            db.append(b"a", b"v");
        }
        db.commit().unwrap();
        let h = db.reader().unwrap();
        let mut steps = Vec::new();
        for r in [&*db, &h] {
            let (s, got) = steps_of(|| r.count(b"a").unwrap());
            assert_eq!(got, n);
            steps.push(s);
        }
        db.append(b"b", b"old");
        db.put(b"b", b"v");
        for _ in 1..n {
            db.append(b"b", b"v");
        }
        db.commit().unwrap();
        for r in [&*db, &h] {
            for k in [b"a", b"b"] {
                let (s, got) = steps_of(|| r.count(k).unwrap());
                assert_eq!(got, n);
                steps.push(s);
            }
        }
        // The chains in a frozen table, a seal held from landing.
        db.hold_seal_landing(true);
        db.seal().unwrap();
        db.append(b"a", b"v");
        db.commit().unwrap();
        {
            let _op = db.op();
            assert_eq!(db.state().frozen.len(), 1, "premise: a frozen table");
        }
        for r in [&*db, &h] {
            for (k, n) in [(b"a", n + 1), (b"b", n)] {
                let (s, got) = steps_of(|| r.count(k).unwrap());
                assert_eq!(got, n);
                steps.push(s);
            }
        }
        db.hold_seal_landing(false);
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        steps
    };
    assert_eq!(at(100), at(5_000));
}

/// A handle's count beside the writer is of the commit it reads at: with a
/// write of the key between its look at the head and at the count, and with
/// that write dropped again before it looks at the head once more, so that
/// the head it finds is the one it left. A put and a delete, whose mark is a
/// tombstone's, as an append.
#[test]
fn a_count_beside_a_write_and_its_rollback_is_its_commits() {
    for write in 0..3 {
        for dropped in [false, true] {
            let (d, mut db) = store(&format!("count-beside-{write}-{dropped}"));
            for _ in 0..100 {
                db.append(b"a", b"v");
            }
            db.commit().unwrap();
            let h = db.reader().unwrap();
            let db = Rc::new(RefCell::new(db));
            let ran = Rc::new(Cell::new(0));
            let (db2, ran2) = (db.clone(), ran.clone());
            set_look(At::CountHead, move || {
                let mut w = db2.borrow_mut();
                match write {
                    0 => w.append(b"a", b"staged"),
                    1 => w.put(b"a", b"staged"),
                    _ => w.delete(b"a"),
                }
                drop(w);
                ran2.set(1);
                if dropped {
                    set_look(At::CountRead, move || {
                        db2.borrow_mut().rollback().unwrap();
                        ran2.set(2);
                    });
                }
            });
            assert_eq!(h.count(b"a").unwrap(), 100, "{write} {dropped}");
            assert_eq!(ran.get(), 1 + u32::from(dropped), "premise: beside it");
            if !dropped {
                // The write stands when the count begins: the writer's own
                // sees it and the handle's does not.
                assert_eq!(h.count(b"a").unwrap(), 100, "{write}");
                let own = db.borrow().count(b"a").unwrap();
                assert_eq!(own, [101, 1, 0][write], "{write}");
                db.borrow_mut().rollback().unwrap();
            }
            assert_eq!(h.count(b"a").unwrap(), 100);
            assert_eq!(db.borrow().count(b"a").unwrap(), 100);
            drop(h);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A handle's count beside a write that is in the key's entry and not yet in
/// the log is of the commit it reads at: the head says it, which the count
/// looks at again.
#[test]
fn a_count_beside_a_write_not_yet_logged_is_its_commits() {
    use std::sync::mpsc::channel;
    let minute = std::time::Duration::from_secs(60);
    let (d, mut db) = store("count-unlogged");
    for _ in 0..100 {
        db.append(b"a", b"v");
    }
    db.commit().unwrap();
    let h = db.reader().unwrap();
    let (go, gone) = channel::<()>();
    let (at, there) = channel::<()>();
    let (free, freed) = channel::<()>();
    let writer = std::thread::spawn(move || {
        gone.recv_timeout(minute).unwrap();
        set_look(At::Counted, move || {
            at.send(()).unwrap();
            freed.recv_timeout(minute).unwrap();
        });
        db.append(b"a", b"staged");
        db
    });
    set_look(At::CountHead, move || {
        go.send(()).unwrap();
        there.recv_timeout(minute).unwrap();
    });
    let got = h.count(b"a").unwrap();
    // Refused where the writer never came by, which its end then says.
    let _ = free.send(());
    let db = writer.join().unwrap();
    assert_eq!(got, 100);
    assert_eq!(db.count(b"a").unwrap(), 101);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle under `Isolation::Dirty` counts what it reads beside a write of
/// the key still being made: at the writer's stop between the chain's head
/// and the entry's count, and with the writer gone on, once the count has
/// looked at the head, to its stop between the count and the mark.
#[test]
fn a_dirty_count_beside_a_write_still_being_made_is_what_a_read_hands_over() {
    use std::sync::mpsc::channel;
    let minute = std::time::Duration::from_secs(60);
    let mut wrong = Vec::new();
    for write in 0..3 {
        for goes_on in [false, true] {
            let (d, mut db) = store(&format!("count-dirty-{write}-{goes_on}"));
            for _ in 0..5 {
                db.append(b"a", b"sealed");
            }
            db.commit().unwrap();
            db.flush().unwrap();
            for _ in 0..20 {
                db.append(b"a", b"v");
            }
            db.commit().unwrap();
            // Staged, so that the log's last write is one of the key's.
            db.append(b"a", b"v");
            let mut h = db.reader().unwrap();
            h.set_isolation(Isolation::Dirty);
            assert_eq!(h.count(b"a").unwrap(), 26, "premise: it sees the staged");
            let (stored, head) = channel::<()>();
            let (go, gone) = channel::<()>();
            let (counted, half) = channel::<()>();
            let (free, freed) = channel::<()>();
            let writer = std::thread::spawn(move || {
                set_look(At::HeadStored, move || {
                    stored.send(()).unwrap();
                    let _ = gone.recv_timeout(minute);
                    set_look(At::Counted, move || {
                        let _ = counted.send(());
                        let _ = freed.recv_timeout(minute);
                    });
                });
                match write {
                    0 => db.append(b"a", b"w"),
                    1 => db.put(b"a", b"w"),
                    _ => db.delete(b"a"),
                }
                db
            });
            head.recv_timeout(minute).unwrap();
            let read = h.read_all(b"a", |_| {}).unwrap();
            assert_eq!(read, [27, 1, 0][write], "premise: the write is read");
            let go = Rc::new(go);
            if goes_on {
                let go = go.clone();
                // Where the count takes the entry's word at all.
                set_look(At::CountHead, move || {
                    let _ = go.send(());
                    let _ = half.recv_timeout(minute);
                });
            }
            let count = h.count(b"a").unwrap();
            set_look(At::CountHead, || {});
            let _ = go.send(());
            let _ = free.send(());
            let db = writer.join().unwrap();
            if count != read {
                wrong.push((write, goes_on, count, read));
            }
            assert_eq!(h.count(b"a").unwrap(), read, "{write} {goes_on}");
            drop(h);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    assert!(wrong.is_empty(), "write, goes on, count, read: {wrong:?}");
}

/// However a key's tombstone came to its chain, a count knows it and leaves
/// the sealed values out: a put or a delete that began the chain, and one
/// that came to a key only appended to. One that has none adds them.
#[test]
fn a_count_knows_a_tombstone_however_it_came() {
    let (d, mut db) = store("count-came");
    let keys = [b"0", b"1", b"2", b"3", b"4"];
    for k in keys {
        db.append(k, b"sealed");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.put(b"1", b"v");
    db.delete(b"2");
    for k in [b"0", b"3", b"4"] {
        db.append(k, b"v");
    }
    db.put(b"3", b"v");
    db.delete(b"4");
    for k in keys {
        for _ in 0..100 {
            db.append(k, b"v");
        }
    }
    db.commit().unwrap();
    let h = db.reader().unwrap();
    for r in [&*db, &h] {
        for (k, n) in keys.iter().zip([102, 101, 100, 101, 100]) {
            assert_eq!(r.count(*k).unwrap(), n, "{k:?}");
        }
    }
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A rollback leaves the entry's count and its mark of a tombstone as the
/// commit had them: a key a put began keeps the mark, a key only appended to
/// has none, and the older values of each are counted or not by it.
#[test]
fn a_rollback_leaves_the_mark_of_a_tombstone_as_the_commit_had_it() {
    let (d, mut db) = store("count-mark");
    for k in [b"a", b"b"] {
        db.append(k, b"sealed");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.put(b"b", b"v");
    for _ in 0..100 {
        db.append(b"a", b"v");
        db.append(b"b", b"v");
    }
    db.commit().unwrap();
    for staged in 0..3 {
        for k in [b"a", b"b"] {
            match staged {
                0 => db.append(k, b"w"),
                1 => db.put(k, b"w"),
                _ => db.delete(k),
            }
        }
        db.rollback().unwrap();
        for k in [b"a", b"b"] {
            assert_eq!(db.count(k).unwrap(), 101, "{staged}");
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
