use super::beside::Beside;
use super::{
    slot_of, BlockShape, HeldBy, LeanRead, LeanWrite, MemTable, Readers, SharedRmw, SharedWrite,
    Stride, TableLocal, LEAN_COPY, LIVE_SMALL, LOCK_HELD, LOCK_LOOKS, LOCK_STEP, NO_CHUNK,
    READ_TRIES, RECYCLE_BATCH, RECYCLE_KEEP, RECYCLE_LENGTHS, SHARED_STRIDE, SLOT_TENTATIVE,
};
use crate::litmus;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::{Acquire, Relaxed};

thread_local! {
    /// A test's: how long this thread's shared inserts wait between
    /// claiming an entry's number and writing the entry, the window in
    /// which the slab's length must not pass the number.
    static HOLD_AFTER_CLAIM: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A test's: a gate this thread's shared inserts wait at between
    /// claiming an entry's number and writing the entry, until the test
    /// opens it (`ClaimGate`). A state held, where `HOLD_AFTER_CLAIM`
    /// only widens a window.
    static CLAIM_GATE: std::cell::RefCell<Option<std::sync::Arc<ClaimGate>>> =
        const { std::cell::RefCell::new(None) };
}

/// A gate a writer waits at after its claim, opened by the test once it
/// has looked at the state the claim left. The wait is bounded, so a
/// test that never opens it ends red rather than hanging.
#[derive(Default)]
struct ClaimGate {
    open: std::sync::Mutex<bool>,
    wake: std::sync::Condvar,
}

/// Opens its gate when it drops, a panic's unwind included, so that a
/// failed assertion ends its test as itself and not at the gate's limit.
struct OpensAtDrop<'a>(&'a ClaimGate);

impl Drop for OpensAtDrop<'_> {
    fn drop(&mut self) {
        self.0.open();
    }
}

impl ClaimGate {
    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.wake.notify_all();
    }

    fn wait(&self) {
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(600);
        let mut open = self.open.lock().unwrap();
        while !*open {
            let left = limit.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "a claim gate the test never opened");
            open = self.wake.wait_timeout(open, left).unwrap().0;
        }
    }
}

thread_local! {
    /// The tables this thread's test makes lay their keys as records
    /// (`MemTable::records`): each test of a writer's path runs once as
    /// entries and once as records (`as_records`).
    static RECORDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `test` with this thread's tables made as records.
fn as_records(test: fn()) {
    RECORDS.with(|r| r.set(true));
    test();
}

thread_local! {
    /// The tables this thread's test makes leave the slab's length to
    /// its readers: each test of the
    /// length runs once as inserts carry it and once as walks do
    /// (`as_lazy`).
    static LAZY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `test` with this thread's tables made as records whose length their
/// readers carry.
fn as_lazy(test: fn()) {
    RECORDS.with(|r| r.set(true));
    LAZY.with(|r| r.set(true));
    test();
}

thread_local! {
    /// A test's: run once between a read's copy of a value and its
    /// second reading of the record's lock (`MemTable::lean_read`,
    /// `MemTable::copy_chain`, `read_again`), the
    /// window an overwrite must send the read round again from.
    static LEAN_COPIED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in the reads of a shared record; see `LEAN_COPIED`.
pub(super) fn lean_copied() {
    if let Some(f) = LEAN_COPIED.with(|h| h.borrow_mut().take()) {
        f();
    }
}

thread_local! {
    /// A test's: run once beside the copy this thread's next read makes under
    /// the record's lock, past its tries (`read_again`).
    static HELD_COPIED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in a read past its tries; see `HELD_COPIED`.
pub(super) fn held_copied() {
    if let Some(f) = HELD_COPIED.with(|h| h.borrow_mut().take()) {
        f();
    }
}

thread_local! {
    /// A test's: run once by this thread's next wait for a key's lock, once
    /// the table has counted it and before it asks for the lock again
    /// (`MemTable::wait_key`).
    static LOCK_ASKED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in a wait for a key's lock; see `LOCK_ASKED`.
pub(super) fn lock_asked() {
    if let Some(f) = LOCK_ASKED.with(|h| h.borrow_mut().take()) {
        f();
    }
}

thread_local! {
    /// A test's: run at each turn this thread's writes give up to a thread
    /// that waits for a key's lock (`MemTable::give_way`).
    static GAVE_WAY: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in a write past its hold of a key's lock; see `GAVE_WAY`.
pub(super) fn gave_way() {
    GAVE_WAY.with(|h| {
        if let Some(f) = &*h.borrow() {
            f();
        }
    });
}

/// `each` run beside every copy this thread's reads make from here on
/// (`LEAN_COPIED`), given how many it has run beside, and that count; a
/// thousand at the most, so that a read that copies for as long as it is
/// written beside ends, and its count says so.
fn beside_every_copy(each: impl Fn(u32) + 'static) -> std::rc::Rc<std::cell::Cell<u32>> {
    type Each = std::rc::Rc<dyn Fn(u32)>;
    fn arm(each: Each, n: std::rc::Rc<std::cell::Cell<u32>>) {
        let f = move || {
            n.set(n.get() + 1);
            each(n.get());
            if n.get() < 1000 {
                arm(each, n);
            }
        };
        LEAN_COPIED.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }
    let n = std::rc::Rc::new(std::cell::Cell::new(0));
    arm(std::rc::Rc::new(each), n.clone());
    n
}

/// The copies counted by `beside_every_copy` so far, and no more of them.
fn copies_so_far(n: &std::cell::Cell<u32>) -> u32 {
    LEAN_COPIED.with(|h| h.borrow_mut().take());
    n.replace(0)
}

thread_local! {
    /// A test's: run once by this thread's next count once it has asked
    /// whether the store holds a tombstone (`Reader::count`), for a
    /// handle's write of the key that lays the first.
    static COUNT_ASKED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in `Reader::count`; see `COUNT_ASKED`.
pub(super) fn count_asked() {
    if let Some(f) = COUNT_ASKED.with(|h| h.borrow_mut().take()) {
        f();
    }
}

/// A count beside the store's first tombstone, laid by a handle's put of
/// the key once the count has asked whether there is any: the put's one
/// value, with none of the older ones it replaced beside it.
#[test]
fn a_count_the_stores_first_put_overtakes_counts_the_put_alone() {
    let d = crate::scratch::path("countonce");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = super::Db::create(
        &d,
        super::Options {
            sync: super::SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            shared_writers: true,
            scan_block_cache: false,
            direct_ingest: false,
            upkeep: super::Upkeep::Inline,
            ..super::Options::default()
        },
    )
    .unwrap();
    db.append(b"k", b"one");
    db.append(b"k", b"two");
    db.commit().unwrap();
    db.seal().unwrap();
    let (r, w) = (db.reader().unwrap(), db.reader().unwrap());
    assert!(w.append(b"k", b"three").unwrap());
    assert_eq!(r.count(b"k").unwrap(), 3, "the key before the put");
    COUNT_ASKED
        .with(|h| *h.borrow_mut() = Some(Box::new(move || assert!(w.put(b"k", b"put").unwrap()))));
    assert_eq!(r.count(b"k").unwrap(), 1, "the put's value alone");
    assert!(
        COUNT_ASKED.with(|h| h.borrow().is_none()),
        "premise: the put was made inside the count"
    );
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A live table handles write is asked for tombstones from its making, before
/// any put lays one, and once it is closed for those its writers laid alone:
/// a table of appends sends no read on the pass a tombstone needs.
#[test]
fn a_shared_table_is_asked_for_tombstones_until_it_is_settled() {
    let d = crate::scratch::path("tombasked");
    for (put, tombs, by_scan) in [
        (false, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let _ = std::fs::remove_dir_all(&d);
        let mut db = super::Db::create(
            &d,
            super::Options {
                sync: super::SyncPolicy::Unlogged,
                atomicity: super::Atomicity::Write,
                shared_writers: true,
                scan_block_cache: false,
                direct_ingest: false,
                upkeep: super::Upkeep::Inline,
                ..super::Options::default()
            },
        )
        .unwrap();
        db.append(b"k", b"one");
        db.commit().unwrap();
        db.seal().unwrap();
        {
            let _e = db.entered();
            assert!(db.mem().records, "premise: a shared table of records");
            assert!(db.state().has_tombstones(), "as it is made");
        }
        let w = db.reader().unwrap();
        assert!(w.append(b"k", b"two").unwrap());
        if put {
            assert!(w.put(b"k", b"three").unwrap());
        }
        if by_scan {
            // As a scan that finds no handle writing closes and settles it
            // (`leave_idle`).
            let r = db.reader().unwrap();
            let st = r.shared.clone();
            let tag = {
                let _e = r.entered();
                super::close_to_writes(&r.mem().closed, &st.readers)
            };
            let _e = r.entered();
            r.settle_idle(r.mem(), r.mem().shared.as_deref().unwrap(), tag);
            assert_eq!(
                db.shared.share_idle[1].load(super::AtomicOrdering::Relaxed),
                1,
                "premise"
            );
        }
        for again in [false, true] {
            let _e = db.entered();
            db.close_shared(db.mem());
            if again {
                db.mem().mark_settled();
            }
            assert_eq!(db.state().has_tombstones(), tombs, "closed, a put: {put}");
        }
        if by_scan {
            let r = db.reader().unwrap();
            let _e = r.entered();
            r.settle_idle(r.mem(), r.mem().shared.as_deref().unwrap(), 0);
            let settled = &db.shared.share_idle[1];
            assert_eq!(settled.load(super::AtomicOrdering::Relaxed), 1, "once");
        }
        drop((w, db));
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit that began over a table a scan had closed and settled, its upkeep
/// lent at its start, and that ends in a seal which shares the next table, for
/// a handle whose write came after its look at the handles: the upkeep is home
/// behind it, and lent to nobody while the shared table stands.
#[test]
fn a_commit_whose_seal_shares_a_table_leaves_the_upkeep_home() {
    let d = crate::scratch::path("sharedcommit");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = super::Db::create(
        &d,
        super::Options {
            sync: super::SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            direct_ingest: false,
            // Every commit lends.
            upkeep: super::Upkeep::Background(3),
            ..super::Options::default()
        },
    )
    .unwrap();
    let w = std::rc::Rc::new(db.writer().unwrap());
    assert!(w.put(b"k", b"one").unwrap());
    db.commit().unwrap();
    {
        // As a scan that finds no handle writing closes and settles it
        // (`leave_idle`).
        let r = db.reader().unwrap();
        let tag = {
            let _e = r.entered();
            super::close_to_writes(&r.mem().closed, &r.shared.readers)
        };
        let _e = r.entered();
        let st = r.mem().shared.as_deref().unwrap();
        let (seen, _) = r.shared.handle_writes();
        st.idle_seen.store(seen, super::AtomicOrdering::Relaxed);
        st.idle_tag.store(tag, super::AtomicOrdering::Release);
        r.settle_idle(r.mem(), st, tag);
        assert!(!r.sharing(), "premise: settled");
        r.mem().full.store(true, super::AtomicOrdering::Release);
    }
    let (late, lent) = (w.clone(), db.upkeep_counts()[1]);
    super::dirty::set_look(super::dirty::At::BeforeSync, move || {
        assert!(!late.put(b"k", b"two").unwrap(), "premise: closed");
    });
    db.commit().unwrap();
    assert_eq!(db.upkeep_counts()[1], lent + 1, "premise: it was lent");
    {
        let _e = db.entered();
        assert!(db.r.sharing(), "premise: the seal shared the next table");
        assert!(db.fs_home(), "lent while a shared table stands");
    }
    assert!(w.put(b"k", b"two").unwrap());
    let mut got = Vec::new();
    w.read_all(b"k", |v| got.push(v.to_vec())).unwrap();
    assert_eq!(got, [b"two"]);
    drop((w, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A conditional write of the writer's checks the key in the table it writes,
/// whichever table stands as it is called. At every publish inside the call a
/// handle puts the key on the value the writer's write is for: where the
/// publish installs a table the handles write, that put is made and the
/// writer's write is refused, and where none does, the writer's is made. A put
/// into a table with nothing in it, or that ends a run of ordered ingest, has
/// the store share; a delete does not; and either seals a table a snapshot has
/// closed to writes.
#[test]
fn of_two_writes_on_one_value_one_is_made_whatever_table_the_call_installs() {
    let d = crate::scratch::path("condonce");
    for table in ["empty", "a run", "the handles'", "a closed one"] {
        for put in [true, false] {
            let what = format!("{table}, a put: {put}");
            let _ = std::fs::remove_dir_all(&d);
            let mut db = super::Db::create(
                &d,
                super::Options {
                    sync: super::SyncPolicy::Unlogged,
                    atomicity: super::Atomicity::Write,
                    ..super::Options::default()
                },
            )
            .unwrap();
            db.append(b"k", b"old");
            db.append(b"z", b"z");
            db.commit().unwrap();
            db.flush().unwrap();
            let shared = table == "the handles'" || table == "a closed one";
            let h = std::rc::Rc::new(if shared {
                db.writer().unwrap()
            } else {
                db.reader().unwrap()
            });
            if shared {
                assert!(h.put(b"other", b"v").unwrap(), "{what}, premise: shared");
            }
            if table == "a closed one" {
                h.snapshot();
                h.release();
                assert!(!h.put(b"other", b"v").unwrap(), "{what}, premise: closed");
            }
            if table == "a run" {
                db.append(b"zz", b"z");
                db.commit().unwrap();
                assert!(db.direct.is_some(), "{what}, premise: a run");
            }
            let made = std::rc::Rc::new(std::cell::Cell::new(0));
            let (handle, n) = (h.clone(), made.clone());
            super::reader_enter::AFTER_PUBLISH.with(|b| {
                *b.borrow_mut() = Some(Box::new(move || {
                    let a = handle.put_if(b"k", Some(b"old"), b"handle").unwrap();
                    n.set(n.get() + u32::from(a == super::CondWrite::Applied));
                }))
            });
            let own = if put {
                db.put_if(b"k", Some(b"old"), b"writer")
            } else {
                db.delete_if(b"k", Some(b"old"))
            }
            .unwrap();
            super::reader_enter::AFTER_PUBLISH.with(|b| *b.borrow_mut() = None);
            let installs = table == "a closed one" || (put && !shared);
            assert_eq!(
                (own, made.get()),
                (!installs, u32::from(installs)),
                "{what}: the writer's write made, and the handle's"
            );
            let want: &[&[u8]] = match (own, put) {
                (false, _) => &[b"handle"],
                (true, true) => &[b"writer"],
                (true, false) => &[],
            };
            for r in [&*h, &*db] {
                let mut got = Vec::new();
                r.read_all(b"k", |v| got.push(v.to_vec())).unwrap();
                assert_eq!(got, want, "{what}");
            }
            drop((h, db));
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

thread_local! {
    /// A test's: run once by this thread's next shared insert between
    /// claiming its slot and making room for what it lays down
    /// (`MemTable::insert_shared`), for another writer's writes past a
    /// slot whose insert is then refused.
    static SLOT_CLAIMED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// A test's: run once by this thread's next shared insert as soon as its
    /// record's slot names it (`Index::name_record`), for another writer's
    /// write of the key and its read of it back.
    static RECORD_NAMED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in `Index::name_record`; see `RECORD_NAMED`.
pub(super) fn record_named() {
    if let Some(f) = RECORD_NAMED.with(|h| h.borrow_mut().take()) {
        f();
    }
}

thread_local! {
    /// A test's: run once by this thread's next shared insert as soon as its
    /// entry's head is stored (`MemTable::insert_record`), from which on a
    /// walk of the table takes the key.
    static ENTRY_HEADED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in `insert_record`; see `ENTRY_HEADED`.
pub(super) fn entry_headed() {
    if let Some(f) = ENTRY_HEADED.with(|h| h.borrow_mut().take()) {
        f();
    }
}

/// A test's seam in `insert_shared`; see `SLOT_CLAIMED`.
pub(super) fn slot_claimed() {
    if let Some(f) = SLOT_CLAIMED.with(|h| h.borrow_mut().take()) {
        f();
    }
}

/// A test's seam in `insert_shared`; see `HOLD_AFTER_CLAIM`.
pub(super) fn hold_after_claim() {
    let us = HOLD_AFTER_CLAIM.with(|h| h.get());
    if us > 0 {
        std::thread::sleep(std::time::Duration::from_micros(us));
    }
    if let Some(gate) = CLAIM_GATE.with(|g| g.borrow().clone()) {
        gate.wait();
    }
}

thread_local! {
    /// A test's: set once this thread waits for an entry claimed and not
    /// yet written (`MemTable::len_written`).
    static LENGTH_WAITS: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam in `MemTable::len_written`; see `LENGTH_WAITS`.
pub(super) fn length_waits() {
    LENGTH_WAITS.with(|w| {
        if let Some(w) = w.borrow().as_ref() {
            w.store(true, Relaxed);
        }
    });
}

fn table(cap: usize) -> MemTable {
    shaped(cap, false)
}

fn shaped(cap: usize, recycles: bool) -> MemTable {
    MemTable::new_shared(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        cap,
        0,
        recycles,
        true,
        RECORDS.with(|r| r.get()),
        false,
        false,
        LAZY.with(|r| r.get()),
    )
    .unwrap()
}

/// A table of records whose puts overwrite in place, recycling what a
/// put of another length replaces.
fn rewriting(cap: usize) -> MemTable {
    MemTable::new_shared(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        cap,
        0,
        true,
        true,
        true,
        true,
        true,
        true,
    )
    .unwrap()
}

/// The key's values, oldest first, and whether a tombstone ends them,
/// copied under the record's lock (`MemTable::copy_chain`).
fn copied(m: &MemTable, k: &[u8]) -> Option<(Vec<Vec<u8>>, bool)> {
    let (_, e) = m.probe_entry(m.hash(k), k)?;
    let mut c = super::ChainCopy::default();
    let tomb = m.copy_chain(e, &mut c);
    Some((c.values().map(|v| v.to_vec()).collect(), tomb))
}

fn key(i: u64) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[..8].copy_from_slice(&i.to_be_bytes());
    k[8..].copy_from_slice(b"sharedkk");
    k
}

/// The key's head value, `None` for a key the table does not hold and
/// `Some(None)` for one a tombstone ends.
fn head_value(m: &MemTable, k: &[u8]) -> Option<Option<Vec<u8>>> {
    let (_, e) = m.probe_entry(m.hash(k), k)?;
    let head = MemTable::head(e);
    if m.is_tomb(head) {
        return Some(None);
    }
    Some(Some(m.value_at(head as usize).to_vec()))
}

/// The chunks of the key's chain, tombstones and values both.
fn chain_len(m: &MemTable, k: &[u8]) -> usize {
    let (_, e) = m.probe_entry(m.hash(k), k).expect("the key is there");
    let (mut at, mut n) = (MemTable::head(e), 0);
    while at != NO_CHUNK {
        n += 1;
        at = m.chunk_prev(at);
    }
    n
}

/// A shared table's replaced ranges are written again under a snapshot
/// taken before the table was made, which cannot reach them, and wait for
/// one taken after.
#[test]
fn a_table_reuses_its_ranges_under_a_snapshot_older_than_it() {
    for older in [true, false] {
        let rd = Readers::new(false);
        let s = rd.claim().unwrap();
        rd.pin(s);
        let end = rd.close_at(&rd.slots[s]);
        let mut m = shaped(64 << 20, true);
        m.born = end + u64::from(older);
        rd.bump();
        let mut l = TableLocal::default();
        const PUTS: u64 = 20_000;
        for n in 0..PUTS {
            let v = [n as u8; 100];
            let k = key(n % 8);
            assert!(m
                .write_shared(&mut l, Some(&rd), m.hash(&k), &k, SharedWrite::Put(&v))
                .unwrap());
        }
        let used = m.vals.shared_used();
        if older {
            assert!(used < 1 << 20, "{used} bytes for eight keys");
        } else {
            assert!(used as u64 > PUTS * 100, "{used} bytes, some reused");
        }
        rd.release(s);
    }
}

/// A pin in a chunk past the reader table's first array is found by
/// every sweep's walk: the epochs' alone (`oldest_reaching`, which the
/// tables' retired indexes and recycled ranges wait out), the walk that
/// remembers its slot (`pins_for`), and the cipher's (`oldest_lent`);
/// and once it unpins, by none. The other slots are given back first,
/// so that the pin is the only one.
#[test]
fn a_pin_past_the_tables_first_array_holds_every_sweep() {
    let rd = Readers::new(false);
    let mut held = Vec::new();
    while held.len() < super::READER_SLOTS * 2 + 3 {
        held.push(rd.claim().expect("a slot"));
    }
    let past = held.pop().unwrap();
    assert!(
        past >= super::TABLE_FIXED + super::READER_SLOTS,
        "premise: a slot of the second chunk, {past}"
    );
    for s in held {
        rd.release(s);
    }
    rd.pin(past);
    let e = rd.epoch.load(Acquire);
    rd.bump();
    rd.bump();
    assert_eq!(rd.oldest_reaching(0), e);
    let found = rd.pins_for(u64::MAX);
    assert_eq!((found.oldest, found.at), (e, past));
    assert_eq!(rd.oldest_lent(), e);
    rd.unpin(past);
    assert_eq!(rd.oldest_reaching(0), u64::MAX);
    assert_eq!(rd.pins_for(u64::MAX).oldest, u64::MAX);
    rd.release(past);
}

/// `f` run on a thread of its own, its answer awaited for a minute: a
/// test of a wait that must not happen ends as a failure where the wait
/// is for good, not as the test binary's hang.
fn ends<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(60)) {
        Ok(Ok(v)) => v,
        Ok(Err(p)) => std::panic::resume_unwind(p),
        Err(_) => panic!("{what}: still waiting a minute on"),
    }
}

/// A layered read-modify-write (`MemTable::rmw_shared`) and the values it
/// gives.
fn rmw(m: &MemTable, l: &mut TableLocal, k: &[u8], v: &[u8]) -> (SharedRmw, Vec<Vec<u8>>) {
    let (mut old, mut got) = (super::OldValues::new(), Vec::new());
    let done = m.rmw_shared(l, None, m.hash(k), k, v, &mut old);
    if matches!(done, SharedRmw::Whole(true)) {
        assert_eq!(
            lock_at(m, k).load(Acquire) & LOCK_HELD,
            0,
            "the key free as its values are given"
        );
        old.give(&mut |v| got.push(v.to_vec()));
    }
    (done, got)
}

/// The lock `k`'s writers take, in either table.
fn lock_at<'t>(m: &'t MemTable, k: &[u8]) -> &'t AtomicU32 {
    let (id, e) = m.probe_entry(m.hash(k), k).expect("the key is there");
    m.key_cells(m.shared.as_deref().unwrap(), id, e).lock
}

/// The layered read-modify-write gives a key's values oldest first and
/// each once, however many its chain holds over its tombstone: none,
/// one, and every count up to what the read keeps beside its lock
/// (`LIVE_SMALL`). In both tables: one that rewrites in place, whose
/// value a put of its length goes over, and one that does not. The values
/// are given once the key's lock is free.
/// One value more than the read keeps is no whole read (`Spread`),
/// with nothing given and nothing put.
#[test]
fn a_layered_rmw_gives_every_value_once_and_oldest_first() {
    for rewrites in [false, true] {
        let m = if rewrites {
            rewriting(1 << 20)
        } else {
            table(1 << 20)
        };
        assert_eq!(m.rewrites, rewrites, "the table each path is for");
        let mut l = TableLocal::default();
        // The key's values over its tombstone, oldest first: copied
        // under the record's lock where the table rewrites, and read
        // where they lie where it does not.
        let held = |k: &[u8]| {
            if rewrites {
                let (values, tomb) = copied(&m, k).expect("the key is there");
                assert!(tomb, "a put's chain ends at its tombstone");
                return values;
            }
            let (_, e) = m.probe_entry(m.hash(k), k).expect("the key is there");
            let (mut at, mut values) = (MemTable::head(e), Vec::new());
            while !m.is_tomb(at) {
                values.push(m.value_at(at as usize).to_vec());
                at = m.chunk_prev(at);
                assert_ne!(at, NO_CHUNK, "a put's chain ends at its tombstone");
            }
            values.reverse();
            values
        };
        for n in 0..=LIVE_SMALL + 1 {
            let k = key(n as u64);
            let h = m.hash(&k);
            // A put, and over it a delete or `n - 1` appends: `n`
            // values over a tombstone, each of a length and a byte of
            // its own.
            let vals: Vec<Vec<u8>> = (0..n).map(|i| vec![b'a' + i as u8; 3 + i]).collect();
            let first = vals.first().map_or(&b"gone"[..], |v| v);
            assert!(m
                .write_shared(&mut l, None, h, &k, SharedWrite::Put(first))
                .unwrap());
            if n == 0 {
                assert!(m
                    .write_shared(&mut l, None, h, &k, SharedWrite::Delete)
                    .unwrap());
            }
            for v in vals.iter().skip(1) {
                assert!(m
                    .write_shared(&mut l, None, h, &k, SharedWrite::Append(v))
                    .unwrap());
            }
            assert_eq!(held(&k), vals, "premise: {n} values over a tombstone");
            let (done, got) = rmw(&m, &mut l, &k, b"the put");
            if n > LIVE_SMALL {
                assert!(matches!(done, SharedRmw::Spread), "{n} values read whole");
                assert!(got.is_empty(), "{n} values: given {}", got.len());
                assert_eq!(held(&k), vals, "{n} values: a put with no read");
                continue;
            }
            assert!(matches!(done, SharedRmw::Whole(true)), "{n} values");
            assert_eq!(got, vals, "{n} values, rewriting {rewrites}");
            assert_eq!(held(&k), vec![b"the put".to_vec()], "{n} values");
        }
        // And one value of the put's length, which a table that
        // rewrites overwrites where it lies, up to what the copy of the
        // old one holds; a longer one is put beside it.
        for len in [7, LEAN_COPY, LEAN_COPY + 1] {
            let k = key(1);
            let (first, second) = (vec![1u8; len], vec![2u8; len]);
            let w = SharedWrite::Put(&first);
            assert!(m.write_shared(&mut l, None, m.hash(&k), &k, w).unwrap());
            let before = l.rewrites;
            let (done, got) = rmw(&m, &mut l, &k, &second);
            assert!(matches!(done, SharedRmw::Whole(true)));
            assert_eq!(got, vec![first], "{len} bytes");
            assert_eq!(held(&k), vec![second], "{len} bytes");
            let over = rewrites && len <= LEAN_COPY;
            assert_eq!(l.rewrites - before, u64::from(over), "{len} in place");
            // And by the lean way, which leaves the longer one to this.
            let (k, w) = (key(2), SharedWrite::Put(&got[0]));
            assert!(m.write_shared(&mut l, None, m.hash(&k), &k, w).unwrap());
            let mut old = super::Replaced::new();
            let done = m.lean_overwrite(&mut l, m.hash(&k), &k, &held(&key(1))[0], Some(&mut old));
            if over {
                assert_eq!((done, old.bytes()), (LeanWrite::Done, &got[0][..]));
            } else {
                assert_eq!(done, LeanWrite::Other, "{len} bytes");
                assert_eq!(held(&k), got, "{len} bytes, nothing written");
            }
        }
    }
}

/// An empty value whose chunk ends the arena's last made block, in a table
/// that rewrites in place, put over by another put of nothing on condition,
/// which takes the locked path (a put of its own copies by the address the
/// record gave it). The value has no byte in the block, and looked for at
/// the next block's first offset it was a panic under the record's lock:
/// the word stayed odd, and every later write and read of the key waited on
/// it for good.
#[test]
fn an_empty_value_that_ends_its_block_is_rewritten_under_its_lock() {
    ends("the empty value put over", || {
        let block = 1usize << super::ARENA_SHIFT;
        let m = rewriting(block);
        let mut l = TableLocal::default();
        // A key whose record, chunks included, is whole words, so that one
        // laid down in the block's last bytes ends it.
        let rec = |klen: usize, v: usize| super::REC_HDR + klen + 2 * super::CHUNK_HDR + v;
        let last = vec![b'l'; 8 + (8 - rec(8, 0) % 8) % 8];
        let put = |l: &mut TableLocal, k: &[u8], v: &[u8]| {
            assert!(m
                .write_shared(l, None, m.hash(k), k, SharedWrite::Put(v))
                .unwrap())
        };
        let mut i = 0u64;
        while l.vals.end != block || l.vals.end - l.vals.at >= 16 << 10 {
            put(&mut l, &key(i), &[b'f'; 4000]);
            i += 1;
        }
        let gap = l.vals.end - l.vals.at - rec(last.len(), 0) - rec(16, 0);
        put(&mut l, &key(i), &vec![b'g'; gap]);
        put(&mut l, &last, b"");
        let at = (l.vals.at, l.vals.end);
        assert_eq!(at, (block, block), "premise: the record ends the block");
        assert!(
            m.vals.blocks[1].load(Acquire).is_null(),
            "premise: the block after it is not made"
        );
        assert_eq!(copied(&m, &last), Some((vec![vec![]], true)));
        let before = l.rewrites;
        let done = m.write_shared_if(
            &mut l,
            None,
            m.hash(&last),
            &last,
            SharedWrite::Put(b""),
            super::Expect::Newest(Some(b"")),
        );
        assert!(
            matches!(done, super::SharedIf::Done(super::CondWrite::Applied)),
            "applied"
        );
        assert_eq!(l.rewrites, before + 1, "premise: rewritten in place");
        assert_eq!(copied(&m, &last), Some((vec![vec![]], true)));
        // The record's lock is down: another write of the key ends.
        let k = &last;
        assert!(m
            .write_shared(&mut l, None, m.hash(k), k, SharedWrite::Delete)
            .is_ok());
    });
}

/// The empty key in a shared table that keeps its keys in an arena of their
/// own, claimed where the writer's stride is spent to the byte: the
/// reservation of nothing takes a stride of its own, not the offset past
/// the stride, which where the stride ended its block is in a block nobody
/// has made.
#[test]
fn the_empty_key_past_a_spent_stride_takes_the_next() {
    let block = 1usize << super::ARENA_SHIFT;
    let m = table(4 * block);
    assert!(!m.records, "premise: the keys in an arena of their own");
    let mut l = TableLocal::default();
    let mut i = 0u64;
    while (l.keys.at, l.keys.end) != (block, block) {
        let mut k = vec![b'k'; 4096];
        k[..8].copy_from_slice(&i.to_be_bytes());
        assert!(m
            .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b""))
            .unwrap());
        i += 1;
        assert!(i <= 1024, "premise: the keys end the first block");
    }
    assert!(
        m.keys.blocks[1].load(Acquire).is_null(),
        "premise: the block after it is not made"
    );
    assert!(m
        .write_shared(&mut l, None, m.hash(b""), b"", SharedWrite::Put(b"value"))
        .unwrap());
    assert_eq!(head_value(&m, b""), Some(Some(b"value".to_vec())));
}

/// The same of a table's first key, by a writer that holds no stride of it:
/// the reservation of nothing names an offset of a block that is made.
#[test]
fn the_empty_key_first_of_a_table_has_a_block_made_for_it() {
    let m = table(1 << super::ARENA_SHIFT);
    assert!(!m.records, "premise: the keys in an arena of their own");
    let mut l = TableLocal::default();
    for (k, v) in [(&b""[..], &b"value"[..]), (b"k", b"another")] {
        assert!(m
            .write_shared(&mut l, None, m.hash(k), k, SharedWrite::Put(v))
            .unwrap());
        assert!(!m.keys.blocks[0].load(Acquire).is_null(), "{k:?}");
    }
    assert_eq!(head_value(&m, b""), Some(Some(b"value".to_vec())));
    assert_eq!(head_value(&m, b"k"), Some(Some(b"another".to_vec())));
}

/// A writer's strides of an arena as it claims them: the first as long as its
/// write needs, in whole lines, and each after as long as all it has claimed
/// there, none past `SHARED_STRIDE` but for a write that is longer itself. Each
/// begins at the arena's end, and is the writer's to the end it moves that to.
#[test]
fn a_writers_strides_grow_with_what_it_has_claimed() {
    const CAP: usize = 1 << super::ARENA_SHIFT;
    let m = whole(CAP, false, false);
    let strides = |writes: &[usize]| {
        let mut s = Stride::default();
        let claim = |&n: &usize| {
            // With nothing left of the one before.
            s.at = s.end;
            let from = m.vals.shared_used();
            let at = m.vals.reserve_shared(&mut s, n, CAP, |e| panic!("{e}"));
            assert_eq!(at, Some(from), "{n} bytes");
            assert_eq!((s.at, s.end), (from + n, m.vals.shared_used()), "{n} bytes");
            s.end - from
        };
        writes.iter().map(claim).collect::<Vec<_>>()
    };
    assert_eq!(
        strides(&[164; 13]),
        [192, 192, 384, 768, 1536, 3072, 6144, 12288, 24576, 49152, 65536, 65536, 65536],
        "writes of one length"
    );
    assert_eq!(
        strides(&[1, 5000, 1, 100_000, 1]),
        [64, 5056, 5120, 100_032, SHARED_STRIDE],
        "a write longer than what was claimed, one longer than a whole stride"
    );
}

/// A stride lies in one block: one that would run past its block's end stops
/// there, and where its write does not fit before that end it is the next
/// block's first, as long as it was to be, and the block is made.
#[test]
fn a_stride_ends_where_its_block_does() {
    const CLAIMED: usize = 4096;
    const CAP: usize = 64 << 20;
    let m = of_slots(CAP, 1 << 10, false, false);
    let block = m.vals.block_len();
    // What is left of each block, and the write; where the stride begins,
    // from that block's end, and how long it is.
    for (i, (left, n, at, len)) in [
        (2 * CLAIMED, 100, -2 * CLAIMED as isize, CLAIMED),
        (CLAIMED, 100, -(CLAIMED as isize), CLAIMED),
        (1024, 100, -1024, 1024),
        (128, 128, -128, 128),
        (128, 129, 0, CLAIMED),
        (64, 100, 0, CLAIMED),
    ]
    .into_iter()
    .enumerate()
    {
        let end = (2 * i + 1) * block;
        m.vals.shared_tail.store(end - left, Relaxed);
        let mut s = Stride {
            claimed: CLAIMED,
            ..Stride::default()
        };
        let got = m
            .vals
            .reserve_shared(&mut s, n, CAP, |e| panic!("{e}"))
            .unwrap();
        let what = format!("{n} bytes with {left} left");
        assert_eq!(got as isize - end as isize, at, "{what}");
        let want = Stride {
            at: got + n,
            end: got + len,
            claimed: CLAIMED + len,
        };
        assert_eq!((s, m.vals.shared_used()), (want, want.end), "{what}");
        assert!(
            !m.vals.blocks[got / block].load(Acquire).is_null(),
            "{what}"
        );
    }
}

/// No stride begins at a table's cap or past it: a write that does not fit in
/// what is left of the block the cap ends finds the table full, with nothing
/// claimed and no block made past it, and one that fits there is laid there. At
/// the cap the table is full for any write.
#[test]
fn no_stride_begins_at_the_cap_of_its_table() {
    let cap = 1 << super::ARENA_SHIFT;
    let m = whole(cap, false, false);
    m.vals.shared_tail.store(cap - 64, Relaxed);
    let mut s = Stride::default();
    let mut claim = |n| m.vals.reserve_shared(&mut s, n, cap, |e| panic!("{e}"));
    assert_eq!((claim(65), m.vals.shared_used()), (None, cap - 64));
    assert_eq!((claim(64), m.vals.shared_used()), (Some(cap - 64), cap));
    assert_eq!((claim(1), m.vals.shared_used()), (None, cap));
    assert_eq!((claim(cap), m.vals.shared_used()), (None, cap));
    assert!(m.vals.blocks[1].load(Acquire).is_null(), "no block past it");
}

/// A table at the top its room gives it takes its writers' strides until it has
/// the least a full table is sealed with in it (`SEAL_CAP_FLOOR`), and is full
/// from there, with nothing claimed.
#[test]
fn a_table_at_the_top_of_its_room_is_full_from_the_least_it_is_sealed_with() {
    use super::SEAL_CAP_FLOOR as FLOOR;
    const CAP: usize = 1 << super::ARENA_SHIFT;
    let m = whole(CAP, false, true);
    let claim = |tail: usize| {
        m.vals.shared_tail.store(tail, Relaxed);
        let mut s = Stride::default();
        let at = m.vals.reserve_shared(&mut s, 64, CAP, |e| panic!("{e}"));
        (at, m.vals.shared_used())
    };
    assert_eq!(claim(FLOOR), (Some(FLOOR), FLOOR + 64), "with room left");
    m.charge.set_room(m.charge.bytes(), 0);
    assert!(m.charge.spent(), "premise: at the top of its room");
    assert_eq!(claim(FLOOR - 64), (Some(FLOOR - 64), FLOOR), "under it");
    assert_eq!(claim(FLOOR), (None, FLOOR), "from it on");
}

/// A table is full by what its writers have claimed, and about half of that is
/// laid down at the least, however many they are and however little each
/// writes. Here they put in turn into a table of the least cap, which is four
/// whole strides, each from a table where its own were whole.
#[test]
fn a_full_table_has_about_half_its_bytes_laid_however_many_write_it() {
    const CAP: usize = 4 * SHARED_STRIDE;
    let record = (super::REC_HDR + 16 + 2 * super::CHUNK_HDR + 100).next_multiple_of(8);
    let put = |m: &MemTable, l: &mut TableLocal, i: u64, v: &[u8]| {
        let k = key(i);
        m.write_shared(l, None, m.hash(&k), &k, SharedWrite::Put(v))
            .unwrap()
    };
    for writers in [1, 4, 5, 17, 100] {
        let before = whole(16 << 20, false, false);
        let mut ls: Vec<_> = (0..writers).map(|_| TableLocal::default()).collect();
        for (i, l) in (0..).zip(&mut ls) {
            assert!(put(&before, l, 2 * i, &[1; 40_000]));
            assert!(put(&before, l, 2 * i + 1, &[1; 40_000]));
            assert!(l.vals.claimed >= SHARED_STRIDE, "premise: whole strides");
        }
        let m = whole(CAP, false, false);
        let mut puts = 0;
        while put(&m, &mut ls[puts % writers], puts as u64, &[2; 100]) {
            puts += 1;
        }
        let (laid, claimed) = (puts * record, m.vals.shared_used());
        assert!(claimed >= CAP, "premise: full by its bytes, {claimed}");
        assert!(
            laid * 20 >= claimed * 9,
            "{writers} writers: {laid} bytes laid of {claimed}"
        );
    }
}

/// Eight writers released together claim strides of an arena until it is at
/// its cap, each stride as long as the one write it is for, of one to three
/// lines: no byte is two writers', and none lies between one stride and the
/// next but at a block's end, where the next did not fit.
#[test]
fn strides_claimed_under_contention_are_each_one_writers() {
    const WRITERS: usize = 8;
    const CAP: usize = 2 << super::ARENA_SHIFT;
    let m = of_slots(CAP, 1 << 10, false, false);
    let block = m.vals.block_len();
    let go = std::sync::Barrier::new(WRITERS);
    let mut all: Vec<_> = std::thread::scope(|s| {
        let writer = |w: usize| {
            let (m, go) = (&m, &go);
            s.spawn(move || {
                let (n, mut strides) = (64 * (1 + w % 3), Vec::new());
                go.wait();
                loop {
                    // Of a writer that has claimed nothing.
                    let mut s = Stride::default();
                    let Some(at) = m.vals.reserve_shared(&mut s, n, CAP, |e| panic!("{e}")) else {
                        return strides;
                    };
                    strides.push((at, s.end));
                }
            })
        };
        let writers: Vec<_> = (0..WRITERS).map(writer).collect();
        writers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    all.sort_unstable();
    let mut end = 0usize;
    for (at, to) in all {
        let left = end.next_multiple_of(block) - end;
        assert!(
            at == end || (at == end + left && left < to - at),
            "{at}..{to} after one that ends at {end}"
        );
        end = to;
    }
    assert_eq!((end, m.vals.shared_used()), (CAP, CAP), "to the cap");
}

/// Eight writers released together each insert keys of their own, so
/// that the entry numbers they claim run across several of the slab's
/// blocks at once (`SLAB_BLOCK` entries a block), each block made by
/// whichever claim reaches it first and every number claimed only
/// once its block stands (`MemTable::claim_shared`): every number is
/// written once, the slab's length reaches every number claimed, and
/// every key is found by its entry.
#[test]
fn claims_across_the_slabs_blocks_under_contention_write_every_number() {
    const WRITERS: u64 = 8;
    const EACH: u64 = (2 * super::SLAB_BLOCK as u64 + 777) / WRITERS;
    let m = table(1 << 30);
    let go = std::sync::Barrier::new(WRITERS as usize);
    std::thread::scope(|s| {
        for w in 0..WRITERS {
            let (m, go) = (&m, &go);
            s.spawn(move || {
                let mut l = TableLocal::default();
                go.wait();
                for i in 0..EACH {
                    let k = key(w * EACH + i);
                    assert!(m
                        .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"v"))
                        .unwrap());
                }
            });
        }
    });
    let st = m.shared.as_deref().unwrap();
    let n = (WRITERS * EACH) as usize;
    assert!(
        n > 2 * super::SLAB_BLOCK,
        "the premise: claims across three blocks"
    );
    assert_eq!(st.claimed.load(Acquire), n, "a number a key");
    assert_eq!(m.len(), n, "the length reaches every number claimed");
    let mut seen = vec![false; n];
    for id in 0..n {
        let e = m.entry(id);
        assert_ne!(MemTable::head(e), NO_CHUNK, "entry {id} written");
        let k = m.key_of(e);
        let i = u64::from_be_bytes(k[..8].try_into().unwrap()) as usize;
        assert!(!seen[i], "key {i} entered twice");
        seen[i] = true;
    }
    for i in 0..n as u64 {
        assert_eq!(
            head_value(&m, &key(i)),
            Some(Some(b"v".to_vec())),
            "key {i}"
        );
    }
}

/// A table refused the slab block its first entry's number falls in:
/// the write is refused before the number is claimed, so the slab's
/// length and the claimed count stand together and nothing waits on
/// a number nobody can write; the table is full, the refusal kept.
#[test]
fn a_slab_block_refused_claims_no_number() {
    let pool = std::sync::Arc::new(super::blocks::BlockPool::new(0, false));
    let m = MemTable::new_shared(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: Some(pool.clone()),
            tables: None,
        },
        1 << 24,
        0,
        false,
        true,
        RECORDS.with(|r| r.get()),
        false,
        false,
        LAZY.with(|r| r.get()),
    )
    .unwrap();
    pool.refusal.arm(super::blocks::FOR_SLAB, u8::MAX, 0, 1);
    let mut l = TableLocal::default();
    let k = key(7);
    let e = m
        .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"v"))
        .expect_err("the refusal is the write's answer");
    assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory, "{e}");
    assert_eq!(pool.refusal.refused(), 1, "the premise, the block refused");
    let st = m.shared.as_deref().unwrap();
    assert_eq!(st.claimed.load(Acquire), 0, "no number claimed");
    assert_eq!(m.len(), 0);
    assert!(
        m.full() && m.shared_refusal().is_some(),
        "full, the refusal kept"
    );
    assert_eq!(head_value(&m, &k), None, "nothing of the write read");
}

#[test]
fn a_slab_block_refused_claims_no_number_as_records() {
    as_records(a_slab_block_refused_claims_no_number);
}

/// Four writers released together put one set of keys over and over --
/// each first round a race to make the keys' entries -- and delete some
/// of them, while two threads read: no read sees a value that is not
/// one write's whole (each value a run of one byte), every key ends with
/// one entry, found once by a walk of the entries and once in the
/// index, the slab's length reaches every entry claimed, and each key's
/// chain holds a tombstone and a value for every put of it and a
/// tombstone for every delete -- no write lost to another's. The
/// writers wait for the readers at every quarter of a round (`Beside`).
#[test]
fn writers_on_threads_make_one_entry_a_key_and_lose_no_write() {
    const KEYS: u64 = 2000;
    const ROUNDS: u64 = 12;
    const WRITERS: u64 = 4;
    const STRETCH: u64 = KEYS / 4;
    let m = table(256 << 20);
    let stop = std::sync::atomic::AtomicBool::new(false);
    // The readers that have counted a read of a written key: the run
    // ends only once every one has, whenever the scheduler first ran
    // it, so a reader paused past the writers' last round still reads.
    let have_read = std::sync::atomic::AtomicUsize::new(0);
    let go = std::sync::Barrier::new(WRITERS as usize);
    let beside = Beside::new(3);
    let uniform = |v: &[u8]| v.iter().all(|&b| b == v[0]);
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..2)
            .map(|r| {
                let (m, stop, beside, have_read) = (&m, &stop, &beside, &have_read);
                s.spawn(move || {
                    let _reading = beside.reader(r, stop);
                    let mut seen = 0u64;
                    while !stop.load(Relaxed) {
                        let before = seen;
                        for i in 0..KEYS {
                            if let Some(Some(v)) = head_value(m, &key(i)) {
                                assert!(uniform(&v), "a value torn between two writes");
                                seen += 1;
                            }
                        }
                        if before == 0 && seen > 0 {
                            have_read.fetch_add(1, Relaxed);
                        }
                        beside.read(r, seen);
                    }
                    seen
                })
            })
            .chain(std::iter::once({
                // A walk of the entries by number, as a snapshot's sort
                // and a seal take them: every entry under the length is
                // written whole.
                let (m, stop, beside, have_read) = (&m, &stop, &beside, &have_read);
                s.spawn(move || {
                    let _reading = beside.reader(2, stop);
                    let mut seen = 0u64;
                    while !stop.load(Relaxed) {
                        let before = seen;
                        for id in 0..m.len() {
                            let e = m.entry(id);
                            let head = MemTable::head(e);
                            assert_ne!(head, NO_CHUNK, "entry {id} unwritten");
                            assert_eq!(m.key_of(e).len(), 16, "entry {id} half made");
                            // The head an entry gives is a chain's: a
                            // tombstone or one put's whole value.
                            if !m.is_tomb(head) {
                                let v = m.value_at(head as usize);
                                assert!(uniform(v) && v.len() == 100, "entry {id}'s head");
                            }
                            seen += 1;
                        }
                        if before == 0 && seen > 0 {
                            have_read.fetch_add(1, Relaxed);
                        }
                        beside.read(2, seen);
                    }
                    seen
                })
            }))
            .collect();
        let writers: Vec<_> = (0..WRITERS)
            .map(|w| {
                let (m, go, beside) = (&m, &go, &beside);
                s.spawn(move || {
                    let mut l = TableLocal::default();
                    // One writer's inserts held open between the claim
                    // and the write, so that the walk meets numbers
                    // claimed and not written while the others write
                    // past them.
                    if w == 0 {
                        HOLD_AFTER_CLAIM.with(|h| h.set(200));
                    }
                    go.wait();
                    for round in 0..ROUNDS {
                        let v = vec![(1 + w * ROUNDS + round) as u8; 100];
                        for i in 0..KEYS {
                            let k = key(i);
                            let del = i % 7 == 0 && round % 3 == 2;
                            let w = if del {
                                SharedWrite::Delete
                            } else {
                                SharedWrite::Put(&v)
                            };
                            assert!(
                                m.write_shared(&mut l, None, m.hash(&k), &k, w).unwrap(),
                                "the table filled"
                            );
                            // After the stretch's puts and never before
                            // a round's first: a reader reads nothing of
                            // a table no writer has put to.
                            if (i + 1).is_multiple_of(STRETCH) {
                                beside.through();
                            }
                        }
                    }
                })
            })
            .collect();
        let done: Vec<_> = writers.into_iter().map(|h| h.join()).collect();
        // Every reader's read of a written key waited for, then the
        // stop: bounded, and the stop stored whatever the wait found,
        // so a reader that never reads fails the test and parks none.
        let all_read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::bytes::wait_for("a reader read nothing", || have_read.load(Relaxed) == 3)
        }))
        .is_ok();
        stop.store(true, Relaxed);
        let reads: Vec<_> = readers.into_iter().map(|h| h.join()).collect();
        for d in done {
            if let Err(p) = d {
                std::panic::resume_unwind(p);
            }
        }
        for r in reads {
            match r {
                Ok(n) => assert!(
                    n >= ROUNDS * (KEYS / STRETCH),
                    "a reader read {n} times, and not once more at each of a writer's waits"
                ),
                Err(p) => std::panic::resume_unwind(p),
            }
        }
        assert!(all_read, "a reader read nothing");
    });
    let st = m.shared.as_deref().unwrap();
    assert_eq!(st.claimed.load(Acquire), KEYS as usize, "one entry a key");
    assert_eq!(
        m.len(),
        KEYS as usize,
        "the length reaches every entry claimed"
    );
    let mut walked = std::collections::HashSet::new();
    for id in 0..m.len() {
        let k = m.key_of(m.entry(id)).to_vec();
        // The probe gives the number the walk finds the key at: a table
        // of records names it in each record, and a scan that reads the
        // live table by a probe's number reads that entry's values.
        assert_eq!(
            m.probe(m.hash(&k), &k),
            Some(id),
            "entry {id}'s key probes elsewhere"
        );
        assert!(walked.insert(k), "a key walked twice");
    }
    let idx = m.index().unwrap();
    let indexed = (0..idx.slots.len())
        .filter(|&i| idx.slots[i].load(Relaxed) != 0)
        .count();
    assert_eq!(indexed, KEYS as usize, "one index word a key");
    let deletes = (ROUNDS / 3) * WRITERS;
    for i in 0..KEYS {
        let k = key(i);
        let (puts, dels) = if i % 7 == 0 {
            (ROUNDS * WRITERS - deletes, deletes)
        } else {
            (ROUNDS * WRITERS, 0)
        };
        assert_eq!(
            chain_len(&m, &k) as u64,
            2 * puts + dels,
            "key {i}: a write lost"
        );
        if let Some(Some(v)) = head_value(&m, &k) {
            assert!(uniform(&v) && v.len() == 100, "key {i}");
        }
    }
    assert!(!m.full());
}

/// A shared table's index has the slots it was asked for, rounded up
/// to a power of two, or where none were asked a slot for each
/// thirty-two bytes of its cap; and the table finds itself full as its
/// entries pass half the slots, the put that would pass it refused.
#[test]
fn a_shared_index_has_the_slots_it_was_asked_for_and_fills_at_half() {
    let shape = || BlockShape {
        index_populated: false,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    };
    let asked = MemTable::new_shared(
        shape(),
        64 << 20,
        5000,
        false,
        true,
        false,
        false,
        false,
        false,
    )
    .unwrap();
    assert_eq!(asked.index().unwrap().slots.len(), 8192);
    let sized =
        MemTable::new_shared(shape(), 1 << 20, 0, false, true, false, false, false, false).unwrap();
    assert_eq!(sized.index().unwrap().slots.len(), (2 << 20) / 64);
    let mut l = TableLocal::default();
    let mut made = 0u64;
    while asked
        .write_shared(
            &mut l,
            None,
            asked.hash(&key(made)),
            &key(made),
            SharedWrite::Put(b"v"),
        )
        .unwrap()
    {
        made += 1;
        assert!(made <= 8192, "the index took more entries than its slots");
    }
    assert_eq!(made, 4096, "the entries the index held before it was full");
    assert!(asked.full());
}

/// Two writers released together, round after round, each making one
/// entry: once both are through, the length has reached both entries,
/// in every round. Each stores its entry's head and then loads the
/// other's to move the length; without the fence in `advance_shared`
/// each may load the other's head unwritten and stop, the length one
/// short with both written, and the next round's inserts carry it on,
/// so it is read at every round's end.
///
/// The rounds of `rounds` whose length was short at their end, the
/// writers' `advance_shared` fenced or bare (`ADVANCE_BARE`).
fn advance_rounds(rounds: u64, bare: bool) -> u64 {
    let rounds = rounds as usize;
    let m = table(64 << 20);
    let started = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let short = std::sync::atomic::AtomicU64::new(0);
    let wait = |c: &std::sync::atomic::AtomicUsize, n: usize| {
        litmus::until(|| c.load(Acquire) >= n);
    };
    std::thread::scope(|s| {
        for t in 0..2usize {
            let (m, started, done, short) = (&m, &started, &done, &short);
            s.spawn(move || {
                super::ADVANCE_BARE.with(|b| b.set(bare));
                let mut l = TableLocal::default();
                for r in 0..rounds {
                    started.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    wait(started, 2 * (r + 1));
                    let k = key((2 * r + t) as u64);
                    assert!(m
                        .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"v"))
                        .unwrap());
                    done.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    wait(done, 2 * (r + 1));
                    if t == 0 && m.len() != 2 * (r + 1) {
                        short.fetch_add(1, Relaxed);
                    }
                }
            });
        }
    });
    // The last round's short length is carried by no later insert.
    if m.len() == 2 * rounds {
        short.load(Relaxed)
    } else {
        short.load(Relaxed).max(1)
    }
}

#[test]
fn two_writers_inserting_at_once_leave_the_length_past_both() {
    let _alone = litmus::alone();
    let missed = advance_rounds(200_000, false);
    litmus::line(&format!("advance shared: 200000 rounds, {missed} missed"));
    assert_eq!(
        missed, 0,
        "rounds that left the length under both writers' entries"
    );
}

/// The same without the fence in `advance_shared` (`ADVANCE_BARE`): each
/// writer's store of its entry's head is a release store, which its acquiring
/// loads of the other's head may pass on x86-64, where both are plain moves,
/// and on aarch64 with RCpc, where the load is `ldapr`. On aarch64 without it
/// the store is `stlr` and the load `ldar`, which ARMv8 orders: four million
/// rounds of hosted ARM Linux showed no miss, and there the line is read and
/// nothing asked. Rounds until some show it, forty million at most
/// (`litmus::missed_of`): hosted Apple silicon shows it about once in a
/// million rounds (sixteen misses in the eighteen million rounds of fifteen
/// runs of this test, the longest wait 3,200,000 rounds and one run of
/// 4,000,000 with none, which a cap of twenty runs failed), where x86-64
/// shows ten or more in each run; forty million rounds there are about a
/// minute. Under qemu-user and the cover and tsan groups' instrumentation the
/// outcome is not asked for (`supdb_emulated`, `supdb_cover`, `supdb_tsan`),
/// and one run is all there is to do.
#[test]
fn two_writers_inserting_at_once_without_the_fence_can_leave_the_length_short() {
    let _alone = litmus::alone();
    let asked = !cfg!(any(supdb_emulated, supdb_cover, supdb_tsan));
    let most = if asked { 40_000_000 } else { 1 };
    let (ran, missed) = litmus::missed_of(most, |n| advance_rounds(n, true));
    litmus::line(&format!(
        "advance shared bare: {ran} rounds, {missed} missed"
    ));
    #[cfg(all(
        not(any(supdb_emulated, supdb_cover, supdb_tsan)),
        any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "rcpc")
        )
    ))]
    assert!(missed > 0, "the processors never showed the pair's outcome");
}

/// The slab's length waits at an entry claimed and not yet written,
/// whatever is written past it: one writer held between its claim and
/// its write while another makes the next entry, the length stays at
/// the held number, and reaches both once the held writer is through.
#[test]
fn the_length_waits_at_an_entry_claimed_and_not_written() {
    let m = table(64 << 20);
    let st = m.shared.as_deref().unwrap();
    let gate = std::sync::Arc::new(ClaimGate::default());
    std::thread::scope(|s| {
        let held = s.spawn(|| {
            CLAIM_GATE.with(|g| *g.borrow_mut() = Some(gate.clone()));
            let mut l = TableLocal::default();
            assert!(m
                .write_shared(
                    &mut l,
                    None,
                    m.hash(&key(1)),
                    &key(1),
                    SharedWrite::Put(b"held")
                )
                .unwrap());
        });
        let t = std::time::Instant::now();
        while st.claimed.load(Acquire) == 0 {
            assert!(t.elapsed().as_secs() < 60, "the held writer never claimed");
            std::thread::yield_now();
        }
        let mut l = TableLocal::default();
        assert!(m
            .write_shared(
                &mut l,
                None,
                m.hash(&key(2)),
                &key(2),
                SharedWrite::Put(b"free")
            )
            .unwrap());
        assert_eq!(head_value(&m, &key(2)), Some(Some(b"free".to_vec())));
        assert_eq!(
            m.len(),
            0,
            "the length passed an entry claimed and not written"
        );
        gate.open();
        held.join().unwrap();
    });
    assert_eq!(m.len(), 2);
    assert_eq!(head_value(&m, &key(1)), Some(Some(b"held".to_vec())));
}

/// What `walk` answers on a thread of its own, begun while a claim is held
/// at `gate`: the gate opens once the walk waits for the claimed entry, or
/// has ended without waiting for it.
fn beside_a_held_claim<T: Send>(gate: &ClaimGate, walk: impl FnOnce() -> T + Send) -> T {
    let waits = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|s| {
        let walked = s.spawn({
            let waits = waits.clone();
            move || {
                LENGTH_WAITS.with(|w| *w.borrow_mut() = Some(waits));
                walk()
            }
        });
        let t = std::time::Instant::now();
        while !waits.load(Relaxed) && !walked.is_finished() {
            assert!(
                t.elapsed().as_secs() < 60,
                "a walk that neither waits nor ends"
            );
            std::thread::yield_now();
        }
        gate.open();
        walked.join().unwrap()
    })
}

/// The length a walk takes covers every entry claimed before it began: with
/// one writer held between its claim and its entry, the length itself stops
/// below a second writer's entry, whose put has returned.
#[test]
fn a_walks_length_covers_a_put_that_returned_above_a_claim_in_flight() {
    let m = table(64 << 20);
    let st = m.shared.as_deref().unwrap();
    let gate = std::sync::Arc::new(ClaimGate::default());
    let put = |k: u64, v: &[u8]| {
        let mut l = TableLocal::default();
        m.write_shared(&mut l, None, m.hash(&key(k)), &key(k), SharedWrite::Put(v))
            .unwrap()
    };
    std::thread::scope(|s| {
        let _opens = OpensAtDrop(&gate);
        let held = s.spawn(|| {
            CLAIM_GATE.with(|g| *g.borrow_mut() = Some(gate.clone()));
            assert!(put(1, b"held"));
        });
        let t = std::time::Instant::now();
        while st.claimed.load(Acquire) == 0 {
            assert!(t.elapsed().as_secs() < 60, "the held writer never claimed");
            std::thread::yield_now();
        }
        assert!(put(2, b"free"));
        assert_eq!(m.len(), 0, "the length stops at the entry not written");
        assert_eq!(beside_a_held_claim(&gate, || m.len_written()), 2);
        held.join().unwrap();
    });
}

/// A handle's scan holds its own put, returned before the scan began, while
/// another handle's put of another key is held between its claim and its
/// entry: the scan ended at the entry not written, and every key above it
/// was missing from it.
#[test]
fn a_scan_holds_the_handles_own_put_beside_another_handles_claim() {
    own_put_beside_a_claim("first", false);
}

/// The same of a handle that has scanned before: the length its next scan
/// asks whether anything was written by is past the entry not written too,
/// or the scan answers from the keys it sorted before.
#[test]
fn a_later_scan_holds_the_handles_own_put_beside_another_handles_claim() {
    own_put_beside_a_claim("later", true);
}

fn own_put_beside_a_claim(name: &str, scanned: bool) {
    let dir = crate::scratch::path(&format!("own-put-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    let db = crate::db::Db::create(
        &dir,
        crate::Options {
            atomicity: crate::Atomicity::Write,
            shared_writers: true,
            sync: crate::SyncPolicy::Unlogged,
            scan_block_cache: false,
            upkeep: crate::db::Upkeep::Inline,
            direct_ingest: false,
            ..Default::default()
        },
    )
    .unwrap();
    let gate = std::sync::Arc::new(ClaimGate::default());
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    if scanned {
        assert!(b.put(b"before", b"0").unwrap());
        assert_eq!(b.scan(b"", usize::MAX, |_, _| {}).unwrap(), 1);
    }
    let keys = std::thread::scope(|s| {
        let _opens = OpensAtDrop(&gate);
        let held = s.spawn({
            let gate = gate.clone();
            move || {
                CLAIM_GATE.with(|g| *g.borrow_mut() = Some(gate));
                assert!(a.put(b"held", b"1").unwrap());
            }
        });
        let claimed = || {
            let _entered = db.entered();
            let st = db.mem().shared.as_deref().expect("a shared live table");
            st.claimed.load(Acquire)
        };
        let t = std::time::Instant::now();
        while claimed() == usize::from(scanned) {
            assert!(t.elapsed().as_secs() < 60, "the held writer never claimed");
            std::thread::yield_now();
        }
        assert!(b.put(b"own", b"2").unwrap());
        let keys = beside_a_held_claim(&gate, move || {
            let mut keys = Vec::new();
            b.scan(b"", usize::MAX, |k, _| keys.push(k.to_vec()))
                .unwrap();
            keys
        });
        held.join().unwrap();
        keys
    });
    assert!(
        keys.iter().any(|k| k == b"own"),
        "a scan without the put its own handle made before it: {keys:?}"
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The same where the entry not written is the table's first, under the older
/// names that share a table beside batches kept whole (`Options::respell`): a
/// read is held to the table's length as it began (`MemTable::committed_at`),
/// which is nothing there, and that is not the mark of a snapshot that leaves
/// the table out. What is put once a handle has scanned the table with nothing
/// in it is in its next scan as it is in its next point read: the handle's own,
/// read dirty or not, and another's under a snapshot, which in this shape bounds
/// no table of the handles'.
#[test]
fn a_scan_and_a_read_agree_beside_a_claim_of_the_tables_first_entry() {
    use crate::db::{Db, Isolation, Options, SyncPolicy, Upkeep};
    for isolation in [Isolation::Latest, Isolation::Dirty, Isolation::Snapshot] {
        let dir = crate::scratch::path(&format!("first-claim-{isolation:?}"));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Db::create(
            &dir,
            Options {
                sync: SyncPolicy::Explicit,
                held_frames: false,
                scan_block_cache: false,
                direct_ingest: false,
                upkeep: Upkeep::Inline,
                ..Options::default()
            },
        )
        .unwrap();
        let [a, b, r] = [(); 3].map(|()| db.reader().unwrap());
        assert!(!a.put(b"asks", b"").unwrap(), "premise: no table of theirs");
        db.commit().unwrap();
        let claimed = || {
            let _entered = db.entered();
            let st = db.mem().shared.as_deref().expect("a shared live table");
            st.claimed.load(Acquire)
        };
        assert_eq!(claimed(), 0, "premise: with nothing in it");
        r.set_isolation(isolation);
        let keys = |r: &crate::Reader| {
            let mut keys = Vec::new();
            r.scan(b"", usize::MAX, |k, _| keys.push(k.to_vec()))
                .unwrap();
            keys
        };
        assert!(keys(&r).is_empty(), "premise: scanned with nothing in it");
        let gate = std::sync::Arc::new(ClaimGate::default());
        let (read, scanned) = std::thread::scope(|s| {
            let _opens = OpensAtDrop(&gate);
            let held = s.spawn({
                let gate = gate.clone();
                move || {
                    CLAIM_GATE.with(|g| *g.borrow_mut() = Some(gate));
                    assert!(a.put(b"held", b"1").unwrap());
                }
            });
            let t = std::time::Instant::now();
            while claimed() == 0 {
                assert!(t.elapsed().as_secs() < 60, "the held writer never claimed");
                std::thread::yield_now();
            }
            // A handle that holds a snapshot writes nothing.
            let writes = if isolation == Isolation::Snapshot {
                &b
            } else {
                &r
            };
            assert!(writes.put(b"own", b"2").unwrap());
            let got = beside_a_held_claim(&gate, move || {
                let mut read = Vec::new();
                r.read_all(b"own", |v| read.push(v.to_vec())).unwrap();
                (read, keys(&r))
            });
            held.join().unwrap();
            got
        });
        assert_eq!(read, [b"2"], "{isolation:?}: a point read");
        assert_eq!(scanned, [&b"held"[..], b"own"], "{isolation:?}: a scan");
        drop((b, db));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A failure of the segment work that lands between a commit's own look
/// for one and the seal its look at the handles makes: the store takes each
/// write by itself, so the look goes on and has the table shared, the writes
/// since the last commit stand, read as they were, and the failure is the next
/// commit's to answer, once.
#[test]
fn a_failure_that_waits_stops_no_look_at_the_handles() {
    for (run, staged) in [(false, true), (false, false), (true, true), (true, false)] {
        let dir = crate::scratch::path(&format!("look-failure-{run}-{staged}"));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = crate::db::Db::create(
            &dir,
            crate::Options {
                atomicity: crate::Atomicity::Write,
                sync: crate::SyncPolicy::Unlogged,
                direct_ingest: run,
                ..Default::default()
            },
        )
        .unwrap();
        db.append(b"j", b"committed");
        db.commit().unwrap();
        assert_eq!(db.direct.is_some(), run, "premise");
        let r = db.reader().unwrap();
        assert!(!r.put(b"handle", b"v").unwrap(), "refused, and counted");
        if staged {
            db.append(b"k", b"x");
        }
        db.shared.put_maint_err(std::io::Error::other("a merge's"));
        {
            // Inside an operation, as the commit whose look it is.
            let _op = db.op();
            assert!(db.mem().shared.is_none(), "premise: the one writer's");
            db.share_look().expect("the look goes on");
            assert!(db.mem().shared.is_some(), "the handles' table");
        }
        assert_eq!(db.count(b"k").unwrap(), u64::from(staged));
        assert!(db.commit().is_err(), "answered once");
        db.commit().unwrap();
        assert_eq!(db.count(b"k").unwrap(), u64::from(staged));
        drop(r);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A commit that answers a failure of the segment work's holds the live table,
/// a run's or one of keys in no order, to a seal's size as any other commit does
/// where it drops none of the writes (`Db::look_behind_answer`): behind one in
/// every commit the table stood unsealed. What that look is refused itself is the
/// next commit's to answer, which looks again.
#[test]
fn a_commit_that_answers_a_failure_seals_a_table_that_is_due() {
    const SEAL: usize = 64 << 10;
    for run in [true, false] {
        let what = if run { "a run" } else { "keys in no order" };
        let dir = crate::scratch::path(&format!("answer-seals-{run}"));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = crate::db::Db::create(
            &dir,
            crate::Options {
                atomicity: crate::Atomicity::Write,
                sync: crate::SyncPolicy::Unlogged,
                direct_ingest: run,
                seal_bytes: SEAL,
                compact: false,
                ..Default::default()
            },
        )
        .unwrap();
        let mut n = 0u32;
        let key = |n: u32| match run {
            true => format!("k{n:08}"),
            false => format!("{:08x}", n.wrapping_mul(0x9e37_79b1)),
        };
        let mut batch = |db: &mut crate::db::Db| {
            for _ in 0..100 {
                db.append(key(n).as_bytes(), &[7; 100]);
                n += 1;
            }
        };
        batch(&mut db);
        db.commit().unwrap();
        assert_eq!(db.direct.is_some(), run, "{what}: premise");
        let one = db.live_table_bytes();
        let fails = |db: &crate::db::Db| {
            db.shared.put_maint_err(std::io::Error::other("a merge's"));
        };
        let mut most = 0;
        for _ in 0..40 {
            fails(&db);
            batch(&mut db);
            let e = db.commit().expect_err("a failure in every batch");
            assert!(e.to_string().contains("a merge's"), "{what}: {e}");
            most = most.max(db.live_table_bytes());
        }
        assert!(most < SEAL + 2 * one, "{what}: {most} bytes in the table");
        // A seal for each time it came due, and one for the rest.
        db.flush().unwrap();
        let pieces = db.levels().1;
        assert!((5..=8).contains(&pieces), "{what}: {pieces} seals");
        if !run {
            while db.live_table_bytes() < SEAL - one {
                batch(&mut db);
                db.commit().unwrap();
            }
            fails(&db);
            batch(&mut db);
            batch(&mut db);
            // The table behind the one the look seals.
            db.refuse_blocks(crate::db::BlockSite::IndexDoubling, 0, 1);
            let e = db.commit().expect_err("what waits");
            assert!(e.to_string().contains("a merge's"), "{e}");
            assert_eq!(db.blocks_refused(), 1, "premise: the look refused");
            assert!(db.live_table_bytes() >= SEAL, "premise: not sealed");
            let e = db.commit().expect_err("what the look met");
            assert!(!e.to_string().contains("a merge's"), "{e}");
            assert!(db.live_table_bytes() < SEAL, "sealed by that commit's look");
            db.commit().unwrap();
            // And the same of the table a handle waits for.
            let r = db.reader().unwrap();
            assert!(!r.put(b"a handle's", b"1").unwrap(), "premise: none yet");
            fails(&db);
            db.refuse_blocks(crate::db::BlockSite::Any, 0, u64::MAX);
            let e = db.commit().expect_err("what waits");
            assert!(e.to_string().contains("a merge's"), "{e}");
            assert!(db.blocks_refused() > 0, "premise: the look refused");
            db.refuse_blocks(crate::db::BlockSite::Any, 0, 0);
            assert!(!r.put(b"a handle's", b"1").unwrap(), "premise: none made");
            let e = db.commit().expect_err("what the look met");
            assert!(!e.to_string().contains("a merge's"), "{e}");
            assert!(r.put(b"a handle's", b"1").unwrap(), "that commit's look");
            db.commit().unwrap();
        }
        assert_eq!(db.count(key(0).as_bytes()).unwrap(), 1, "{what}");
        assert_eq!(db.count(key(4_000).as_bytes()).unwrap(), 1, "{what}");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// The same of a failure the store keeps, the seal queue's stop: the batch
/// its look dropped, of a run or of the log, is that commit's to answer,
/// and with nothing staged the commit has nothing to answer and is over.
/// A batch no step dropped is answered as well.
#[test]
fn a_kept_failure_met_by_the_look_is_this_commits_where_the_batch_went() {
    for (run, staged) in [(true, true), (true, false), (false, true), (false, false)] {
        let what = format!("run {run}, staged {staged}");
        let dir = crate::scratch::path(&format!("look-kept-{run}-{staged}"));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = crate::db::Db::create(
            &dir,
            crate::Options {
                atomicity: crate::Atomicity::Write,
                sync: crate::SyncPolicy::Unlogged,
                direct_ingest: run,
                ..Default::default()
            },
        )
        .unwrap();
        db.append(b"j", b"committed");
        db.commit().unwrap();
        assert_eq!(db.direct.is_some(), run, "{what}: premise");
        let r = db.reader().unwrap();
        assert!(!r.put(b"handle", b"v").unwrap(), "refused, and counted");
        if staged {
            db.append(b"k", b"x");
        }
        let e = std::io::Error::other("a seal's fsync");
        db.shared.wedge(crate::db::KEPT_SEAL, &e);
        let op = db.op();
        let e = db.share_look().unwrap_err();
        assert!(db.lost.is_some(), "{what}: premise: kept");
        let got = db.share_look_failed(e);
        assert_eq!(got.is_err(), staged, "{what}");
        assert!(got.unwrap_or(true), "{what}: the commit is over");
        drop(op);
        for _ in 0..2 {
            db.commit().expect_err("the kept failure");
        }
        assert_eq!(db.count(b"j").unwrap(), 1, "{what}");
        assert_eq!(db.count(b"k").unwrap(), u64::from(staged), "{what}: seen");
        drop(r);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A table that fills says so and refuses the put that found it full,
/// writing nothing of it: the key a refused put was to make is absent,
/// and a key a refused put was to rewrite keeps the value it had; the
/// slab's length reaches every entry claimed.
#[test]
fn a_full_shared_table_refuses_a_put_and_writes_nothing_of_it() {
    let m = table(1 << 20);
    let mut l = TableLocal::default();
    let v = [7u8; 200];
    let mut made = 0u64;
    while m
        .write_shared(
            &mut l,
            None,
            m.hash(&key(made)),
            &key(made),
            SharedWrite::Put(&v),
        )
        .unwrap()
    {
        made += 1;
        assert!(made < 1 << 20, "the table never filled");
    }
    assert!(m.full());
    assert_eq!(
        head_value(&m, &key(made)),
        None,
        "the refused key is absent"
    );
    // Refused again, and promptly: the refused insert left its word in the
    // slot it claimed, and a writer of the key waits for it only while the
    // table has room.
    assert!(!m
        .write_shared(
            &mut l,
            None,
            m.hash(&key(made)),
            &key(made),
            SharedWrite::Put(&v)
        )
        .unwrap());
    let w = [9u8; 200];
    assert!(!m
        .write_shared(&mut l, None, m.hash(&key(0)), &key(0), SharedWrite::Put(&w))
        .unwrap());
    assert_eq!(
        head_value(&m, &key(0)),
        Some(Some(v.to_vec())),
        "the old value stands"
    );
    let st = m.shared.as_deref().unwrap();
    assert_eq!(st.claimed.load(Acquire), made as usize);
    assert_eq!(m.len(), made as usize);
}

/// An insert refused after it claimed its slot breaks no other key's
/// probe: a writer steps past the claimed slot and makes its key at a later
/// one, the insert that claimed the slot then finds the table full, and the
/// other key reads. A write of the refused key is then answered as a full
/// table's, promptly, whether or not on a condition; and a writer that read
/// the slot vacant before the claim takes it for lost, where a slot vacant
/// again would let it make a second entry for a key that stands past it.
#[test]
fn an_insert_refused_past_its_slot_cuts_no_other_keys_probe() {
    const CAP: usize = 1 << 20;
    // A write that goes on asking a slot refused for good ends the process.
    let (_done, ended) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let waited = ended.recv_timeout(std::time::Duration::from_secs(20));
        if waited == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            // Not by `eprintln`, which the harness keeps.
            let said = b"watchdog: a write past a refused slot never ended\n";
            let _ = std::io::Write::write_all(&mut std::io::stderr(), said);
            std::process::exit(101);
        }
    });
    let m = std::sync::Arc::new(table(CAP));
    let mask = m.index().unwrap().mask;
    let home = |i: u64| slot_of(m.hash(&key(i)), mask);
    let ka = 0u64;
    let kb = (1..)
        .find(|&i| home(i) == home(ka) && m.hash(&key(i)) >> 32 != m.hash(&key(ka)) >> 32)
        .unwrap();
    let far = (1..)
        .find(|&i| home(i).abs_diff(home(ka)) > 64 && home(i) + 64 < mask)
        .unwrap();
    let put = |m: &MemTable, l: &mut TableLocal, k: u64, v: &[u8]| {
        m.write_shared(l, None, m.hash(&key(k)), &key(k), SharedWrite::Put(v))
            .unwrap()
    };
    // The other writer holds a stride with room in it, and the arena is
    // at its cap: the first writer, which holds none, finds no room.
    let mut lb = TableLocal::default();
    while lb.vals.end - lb.vals.at < 256 {
        assert!(put(&m, &mut lb, far, b"far"));
    }
    m.vals.shared_tail.fetch_max(CAP, Relaxed);
    m.keys.shared_tail.fetch_max(CAP, Relaxed);
    assert!(!m.full(), "nothing has found the table full");
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    {
        let (m, ran) = (m.clone(), ran.clone());
        SLOT_CLAIMED.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                assert!(put(&m, &mut lb, kb, b"b"), "the other writer has room");
                ran.set(true);
            }))
        });
    }
    let mut la = TableLocal::default();
    assert!(!put(&m, &mut la, ka, b"a"), "the insert is refused");
    assert!(ran.get(), "the other writer wrote inside the claim");
    assert!(m.full());
    assert_eq!(
        head_value(&m, &key(kb)),
        Some(Some(b"b".to_vec())),
        "the key past the refused slot"
    );
    assert_eq!(head_value(&m, &key(ka)), None, "the refused key");
    // Asked again, on a thread of its own so that a wait for the word ends
    // the test.
    let (tx, rx) = std::sync::mpsc::channel();
    let again = m.clone();
    std::thread::spawn(move || {
        let mut l = TableLocal::default();
        let full = !put(&again, &mut l, ka, b"a");
        let h = again.hash(&key(ka));
        let cond = again.write_shared_if(
            &mut l,
            None,
            h,
            &key(ka),
            SharedWrite::Put(b"a"),
            super::Expect::Newest(None),
        );
        let cond = matches!(cond, super::SharedIf::Done(crate::CondWrite::Full));
        let _ = tx.send((full, cond));
    });
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(20)),
        Ok((true, true)),
        "a write of the refused key, and one on a condition"
    );
    // The slot read vacant before the claim, by a writer slower than all of
    // that, which asked whether the table was full before it was.
    m.full.store(false, Relaxed);
    let h = m.hash(&key(kb));
    let slot = home(ka);
    assert!(
        matches!(
            m.insert_shared_if(&mut la, None, slot, h, &key(kb), SharedWrite::Put(b"2")),
            super::SharedInsert::Lost
        ),
        "a slot once claimed is never vacant again"
    );
}

/// A writer's own state of a table -- its reservation in the value
/// arena and the ranges it keeps for reuse -- is of that table and no
/// other: a table made where a freed one stood, at its address, is
/// written as a fresh table, and every key of it reads back what its
/// writes put. The state was keyed by the table's address, which a
/// freeze's seal frees and the next table can take: the threaded
/// writers' test met it one run in thirty, the writer reusing a range
/// of the old table in the new one and a chunk's raw `prev` landing on
/// a record's head. The two tables here stand in one allocation.
#[test]
fn a_writers_state_of_a_freed_table_is_not_taken_for_one_at_its_address() {
    as_records(|| {
        let rd = Readers::new(false);
        let mut l = TableLocal::default();
        let put = |m: &MemTable, l: &mut TableLocal, k: &[u8], v: &[u8]| {
            assert!(m
                .write_shared(l, Some(&rd), m.hash(k), k, SharedWrite::Put(v))
                .unwrap());
        };
        let mut room = Box::new(std::mem::MaybeUninit::<MemTable>::uninit());
        let a: &MemTable = room.write(shaped(64 << 20, true));
        let at = a as *const MemTable;
        for round in 0..4 * RECYCLE_BATCH {
            put(a, &mut l, &key((round % 8) as u64), &[round as u8; 100]);
        }
        assert!(l.kept > 0, "the writer keeps ranges of the first table");
        // SAFETY: written above, and nothing borrows it past here.
        unsafe { room.assume_init_drop() };
        let b: &MemTable = room.write(shaped(64 << 20, true));
        assert_eq!(
            b as *const MemTable, at,
            "the second table at the first's address"
        );
        for i in 0..64 {
            put(b, &mut l, &key(1000 + i), &[0xB0; 100]);
        }
        for i in 0..64 {
            assert_eq!(
                head_value(b, &key(1000 + i)),
                Some(Some(vec![0xB0; 100])),
                "key {i} of the second table"
            );
        }
        assert_eq!(l.kept, 0, "nothing of the first table kept for the second");
        // SAFETY: written above, and nothing borrows it past here.
        unsafe { room.assume_init_drop() };
    });
}

/// What a writer keeps for reuse follows the lengths it writes: past the
/// ranges it keeps the older go, so a length it comes to later is reused
/// however full of others the queues were, and a length with nothing left
/// is one no put looks past.
#[test]
fn a_writers_ranges_for_reuse_follow_the_lengths_it_writes() {
    let rd = Readers::new(false);
    let mut l = TableLocal::default();
    let mut off = 0;
    let mut retire = |l: &mut TableLocal, len: usize, n: usize| {
        for _ in 0..n {
            l.retire(off, len, &rd, 0);
            off += len;
        }
    };
    retire(&mut l, 124, RECYCLE_KEEP + 3 * RECYCLE_BATCH);
    assert!(l.kept <= RECYCLE_KEEP);
    retire(&mut l, 224, RECYCLE_BATCH);
    retire(&mut l, 224, RECYCLE_BATCH);
    assert!(l.reuse(224).is_some(), "the length the writer writes now");
    // The oldest went, and the newest stand.
    assert!(l.kept >= RECYCLE_KEEP / 2 - RECYCLE_BATCH);
    let first = l.reuse(124).unwrap() / 124;
    assert!(
        first >= RECYCLE_KEEP / 2,
        "range {first} is of the old half"
    );
    let mut l = TableLocal::default();
    for len in 1..=5000 {
        retire(&mut l, len, RECYCLE_BATCH);
        let mut n = 0;
        while l.reuse(len).is_some() {
            n += 1;
        }
        assert_eq!(n, RECYCLE_BATCH, "length {len}");
        assert!(
            l.kept == 0 && l.more.is_empty() && l.ready.len() <= RECYCLE_LENGTHS,
            "a queue of nothing stands"
        );
    }
    // A length that came past the first ones keeps to one queue once one of
    // theirs is spent, and a new length takes the spent one's place.
    let mut l = TableLocal::default();
    let late = RECYCLE_LENGTHS + 1;
    for len in 1..=late {
        retire(&mut l, len, RECYCLE_BATCH);
    }
    assert_eq!(l.more.len(), 1, "the premise");
    while l.reuse(1).is_some() {}
    retire(&mut l, late, RECYCLE_BATCH);
    retire(&mut l, late + 1, RECYCLE_BATCH);
    assert_eq!(l.more.len(), 1);
    for (len, n) in [(late, 2 * RECYCLE_BATCH), (late + 1, RECYCLE_BATCH)] {
        assert_eq!(
            std::iter::from_fn(|| l.reuse(len)).count(),
            n,
            "length {len}"
        );
    }
    let mut l = TableLocal::default();
    // Lengths of few ranges each, past the bound: the queues stay of those
    // the last batches gave.
    for len in 1..=5 * RECYCLE_KEEP {
        retire(&mut l, len, 1);
        assert!(l.kept <= RECYCLE_KEEP && l.more.len() <= l.kept);
        assert!(l.ready.len() <= RECYCLE_LENGTHS);
    }
    let held = |l: &TableLocal| -> usize {
        let first: usize = l.ready.iter().map(|(_, q)| q.len()).sum();
        first + l.more.values().map(|q| q.len()).sum::<usize>()
    };
    assert_eq!(held(&l), l.kept);
    // Every length past the first gives back what it holds.
    retire(&mut l, 1, 2 * RECYCLE_BATCH);
    let lens: Vec<(usize, usize)> = l.more.iter().map(|(&n, q)| (n, q.len())).collect();
    assert!(lens.len() > RECYCLE_LENGTHS, "the premise");
    for (len, n) in lens {
        for _ in 0..n {
            assert!(l.reuse(len).is_some(), "length {len}");
        }
        assert!(l.reuse(len).is_none(), "length {len}, spent");
    }
    assert!(l.more.is_empty());
    assert_eq!(held(&l), l.kept);
}

/// A table whose writer's values change length goes on reusing: it stops
/// growing at the new length as it had at the old.
#[test]
fn a_table_whose_values_change_length_stops_growing_again() {
    let m = rewriting(64 << 20);
    let rd = Readers::new(false);
    let mut l = TableLocal::default();
    let mut round = |keys: u32, len: usize| {
        for i in 0..keys {
            let (k, v) = (i.to_be_bytes(), vec![b'v'; len]);
            assert!(m
                .write_shared(&mut l, Some(&rd), m.hash(&k), &k, SharedWrite::Put(&v))
                .unwrap());
        }
        m.vals.shared_used()
    };
    // More keys than the writer keeps ranges, each value's length unlike
    // the one it replaces, so that no put rewrites in place.
    for _ in 0..2 {
        round(RECYCLE_KEEP as u32 + 1000, 100);
        round(RECYCLE_KEEP as u32 + 1000, 101);
    }
    for _ in 0..4 {
        round(500, 200);
        round(500, 201);
    }
    let used = round(500, 200);
    for _ in 0..8 {
        round(500, 201);
        round(500, 200);
    }
    assert_eq!(m.vals.shared_used(), used, "the new lengths reuse nothing");
}

/// A writer's puts over one key reuse the bytes of the puts they
/// replace once no reader can hold them:
/// with nothing pinned the table stops growing after its first
/// batches, every read the last put whole. A reader pinned meanwhile
/// keeps the bytes it read as it read them, while the table grows beside
/// it; once it has gone, the writer reuses again.
#[test]
fn a_put_reuses_what_it_replaced_once_no_reader_can_hold_it() {
    let m = shaped(64 << 20, true);
    let rd = Readers::new(false);
    let mut l = TableLocal::default();
    let k = key(1);
    let put = |l: &mut TableLocal, b: usize| {
        let v = [b as u8; 100];
        assert!(m
            .write_shared(l, Some(&rd), m.hash(&k), &k, SharedWrite::Put(&v))
            .unwrap());
    };
    for i in 0..4 * RECYCLE_BATCH {
        put(&mut l, i);
    }
    let grown = m.vals.shared_used();
    for i in 0..64 * RECYCLE_BATCH {
        put(&mut l, i);
    }
    assert_eq!(
        m.vals.shared_used(),
        grown,
        "puts over one key grew the table, nothing pinned"
    );
    assert_eq!(
        head_value(&m, &k),
        Some(Some(vec![(64 * RECYCLE_BATCH - 1) as u8; 100]))
    );
    assert_eq!(
        chain_len(&m, &k),
        2,
        "a put's tombstone over nothing, and its value"
    );
    let slot = rd.claim().unwrap();
    rd.pin(slot);
    let (_, e) = m.probe_entry(m.hash(&k), &k).unwrap();
    let held = m.value_at(MemTable::head(e) as usize);
    let copy = held.to_vec();
    for i in 0..64 * RECYCLE_BATCH {
        put(&mut l, i + 7);
    }
    assert_eq!(
        held,
        copy.as_slice(),
        "the bytes a pinned reader held were written again"
    );
    assert!(
        m.vals.shared_used() > grown,
        "the writer reused past a pinned reader"
    );
    rd.unpin(slot);
    for i in 0..4 * RECYCLE_BATCH {
        put(&mut l, i);
    }
    let back = m.vals.shared_used();
    for i in 0..64 * RECYCLE_BATCH {
        put(&mut l, i);
    }
    assert_eq!(
        m.vals.shared_used(),
        back,
        "the reader gone, the writer reused nothing"
    );
    rd.release(slot);
}

/// Writers on threads put and delete a few keys over and over beside
/// readers that pin for each read, as a handle does: no read sees a
/// value that is not one put's whole, each value a run of one byte.
/// What the table grows by here is the readers' business -- a reader
/// held off its core while pinned holds every writer's reuse back with
/// it, 0.2 to 9 MB over these puts by the readers' count, and 20 to 32
/// with the other tests' threads on the same cores -- so the bound is
/// the next test's, with no reader.
#[test]
fn writers_reuse_beside_pinned_readers_and_no_read_is_torn() {
    writers_over_few_keys(2);
}

/// The same writers with no reader pinned at all: each reuses ranges
/// the others replaced, and the table holds at a few strides a writer
/// where every put appended would take fifty-six megabytes.
#[test]
fn writers_on_threads_reuse_one_anothers_ranges() {
    let used = writers_over_few_keys(0);
    assert!(
        used < 1 << 20,
        "{used} bytes for the writers' puts over a few keys"
    );
}

/// Three writers' puts and deletes over 64 keys beside `readers`
/// readers, each read whole, the writers waiting for the readers at
/// every stretch of their puts (`Beside`); the value arena's bytes
/// after.
fn writers_over_few_keys(readers: usize) -> usize {
    const KEYS: u64 = 64;
    const PUTS: u64 = 150_000;
    const WRITERS: u64 = 3;
    const STRETCH: u64 = 4096;
    let m = shaped(256 << 20, true);
    let rd = Readers::new(false);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let beside = Beside::new(readers);
    let uniform = |v: &[u8]| v.iter().all(|&b| b == v[0]);
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..readers)
            .map(|r| {
                let (m, rd, stop, beside) = (&m, &rd, &stop, &beside);
                s.spawn(move || {
                    let _reading = beside.reader(r, stop);
                    let slot = rd.claim().unwrap();
                    let mut seen = 0u64;
                    while !stop.load(Relaxed) {
                        for i in 0..KEYS {
                            rd.pin(slot);
                            if let Some(Some(v)) = head_value(m, &key(i)) {
                                assert!(uniform(&v) && v.len() == 100, "a value torn by a reuse");
                                seen += 1;
                            }
                            rd.unpin(slot);
                        }
                        beside.read(r, seen);
                    }
                    rd.release(slot);
                    seen
                })
            })
            .collect();
        let writers: Vec<_> = (0..WRITERS)
            .map(|w| {
                let (m, rd, beside) = (&m, &rd, &beside);
                s.spawn(move || {
                    let mut l = TableLocal::default();
                    for n in 0..PUTS {
                        let k = key((n * 7 + w) % KEYS);
                        let v = [(1 + (n + w) % 250) as u8; 100];
                        let op = if n % 97 == 0 {
                            SharedWrite::Delete
                        } else {
                            SharedWrite::Put(&v)
                        };
                        assert!(
                            m.write_shared(&mut l, Some(rd), m.hash(&k), &k, op)
                                .unwrap(),
                            "the table filled"
                        );
                        if (n + 1).is_multiple_of(STRETCH) {
                            beside.through();
                        }
                    }
                })
            })
            .collect();
        let done: Vec<_> = writers.into_iter().map(|h| h.join()).collect();
        stop.store(true, Relaxed);
        let reads: Vec<_> = readers.into_iter().map(|h| h.join()).collect();
        for d in done {
            if let Err(p) = d {
                std::panic::resume_unwind(p);
            }
        }
        for r in reads {
            match r {
                Ok(n) => assert!(
                    n >= PUTS / STRETCH,
                    "a reader read {n} times, and not once more at each of a writer's waits"
                ),
                Err(p) => std::panic::resume_unwind(p),
            }
        }
    });
    m.vals.shared_used()
}

/// A put of a value of the length its key's value has, over a chain one
/// put made, overwrites the value where it lies: the arena grows by
/// nothing, the head stays, and the copy under the record's lock reads
/// the new value. A put of another length lays its value down; a put of
/// that length after it overwrites that one.
#[test]
fn a_put_of_its_length_overwrites_in_place_and_the_copy_reads_it() {
    let m = rewriting(64 << 20);
    let mut l = TableLocal::default();
    let k = key(1);
    let put = |l: &mut TableLocal, v: &[u8]| {
        assert!(m
            .write_shared(l, None, m.hash(&k), &k, SharedWrite::Put(v))
            .unwrap());
    };
    put(&mut l, &[1u8; 100]);
    let (_, e) = m.probe_entry(m.hash(&k), &k).unwrap();
    let (head, used) = (MemTable::head(e), m.vals.shared_used());
    for b in 2..200u8 {
        put(&mut l, &[b; 100]);
    }
    let (_, e) = m.probe_entry(m.hash(&k), &k).unwrap();
    assert_eq!(MemTable::head(e), head, "an overwrite moved the head");
    assert_eq!(m.vals.shared_used(), used, "an overwrite laid bytes down");
    assert_eq!(copied(&m, &k), Some((vec![vec![199u8; 100]], true)));
    put(&mut l, &[7u8; 60]);
    let (_, e) = m.probe_entry(m.hash(&k), &k).unwrap();
    let moved = MemTable::head(e);
    assert_ne!(moved, head, "a put of another length laid its value down");
    put(&mut l, &[8u8; 60]);
    let (_, e) = m.probe_entry(m.hash(&k), &k).unwrap();
    assert_eq!(
        MemTable::head(e),
        moved,
        "the put of its length overwrote it"
    );
    assert_eq!(copied(&m, &k), Some((vec![vec![8u8; 60]], true)));
}

/// Writers on threads overwrite a few keys in place, over and over,
/// while readers copy them under their records' locks: no copy is a
/// value that is not one put's whole, each a run of one byte, which a
/// copy that kept bytes a writer was writing would show. The writers
/// wait for the readers at every stretch of their puts (`Beside`).
#[test]
fn readers_copy_values_writers_overwrite_and_no_copy_is_torn() {
    const KEYS: u64 = 16;
    const PUTS: u64 = 200_000;
    const STRETCH: u64 = 4096;
    let m = rewriting(64 << 20);
    {
        let mut l = TableLocal::default();
        for i in 0..KEYS {
            let k = key(i);
            assert!(m
                .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(&[1u8; 256]))
                .unwrap());
        }
    }
    let stop = std::sync::atomic::AtomicBool::new(false);
    let beside = Beside::new(2);
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..2)
            .map(|r| {
                let (m, stop, beside) = (&m, &stop, &beside);
                s.spawn(move || {
                    let _reading = beside.reader(r, stop);
                    let mut seen = 0u64;
                    while !stop.load(Relaxed) {
                        for i in 0..KEYS {
                            let (vs, tomb) = copied(m, &key(i)).unwrap();
                            assert!(tomb && vs.len() == 1, "key {i}: {} values", vs.len());
                            let v = &vs[0];
                            assert!(
                                v.len() == 256 && v.iter().all(|&b| b == v[0]),
                                "a value torn by an overwrite"
                            );
                            seen += 1;
                        }
                        beside.read(r, seen);
                    }
                    seen
                })
            })
            .collect();
        let writers: Vec<_> = (0..2u64)
            .map(|w| {
                let (m, beside) = (&m, &beside);
                s.spawn(move || {
                    let mut l = TableLocal::default();
                    for n in 0..PUTS {
                        let k = key((n + w) % KEYS);
                        let v = [(2 + (n * 2 + w) % 250) as u8; 256];
                        assert!(m
                            .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(&v))
                            .unwrap());
                        if (n + 1).is_multiple_of(STRETCH) {
                            beside.through();
                        }
                    }
                })
            })
            .collect();
        let done: Vec<_> = writers.into_iter().map(|h| h.join()).collect();
        stop.store(true, Relaxed);
        let reads: Vec<_> = readers.into_iter().map(|h| h.join()).collect();
        for d in done {
            if let Err(p) = d {
                std::panic::resume_unwind(p);
            }
        }
        for r in reads {
            match r {
                Ok(n) => assert!(
                    n >= PUTS / STRETCH,
                    "a reader read {n} times, and not once more at each of a writer's waits"
                ),
                Err(p) => std::panic::resume_unwind(p),
            }
        }
    });
}

/// A table of records that does not rewrite, read as a frozen table is.
fn records_kept(cap: usize) -> MemTable {
    MemTable::new_shared(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        cap,
        0,
        true,
        true,
        true,
        false,
        false,
        true,
    )
    .unwrap()
}

/// The lean read of `k`: what it came to, and the values it gave.
fn lean(m: &MemTable, k: &[u8]) -> (&'static str, Vec<Vec<u8>>) {
    let mut got = Vec::new();
    // The frame, and room past it: a read that ran past its frame answers with
    // what it copied there, and not by what it wrote over.
    let mut buf: [super::LeanFrame; 2] = [[std::mem::MaybeUninit::uninit(); LEAN_COPY]; 2];
    let r = m.lean_read(m.hash(k), k, &mut buf[0], &mut |v: &[u8]| {
        got.push(v.to_vec())
    });
    let r = match r {
        LeanRead::Above(len) => {
            assert_eq!(got.len(), 0, "left for the caller to give");
            // SAFETY: the bytes the read wrote.
            let v = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, len) };
            got.push(v.to_vec());
            "above"
        }
        LeanRead::Done(n) => {
            assert_eq!(n as usize, got.len(), "a count of the values it gave");
            "done"
        }
        LeanRead::Absent => "absent",
        LeanRead::General => "general",
    };
    (r, got)
}

/// The lock word of `k`'s record.
fn lock_of(m: &MemTable, k: &[u8]) -> u32 {
    let (r, p) = m.lean_find(m.hash(k), k, false).unwrap().unwrap();
    m.lean_words(r, p).0.load(Acquire)
}

/// The lean read ends a key's read where the live table's chain is one
/// put's -- its one value -- or one delete's -- none -- in a table that
/// rewrites and in one that does not. One append's value over nothing it
/// leaves in the frame, to be given after the older sources'. Every other
/// chain, and every key it has no record of, it leaves to the layered read:
/// values appended with no tombstone under them, a put with an append over it,
/// an append longer than the frame, and in a table that rewrites, a put longer
/// than it.
#[test]
fn a_lean_read_ends_a_read_of_one_put_or_one_delete_and_leaves_the_rest() {
    for m in [rewriting(64 << 20), records_kept(64 << 20)] {
        let rewrites = m.rewrites;
        let mut l = TableLocal::default();
        let w = |l: &mut TableLocal, i: u64, w: SharedWrite<'_>| {
            let k = key(i);
            assert!(m.write_shared(l, None, m.hash(&k), &k, w).unwrap());
        };
        w(&mut l, 1, SharedWrite::Put(&[1u8; 100]));
        w(&mut l, 2, SharedWrite::Put(&[2u8; 100]));
        w(&mut l, 2, SharedWrite::Delete);
        w(&mut l, 3, SharedWrite::Append(b"a"));
        w(&mut l, 3, SharedWrite::Append(b"b"));
        w(&mut l, 5, SharedWrite::Put(&[5u8; 100]));
        w(&mut l, 5, SharedWrite::Put(&[6u8; 60]));
        w(&mut l, 6, SharedWrite::Put(b"p"));
        w(&mut l, 6, SharedWrite::Append(b"q"));
        let long = vec![7u8; LEAN_COPY + 1];
        w(&mut l, 7, SharedWrite::Put(&long));
        w(&mut l, 8, SharedWrite::Append(b"alone"));
        w(&mut l, 9, SharedWrite::Append(&long));
        assert_eq!(lean(&m, &key(1)), ("done", vec![vec![1u8; 100]]));
        assert_eq!(lean(&m, &key(2)), ("done", vec![]));
        assert_eq!(lean(&m, &key(3)), ("general", vec![]));
        assert_eq!(lean(&m, &key(4)), ("absent", vec![]));
        assert_eq!(lean(&m, &key(5)), ("done", vec![vec![6u8; 60]]));
        assert_eq!(lean(&m, &key(6)), ("general", vec![]));
        assert_eq!(lean(&m, &key(8)), ("above", vec![b"alone".to_vec()]));
        assert_eq!(lean(&m, &key(9)), ("general", vec![]));
        if rewrites {
            assert_eq!(lean(&m, &key(7)), ("general", vec![]));
        } else {
            assert_eq!(lean(&m, &key(7)), ("done", vec![long.clone()]));
        }
    }
}

/// A lean read whose copy an overwrite lands beside -- between its copy
/// and its second reading of the record's lock -- reads again, and gives
/// the value the overwrite left, once: a read that kept its first copy
/// would give bytes a writer may have been writing.
#[test]
fn a_lean_read_whose_copy_meets_an_overwrite_reads_again() {
    let m: &'static MemTable = Box::leak(Box::new(rewriting(1 << 20)));
    let k = key(1);
    let mut l = TableLocal::default();
    assert!(m
        .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(&[1u8; 100]))
        .unwrap());
    LEAN_COPIED.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            let mut l = TableLocal::default();
            assert_eq!(
                m.lean_overwrite(&mut l, m.hash(&k), &k, &[2u8; 100], None),
                LeanWrite::Done
            );
        }))
    });
    assert_eq!(lean(m, &k), ("done", vec![vec![2u8; 100]]));
    assert!(
        LEAN_COPIED.with(|h| h.borrow().is_none()),
        "the overwrite ran"
    );
}

/// A read whose every copy a put of its key lands beside: past `READ_TRIES`
/// of them it takes the record's lock for one more, as a reader, which is
/// whole and of the last put, and gives the lock's word back as that put left
/// it, by the lean read and by the layered one for a value past the lean read's
/// frame. A copy no put goes over where it lies -- of values appended, or of
/// a put's under an append -- is whole whatever the lock says, and made once.
#[test]
fn a_read_whose_every_copy_meets_a_put_ends_under_the_records_lock() {
    let m: &'static MemTable = Box::leak(Box::new(rewriting(8 << 20)));
    let write = move |k: &[u8], w: SharedWrite<'_>| {
        let mut l = TableLocal::default();
        assert!(m.write_shared(&mut l, None, m.hash(k), k, w).unwrap());
    };
    for (i, len) in [0, 1, 100, LEAN_COPY, LEAN_COPY + 1, 5000]
        .into_iter()
        .enumerate()
    {
        let k = key(i as u64);
        write(&k, SharedWrite::Put(&vec![0u8; len]));
        let before = lock_of(m, &k);
        let n = beside_every_copy(move |n| {
            let mut l = TableLocal::default();
            let v = vec![n as u8; len];
            let done = m.lean_overwrite(&mut l, m.hash(&k), &k, &v, None);
            assert_eq!(done, LeanWrite::Done, "premise: written where it lies");
        });
        let under = std::rc::Rc::new(std::cell::Cell::new(None));
        let word = under.clone();
        let look = move || word.set(Some(lock_of(m, &k)));
        HELD_COPIED.with(|h| *h.borrow_mut() = Some(Box::new(look)));
        let (got, whole) = match len <= LEAN_COPY {
            true => (lean(m, &k).1, true),
            false => copied(m, &k).unwrap(),
        };
        let copies = copies_so_far(&n);
        assert_eq!(copies, READ_TRIES, "{len} bytes: the copies thrown away");
        assert_eq!(
            got,
            [vec![copies as u8; len]],
            "{len} bytes: the last put's"
        );
        assert!(whole, "{len} bytes: a put's chain");
        let left = before + copies * LOCK_STEP;
        assert_eq!(
            under.get(),
            Some(left + HeldBy::Reader as u32),
            "{len} bytes: the lock a reader's for the last copy"
        );
        assert_eq!(
            lock_of(m, &k),
            left,
            "{len} bytes: the lock as the last put left it"
        );
    }
    // One value appended, and two; and one put's under an append.
    for (i, values) in [(100, &[b"a"][..]), (101, &[b"a", b"b"])] {
        let k = key(i);
        for v in values {
            write(&k, SharedWrite::Append(*v));
        }
        let n = beside_every_copy(move |_| write(&k, SharedWrite::Append(b"c")));
        let (got, whole) = copied(m, &k).unwrap();
        let what = format!("{} appended", values.len());
        assert_eq!(copies_so_far(&n), 1, "{what}: its copies");
        assert_eq!(got, values, "{what}: as its first copy found it");
        assert!(!whole, "{what}: no tombstone ends it");
    }
    let resized = key(102);
    write(&resized, SharedWrite::Put(&[0u8; 100]));
    write(&resized, SharedWrite::Append(&[1u8; 100]));
    let n = beside_every_copy(move |n| {
        write(&resized, SharedWrite::Put(&vec![n as u8; 100 + n as usize]));
        write(&resized, SharedWrite::Append(b"on"));
    });
    let (got, whole) = copied(m, &resized).unwrap();
    assert_eq!(copies_so_far(&n), 1, "a value's under an append");
    assert_eq!(got, [[0u8; 100], [1u8; 100]], "as its first copy found it");
    assert!(whole);
}

/// What a lean read past its first look makes of each chain is what a first
/// look does: one append's value over nothing is left in the frame for the
/// caller, a delete's chain ends the read with none, and a value past the
/// frame, an append's or a put's, is the layered read's. The second look is had
/// by a writer's hold the first one meets, and for a put's value, whose copy
/// the hold would keep waiting, by the put that lands beside the first copy.
#[test]
fn a_lean_reads_second_look_makes_of_each_chain_what_its_first_does() {
    let m: &'static MemTable = Box::leak(Box::new(rewriting(8 << 20)));
    let write = move |k: &[u8], w: SharedWrite<'_>| {
        let mut l = TableLocal::default();
        assert!(m.write_shared(&mut l, None, m.hash(k), k, w).unwrap());
    };
    let long = [7u8; LEAN_COPY + 1];
    for (i, w, first) in [
        (
            1,
            SharedWrite::Append(b"alone"),
            ("above", vec![b"alone".to_vec()]),
        ),
        (2, SharedWrite::Append(&long), ("general", vec![])),
        (3, SharedWrite::Delete, ("done", vec![])),
    ] {
        let k = key(i);
        write(&k, w);
        assert_eq!(lean(m, &k), first, "key {i}: a first look");
        let what = format!("key {i}: a second look");
        let (met, second) = beside_a_hold(&what, m, &k, HeldBy::Writer, || lean(m, &k));
        assert_eq!(second, first, "{what}");
        let looked = (met.waited, met.looks);
        assert_eq!(
            looked,
            (false, u64::from(1 + LOCK_LOOKS)),
            "premise, {what}"
        );
    }
    let k = key(4);
    write(&k, SharedWrite::Put(b"short"));
    let n = beside_every_copy(move |n| {
        if n == 1 {
            write(&k, SharedWrite::Put(&long));
        }
    });
    let second = lean(m, &k);
    assert_eq!(copies_so_far(&n), 2, "premise: a look past the put");
    assert_eq!(second, ("general", vec![]), "a put's value past the frame");
}

/// The lock of `k`'s writers held until this is dropped, a failed test's
/// unwinding included, so that no thread waits for it past the test.
struct HeldLock(&'static AtomicU32, u32);

impl HeldLock {
    /// Held as a write or a read holds it, by what `by` says. Asked for until it
    /// is, since the engine's one try may fail where nobody holds the lock.
    fn of(m: &'static MemTable, k: &[u8], by: HeldBy) -> HeldLock {
        let lock = lock_at(m, k);
        let free = lock.load(Acquire);
        assert_eq!(free & LOCK_HELD, 0, "premise: a lock nobody holds");
        let mut took = None;
        litmus::until(|| {
            took = super::shared_try(lock, by);
            took.is_some()
        });
        assert_eq!(took, Some(free), "premise: taken as it was found");
        HeldLock(lock, free)
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        super::shared_unlock(self.0, self.1);
    }
}

/// Where the table counts the threads that wait for the lock of `k`'s writers.
fn waits_at<'t>(m: &'t MemTable, k: &[u8]) -> &'t AtomicU32 {
    m.shared.as_deref().unwrap().asked.of(lock_at(m, k))
}

/// The threads the table counts waiting for the lock of `k`'s writers.
fn asked(m: &MemTable, k: &[u8]) -> u32 {
    waits_at(m, k).load(Acquire)
}

/// What a read or a write beside a hold of its key's lock met (`beside_a_hold`).
#[derive(Debug, PartialEq)]
struct Met {
    /// It waited for the lock, where otherwise it ended while the hold stood.
    waited: bool,
    /// A read's copies with the lock not its own, and its looks that found the
    /// lock held.
    copies: u32,
    looks: u64,
    /// The lock's word under a read's copy with the lock its own.
    under: Option<u32>,
}

/// `work` on `k` on a thread of its own beside a hold of the key's lock, which
/// stands until the work ends, waits for the lock (`MemTable::wait_key`), or
/// looks at it past any bound: what it met, and its answer. The word is the
/// holder's as long as the hold stands, and the table counts the thread among
/// those who wait for the lock while it does and no longer.
fn beside_a_hold<T: Send>(
    what: &str,
    m: &'static MemTable,
    k: &[u8],
    by: HeldBy,
    work: impl FnOnce() -> T + Send,
) -> (Met, T) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Release};
    let looks = std::sync::Arc::new(AtomicU64::new(0));
    let waits = std::sync::Arc::new(AtomicBool::new(false));
    std::thread::scope(|s| {
        let held = HeldLock::of(m, k, by);
        let (lock, free) = (held.0, held.1);
        let (count, wait) = (looks.clone(), waits.clone());
        let work = s.spawn(move || {
            super::STRIPE_WAITS.with(|w| *w.borrow_mut() = Some(count));
            let asks = move || wait.store(true, Release);
            LOCK_ASKED.with(|h| *h.borrow_mut() = Some(Box::new(asks)));
            let under = std::rc::Rc::new(std::cell::Cell::new(None));
            let word = under.clone();
            let look = move || word.set(Some(lock.load(Acquire)));
            HELD_COPIED.with(|h| *h.borrow_mut() = Some(Box::new(look)));
            let n = beside_every_copy(|_| ());
            let got = work();
            (copies_so_far(&n), under.get(), got)
        });
        let looked = || looks.load(Acquire) > 1 << 20;
        litmus::until(|| waits.load(Acquire) || work.is_finished() || looked());
        let (waited, ended) = (waits.load(Acquire), work.is_finished());
        let (word, counted) = (lock.load(Acquire), asked(m, k));
        drop(held);
        let (copies, under, got) = work.join().unwrap();
        assert_ne!(waited, ended, "{what}: it waited, or ended under the hold");
        assert_eq!(word, free + by as u32, "{what}: the word under the hold");
        assert_eq!(counted, u32::from(waited), "{what}: counted as it waited");
        assert_eq!(asked(m, k), 0, "{what}: nobody waits now");
        let met = Met {
            waited,
            copies,
            looks: looks.load(Acquire),
            under,
        };
        (met, got)
    })
}

/// A read of a value whose lock a write holds on to looks at the lock so many
/// times for each of its copies and no more (`LOCK_LOOKS`), and then waits for
/// it among those the table counts, by the lean read and by the layered one;
/// given back, the lock is the read's for its last copy, and its word stands as
/// the holder left it. Where another read holds it, under which no byte is
/// written, the read keeps its first copy, past the first look, and ends while
/// the lock is held; and so, whoever holds it, does a read of values appended,
/// which no write goes over where they lie.
#[test]
fn a_read_of_a_value_whose_lock_is_held_on_to_asks_for_it_after_so_many_looks() {
    let m: &'static MemTable = Box::leak(Box::new(rewriting(8 << 20)));
    for (i, len, puts) in [(1, LEAN_COPY, 1), (2, LEAN_COPY + 1, 1), (3, 100, 0)] {
        let (k, v) = (key(i), vec![i as u8; len]);
        let mut l = TableLocal::default();
        let mut write = |w: SharedWrite<'_>| {
            assert!(m.write_shared(&mut l, None, m.hash(&k), &k, w).unwrap());
        };
        let values = match puts {
            1 => {
                write(SharedWrite::Put(&v));
                vec![v.clone()]
            }
            _ => {
                write(SharedWrite::Append(&v));
                write(SharedWrite::Append(b"on"));
                vec![v.clone(), b"on".to_vec()]
            }
        };
        let before = lock_of(m, &k);
        for by in [HeldBy::Writer, HeldBy::Reader] {
            let what = format!("{len} bytes, {puts} puts, held by a {by:?}");
            let read = || match puts == 1 && len <= LEAN_COPY {
                true => lean(m, &k).1,
                false => copied(m, &k).unwrap().0,
            };
            let (met, got) = beside_a_hold(&what, m, &k, by, read);
            // The copies, and the looks of each past the first look's one.
            let waited = by == HeldBy::Writer && puts == 1;
            let (copies, looks) = match (by, puts) {
                (HeldBy::Reader, _) => (1, 0),
                (HeldBy::Writer, 1) => (READ_TRIES - 1, (READ_TRIES - 1) * LOCK_LOOKS),
                (HeldBy::Writer, _) => (1, LOCK_LOOKS),
            };
            let want = Met {
                waited,
                copies,
                looks: u64::from(1 + looks),
                under: waited.then_some(before + HeldBy::Reader as u32),
            };
            assert_eq!(met, want, "{what}");
            assert_eq!(got, values, "{what}");
            assert_eq!(lock_of(m, &k), before, "{what}: the word as it was");
        }
    }
}

/// Each of a copy's two readings of its lock, past the first look, takes
/// another read's hold for none by itself, and a write's for one: a copy begun
/// beside a hold that is given back before it ends, or ended beside one taken
/// since it began, is kept where a read holds the lock, and where a write does
/// the copy is made again, the last time beside nobody.
#[test]
fn a_copy_begun_or_ended_beside_a_hold_is_kept_where_a_read_holds_the_lock() {
    let m: &'static MemTable = Box::leak(Box::new(rewriting(8 << 20)));
    for (i, len) in [(1, LEAN_COPY), (2, LEAN_COPY + 1)] {
        let k = key(i);
        let put = move |byte: u8| {
            let mut l = TableLocal::default();
            let w = vec![byte; len];
            let w = SharedWrite::Put(&w);
            assert!(m.write_shared(&mut l, None, m.hash(&k), &k, w).unwrap());
        };
        let read = || match len <= LEAN_COPY {
            true => lean(m, &k).1,
            false => copied(m, &k).unwrap().0,
        };
        for (by, begun, ended) in [(HeldBy::Reader, 1, 2), (HeldBy::Writer, 2, READ_TRIES)] {
            let what = format!("{len} bytes, held by a {by:?}");
            put(1);
            let hold = std::cell::RefCell::new(Some(HeldLock::of(m, &k, by)));
            let hold = std::rc::Rc::new(hold);
            let ends = hold.clone();
            let n = beside_every_copy(move |_| drop(ends.take()));
            let got = read();
            assert_eq!(copies_so_far(&n), begun, "{what} as it began");
            assert_eq!(got, [vec![1; len]], "{what} as it began");
            let begins = hold.clone();
            let n = beside_every_copy(move |n| match n {
                // The first look's, which the put has thrown away.
                1 => put(2),
                2 => *begins.borrow_mut() = Some(HeldLock::of(m, &k, by)),
                // Given back once a copy more is made, so that the read ends.
                _ => drop(begins.take()),
            });
            let got = read();
            let (copies, stood) = (copies_so_far(&n), hold.take().is_some());
            assert_eq!(copies, ended, "{what} as it ended");
            assert_eq!(got, [vec![2; len]], "{what} as it ended");
            let kept = by == HeldBy::Reader;
            assert_eq!(stood, kept, "premise, {what} as the kept one ended");
        }
    }
}

/// A write of a key whose one value is a put's `one`.
struct WriteOverOne {
    what: &'static str,
    /// It writes where that value lies.
    in_place: bool,
    make: fn(&MemTable, &[u8]),
    /// The key's values after it.
    after: &'static [&'static [u8]],
}

/// Every way a key of a table that rewrites is written where it holds one.
fn writes_over_one() -> [WriteOverOne; 7] {
    fn write(m: &MemTable, k: &[u8], w: SharedWrite<'_>) {
        let mut l = TableLocal::default();
        assert!(m.write_shared(&mut l, None, m.hash(k), k, w).unwrap());
    }
    [
        WriteOverOne {
            what: "a lean put",
            in_place: true,
            make: |m, k| {
                let mut l = TableLocal::default();
                let done = m.lean_overwrite(&mut l, m.hash(k), k, b"two", None);
                assert_eq!(done, LeanWrite::Done);
            },
            after: &[b"two"],
        },
        WriteOverOne {
            what: "a put",
            in_place: true,
            make: |m, k| write(m, k, SharedWrite::Put(b"two")),
            after: &[b"two"],
        },
        WriteOverOne {
            what: "a put of another length",
            in_place: false,
            make: |m, k| write(m, k, SharedWrite::Put(b"three")),
            after: &[b"three"],
        },
        WriteOverOne {
            what: "an append",
            in_place: false,
            make: |m, k| write(m, k, SharedWrite::Append(b"two")),
            after: &[b"one", b"two"],
        },
        WriteOverOne {
            what: "a delete",
            in_place: false,
            make: |m, k| write(m, k, SharedWrite::Delete),
            after: &[],
        },
        WriteOverOne {
            what: "a read-modify-write",
            in_place: true,
            make: |m, k| {
                let (done, old) = rmw(m, &mut TableLocal::default(), k, b"two");
                assert!(matches!(done, SharedRmw::Whole(true)));
                assert_eq!(old, [b"one"]);
            },
            after: &[b"two"],
        },
        WriteOverOne {
            what: "a conditional put",
            in_place: true,
            make: |m, k| {
                let mut l = TableLocal::default();
                let (w, if_one) = (
                    SharedWrite::Put(b"two"),
                    super::Expect::Newest(Some(b"one")),
                );
                let done = m.write_shared_if(&mut l, None, m.hash(k), k, w, if_one);
                assert!(matches!(
                    done,
                    super::SharedIf::Done(super::CondWrite::Applied)
                ));
            },
            after: &[b"two"],
        },
    ]
}

/// A write of a key waits for a read's hold of its lock to end, whichever way
/// it writes, and then lands, the word one change on.
#[test]
fn a_write_waits_out_a_reads_hold_of_its_keys_lock() {
    let m: &'static MemTable = Box::leak(Box::new(rewriting(8 << 20)));
    for (i, w) in writes_over_one().into_iter().enumerate() {
        let (k, what) = (key(i as u64), w.what);
        let (mut l, one) = (TableLocal::default(), SharedWrite::Put(b"one"));
        assert!(m.write_shared(&mut l, None, m.hash(&k), &k, one).unwrap());
        let before = lock_of(m, &k);
        let make = || (w.make)(m, &k);
        let (met, ()) = beside_a_hold(what, m, &k, HeldBy::Reader, make);
        assert!(met.waited, "{what}: it waits for the read");
        assert_eq!(lock_of(m, &k), before + LOCK_STEP, "{what}: one change");
        assert_eq!(copied(m, &k).unwrap().0, w.after, "{what}: what it wrote");
    }
}

/// A write that goes over a value where it lies holds the key's lock as a
/// writer, whichever way it writes, so that no read keeps a copy made beside
/// its bytes: parked inside the lock, before them (`MemTable::hold_rewrite`),
/// it has the word a writer's.
#[test]
fn a_write_over_a_value_where_it_lies_holds_its_lock_as_a_writer() {
    use std::sync::atomic::Ordering::AcqRel;
    let m: &'static MemTable = Box::leak(Box::new(rewriting(8 << 20)));
    let writes = writes_over_one().into_iter().filter(|w| w.in_place);
    for (i, w) in writes.enumerate() {
        let (k, what) = (key(i as u64), w.what);
        let (mut l, one) = (TableLocal::default(), SharedWrite::Put(b"one"));
        assert!(m.write_shared(&mut l, None, m.hash(&k), &k, one).unwrap());
        let before = lock_of(m, &k);
        m.rewrite_hold.fetch_or(1, AcqRel);
        let writer = std::thread::spawn(move || (w.make)(m, &k));
        let t = std::time::Instant::now();
        let parked = || m.rewrite_hold.load(Acquire) & 2 != 0;
        while !parked() && !writer.is_finished() && t.elapsed().as_secs() < 60 {
            std::thread::yield_now();
        }
        // Read, and the hold let go before anything is asserted, so
        // that a failure leaves no thread parked.
        let (parked, held) = (parked(), lock_of(m, &k));
        m.rewrite_hold.fetch_and(!1, AcqRel);
        writer.join().unwrap();
        assert!(parked, "premise, {what}: it waits inside its lock");
        assert_eq!(held, before + HeldBy::Writer as u32, "{what}: the word");
        assert_eq!(copied(m, &k).unwrap().0, w.after, "{what}: what it wrote");
    }
}

/// A write past a long value's hold of its key's lock gives its turn up once
/// while a thread waits for that lock, the lock given back by then, whichever
/// way it wrote: over a value of its length, by the lean put and by the layered
/// one, beside a value of another length, and under an append. Past a short
/// value's hold, with no thread waiting, and while one waits for another key's
/// lock, it gives none up. In a table of records that rewrites in place, and in
/// one of entries, whose locks are its stripes'.
#[test]
fn a_write_of_a_long_value_gives_its_turn_up_while_a_thread_waits_for_its_lock() {
    for (m, records) in [(rewriting(8 << 20), true), (table(8 << 20), false)] {
        let m: &'static MemTable = Box::leak(Box::new(m));
        assert_eq!((m.records, m.rewrites), (records, records), "premise");
        let what = if records { "records" } else { "entries" };
        let write = |k: &[u8], w: SharedWrite<'_>| {
            let mut l = TableLocal::default();
            assert!(m.write_shared(&mut l, None, m.hash(k), k, w).unwrap());
        };
        let k = key(1);
        write(&k, SharedWrite::Put(b"a put's"));
        // Two locks may share a count, which their addresses pick.
        let other = (2..1000).map(key).find(|other| {
            write(other, SharedWrite::Put(b"another's"));
            !std::ptr::eq(waits_at(m, other), waits_at(m, &k))
        });
        let other = other.expect("premise: a lock of another count");
        let lean_put = |v: &[u8]| {
            let mut l = TableLocal::default();
            let done = m.lean_overwrite(&mut l, m.hash(&k), &k, v, None);
            let want = match records {
                true => LeanWrite::Done,
                false => LeanWrite::Other,
            };
            assert_eq!(done, want, "premise, {what}: written where it lies");
        };
        let turns = std::rc::Rc::new(std::cell::Cell::new(0));
        let n = turns.clone();
        GAVE_WAY.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                // One given up with the lock still held counts for a hundred,
                // and not as the test's end, which would leave it held.
                let held = lock_at(m, &k).load(Acquire) & LOCK_HELD;
                n.set(n.get() + 1 + 99 * held);
            }))
        });
        // Each write's turns, those of the shortest value that gives one up
        // however it is written and of the longest that gives none up, whose
        // put lays down two headers beside it.
        let written = || {
            let short = LEAN_COPY - 2 * super::CHUNK_HDR;
            let (long, short) = (vec![1u8; LEAN_COPY + 1], vec![2u8; short]);
            [&long, &short].map(|v| {
                let given = |w: &dyn Fn()| {
                    w();
                    turns.replace(0)
                };
                [
                    given(&|| write(&k, SharedWrite::Put(v))),
                    given(&|| write(&k, SharedWrite::Put(v))),
                    given(&|| lean_put(v)),
                    given(&|| write(&k, SharedWrite::Append(v))),
                    given(&|| write(&k, SharedWrite::Delete)),
                ]
            })
        };
        // The same while a thread waits for `waited`'s lock: counted, and at a
        // gate until they are made, so that it takes the lock after them.
        let beside = |waited: &[u8]| {
            std::thread::scope(|s| {
                let (open, gate) = std::sync::mpsc::channel::<()>();
                let (at_it, waits) = std::sync::mpsc::channel();
                let held = HeldLock::of(m, waited, HeldBy::Writer);
                let lock = held.0;
                let waiter = s.spawn(move || {
                    let shut = move || {
                        at_it.send(()).unwrap();
                        let _ = gate.recv();
                    };
                    LOCK_ASKED.with(|h| *h.borrow_mut() = Some(Box::new(shut)));
                    super::shared_unlock(lock, m.lock_key(lock, HeldBy::Writer));
                });
                waits.recv().expect("premise: it waits for the lock");
                drop(held);
                let turns = written();
                drop(open);
                waiter.join().unwrap();
                turns
            })
        };
        let in_place = u32::from(records);
        assert_eq!(written(), [[0; 5]; 2], "{what}: no thread waits");
        assert_eq!(beside(&other), [[0; 5]; 2], "{what}: for another's lock");
        assert_eq!(
            beside(&k),
            [[1, 1, in_place, 1, 0], [0; 5]],
            "{what}: for the key's"
        );
        assert_eq!(written(), [[0; 5]; 2], "{what}: no thread waits now");
    }
}

/// `write` made while another thread waits for `k`'s lock, and waits on until
/// `write` has ended.
fn beside_a_waiter<T>(m: &'static MemTable, k: &[u8], write: impl FnOnce() -> T) -> T {
    std::thread::scope(|s| {
        let (open, gate) = std::sync::mpsc::channel::<()>();
        let (at_it, at) = std::sync::mpsc::channel();
        let held = HeldLock::of(m, k, HeldBy::Writer);
        let lock = held.0;
        let waiter = s.spawn(move || {
            let shut = move || {
                at_it.send(()).unwrap();
                let _ = gate.recv();
            };
            LOCK_ASKED.with(|h| *h.borrow_mut() = Some(Box::new(shut)));
            super::shared_unlock(lock, m.lock_key(lock, HeldBy::Writer));
        });
        at.recv().expect("premise: it waits for the lock");
        drop(held);
        let done = write();
        drop(open);
        waiter.join().unwrap();
        done
    })
}

/// The turns this thread gives up from here on, each with `k`'s lock given back
/// by then: one given up with the lock still held counts for a hundred.
fn turns_past(m: &'static MemTable, k: Vec<u8>) -> std::rc::Rc<std::cell::Cell<u32>> {
    let turns = std::rc::Rc::new(std::cell::Cell::new(0));
    let n = turns.clone();
    GAVE_WAY.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            let held = lock_at(m, &k).load(Acquire) & LOCK_HELD;
            n.set(n.get() + 1 + 99 * held);
        }))
    });
    turns
}

/// A conditional write's compare is made in its hold of the key's lock. Past a
/// long one it gives its turn up once while a thread waits for that lock, the
/// lock given back by then: refused, or made of a delete, of a short value, of
/// one of the same length or of a longer. Past a short one it gives none up, and
/// past a long one none where no thread waits.
#[test]
fn a_conditional_write_gives_its_turn_up_past_a_long_compare() {
    use super::{CondWrite, Expect, SharedIf};
    let m: &'static MemTable = Box::leak(Box::new(rewriting(8 << 20)));
    let k = key(1);
    let (long, short) = (vec![1u8; LEAN_COPY + 1], vec![2u8; 8]);
    let (mut other, longer) = (long.clone(), vec![4u8; 2 * LEAN_COPY]);
    other[LEAN_COPY] = 3;
    let turns = turns_past(m, k.to_vec());
    // What the key holds, what it is asked to hold, the write, and the turns
    // it gives up beside a thread that waits.
    let cases: [(&[u8], &[u8], SharedWrite<'_>, u32); 8] = [
        (&long, &other, SharedWrite::Put(&short), 1),
        (&long, &other, SharedWrite::Delete, 1),
        (&long, &long, SharedWrite::Delete, 1),
        (&long, &long, SharedWrite::Put(&short), 1),
        (&long, &long, SharedWrite::Put(&other), 1),
        (&long, &long, SharedWrite::Put(&longer), 1),
        (&short, &short, SharedWrite::Delete, 0),
        (&short, b"another", SharedWrite::Put(&long), 0),
    ];
    for (i, (has, asked, w, want)) in cases.into_iter().enumerate() {
        for waits in [true, false] {
            let what = format!("case {i}, a thread waits: {waits}");
            let mut l = TableLocal::default();
            let put = m.write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(has));
            assert!(put.unwrap(), "{what}: premise: room");
            turns.set(0);
            let mut write = || {
                let asks = Expect::Newest(Some(asked));
                m.write_shared_if(&mut l, None, m.hash(&k), &k, w, asks)
            };
            let done = match waits {
                true => beside_a_waiter(m, &k, write),
                false => write(),
            };
            let met = has == asked;
            let made = matches!(done, SharedIf::Done(CondWrite::Applied));
            let refused = matches!(done, SharedIf::Done(CondWrite::Refused));
            assert!(if met { made } else { refused }, "{what}: premise");
            assert_eq!(turns.get(), if waits { want } else { 0 }, "{what}");
        }
    }
}

/// So does one the table has no room for, whose long value is then never
/// written and gives up no turn of its own: a caller that asks again until a
/// commit makes room holds the key's lock through a compare at each ask.
#[test]
fn a_conditional_write_a_full_table_refuses_gives_its_turn_up_past_a_long_compare() {
    use super::{CondWrite, Expect, SharedIf};
    let m: &'static MemTable = Box::leak(Box::new(rewriting(1 << 20)));
    let has = [vec![1u8; LEAN_COPY + 1], vec![1u8; 8]];
    let mut l = TableLocal::default();
    let mut put = |k: u64, v: &[u8]| {
        let k = key(k);
        m.write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(v))
            .unwrap()
    };
    for (k, has) in (1u64..).zip(&has) {
        assert!(put(k, has), "premise: room");
    }
    // Of two lengths by turns, each laid beside the last, until one has none.
    let fill = [LEAN_COPY + 2, LEAN_COPY + 3].map(|n| vec![2u8; n]);
    let _ = fill.iter().cycle().find(|v| !put(3, v));
    let longer = vec![3u8; 2 * LEAN_COPY];
    for (k, has) in (1u64..).zip(&has) {
        let long = has.len() > LEAN_COPY;
        for waits in [true, false] {
            let what = format!("a long compare: {long}, a thread waits: {waits}");
            let turns = turns_past(m, key(k).to_vec());
            let mut write = || {
                let (k, asks) = (key(k), Expect::Newest(Some(has)));
                let w = SharedWrite::Put(&longer);
                m.write_shared_if(&mut l, None, m.hash(&k), &k, w, asks)
            };
            let done = match waits {
                true => beside_a_waiter(m, &key(k), write),
                false => write(),
            };
            let full = matches!(done, SharedIf::Done(CondWrite::Full));
            assert!(full, "{what}: premise: no room");
            assert_eq!(turns.get(), u32::from(long && waits), "{what}");
        }
    }
}

/// A handle's reads of a key that another handle puts beside every copy they
/// make: a point read, a page and a scan each end, with one value of the key
/// and that whole, for a value of the lean read's frame and one past it.
#[test]
fn a_handles_reads_end_beside_one_that_puts_their_key_at_every_copy() {
    let d = crate::scratch::path("readsend");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = super::Db::create(
        &d,
        super::Options {
            sync: super::SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            upkeep: super::Upkeep::Inline,
            ..super::Options::default()
        },
    )
    .unwrap();
    let (r, w) = (db.reader().unwrap(), std::rc::Rc::new(db.writer().unwrap()));
    type Read = fn(&super::Reader, &mut dyn FnMut(&[u8]));
    let reads: [(&str, Read); 3] = [
        ("read_all", |r, f| {
            r.read_all(b"k", |v| f(v)).unwrap();
        }),
        ("scan", |r, f| {
            r.scan(b"", usize::MAX, |k, v| {
                if k == b"k" {
                    f(v)
                }
            })
            .unwrap();
        }),
        ("page", |r, f| {
            r.scan_page(b"k", 1, |k, v| {
                assert_eq!(k, b"k");
                f(v);
            })
            .unwrap();
        }),
    ];
    for (name, read) in reads {
        for len in [8, LEAN_COPY, LEAN_COPY + 1, 3000] {
            assert!(w.put(b"k", &vec![0u8; len]).unwrap());
            let by = w.clone();
            let n = beside_every_copy(move |n| {
                assert!(by.put(b"k", &vec![n as u8; len]).unwrap());
            });
            let mut got = Vec::new();
            read(&r, &mut |v| got.push(v.to_vec()));
            let copies = copies_so_far(&n);
            assert!(copies > 0, "premise, {name}, {len} bytes: a put beside it");
            assert!(
                copies <= 2 * super::READ_TRIES,
                "{name}, {len} bytes: {copies} copies"
            );
            assert_eq!(got.len(), 1, "{name}, {len} bytes: one value");
            assert_eq!(got[0].len(), len, "{name}, {len} bytes: its length");
            assert!(
                got[0].iter().all(|b| *b == got[0][0]),
                "{name}, {len} bytes: one put's bytes"
            );
        }
    }
    drop((r, w, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A read-modify-write that overwrites where the value lies holds the
/// record's lock from its copy of the old value to its own release, on the
/// lean path and on the layered: parked inside the lock, past the copy and
/// before the bytes (`MemTable::hold_rewrite`), it has the word a writer's,
/// and leaves it one change on once it is let go.
#[test]
fn an_rmw_that_overwrites_holds_its_lock_from_its_read_to_its_write() {
    use std::sync::atomic::Ordering::AcqRel;
    for layered in [false, true] {
        let m: &'static MemTable = Box::leak(Box::new(rewriting(1 << 20)));
        let k = key(1);
        let mut l = TableLocal::default();
        assert!(m
            .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(&[1u8; 100]))
            .unwrap());
        let before = lock_of(m, &k);
        assert_eq!(before & LOCK_HELD, 0, "premise: nobody in the record");
        m.rewrite_hold.fetch_or(1, AcqRel);
        let writer = std::thread::spawn(move || {
            let mut l = TableLocal::default();
            if layered {
                let (done, given) = rmw(m, &mut l, &k, &[2u8; 100]);
                return (matches!(done, SharedRmw::Whole(true)), given, l.rewrites);
            }
            let mut old = super::Replaced::new();
            let done = m.lean_overwrite(&mut l, m.hash(&k), &k, &[2u8; 100], Some(&mut old));
            let given = vec![old.bytes().to_vec()];
            (done == LeanWrite::Done, given, l.rewrites)
        });
        let t = std::time::Instant::now();
        while m.rewrite_hold.load(Acquire) & 2 == 0 && t.elapsed().as_secs() < 60 {
            std::thread::yield_now();
        }
        // Read, and the hold let go before anything is asserted, so
        // that a failure leaves no thread parked.
        let (parked, held) = (m.rewrite_hold.load(Acquire) & 2 != 0, lock_of(m, &k));
        m.rewrite_hold.fetch_and(!1, AcqRel);
        let (done, given, rewrites) = writer.join().unwrap();
        assert!(
            parked,
            "premise: the overwrite waits inside its lock (layered {layered})"
        );
        assert_eq!(
            held,
            before + HeldBy::Writer as u32,
            "the lock while the overwrite waits (layered {layered})"
        );
        assert!(done, "layered {layered}");
        assert_eq!(given, vec![vec![1u8; 100]]);
        assert_eq!(rewrites, 1, "in place (layered {layered})");
        assert_eq!(lock_of(m, &k), before + LOCK_STEP);
        assert_eq!(lean(m, &k), ("done", vec![vec![2u8; 100]]));
    }
}

/// A put of another length lays its value where the arena has come to since,
/// which may be another block of it than the key's record is in: the lean read
/// and the lean overwrite find the value there by the record's word
/// (`HeadWord`).
#[test]
fn a_value_laid_in_another_block_than_its_record_is_read_and_written_there() {
    let m = rewriting(64 << 20);
    let mut l = TableLocal::default();
    let put = |l: &mut TableLocal, k: &[u8], v: &[u8]| {
        let w = SharedWrite::Put(v);
        assert!(m.write_shared(l, None, m.hash(k), k, w).unwrap());
    };
    let (k, block) = (key(0), m.vals.block_len());
    put(&mut l, &k, &[1u8; 100]);
    let e = m.probe_entry(m.hash(&k), &k).unwrap().1;
    let r = e.key_off as usize - super::REC_HDR;
    let mut i = 1;
    while m.vals.shared_used() < 2 * block {
        put(&mut l, &key(i), &[7u8; 100]);
        i += 1;
    }
    put(&mut l, &k, &[2u8; 60]);
    let at = MemTable::head(m.probe_entry(m.hash(&k), &k).unwrap().1) as usize;
    assert_ne!(at / block, r / block, "premise: another block");
    let word = m.rec_head(r).load();
    assert_eq!(word.one(), Some(60), "premise: the word says the length");
    assert_eq!(lean(&m, &k), ("done", vec![vec![2u8; 60]]));
    let mut old = super::Replaced::new();
    assert_eq!(
        m.lean_overwrite(&mut l, m.hash(&k), &k, &[3u8; 60], Some(&mut old)),
        LeanWrite::Done
    );
    assert_eq!(old.bytes(), [2u8; 60]);
    assert_eq!(lean(&m, &k), ("done", vec![vec![3u8; 60]]));
    for j in 1..i {
        assert_eq!(lean(&m, &key(j)), ("done", vec![vec![7u8; 100]]), "{j}");
    }
}

/// A lean overwrite writes a value of its key's value's length where it
/// lies, under the record's lock, giving the value it replaces first:
/// no head moved, no byte laid down, the lock one change on. It
/// leaves to the layered path, with nothing written and the lock as it
/// found it, a value of another length, a deleted key, a chain of
/// appends, a key with no record, a table closed to overwrites and a
/// table that does not rewrite.
#[test]
fn a_lean_overwrite_writes_its_length_where_it_lies_and_leaves_the_rest() {
    let m = rewriting(64 << 20);
    let mut l = TableLocal::default();
    let w = |l: &mut TableLocal, i: u64, w: SharedWrite<'_>| {
        let k = key(i);
        assert!(m.write_shared(l, None, m.hash(&k), &k, w).unwrap());
    };
    w(&mut l, 1, SharedWrite::Put(&[1u8; 100]));
    w(&mut l, 2, SharedWrite::Delete);
    w(&mut l, 3, SharedWrite::Append(b"a"));
    let (k1, k2, k3) = (key(1), key(2), key(3));
    let head = |k: &[u8]| MemTable::head(m.probe_entry(m.hash(k), k).unwrap().1);
    let (h1, used, lock1) = (head(&k1), m.vals.shared_used(), lock_of(&m, &k1));
    let rewrites = l.rewrites;
    let mut old = super::Replaced::new();
    assert_eq!(
        m.lean_overwrite(&mut l, m.hash(&k1), &k1, &[2u8; 100], Some(&mut old)),
        LeanWrite::Done
    );
    assert_eq!(old.bytes(), [1u8; 100], "the value it replaced");
    assert_eq!((head(&k1), m.vals.shared_used()), (h1, used));
    assert_eq!(lock_of(&m, &k1), lock1 + LOCK_STEP);
    assert_eq!(l.rewrites, rewrites + 1);
    assert_eq!(lean(&m, &k1), ("done", vec![vec![2u8; 100]]));
    // What it leaves: nothing written, the lock as it was.
    let refused = |m: &MemTable, l: &mut TableLocal, k: &[u8], v: &[u8]| {
        let lock = m
            .lean_find(m.hash(k), k, false)
            .unwrap()
            .map(|_| lock_of(m, k));
        let mut old = super::Replaced::new();
        assert_ne!(
            m.lean_overwrite(l, m.hash(k), k, v, Some(&mut old)),
            LeanWrite::Done
        );
        assert!(old.bytes().is_empty(), "nothing read");
        if let Some(lock) = lock {
            assert_eq!(lock_of(m, k), lock, "the lock as it was");
        }
    };
    refused(&m, &mut l, &k1, &[3u8; 60]);
    refused(&m, &mut l, &k2, &[3u8; 100]);
    refused(&m, &mut l, &k3, b"b");
    refused(&m, &mut l, &key(4), &[3u8; 100]);
    assert_eq!(lean(&m, &k1), ("done", vec![vec![2u8; 100]]));
    assert_eq!(lean(&m, &k2), ("done", vec![]));
    m.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    refused(&m, &mut l, &k1, &[3u8; 100]);
    assert_eq!(lean(&m, &k1), ("done", vec![vec![2u8; 100]]));
    let kept = records_kept(1 << 20);
    let mut lk = TableLocal::default();
    assert!(kept
        .write_shared(
            &mut lk,
            None,
            kept.hash(&k1),
            &k1,
            SharedWrite::Put(&[1u8; 100])
        )
        .unwrap());
    refused(&kept, &mut lk, &k1, &[3u8; 100]);
    assert_eq!(lean(&kept, &k1), ("done", vec![vec![1u8; 100]]));
    // A table that recycles nothing lays a put of another length's
    // tombstone over the chain it replaces: read whole by the lean read,
    // since a tombstone masks what is under it, and overwritten by
    // neither path, which overwrite one put's tombstone over nothing
    // alone.
    let piled = MemTable::new_shared(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        1 << 20,
        0,
        false,
        true,
        true,
        true,
        false,
        true,
    )
    .unwrap();
    let mut lp = TableLocal::default();
    let put = |l: &mut TableLocal, v: &[u8]| {
        assert!(piled
            .write_shared(l, None, piled.hash(&k1), &k1, SharedWrite::Put(v))
            .unwrap());
    };
    put(&mut lp, &[1u8; 100]);
    put(&mut lp, &[2u8; 60]);
    assert_eq!(lean(&piled, &k1), ("done", vec![vec![2u8; 60]]));
    refused(&piled, &mut lp, &k1, &[3u8; 60]);
    put(&mut lp, &[4u8; 60]);
    assert_eq!(lp.rewrites, 0, "the layered path overwrote nothing");
    assert_eq!(lean(&piled, &k1), ("done", vec![vec![4u8; 60]]));
}

/// A slot an insert is still laying down under a key's tag is read past
/// by a lean reader, for whom the insert has not happened, and is left
/// by a lean writer to the layered path, which waits it out: a writer
/// that read past it would lay a second record for the key.
#[test]
fn a_lean_writer_leaves_a_tentative_slot_of_its_tag_to_the_layered_path() {
    let m = rewriting(1 << 20);
    let k = key(1);
    let h = m.hash(&k);
    let idx = m.index().unwrap();
    idx.slots[slot_of(h, idx.mask)].store((h & !0xffff_ffff) | SLOT_TENTATIVE, Relaxed);
    assert!(m.lean_find(h, &k, true).is_err());
    assert_eq!(m.lean_find(h, &k, false).map(|p| p.is_none()), Ok(true));
    let mut l = TableLocal::default();
    assert_eq!(
        m.lean_overwrite(&mut l, h, &k, &[1u8; 100], None),
        LeanWrite::Other
    );
}

/// A record's mark is set by the time its slot names it: a second writer
/// that meets the slot writes the key, and its own read of the key, which
/// asks the marks first, finds what it wrote. The first writer is held as
/// soon as its slot is stored.
#[test]
fn a_record_is_marked_before_its_slot_names_it() {
    let d = crate::scratch::path("marked-first");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = super::Db::create(
        &d,
        super::Options {
            sync: super::SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            ..super::Options::default()
        },
    )
    .unwrap();
    let (first, second) = (db.reader().unwrap(), db.reader().unwrap());
    // The live table is shared from the first handle's claim on.
    let w = db.writer().unwrap();
    assert!(w.put(b"other", b"v").unwrap());
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let at = ran.clone();
    RECORD_NAMED.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            assert!(second.put(b"k", b"two").unwrap());
            let mut got = Vec::new();
            second.read_all(b"k", |v| got.push(v.to_vec())).unwrap();
            assert_eq!(got, [b"two"], "the second writer's own write");
            at.set(true);
        }))
    });
    assert!(first.put(b"k", b"one").unwrap());
    assert!(ran.get(), "premise: the second writer met the slot");
    drop((first, w, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A key a scan has handed over is one every read by key begun after it
/// finds as the scan had it: a record's slot names it before its entry is
/// there for a walk to take. An older value of the key lies below the table, and
/// another handle's put of it is held as soon as its entry's head is stored.
#[test]
fn a_key_a_scan_has_handed_over_is_found_by_key() {
    let d = crate::scratch::path("walked-named");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = super::Db::create(
        &d,
        super::Options {
            sync: super::SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            ..super::Options::default()
        },
    )
    .unwrap();
    db.put(b"k", b"old");
    db.flush().unwrap();
    let (w, r, other) = (
        db.writer().unwrap(),
        db.reader().unwrap(),
        db.reader().unwrap(),
    );
    assert!(w.put(b"another", b"v").unwrap());
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let at = ran.clone();
    ENTRY_HEADED.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            let mut scanned = Vec::new();
            r.scan(b"k", 1, |k, v| scanned.push((k.to_vec(), v.to_vec())))
                .unwrap();
            assert_eq!(scanned, [(b"k".to_vec(), b"new".to_vec())], "the walk");
            for by in [&r, &other] {
                let mut read = Vec::new();
                by.read_all(b"k", |v| read.push(v.to_vec())).unwrap();
                assert_eq!(read, [b"new"], "a read by key after it");
                assert_eq!(by.count(b"k").unwrap(), 1, "a count after it");
            }
            assert_eq!(
                other.put_if(b"k", Some(b"old"), b"lost").unwrap(),
                super::CondWrite::Refused,
                "a put on condition of what the key no longer holds"
            );
            at.set(true);
        }))
    });
    assert!(w.put(b"k", b"new").unwrap());
    assert!(ran.get(), "premise: read at the entry");
    drop((w, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A record is read and written by its key from the moment its slot names
/// it, its entry not there yet: every read and write by key goes from the slot to
/// the record, and the entry, when it comes, is the one walk's way to the key.
#[test]
fn a_record_is_read_and_written_by_key_before_its_entry_is_there() {
    let d = crate::scratch::path("named-first");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = super::Db::create(
        &d,
        super::Options {
            sync: super::SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            ..super::Options::default()
        },
    )
    .unwrap();
    let (w, r) = (db.writer().unwrap(), db.reader().unwrap());
    assert!(w.put(b"another", b"v").unwrap());
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let at = ran.clone();
    RECORD_NAMED.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            {
                let _e = r.entered();
                let m = r.mem();
                let claimed = m.shared.as_deref().unwrap().claimed.load(Acquire);
                let head = m.entries.get(claimed - 1).head.load(Acquire);
                assert_eq!((claimed, head), (2, 0), "premise: the entry not there");
            }
            let read = |want: &[&[u8]]| {
                let mut got = Vec::new();
                r.read_all(b"k", |v| got.push(v.to_vec())).unwrap();
                assert_eq!(got, want);
                assert_eq!(r.count(b"k").unwrap(), want.len() as u64);
            };
            read(&[b"first"]);
            assert!(r.append(b"k", b"more").unwrap());
            read(&[b"first", b"more"]);
            let mut given = Vec::new();
            assert!(r
                .rmw(b"k", b"third", |v: &[u8]| given.push(v.to_vec()))
                .unwrap());
            assert_eq!(given, [&b"first"[..], b"more"]);
            let applied = super::CondWrite::Applied;
            assert_eq!(r.put_if(b"k", Some(b"third"), b"4th").unwrap(), applied);
            read(&[b"4th"]);
            assert_eq!(r.delete_if(b"k", Some(b"4th")).unwrap(), applied);
            read(&[]);
            assert!(r.put(b"k", b"last").unwrap());
            read(&[b"last"]);
            at.set(true);
        }))
    });
    assert!(w.put(b"k", b"first").unwrap());
    assert!(ran.get(), "premise: the record was met before its entry");
    let mut scanned = Vec::new();
    w.scan(b"", usize::MAX, |k, v| {
        scanned.push((k.to_vec(), v.to_vec()))
    })
    .unwrap();
    let pair = |k: &[u8], v: &[u8]| (k.to_vec(), v.to_vec());
    assert_eq!(scanned, [pair(b"another", b"v"), pair(b"k", b"last")]);
    drop((w, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Every key the table's length has reached is one its index names, on a
/// processor that lets one store pass another as well: one thread makes
/// keys, and another probes for the last one each time the length has moved.
/// The slot is stored before the entry's head, a release, which the length's
/// reader acquires, and the slot with it.
#[test]
fn every_key_the_length_has_reached_is_named() {
    const KEYS: usize = 200_000;
    let _alone = litmus::alone();
    let m = rewriting(64 << 20);
    let (looks, missed) = std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut l = TableLocal::default();
            for i in 0..KEYS {
                let k = key(i as u64);
                assert!(m
                    .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"v"))
                    .unwrap());
            }
        });
        let (mut seen, mut looks, mut missed) = (0, 0, 0);
        while seen < KEYS {
            let len = m.len_written();
            if len > seen {
                let k = m.key_of(m.entry(len - 1));
                missed += u32::from(m.probe_entry(m.hash(k), k).is_none());
                (seen, looks) = (len, looks + 1);
            }
        }
        writer.join().unwrap();
        (looks, missed)
    });
    litmus::line(&format!(
        "a length's key named: {looks} looks, {missed} missed"
    ));
    assert_eq!(missed, 0, "keys the length had reached and no probe found");
}

/// The marks of an index at its half load: every key the table holds is
/// marked, about a quarter of the keys it does not hold are too, and a mark
/// is no sign of the key's slot. A table made without them asks nothing of
/// them and holds every key for a possible one.
#[test]
fn the_marks_hold_every_key_of_the_table_and_a_quarter_of_the_others() {
    let m = rewriting(1 << 20);
    let idx = m.index().unwrap();
    let n = idx.slots.len() as u64 / 2;
    assert_eq!(idx.slots.own_marks, idx.slots.len() / super::MARKED_SLOTS);
    assert!(!m.may_hold(m.hash(&key(0))), "an empty table");
    for i in 0..n {
        let k = key(i);
        let h = m.hash(&k);
        idx.name_record(slot_of(h, idx.mask), h, 1);
    }
    for i in 0..n {
        assert!(m.may_hold(m.hash(&key(i))), "key {i}");
    }
    let alike = (n..5 * n).filter(|&i| m.may_hold(m.hash(&key(i)))).count() as f64;
    let part = alike / (4 * n) as f64;
    assert!((0.20..0.24).contains(&part), "{part} of the keys it lacks");
    let bare = rewriting(1 << 20).unmarked();
    assert!(bare.may_hold(bare.hash(&key(1))));
    let mut l = TableLocal::default();
    assert_eq!(lean(&bare, &key(1)), ("absent", vec![]));
    assert!(bare
        .write_shared(
            &mut l,
            None,
            bare.hash(&key(1)),
            &key(1),
            SharedWrite::Put(b"v")
        )
        .unwrap());
    assert_eq!(lean(&bare, &key(1)), ("done", vec![b"v".to_vec()]));
    let made = &bare.index().unwrap().slots;
    // SAFETY: the marks' words of a table this test alone holds.
    let words = unsafe { std::slice::from_raw_parts(made.ptr.add(made.n), made.own_marks) };
    assert!(words.iter().all(|w| w.load(Relaxed) == 0), "left unwritten");
}

/// A shared table's index is sized at the mean record of the store's
/// segments, held between the least a record lays down and four times that:
/// for a store that holds nothing or keys alone, hundred-byte values, and
/// values of a kilobyte. Its marks keep to `MARK_WORDS`, however many slots
/// they stand for.
#[test]
fn a_shared_index_is_sized_by_the_records_the_store_holds() {
    for (len, want) in [
        (None, 64),
        (Some(0), 64),
        (Some(100), 164),
        (Some(1000), 256),
    ] {
        let d = crate::scratch::path(&format!("sized-index-{len:?}"));
        let _ = std::fs::remove_dir_all(&d);
        let mut db = super::Db::create(
            &d,
            super::Options {
                sync: super::SyncPolicy::Unlogged,
                atomicity: super::Atomicity::Write,
                // A machine short of memory sizes the index for less.
                seal_room: false,
                ..super::Options::default()
            },
        )
        .unwrap();
        if let Some(len) = len {
            for i in 0..200 {
                db.append(&key(i), &vec![7u8; len]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
        }
        let _op = db.op();
        let st = db.state();
        assert_eq!(st.segs.is_empty(), len.is_none(), "premise: {len:?}");
        assert_eq!(super::shared_entry_bytes(&st.segs), want, "{len:?}");
        let cap = db.r.shared.shared_cap.load(Relaxed);
        drop(_op);
        let w = db.writer().unwrap();
        assert!(w.put(b"k", b"v").unwrap());
        let _op = db.op();
        let idx = db.mem().index().unwrap();
        assert!(db.mem().shared.is_some(), "premise: a shared table");
        assert_eq!(
            idx.slots.len(),
            (2 * cap / want).next_power_of_two(),
            "{len:?}"
        );
        drop(_op);
        drop((w, db));
        let _ = std::fs::remove_dir_all(&d);
    }
    let src = super::blocks::Source::new(true, None);
    let wide = super::Index::with_marks(super::MARKED_SLOTS * super::MARK_WORDS * 2, src).unwrap();
    assert_eq!(wide.slots.own_marks, super::MARK_WORDS);
    assert_eq!(wide.slots.mark_bits, super::MARK_WORDS * 64 - 1);
}

/// Whatever the options size a shared table's index for, the one made for the
/// writer's own puts has the slots of `OWN_PUTS_SEALS` of the store's seals.
/// The one after it, where those puts fill it, has the whole size, and so has
/// a handle's from the first; and once the writer has left its shared table,
/// the next of its own is small again. Options that size it for less are kept
/// to, by the slots or by the table's bytes.
#[test]
fn the_index_for_the_writers_own_puts_is_small_until_they_fill_it() {
    const SEAL: usize = 256 << 10;
    let own = 2 * super::flush::OWN_PUTS_SEALS * SEAL / 64;
    // The table's bytes and the slots, as the options have them; what the
    // writer's own puts find, and what a handle's.
    for (bytes, slots, small, whole) in [
        (16 << 20, 1 << 18, own, 1 << 18),
        (16 << 20, 0, own, 1 << 19),
        (16 << 20, own / 4, own / 4, own / 4),
        (0, 0, 2 * SEAL / 64, 2 * SEAL / 64),
    ] {
        let what = format!("{bytes} bytes, {slots} slots");
        let made = |name: &str| {
            let d = crate::scratch::path(&format!("own-puts-{name}-{bytes}-{slots}"));
            let _ = std::fs::remove_dir_all(&d);
            let opts = super::Options {
                sync: super::SyncPolicy::Unlogged,
                atomicity: super::Atomicity::Write,
                seal_bytes: SEAL,
                seal_idle: false,
                shared_table_bytes: bytes,
                shared_index_slots: slots,
                // A machine short of memory sizes the index for less.
                seal_room: false,
                ..super::Options::default()
            };
            let mut db = super::Db::create(&d, opts).unwrap();
            // The writer's own puts ask for a shared table below its greatest
            // key alone.
            db.append(b"~", b"");
            db.commit().unwrap();
            db.flush().unwrap();
            (d, db)
        };
        let slots_of = |db: &super::Db| {
            let _op = db.op();
            let shared = db.mem().shared.is_some();
            shared.then(|| db.mem().index().unwrap().slots.len())
        };

        let (d, mut db) = made("writer");
        assert_eq!(slots_of(&db), None, "premise: {what}");
        db.put(&key(0), b"");
        assert_eq!(slots_of(&db), Some(small), "the first put's: {what}");
        // Every put in one table until it is full.
        let uid = |db: &super::Db| {
            let _op = db.op();
            db.mem().shared.as_ref().map(|t| t.uid)
        };
        let first = uid(&db);
        let mut i = 1;
        while uid(&db) == first && i < 1 << 20 {
            db.put(&key(i), b"");
            db.commit().unwrap();
            i += 1;
        }
        assert!(i > small as u64 / 4, "filled by its puts: {what}, {i}");
        assert_eq!(slots_of(&db), Some(whole), "the one after it: {what}");
        db.flush().unwrap();
        for _ in 0..4 {
            db.commit().unwrap();
        }
        assert_eq!(slots_of(&db), None, "premise: left, {what}");
        db.put(&key(0), b"");
        assert_eq!(slots_of(&db), Some(small), "its own again: {what}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);

        let (d, mut db) = made("handle");
        let w = db.writer().unwrap();
        assert!(w.put(&key(0), b"").unwrap());
        assert_eq!(slots_of(&db), Some(whole), "a handle's: {what}");
        drop((w, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An index asked for by its slots is held to the memory the store may take as
/// one sized from the table's bytes is, for a handle's writes and for the
/// writer's own; and one that fits is made as asked.
#[test]
fn an_index_asked_for_by_slots_is_held_to_the_memory_the_store_may_take() {
    const MEMORY: u64 = 256 << 20;
    // Its words are as many bytes as the whole of the memory.
    let asked = MEMORY as usize / 8;
    let made = |slots: usize, by_handle: bool| {
        let d = crate::scratch::path(&format!("index-held-{slots}-{by_handle}"));
        let _ = std::fs::remove_dir_all(&d);
        let opts = super::Options {
            sync: super::SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            memory_budget: Some(MEMORY),
            // So large that the writer's own first table is sized for no less.
            seal_bytes: 1 << 30,
            seal_idle: false,
            shared_table_bytes: 1 << 30,
            shared_index_slots: slots,
            ..super::Options::default()
        };
        let mut db = super::Db::create(&d, opts).unwrap();
        db.append(b"~", b"");
        db.commit().unwrap();
        db.flush().unwrap();
        if by_handle {
            let w = db.writer().unwrap();
            assert!(w.put(&key(0), b"").unwrap());
        } else {
            db.put(&key(0), b"");
        }
        let got = {
            let _op = db.op();
            let t = db.mem();
            assert!(t.shared.is_some(), "premise: a shared table");
            (t.index().unwrap().slots.len(), t.charge.top())
        };
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        got
    };
    for by_handle in [true, false] {
        let (slots, top) = made(asked, by_handle);
        assert!(
            top < MEMORY as usize,
            "premise: the store has a room, {top}"
        );
        assert!(
            slots * 8 <= top / 4,
            "{slots} slots in a table that may take {top}, {by_handle}"
        );
        assert_eq!(slots, made(0, by_handle).0, "as by its bytes, {by_handle}");
        assert_eq!(made(1 << 12, by_handle).0, 1 << 12, "as asked, {by_handle}");
    }
}

/// A table made for the writer's own puts takes the memory its writes touch:
/// one put after scans has the pages of its record and of its entry, and
/// neither a huge page for its first record nor the whole of a block of
/// entries the pool held. A handle's is made whole and begins at a huge page.
#[cfg(target_os = "linux")]
#[test]
fn a_put_between_scans_takes_the_pages_it_writes() {
    use super::blocks::{resident_of, Source, HUGE, LEAD};
    let slab = super::Slab::<super::MemEntry>::block_bytes();
    let d = crate::scratch::path("own-puts-paged");
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        sync: super::SyncPolicy::Unlogged,
        atomicity: super::Atomicity::Write,
        seal_bytes: 1 << 20,
        shared_table_bytes: 16 << 20,
        // A machine short of memory sizes the index for less.
        seal_room: false,
        ..super::Options::default()
    };
    let mut db = super::Db::create(&d, opts).unwrap();
    db.append(b"~", b"");
    db.commit().unwrap();
    db.flush().unwrap();
    // A block of the length of the entries' in the pool, all of it written.
    let pool = db.shared.table_pool.0.clone().expect("premise: a pool");
    let src = Source::new(true, Some(pool.clone()));
    let p = src.alloc(slab, false).unwrap();
    // SAFETY: a block of this length, and then given back to its source.
    unsafe {
        std::ptr::write_bytes(p, 0xff, slab);
        src.free(p, slab);
    }
    let held = pool.counts();
    let firsts = |db: &super::Db| {
        let _op = db.op();
        let m = db.mem();
        assert!(m.shared.is_some(), "premise: a shared table");
        assert!(m.vals.block_len() >= HUGE, "premise: blocks of huge pages");
        (
            m.shared.as_ref().unwrap().uid,
            m.vals.blocks[0].load(Relaxed),
            m.vals.block_len(),
            m.entries.blocks[0].load(Relaxed) as *mut u8,
        )
    };
    let (mut before, mut first) = (None, None);
    let mut charges = Vec::new();
    // Each table, held until the pool's count is read: one that has landed
    // gives the pool its index, which the next would take.
    let mut tables = Vec::new();
    for i in 0..3 {
        db.put(&key(i), b"v");
        db.commit().unwrap();
        let (uid, vals, len, entries) = firsts(&db);
        assert_ne!(Some(uid), before, "premise: a table for each put");
        before = Some(uid);
        assert_eq!((vals as usize + LEAD) % HUGE, 0, "{i}");
        #[cfg(not(supdb_emulated))]
        for (p, len) in [(vals, len), (entries, slab)] {
            let came = resident_of(p, len);
            assert!((1..=LEAD / 2).contains(&came), "{i}: {came} of {len}");
        }
        let slots = {
            let _op = db.op();
            charges.push(db.mem().charge.clone());
            tables.push(db.mem().clone());
            db.mem().index().unwrap().slots.len()
        };
        assert!(charges[i as usize].bytes() > len + LEAD, "{i}: all it maps");
        assert_eq!(*first.get_or_insert(slots), slots, "{i}: the index's size");
        // Scans, until one closes the table: the next put is to another.
        let r = db.reader().unwrap();
        let closed = || {
            let _op = db.op();
            db.mem().closed.load(Relaxed)
        };
        for _ in 0..1000 {
            let mut n = 0;
            r.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
            assert_eq!(n, i + 2);
            if closed() {
                break;
            }
        }
        assert!(closed(), "premise: the scans close the table");
    }
    assert_eq!(pool.counts().1, held.1, "a block of the pool's taken");
    drop(tables);
    // The arena's blocks after the first are whole huge pages.
    {
        let _op = db.op();
        let vals = &db.mem().vals;
        vals.install_shared(1, vals.block_len()).unwrap();
        assert_eq!(vals.blocks[1].load(Relaxed) as usize % HUGE, 0);
    }
    // A handle that writes since the scans closed the table has the next one,
    // which is a handle's.
    let w = db.writer().unwrap();
    assert!(w.put(&key(9), b"").unwrap());
    let slots = {
        let _op = db.op();
        db.mem().index().unwrap().slots.len()
    };
    assert_eq!(firsts(&db).1 as usize % HUGE, 0, "a handle's");
    assert!(slots > first.unwrap(), "a handle's: {slots} slots");
    drop((w, db));
    // What each maps goes back whole, the bytes past its first block's too.
    let left: Vec<usize> = charges.iter().map(|c| c.bytes()).collect();
    assert_eq!(left, [0, 0, 0], "bytes of dropped tables");
    let _ = std::fs::remove_dir_all(&d);
}

/// The first value of a table for the writer's own puts, longer than a block:
/// it starts past the block made with the table, which is one block's, and a
/// small one after it reads back beside it.
#[test]
fn a_first_value_past_a_block_starts_past_the_one_made_ahead() {
    let d = crate::scratch::path("own-puts-long");
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        sync: super::SyncPolicy::Unlogged,
        atomicity: super::Atomicity::Write,
        seal_bytes: 64 << 20,
        // A machine short of memory cuts no table under the puts.
        seal_room: false,
        ..super::Options::default()
    };
    let mut db = super::Db::create(&d, opts).unwrap();
    db.append(b"~", b"");
    db.commit().unwrap();
    db.flush().unwrap();
    let block = 1usize << super::ARENA_SHIFT;
    let long: Vec<u8> = (0..block + block / 2).map(|i| (i % 251) as u8).collect();
    db.put(&key(1), &long);
    db.put(&key(2), b"short");
    {
        let _op = db.op();
        let m = db.mem();
        assert!(m.shared.is_some(), "premise: a shared table");
        if cfg!(unix) {
            assert_eq!(m.vals.made_ahead.load(Relaxed), 1, "premise: one ahead");
        }
        assert!(m.vals.shared_used() > 2 * block, "{}", m.vals.shared_used());
    }
    for (k, want) in [(key(1), &long[..]), (key(2), b"short")] {
        let mut got = Vec::new();
        db.read_all(&k, |v| got = v.to_vec()).unwrap();
        assert!(got == want, "{} bytes of {}", got.len(), want.len());
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A lean probe takes only the record of its own key where a slot
/// under the key's tag names another key's record, as two keys that
/// share a tag leave: one whose key is this key and one byte more, and
/// one of this key's length with other bytes. A probe that compared no
/// length would read the longer key's first bytes as this key; one that
/// compared no key would take either.
#[test]
fn a_lean_probe_takes_only_the_record_of_its_key() {
    let m = rewriting(1 << 20);
    let mut l = TableLocal::default();
    let a = b"lean-probe-key-a".to_vec();
    let mut longer = a.clone();
    longer.push(b'+');
    let mut other = a.clone();
    *other.last_mut().unwrap() ^= 1;
    for k in [&longer, &other] {
        assert!(m
            .write_shared(&mut l, None, m.hash(k), k, SharedWrite::Put(b"v"))
            .unwrap());
        let idx = m.index().unwrap();
        let named = (0..idx.slots.len())
            .map(|i| idx.slots[i].load(Relaxed))
            .find(|&s| {
                s != 0
                    && m.lean_find(m.hash(k), k, false).unwrap().unwrap().0
                        == ((s & 0xffff_ffff) - 1) as usize * 8
            })
            .expect("the record's slot");
        // `a`'s first slot, under `a`'s tag, naming the other record.
        let h = m.hash(&a);
        let i = slot_of(h, idx.mask);
        assert_eq!(idx.slots[i].load(Relaxed), 0, "a's first slot is vacant");
        idx.slots[i].store((h & !0xffff_ffff) | (named & 0xffff_ffff), Relaxed);
        assert_eq!(idx.slots[(i + 1) & idx.mask].load(Relaxed), 0);
        assert_eq!(
            m.lean_find(h, &a, false).map(|p| p.is_none()),
            Ok(true),
            "{k:?}"
        );
        assert_eq!(lean(&m, &a), ("absent", vec![]));
        idx.slots[i].store(0, Relaxed);
    }
}

/// The racy copies' cut (`racy_cut`) covers every byte of the range
/// once, in order, each access at its size's alignment, at every
/// address modulo eight and every length to past ten words.
#[test]
fn the_racy_cut_covers_the_range_in_aligned_steps() {
    for a in 64..72usize {
        for len in 0..=80 {
            let mut at = 0;
            super::racy_cut(a, len, |i, n| {
                assert_eq!(i, at, "addr {a} len {len}: a step out of order");
                assert!(matches!(n, 1 | 2 | 4 | 8), "a step of {n}");
                assert_eq!((a + i) % n, 0, "addr {a} len {len}: {n} at {i} unaligned");
                at += n;
            });
            assert_eq!(at, len, "addr {a} len {len}: the steps cover {at}");
        }
    }
}

/// The two sides of the sequence lock make the same accesses on the
/// shared bytes: for every start at every address modulo eight and every
/// length to past ten words, the loads a copy out makes from a range and
/// the stores a copy in makes over it are one list, offset and size,
/// each aligned for its size, covering the range once in order.
#[test]
fn the_racy_copies_make_the_same_accesses_on_both_sides() {
    let mut shared = [0u64; 16];
    let mut private = [0u8; 128];
    let base = shared.as_mut_ptr() as *mut u8;
    for so in 0..8 {
        for len in 0..=80 {
            let (mut out, mut inn) = (Vec::new(), Vec::new());
            // SAFETY: both ranges inside their arrays, one thread.
            unsafe {
                super::racy_copy_out_seen(base.add(so), private.as_mut_ptr(), len, |i, n| {
                    out.push((i, n))
                });
                super::racy_copy_in_seen(private.as_ptr(), base.add(so), len, |i, n| {
                    inn.push((i, n))
                });
            }
            assert_eq!(out, inn, "start {so} len {len}: the sides' accesses differ");
            let mut at = 0;
            for &(i, n) in &out {
                assert_eq!(i, at, "start {so} len {len}: out of order");
                assert_eq!(
                    (base as usize + so + i) % n,
                    0,
                    "start {so} len {len}: {n} at {i}"
                );
                at += n;
            }
            assert_eq!(at, len, "start {so} len {len}: the accesses cover {at}");
        }
    }
}

/// The sequence lock's copies (`racy_copy_out`, `racy_copy_in`) move
/// every byte of every range, at every alignment of either end and every
/// length to past four words, and nothing outside it.
#[test]
fn the_racy_copies_move_every_byte_at_every_alignment_and_length() {
    let src: Vec<u8> = (0..340u32).map(|i| (i * 7 + 3) as u8).collect();
    for so in 0..16 {
        for d in 0..16 {
            for len in 0..=300 {
                let mut out = vec![0xeeu8; 340];
                // SAFETY: both ranges inside their vectors, one thread.
                unsafe { super::racy_copy_out(src.as_ptr().add(so), out.as_mut_ptr().add(d), len) };
                assert_eq!(&out[d..d + len], &src[so..so + len], "out {so} {d} {len}");
                assert!(out[..d].iter().chain(&out[d + len..]).all(|&b| b == 0xee));
                let mut over = vec![0xeeu8; 340];
                // SAFETY: as above.
                unsafe { super::racy_copy_in(src.as_ptr().add(so), over.as_mut_ptr().add(d), len) };
                assert_eq!(&over[d..d + len], &src[so..so + len], "in {so} {d} {len}");
                assert!(over[..d].iter().chain(&over[d + len..]).all(|&b| b == 0xee));
            }
        }
    }
}

/// Writers on threads overwrite a few keys through the lean path, over
/// and over, while readers read them through it: every read ends in
/// the live table with one value that is one put's whole, each a run of
/// one byte, which a read that kept bytes a writer was writing would
/// show.
#[test]
fn readers_read_lean_values_writers_overwrite_lean_and_no_read_is_torn() {
    const KEYS: u64 = 16;
    const PUTS: u64 = 200_000;
    let m = rewriting(64 << 20);
    {
        let mut l = TableLocal::default();
        for i in 0..KEYS {
            let k = key(i);
            assert!(m
                .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(&[1u8; 256]))
                .unwrap());
        }
    }
    let stop = std::sync::atomic::AtomicBool::new(false);
    // Each reader's rounds so far. The writers go on past their puts
    // until every reader has read whole rounds beside them, and the
    // readers read their first round before the writers start: a reader
    // whose thread first ran after the writers had done looked at the
    // stop before its first read and read nothing, beside busy loops.
    let rounds = [
        std::sync::atomic::AtomicU64::new(0),
        std::sync::atomic::AtomicU64::new(0),
    ];
    let started = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..2)
            .map(|me| {
                let (m, stop, rounds, started) = (&m, &stop, &rounds, &started);
                s.spawn(move || {
                    let mut first = true;
                    while first || !stop.load(Relaxed) {
                        for i in 0..KEYS {
                            let (r, vs) = lean(m, &key(i));
                            assert_eq!((r, vs.len()), ("done", 1), "key {i}");
                            let v = &vs[0];
                            assert!(
                                v.len() == 256 && v.iter().all(|&b| b == v[0]),
                                "a value torn by an overwrite"
                            );
                        }
                        rounds[me].fetch_add(1, Relaxed);
                        if std::mem::take(&mut first) {
                            started.wait();
                        }
                    }
                })
            })
            .collect();
        let writers: Vec<_> = (0..2u64)
            .map(|w| {
                let (m, rounds, started) = (&m, &rounds, &started);
                s.spawn(move || {
                    started.wait();
                    let at = [rounds[0].load(Relaxed), rounds[1].load(Relaxed)];
                    let beside = || (0..2).all(|r| rounds[r].load(Relaxed) >= at[r] + 2);
                    let mut l = TableLocal::default();
                    let mut n = 0u64;
                    while n < PUTS || !beside() {
                        let k = key((n + w) % KEYS);
                        let v = [(2 + (n * 2 + w) % 250) as u8; 256];
                        assert_eq!(
                            m.lean_overwrite(&mut l, m.hash(&k), &k, &v, None),
                            LeanWrite::Done
                        );
                        n += 1;
                    }
                })
            })
            .collect();
        for h in writers {
            h.join().unwrap();
        }
        stop.store(true, Relaxed);
        for h in readers {
            h.join().unwrap();
        }
    });
    for r in &rounds {
        assert!(
            r.load(Relaxed) >= 3,
            "a reader read {} rounds, one before the writes and not two beside them",
            r.load(Relaxed)
        );
    }
}

/// A read of a table that rewrites in place through the plain value
/// read, which hands out the bytes where they lie, is refused in a
/// checked build: only the copy under the record's lock may read them.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "read without its record's lock")]
fn a_plain_read_of_a_table_that_rewrites_is_refused() {
    let m = rewriting(1 << 20);
    let mut l = TableLocal::default();
    let k = key(1);
    assert!(m
        .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"v"))
        .unwrap());
    let (_, e) = m.probe_entry(m.hash(&k), &k).unwrap();
    let _ = m.value_at(MemTable::head(e) as usize);
}

// Each test of a writer's path again over a table of records.
#[test]
fn writers_on_threads_make_one_entry_a_key_and_lose_no_write_as_records() {
    as_records(writers_on_threads_make_one_entry_a_key_and_lose_no_write);
}
#[test]
fn two_writers_inserting_at_once_leave_the_length_past_both_as_records() {
    as_records(two_writers_inserting_at_once_leave_the_length_past_both);
}
#[test]
fn the_length_waits_at_an_entry_claimed_and_not_written_as_records() {
    as_records(the_length_waits_at_an_entry_claimed_and_not_written);
}
#[test]
fn a_walks_length_covers_a_put_that_returned_above_a_claim_in_flight_as_records() {
    as_records(a_walks_length_covers_a_put_that_returned_above_a_claim_in_flight);
}
#[test]
fn a_full_shared_table_refuses_a_put_and_writes_nothing_of_it_as_records() {
    as_records(a_full_shared_table_refuses_a_put_and_writes_nothing_of_it);
}
#[test]
fn an_insert_refused_past_its_slot_cuts_no_other_keys_probe_as_records() {
    as_records(an_insert_refused_past_its_slot_cuts_no_other_keys_probe);
}
#[test]
fn an_insert_refused_past_its_slot_cuts_no_other_keys_probe_lazy() {
    as_lazy(an_insert_refused_past_its_slot_cuts_no_other_keys_probe);
}
#[test]
fn a_put_reuses_what_it_replaced_once_no_reader_can_hold_it_as_records() {
    as_records(a_put_reuses_what_it_replaced_once_no_reader_can_hold_it);
}
#[test]
fn writers_reuse_beside_pinned_readers_and_no_read_is_torn_as_records() {
    as_records(writers_reuse_beside_pinned_readers_and_no_read_is_torn);
}
#[test]
fn writers_on_threads_reuse_one_anothers_ranges_as_records() {
    as_records(writers_on_threads_reuse_one_anothers_ranges);
}

// And over a table of records whose length its readers carry.
#[test]
fn writers_on_threads_make_one_entry_a_key_and_lose_no_write_lazy() {
    as_lazy(writers_on_threads_make_one_entry_a_key_and_lose_no_write);
}
#[test]
fn two_writers_inserting_at_once_leave_the_length_past_both_lazy() {
    as_lazy(two_writers_inserting_at_once_leave_the_length_past_both);
}
#[test]
fn the_length_waits_at_an_entry_claimed_and_not_written_lazy() {
    as_lazy(the_length_waits_at_an_entry_claimed_and_not_written);
}
#[test]
fn a_walks_length_covers_a_put_that_returned_above_a_claim_in_flight_lazy() {
    as_lazy(a_walks_length_covers_a_put_that_returned_above_a_claim_in_flight);
}
#[test]
fn a_full_shared_table_refuses_a_put_and_writes_nothing_of_it_lazy() {
    as_lazy(a_full_shared_table_refuses_a_put_and_writes_nothing_of_it);
}
#[test]
fn a_put_reuses_what_it_replaced_once_no_reader_can_hold_it_lazy() {
    as_lazy(a_put_reuses_what_it_replaced_once_no_reader_can_hold_it);
}
#[test]
fn writers_reuse_beside_pinned_readers_and_no_read_is_torn_lazy() {
    as_lazy(writers_reuse_beside_pinned_readers_and_no_read_is_torn);
}
#[test]
fn writers_on_threads_reuse_one_anothers_ranges_lazy() {
    as_lazy(writers_on_threads_reuse_one_anothers_ranges);
}

/// A table of records made whole or not, of `cap` bytes, on huge
/// pages or not.
fn whole(cap: usize, huge: bool, made: bool) -> MemTable {
    of_slots(cap, 0, huge, made)
}

/// `whole` with an index of `slots`, or of what `cap` asks for at zero.
fn of_slots(cap: usize, slots: usize, huge: bool, made: bool) -> MemTable {
    let m = MemTable::new_shared(
        BlockShape {
            index_populated: true,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        cap,
        slots,
        true,
        true,
        true,
        true,
        huge,
        true,
    )
    .unwrap();
    if made {
        m.populate_shared().unwrap();
    }
    m
}

/// A table made ahead of its writers is made whole only where its top has
/// room for that beside what it holds already. Where it has not, it is
/// blocks of the arena in half of what is left, and no entry: made to its
/// top, or past it, a table is one its first commit seals.
#[test]
fn a_table_is_made_ahead_in_half_of_a_room_that_does_not_hold_it() {
    let fresh = || whole(24 << 20, false, false);
    let all = fresh().populate_shared().unwrap();
    let block = fresh().vals.block_len();
    for (left, want) in [
        (all, all),
        (all - 1, (all - 1) / 2 / block * block),
        (5 * block, 2 * block),
        (block, 0),
        (0, 0),
    ] {
        let m = fresh();
        let had = m.charge.bytes();
        assert!(had > 0, "its index is the table's already");
        m.charge.set_room(had + left, 0);
        assert_eq!(m.populate_shared().unwrap(), want, "{left} left");
        assert_eq!(m.charge.bytes(), had + want);
        assert_eq!(m.vals.made_ahead.load(Acquire), want.min(24 << 20) / block);
        assert_eq!(m.entries.blocks[0].load(Acquire).is_null(), want < all);
    }
}

/// A table made whole (`MemTable::populate_shared`) has every block of
/// its value arena up to its cap, each a block's bytes, and the slab's
/// blocks for the entries its index takes at half load, made and every
/// page of them resident before a writer comes, and no block past
/// either; the bytes it answers are those. A table not made whole has
/// no block of either. Writes into the one made whole land and read
/// back. Read off `mincore`, and so not under qemu-user, which passes
/// no `MADV_POPULATE_WRITE` to the kernel
/// (`blocks::a_populating_source_maps_a_zeroed_block_written_and_no_other`).
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_table_made_whole_has_its_arena_and_slab_resident_before_a_write() {
    use super::{blocks, MemEntry, Slab, SLAB_BLOCK};
    let cap = 6usize << 20;
    for huge in [true, false] {
        let bare = whole(cap, huge, false);
        assert!(bare.vals.blocks[0].load(Acquire).is_null(), "huge {huge}");
        assert!(
            bare.entries.blocks[0].load(Acquire).is_null(),
            "huge {huge}"
        );
        assert_eq!(bare.vals.made_ahead.load(Acquire), 0);

        let m = whole(cap, huge, false);
        let bytes = m.populate_shared().unwrap();
        let block = m.vals.block_len();
        let n = cap.div_ceil(block);
        assert!(n >= 2, "the cap is over a block, or the loop is not held");
        assert_eq!(m.vals.made_ahead.load(Acquire), n, "huge {huge}");
        let mut want = 0;
        for b in 0..n {
            let p = m.vals.blocks[b].load(Acquire);
            assert!(!p.is_null(), "huge {huge}: arena block {b}");
            assert_eq!(m.vals.caps[b].load(Acquire), block, "block {b}");
            assert_eq!(
                blocks::resident_of(p, block),
                block,
                "huge {huge}: arena block {b} resident"
            );
            want += block;
        }
        assert!(
            m.vals.blocks[n].load(Acquire).is_null(),
            "huge {huge}: no arena block past the cap"
        );
        let slots = m.index().unwrap().slots.len();
        let slab = Slab::<MemEntry>::block_bytes();
        let slabs = (slots / 2).div_ceil(SLAB_BLOCK);
        assert!(slabs >= 2, "the index takes over a slab block's entries");
        for i in 0..slabs {
            let p = m.entries.blocks[i].load(Acquire) as *mut u8;
            assert!(!p.is_null(), "huge {huge}: slab block {i}");
            assert_eq!(
                blocks::resident_of(p, slab),
                slab,
                "huge {huge}: slab block {i} resident"
            );
            want += slab;
        }
        assert!(
            m.entries.blocks[slabs].load(Acquire).is_null(),
            "huge {huge}: no slab block past the index's entries"
        );
        assert_eq!(bytes, want, "huge {huge}: the bytes made");

        let mut l = TableLocal::default();
        for i in 0..200 {
            let k = key(i);
            let v = format!("made-{i}");
            assert!(m
                .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(v.as_bytes()))
                .unwrap());
        }
        for i in 0..200 {
            let k = key(i);
            assert_eq!(
                copied(&m, &k).map(|(v, _)| v),
                Some(vec![format!("made-{i}").into_bytes()]),
                "huge {huge}: key {i}"
            );
        }
    }
}

/// The entries a table is made whole with are those its index takes at half
/// load, and where its bytes hold fewer keys than that, at the least a record is
/// taken to lay down (`SHARED_ENTRY_BYTES`), as many as they hold. Keys that lay
/// down less fill a table past them, on entries made as they are claimed.
#[test]
fn the_entries_made_ahead_are_held_to_the_slots_and_to_the_bytes() {
    use super::{MemEntry, Slab, SHARED_ENTRY_BYTES, SLAB_BLOCK};
    let cap = 2 * SLAB_BLOCK * SHARED_ENTRY_BYTES;
    let blocks = |m: &MemTable| {
        let made = |b: &&std::sync::atomic::AtomicPtr<MemEntry>| !b.load(Acquire).is_null();
        m.entries.blocks.iter().filter(made).count()
    };
    // The blocks of entries half the slots take, and those made.
    for (asked, want) in [(1, 1), (2, 2), (16, 2)] {
        let m = of_slots(cap, 2 * asked * SLAB_BLOCK, false, false);
        let slots = m.index().unwrap().slots.len();
        assert_eq!(slots, 2 * asked * SLAB_BLOCK, "premise: as asked");
        let arena = cap.next_multiple_of(m.vals.block_len());
        let slab = want * Slab::<MemEntry>::block_bytes();
        assert_eq!(m.populate_shared().unwrap(), arena + slab, "{asked}");
        assert_eq!(blocks(&m), want, "{asked}");
    }
    let m = of_slots(cap, 32 * SLAB_BLOCK, false, true);
    let mut l = TableLocal::default();
    let mut put = |n: u64| {
        let k = n.to_be_bytes();
        m.write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b""))
            .unwrap()
    };
    let n = (0..).find(|&n| !put(n)).unwrap();
    assert!(n as usize > 2 * SLAB_BLOCK, "premise: past them, {n} keys");
    assert!(m.vals.shared_used() >= cap, "premise: full by its bytes");
    assert_eq!((blocks(&m), m.len()), (3, n as usize), "made as they come");
    for i in [0, 2 * SLAB_BLOCK as u64, n - 1] {
        let got = copied(&m, &i.to_be_bytes());
        assert_eq!(got, Some((vec![vec![]], true)), "key {i}");
    }
}

/// A range of over half a block takes one allocation over
/// block-aligned blocks of its own, and the blocks a table made whole
/// has ahead are a block's bytes each: such a range is laid past them,
/// where its allocation is its own, and with the arena's end past the
/// cap the table's strides are done. In a table not made whole it is
/// laid at the arena's end as it always was, and the strides go on.
/// And a value of that size put into a table made whole reads back
/// whole beside the keys before it.
#[test]
fn a_range_over_a_block_is_laid_past_the_blocks_made_ahead() {
    let cap = 6usize << 20;
    let m = whole(cap, false, true);
    let block = m.vals.block_len();
    let n = cap.div_ceil(block);
    let at = m.vals.reserve_shared_large(block + 1).unwrap().unwrap();
    assert_eq!(at, n * block, "past the blocks made ahead");
    assert_eq!(
        m.vals.caps[n].load(Acquire),
        2 * block,
        "its own allocation"
    );
    let mut stride = Stride::default();
    assert!(
        m.vals
            .reserve_shared(&mut stride, 64, cap, |e| panic!("{e}"))
            .is_none(),
        "the arena's end is past the cap"
    );

    // With room past the range, so that the strides after it show.
    let roomy = 4 * block;
    let bare = whole(roomy, false, false);
    assert_eq!(bare.vals.reserve_shared_large(block + 1).unwrap(), Some(0));
    assert_eq!(bare.vals.caps[0].load(Acquire), 2 * block);
    let mut stride = Stride::default();
    assert_eq!(
        bare.vals
            .reserve_shared(&mut stride, 64, roomy, |e| panic!("{e}")),
        Some(2 * block),
        "a table not made whole goes on past the range"
    );

    let m = whole(cap, false, true);
    let mut l = TableLocal::default();
    for i in 0..50 {
        let k = key(i);
        assert!(m
            .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"small"))
            .unwrap());
    }
    let big: Vec<u8> = (0..block + 4096).map(|i| (i % 251) as u8).collect();
    let k = key(1000);
    assert!(m
        .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(&big))
        .unwrap());
    assert_eq!(
        copied(&m, &k).map(|(v, _)| v),
        Some(vec![big]),
        "the value over a block"
    );
    for i in 0..50 {
        assert_eq!(
            copied(&m, &key(i)).map(|(v, _)| v),
            Some(vec![b"small".to_vec()]),
            "key {i} beside it"
        );
    }
}

/// A shared table that asks for huge pages
/// has its value arena, where its records lie, and its index mapped
/// advised onto them, and one that does not has neither: read off the
/// kernel's flags for the mapping that holds a record and the index.
/// Not under qemu-user (`supdb_emulated`), which answers the advice
/// and passes it to no kernel, so no mapping there carries the flag
/// (`blocks::a_huge_source_maps_its_large_blocks_aligned_and_advised_and_pools_none`);
/// the native ARM leg runs it.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_shared_table_on_huge_pages_maps_its_records_and_index_there() {
    if !std::path::Path::new("/sys/kernel/mm/transparent_hugepage/enabled").exists() {
        return;
    }
    let advised = |p: *const u8| {
        super::blocks::vm_flags(p)
            .split_whitespace()
            .any(|f| f == "hg")
    };
    for huge in [true, false] {
        let m = MemTable::new_shared(
            BlockShape {
                index_populated: false,
                seed: crate::db::test_seed(),
                pool: None,
                tables: None,
            },
            64 << 20,
            1 << 20,
            true,
            true,
            true,
            true,
            huge,
            true,
        )
        .unwrap();
        let mut l = TableLocal::default();
        let k = key(1);
        assert!(m
            .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"v"))
            .unwrap());
        let (_, p) = m.lean_find(m.hash(&k), &k, false).unwrap().unwrap();
        let idx = m.index().unwrap();
        assert_eq!(advised(p), huge, "the record's mapping, huge {huge}");
        assert_eq!(
            advised(idx.slots.as_ptr() as *const u8),
            huge,
            "the index's mapping, huge {huge}"
        );
    }
}

/// A table whose length its readers carry leaves it where it is at
/// every insert, and the first read of it carries it over every entry
/// written; a table whose inserts carry it has it at every entry the
/// moment each insert returns.
#[test]
fn an_insert_leaves_the_length_to_its_readers_where_the_table_says() {
    for lazy in [true, false] {
        LAZY.with(|r| r.set(lazy));
        RECORDS.with(|r| r.set(true));
        let m = table(1 << 20);
        let mut l = TableLocal::default();
        for i in 0..100 {
            let k = key(i);
            assert!(m
                .write_shared(&mut l, None, m.hash(&k), &k, SharedWrite::Put(b"v"))
                .unwrap());
        }
        let carried = m.entries.len();
        assert_eq!(carried, if lazy { 0 } else { 100 }, "lazy {lazy}");
        assert_eq!(m.len(), 100, "lazy {lazy}: a read carries it");
        assert_eq!(m.entries.len(), 100, "lazy {lazy}: and leaves it carried");
    }
}

/// The range a read-modify-write replaces (`MemTable::rmw_shared`) is
/// written again under a snapshot taken before its table was made, and
/// waits for one taken after.
#[test]
fn a_range_a_read_modify_write_replaced_waits_for_the_snapshots_that_hold_its_table() {
    for older in [true, false] {
        let rd = Readers::new(false);
        let s = rd.claim().unwrap();
        rd.pin(s);
        let end = rd.close_at(&rd.slots[s]);
        let mut m = shaped(64 << 20, true);
        m.born = end + u64::from(older);
        rd.bump();
        let mut l = TableLocal::default();
        const WRITES: u64 = 20_000;
        for n in 0..WRITES {
            let v = [n as u8; 100];
            let k = key(n % 8);
            let h = m.hash(&k);
            if n < 8 {
                assert!(m
                    .write_shared(&mut l, Some(&rd), h, &k, SharedWrite::Put(&v))
                    .unwrap());
                continue;
            }
            let mut old = super::OldValues::new();
            let done = m.rmw_shared(&mut l, Some(&rd), h, &k, &v, &mut old);
            assert!(matches!(done, SharedRmw::Whole(true)));
        }
        let used = m.vals.shared_used();
        if older {
            assert!(used < 1 << 20, "{used} bytes for eight keys");
        } else {
            assert!(used as u64 > WRITES * 100, "{used} bytes, some reused");
        }
        rd.release(s);
    }
}

/// A read that waits at a held stripe as its thread ends, by a local that
/// outlived the count of such waits, goes on: a panic in the drop of a
/// thread's local ends the process.
#[test]
fn a_wait_at_a_stripe_at_its_threads_end_goes_on() {
    /// The count found gone, and the wait returned.
    type Said = std::sync::Arc<std::sync::Mutex<Option<(bool, bool)>>>;
    struct Last(Said);
    impl Drop for Last {
        fn drop(&mut self) {
            let gone = super::STRIPE_WAITS.try_with(|_| ()).is_err();
            let went_on = std::panic::catch_unwind(super::stripe_waited).is_ok();
            *self.0.lock().unwrap() = Some((gone, went_on));
        }
    }
    thread_local! {
        static LAST: std::cell::RefCell<Option<Last>> = const { std::cell::RefCell::new(None) };
    }
    let said = Said::default();
    let to = said.clone();
    // The thread's last local made first, and so dropped last.
    std::thread::spawn(move || {
        LAST.with(|l| *l.borrow_mut() = Some(Last(to)));
        super::STRIPE_WAITS.with(|w| *w.borrow_mut() = Some(Default::default()));
        super::stripe_waited();
    })
    .join()
    .unwrap();
    assert_eq!(*said.lock().unwrap(), Some((true, true)));
}

/// A key asked for whose tag is a shorter key's, the shorter one's record the
/// last of its block: a lookup of the longer reads no further than the record
/// goes, and finds none of its own.
///
/// The longer key is of four thousand bytes, past the block's end from where
/// the record stands, and its tag is the shorter's by a search over both.
#[test]
fn a_long_key_of_a_short_records_tag_is_asked_for_at_a_blocks_end() {
    use crate::db::{Atomicity, Db, Options, SyncPolicy, Upkeep};
    let d = crate::scratch::path("long-tag");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(
        &d,
        Options {
            sync: SyncPolicy::Unlogged,
            atomicity: Atomicity::Write,
            shared_writers: true,
            shared_table_bytes: 64 << 20,
            scan_block_cache: false,
            direct_ingest: false,
            upkeep: Upkeep::Inline,
            // A machine short of memory cuts no table under the puts.
            seal_room: false,
            ..Options::default()
        },
    )
    .unwrap();
    let r = db.writer().unwrap();
    let tag = |k: &[u8]| (r.mem().hash(k) >> 32) as u32;
    let long_key = |i: u32| {
        let mut k = vec![b'x'; 4000];
        k[..4].copy_from_slice(&i.to_le_bytes());
        k
    };
    let longs: std::collections::HashMap<u32, u32> =
        (0..20_000).map(|i| (tag(&long_key(i)), i)).collect();
    let (short, long) = (0u64..)
        .map(u64::to_le_bytes)
        .find_map(|k| longs.get(&tag(&k)).map(|&i| (k, long_key(i))))
        .unwrap();
    let block = r.mem().vals.block_len();
    let left = || {
        let s = r.shared_local.borrow().vals;
        s.end.is_multiple_of(block).then(|| s.end - s.at)
    };
    for n in 0.. {
        assert!(r
            .put(format!("filler{n:010}").as_bytes(), &[7; 40])
            .unwrap());
        if left().is_some_and(|l| (200..2000).contains(&l)) {
            break;
        }
    }
    assert!(r.put(&short, b"short").unwrap());
    assert!(
        left().is_some_and(|l| l < 2000),
        "premise: the block's last"
    );
    assert_eq!(tag(&short), tag(&long), "premise: one tag");
    let value = |k: &[u8]| {
        let mut got = Vec::new();
        r.read_all(k, |v| got.push(v.to_vec())).unwrap();
        got
    };
    assert_eq!(value(&long), Vec::<Vec<u8>>::new(), "a read");
    assert!(r.put(&long, b"long").unwrap(), "a put");
    assert_eq!(value(&long), [b"long".to_vec()]);
    assert_eq!(value(&short), [b"short".to_vec()]);
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A record's lock word counts its overwrites and goes round at its end, under
/// either hold: a read's there is the greatest word, beside which another read
/// keeps its first copy, and is given back as it was; and the overwrite there
/// lands, and the key is read and overwritten after it.
#[test]
fn a_lock_word_at_its_end_goes_round() {
    let m: &'static MemTable = Box::leak(Box::new(rewriting(1 << 20)));
    let mut l = TableLocal::default();
    let k = key(1);
    let h = m.hash(&k);
    assert!(m
        .write_shared(&mut l, None, h, &k, SharedWrite::Put(b"a"))
        .unwrap());
    let word = lock_at(m, &k);
    let last = 0u32.wrapping_sub(LOCK_STEP);
    word.store(last, Relaxed);
    assert_eq!(
        last + HeldBy::Reader as u32,
        u32::MAX,
        "a read's hold there"
    );
    let what = "a read beside a read's hold";
    let (met, got) = beside_a_hold(what, m, &k, HeldBy::Reader, || copied(m, &k));
    assert_eq!((met.waited, met.copies), (false, 1), "{what}");
    assert_eq!(got, Some((vec![b"a".to_vec()], true)), "{what}");
    assert_eq!(word.load(Relaxed), last, "given back as it was");
    for (v, after) in [(b"b", 0), (b"c", LOCK_STEP)] {
        assert_eq!(m.lean_overwrite(&mut l, h, &k, v, None), LeanWrite::Done);
        assert_eq!(word.load(Relaxed), after, "the first version, and the next");
        assert_eq!(copied(m, &k), Some((vec![v.to_vec()], true)));
    }
}

/// The modes by the names they had in the suite this one is timed against
/// (`Options::respell`): no frames is no log, beside a put in place or a table
/// every thread writes each write by itself, and under a policy that logs a
/// refusal that leaves the directory as it was.
#[test]
fn the_older_names_open_the_modes() {
    use crate::db::{Atomicity, Db, Options, SyncPolicy, Upkeep};
    let d = crate::scratch::path("older-names");
    let _ = std::fs::remove_dir_all(&d);
    let older = |sync, put_in_place, shared_writers, share_on_write| Options {
        sync,
        held_frames: false,
        put_in_place,
        shared_writers,
        share_on_write,
        scan_block_cache: false,
        direct_ingest: false,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    for sync in [SyncPolicy::Always, SyncPolicy::EveryN(8)] {
        let e = Db::create(&d, older(sync, true, false, true))
            .err()
            .expect("a policy that logs");
        assert!(
            e.to_string().contains("held_frames off keeps no log"),
            "{e}"
        );
        assert!(!d.exists(), "nothing made by a refused create");
    }
    let (batch, write) = (Atomicity::Batch, Atomicity::Write);
    for (opts, atomicity, shares, puts_share) in [
        (
            older(SyncPolicy::Explicit, false, false, true),
            batch,
            true,
            false,
        ),
        (
            older(SyncPolicy::Explicit, false, false, false),
            batch,
            false,
            false,
        ),
        (
            older(SyncPolicy::Explicit, true, false, true),
            write,
            true,
            true,
        ),
        (
            older(SyncPolicy::Unlogged, true, false, false),
            write,
            true,
            true,
        ),
        (
            older(SyncPolicy::Explicit, false, true, true),
            write,
            false,
            false,
        ),
    ] {
        let db = Db::create(&d, opts).unwrap();
        assert_eq!(db.opts.sync, SyncPolicy::Unlogged);
        assert_eq!(db.opts.atomicity, atomicity);
        assert_eq!(
            (db.shared.shares, db.shared.puts_share),
            (shares, puts_share)
        );
        drop(db);
        std::fs::remove_dir_all(&d).unwrap();
    }
    // The names alone, and the modes alone, say nothing of each other.
    let db = Db::create(
        &d,
        Options {
            put_in_place: true,
            shared_fall_always: true,
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(
        (db.opts.sync, db.opts.atomicity),
        (SyncPolicy::Always, batch)
    );
    assert!(!db.shared.shares && !db.shared.puts_share);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// `supdb-heldnoframes` by those names: the writer's puts stay in a table of
/// its own, seen at its commit and dropped by a rollback, until a handle asks
/// to write, and the commit after that shares the table with it.
#[test]
fn by_the_older_names_the_writer_batches_until_a_handle_writes() {
    use crate::db::{Db, Options, SyncPolicy};
    let d = crate::scratch::path("older-batches");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(
        &d,
        Options {
            sync: SyncPolicy::Explicit,
            held_frames: false,
            ..Options::default()
        },
    )
    .unwrap();
    let r = db.reader().unwrap();
    let value = |k: &[u8]| {
        let mut got = Vec::new();
        r.read_all(k, |v| got.push(v.to_vec())).unwrap();
        got
    };
    for v in [b"one", b"two"] {
        db.put(b"b", v);
        db.put(b"a", v);
        db.commit().unwrap();
    }
    let shared = |r: &crate::db::Reader| {
        let _op = r.entered();
        r.mem().shared.is_some()
    };
    assert!(
        !shared(&r) && db.share_puts == [false; 2],
        "the writer's puts ask for no shared table"
    );
    assert_eq!(value(b"a"), [b"two".to_vec()]);
    db.put(b"a", b"not yet");
    assert_eq!(value(b"a"), [b"two".to_vec()], "seen at its commit");
    db.rollback().unwrap();
    db.commit().unwrap();
    assert_eq!(value(b"a"), [b"two".to_vec()], "dropped whole");
    // The handle is answered to come again after a commit, which shares.
    assert!(!r.put(b"a", b"three").unwrap());
    db.commit().unwrap();
    assert!(shared(&r), "shared for the handle");
    assert!(r.put(b"a", b"three").unwrap());
    db.put(b"b", b"three");
    db.commit().unwrap();
    assert_eq!(
        (value(b"a"), value(b"b")),
        (vec![b"three".to_vec()], vec![b"three".to_vec()])
    );
    assert!(shared(&r), "premise: written while shared");
    assert_eq!(
        db.share_puts, [false; 2],
        "a put to it asks for no next one"
    );
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A store that takes each write by itself, its run come to a seal's size with
/// nothing committed of it since.
fn a_run_due(name: &str) -> (std::path::PathBuf, crate::db::Db) {
    const SEAL: usize = 64 << 10;
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = crate::db::Db::create(
        &dir,
        crate::Options {
            atomicity: crate::Atomicity::Write,
            sync: crate::SyncPolicy::Unlogged,
            seal_bytes: SEAL,
            ..Default::default()
        },
    )
    .unwrap();
    let mut n = 0u32;
    while db.live_table_bytes() < SEAL {
        db.put(format!("k{n:08}").as_bytes(), &[7; 100]);
        if n == 0 {
            db.commit().unwrap();
        }
        n += 1;
    }
    assert!(db.direct.is_some(), "premise: a run, begun");
    assert!(!db.table_handed(), "premise: held by nothing yet");
    (dir, db)
}

/// Under a failure the store keeps, a run that has come to a seal's size is
/// held from no write: every call answers the failure there, and no close is
/// asked of the device ahead of a write.
#[test]
fn a_kept_failure_holds_no_run_from_its_writes() {
    let (dir, mut db) = a_run_due("kept-holds-no-run");
    {
        let _op = db.op();
        assert!(db.run_waits(), "premise: a run");
        db.keep_lost(std::io::Error::other("a barrier"));
        db.hold_run_writes();
    }
    assert!(!db.table_handed(), "held for a close nobody may ask");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A run held for its size before the store kept a failure is closed by the next
/// write all the same, and the write is made and read as each is by itself: its
/// writer has hashed no dropped batch, which alone leaves a run standing there
/// (`Db::close_cut_run`). The commit answers what is kept.
#[test]
fn a_run_held_before_a_kept_failure_is_closed_by_the_next_write() {
    let (dir, mut db) = a_run_due("kept-closes-held");
    let h = db.reader().unwrap();
    {
        let _op = db.op();
        db.hold_run_writes();
        assert!(db.run_waits(), "premise: a run");
        db.keep_lost(std::io::Error::other("a barrier"));
    }
    assert!(db.table_handed(), "premise: held");
    db.put(b"x", b"1");
    assert!(db.direct.is_none(), "the close is made");
    for (r, who) in [(&db.r, "the writer"), (&h, "a handle")] {
        assert_eq!(r.count(b"x").unwrap(), 1, "{who}: the write");
        assert_eq!(r.count(b"k00000000").unwrap(), 1, "{who}: the run");
    }
    let e = db.commit().expect_err("the kept failure");
    assert_eq!(e.kind(), crate::ErrorKind::Kept, "{e}");
    drop((h, db));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A run whose close the device refused is closed by the write that ends it
/// once the store keeps a failure: the refusal stands for no try there, since
/// the close asks the device for nothing, and is made.
#[test]
fn a_kept_failure_lets_a_write_end_a_run_refused_its_close() {
    let dir = crate::scratch::path("kept-refused-close");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = crate::db::Db::create(
        &dir,
        crate::Options {
            sync: crate::SyncPolicy::Explicit,
            ..Default::default()
        },
    )
    .unwrap();
    db.append(b"a", b"1");
    db.append(b"b", b"2");
    db.commit().unwrap();
    assert!(db.direct.is_some(), "premise: a run");
    db.fail_next_run_write();
    db.delete(b"a");
    assert!(db.direct.is_some(), "premise: the close refused");
    assert_eq!(db.count(b"a").unwrap(), 1, "premise: not taken");
    let e = std::io::Error::other("a seal's fsync");
    db.shared.wedge(crate::db::KEPT_SEAL, &e);
    db.put_if(b"c", None, b"3").expect_err("the kept failure");
    assert!(db.lost.is_some(), "premise: kept");
    db.delete(b"b");
    assert!(db.direct.is_none(), "the close is made");
    db.commit().expect_err("the kept failure");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
