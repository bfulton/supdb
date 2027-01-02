//! One writer's lives held to a model, answer by answer: what each isolation
//! lets a handle read while the writer writes, writes on a condition,
//! commits transactions, rolls back, syncs, flushes, meets a failed write or
//! a failed sync of its log, crashes, drops and closes.
//!
//! The writer's order is one thread's and its seed's. After each of its
//! calls the writer and a handle of each isolation are read whole; scans,
//! cursors and reads inside a scan stand across turns of the writer; and in
//! half the lives a `Latest` and a `Dirty` handle read on threads of their
//! own, each answer held to what may stand at some moment of the read. An
//! open is held to the states a crash, a drop or a close may leave.
//!
//! It sees a rollback that leaves the batch in the log's staged frames, a
//! rollback that leaves it in the table, a transaction's write on a
//! condition decided without the transaction's own writes, a failed sync of
//! the log that is not kept, a commit shown to `Latest` before its sync, and a
//! `Dirty` read that loses the staged writes of a run as it is cut:
//! each was put into the engine and failed every mode it can occur in.
//!
//! A life counts what it is for and a test asserts the counts: the runs of
//! ordered ingest a write out of order cut with writes staged above all,
//! since keys drawn alone almost never make one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use supdb::{Db, Isolation, Options, Reader, SyncPolicy};

mod common;
use common::{kv, scratch, vf};

/// The keys the lives write out of order, and read one at a time.
const KEYS: u64 = 48;
/// The first key of the ordered stretches, past every one of `KEYS`.
const ORDERED: u64 = 1000;
/// More keys than a store here holds: a scan's limit.
const WHOLE: usize = 1 << 20;
/// A key past the longest a record takes, which a commit refuses.
const TOO_LONG: usize = 65_536;

/// A key's values by their ids, oldest first (`value`).
type Model = BTreeMap<u64, Vec<u64>>;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// How a store spells its keys. Key 0 is the empty key; key 1 is above every
/// other in a store that has such a key, over which no ordered run opens.
#[derive(Clone, Copy)]
struct Keys {
    top: bool,
}

impl Keys {
    fn key(self, i: u64) -> Vec<u8> {
        match i {
            0 => Vec::new(),
            1 if self.top => vec![0xff; 9],
            _ => format!("user{i:06}").into_bytes(),
        }
    }
}

fn key_of(k: &[u8]) -> u64 {
    match k.first() {
        None => 0,
        Some(0xff) => 1,
        Some(_) => std::str::from_utf8(&k[4..]).unwrap().parse().unwrap(),
    }
}

/// The value of an id: the id, then filler of a length the id draws, a few
/// of them past a page.
fn value(id: u64) -> Vec<u8> {
    let mut rng = Rng(id);
    let len = match rng.next() % 40 {
        0 => 5000,
        1..=6 => 900,
        _ => 8 + rng.next() as usize % 90,
    };
    let mut v = id.to_le_bytes().to_vec();
    v.resize(len, id as u8);
    v
}

fn id_of(v: &[u8]) -> u64 {
    let id = u64::from_le_bytes(v[..8].try_into().unwrap());
    assert!(v == value(id), "value {id} read with other bytes");
    id
}

#[derive(Clone, Copy, Debug)]
enum Write {
    Append(u64, u64),
    Put(u64, u64),
    Delete(u64),
}

fn apply(m: &mut Model, w: Write) {
    match w {
        Write::Append(k, id) => m.entry(k).or_default().push(id),
        Write::Put(k, id) => {
            m.insert(k, vec![id]);
        }
        Write::Delete(k) => {
            m.remove(&k);
        }
    }
}

fn last_of(m: &Model, k: u64) -> Option<u64> {
    m.get(&k).and_then(|v| v.last().copied())
}

fn first_of(m: &Model, k: u64) -> Option<u64> {
    m.get(&k).and_then(|v| v.first().copied())
}

/// The keys the two differ at, as many as a message holds.
fn diff(got: &Model, want: &Model) -> String {
    let mut s = String::new();
    for k in got.keys().chain(want.keys()).collect::<BTreeSet<_>>() {
        if s.len() < 900 && got.get(k) != want.get(k) {
            s += &format!("key {k} {:?} for {:?}; ", got.get(k), want.get(k));
        }
    }
    s
}

fn scan_of(r: &Reader) -> Model {
    let mut m = Model::new();
    r.scan(
        b"",
        WHOLE,
        kv(&mut |k, v| m.entry(key_of(k)).or_default().push(id_of(v))),
    )
    .unwrap();
    m
}

fn read_of(r: &Reader, key: &[u8]) -> Vec<u64> {
    let mut ids = Vec::new();
    r.read_all(key, vf(&mut |v| ids.push(id_of(v)))).unwrap();
    ids
}

/// What a handle on another thread may read from one of the writer's steps
/// to the next.
struct Moment {
    what: String,
    /// The states a `Latest` read may answer.
    latest: Vec<Arc<Model>>,
    /// The states a `Dirty` read may answer.
    dirty: Vec<Arc<Model>>,
    /// A batch whose commit has not answered. A `Latest` read may hold it,
    /// and then the commit may not fail.
    pending: Option<Arc<Model>>,
    pending_read: bool,
}

/// The writer's moments so far, for the handles that read beside it.
#[derive(Default)]
struct Ledger {
    moments: Mutex<Vec<Moment>>,
    stop: AtomicBool,
    /// Reads that ended at a later moment than they began at.
    beside: AtomicU64,
    /// `Dirty` reads of a transaction applied in part, which that isolation
    /// lets a handle see (`Isolation::Dirty`).
    halves: AtomicU64,
}

/// Reads through `r` until the ledger says to stop, a key or the whole of
/// the store, and holds each answer to the moments the read spanned.
fn watch(r: &Reader, dirty: bool, ledger: &Ledger, keys: Keys, mut rng: Rng) {
    while !ledger.stop.load(Relaxed) {
        let from = ledger.moments.lock().unwrap().len() - 1;
        let one = (rng.below(3) == 0).then(|| rng.below(KEYS));
        let got = match one {
            None => scan_of(r),
            Some(k) => {
                let ids = read_of(r, &keys.key(k));
                let held = (!ids.is_empty()).then_some((k, ids));
                held.into_iter().collect()
            }
        };
        let same = |m: &Arc<Model>| match one {
            Some(k) => m.get(&k) == got.get(&k),
            None => **m == got,
        };
        let mut moments = ledger.moments.lock().unwrap();
        let spanned = &mut moments[from..];
        if spanned.len() > 1 {
            ledger.beside.fetch_add(1, Relaxed);
        }
        let may = |m: &Moment| if dirty { &m.dirty } else { &m.latest }.iter().any(same);
        if spanned.iter().any(may) {
            continue;
        }
        let pending = |m: &&mut Moment| m.pending.as_ref().is_some_and(same);
        if dirty {
            if spanned.iter().any(|m| m.what == "a transaction") {
                ledger.halves.fetch_add(1, Relaxed);
                continue;
            }
        } else if let Some(m) = spanned.iter_mut().find(pending) {
            m.pending_read = true;
            continue;
        }
        let mut said = String::new();
        for m in spanned.iter() {
            let near = if dirty {
                m.dirty.last()
            } else {
                m.latest.first()
            };
            let near = near.map_or(String::new(), |s| diff(&got, s));
            said += &format!("\n  {}: {near}", m.what);
        }
        drop(moments);
        let who = if dirty { "Dirty" } else { "Latest" };
        panic!("a {who} handle beside the writer read what never stood, one key {one:?}:{said}");
    }
}

/// The handles that read on threads of their own, told to stop and waited
/// for however the life ends.
struct Watchers {
    ledger: Arc<Ledger>,
    threads: Vec<JoinHandle<()>>,
}

impl Watchers {
    fn end(mut self) {
        self.ledger.stop.store(true, Relaxed);
        for t in self.threads.drain(..) {
            if let Err(e) = t.join() {
                std::panic::resume_unwind(e);
            }
        }
    }
}

impl Drop for Watchers {
    fn drop(&mut self) {
        self.ledger.stop.store(true, Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// The writer's last steps, which a failure prints.
struct Trail(Vec<String>);

impl Trail {
    fn say(&mut self, s: String) {
        if self.0.len() > 60 {
            self.0.remove(0);
        }
        self.0.push(s);
    }

    fn wrong(&self, s: &str) -> ! {
        panic!("{s}\nthe last steps:\n  {}", self.0.join("\n  "))
    }
}

/// What the lives of a mode met.
#[derive(Default, Debug)]
struct Counts {
    /// Ordered runs a write out of order cut with writes staged over a
    /// commit.
    cuts: u64,
    failed_writes: u64,
    failed_syncs: u64,
    transactions: u64,
    rollbacks: u64,
    crashes: u64,
    /// Scans and cursors that stood across turns of the writer.
    stood: u64,
    /// Those over writes not committed.
    staged: u64,
    /// Reads on other threads that spanned a step of the writer's.
    beside: u64,
    halves: u64,
}

/// A failure of the log's that is set and not met yet.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Armed {
    Nothing,
    Write,
    Sync,
}

/// A state a crash may leave: a commit's, or a batch's whose commit failed
/// at its sync, whose bytes may be on the device all the same.
#[derive(Clone)]
struct Left {
    state: Model,
    failed: bool,
}

enum Step {
    Write,
    OnCondition { delete: bool },
    Transaction,
    Rollback,
    Commit,
    Sync,
    Flush,
    KeyTooLong,
    FailTheLog,
    Nothing,
}

/// A store from an open to its end, and what it is to hold.
struct Life<'a> {
    db: Db,
    keys: Keys,
    rng: Rng,
    counts: &'a mut Counts,
    trail: Trail,
    ledger: Arc<Ledger>,
    /// A `Latest`, a `Dirty` and a `Snapshot` handle, and what the last
    /// was taken at.
    handles: Vec<Reader>,
    snap: Model,
    /// What the last commit left, and that with the staged writes.
    committed: Model,
    staged: Model,
    /// The writes staged, and whether one of them is too long to commit.
    n: u64,
    too_long: bool,
    /// The states since the last sync, those of earlier lives too.
    left: Vec<Left>,
    armed: Armed,
    /// A write on a condition was answered a copy of a failure that waits for
    /// the call that ends the batch, which is to answer it still.
    waits: bool,
    /// A sync of the log failed: every call after it answers so.
    kept: bool,
    /// The keys left of an ordered stretch, and the last of them.
    ordered: u64,
    high: u64,
    id: u64,
}

impl Life<'_> {
    fn below(&mut self, n: u64) -> u64 {
        self.rng.below(n)
    }

    fn moment(&self, what: &str, latest: &[&Model], dirty: &[&Model], pending: Option<&Model>) {
        let arcs = |l: &[&Model]| l.iter().map(|m| Arc::new((*m).clone())).collect();
        self.ledger.moments.lock().unwrap().push(Moment {
            what: what.to_string(),
            latest: arcs(latest),
            dirty: arcs(dirty),
            pending: pending.map(|m| Arc::new(m.clone())),
            pending_read: false,
        });
    }

    /// A call that ends the batch begins.
    fn begins(&self, what: &str) {
        let (c, s) = (&self.committed, &self.staged);
        self.moment(what, &[c], &[s, c], (self.n > 0).then_some(s));
    }

    /// The call has answered: a batch it did not commit was read by no
    /// `Latest` handle, one it did may have been.
    fn answered(&self, what: &str) {
        {
            let mut moments = self.ledger.moments.lock().unwrap();
            let m = moments.last_mut().unwrap();
            if let Some(p) = m.pending.take() {
                if *p == self.committed {
                    m.latest.push(p);
                } else if m.pending_read {
                    drop(moments);
                    self.trail.wrong(&format!(
                        "{what} failed, and a Latest handle had read its batch"
                    ));
                }
            }
        }
        let after = format!("after {what}");
        self.moment(&after, &[&self.committed], &[&self.staged], None);
    }

    /// The next write: the next key of an ordered stretch, or one out of
    /// order, which ends a stretch.
    fn draw(&mut self) -> Write {
        self.id += 1;
        if self.ordered > 0 {
            self.ordered -= 1;
            self.high += 1;
            if self.ordered > 0 {
                return Write::Put(self.high, self.id);
            }
            let k = self.below(KEYS);
            return match self.below(4) {
                0 => Write::Delete(k),
                1 => Write::Append(k, self.id),
                _ => Write::Put(k, self.id),
            };
        }
        if self.below(5) == 0 {
            self.ordered = 5 + self.below(60);
        }
        let k = self.below(KEYS);
        match self.below(6) {
            0 => Write::Delete(k),
            1 | 2 => Write::Append(k, self.id),
            _ => Write::Put(k, self.id),
        }
    }

    /// Holds an error to the ones the call may answer.
    fn refused(&mut self, what: &str, e: &supdb::Error) {
        self.trail.say(format!("{what} failed: {e}"));
        if self.kept || self.too_long {
            return;
        }
        match self.armed {
            Armed::Sync => {
                self.kept = true;
                self.counts.failed_syncs += 1;
            }
            Armed::Write => {
                if self.db.fail_no_wal_write() {
                    self.trail
                        .wrong(&format!("{what} failed before any write did: {e}"));
                }
                self.counts.failed_writes += 1;
            }
            Armed::Nothing => self
                .trail
                .wrong(&format!("{what} failed with nothing the matter: {e}")),
        }
        self.armed = Armed::Nothing;
    }

    /// A call that commits has answered `e`. `whole`: an error says none of
    /// the batch is committed. `durable`: an `Ok` says all of it is synced.
    fn ended(&mut self, what: &str, e: supdb::Result<()>, whole: bool, durable: bool) {
        let batch = std::mem::take(&mut self.staged);
        let had = self.n > 0;
        match e {
            Ok(()) => {
                self.trail.say(format!("{what} ok, {} staged", self.n));
                if self.kept {
                    self.trail
                        .wrong(&format!("{what} answered Ok behind a failed sync"));
                }
                if self.too_long {
                    self.trail
                        .wrong(&format!("{what} answered Ok over a key too long"));
                }
                if self.waits {
                    self.trail
                        .wrong(&format!("{what} answered Ok over a failure that waited"));
                }
                if durable {
                    self.left.clear();
                }
                if had || durable {
                    self.left.push(Left {
                        state: batch.clone(),
                        failed: false,
                    });
                }
                self.committed = batch;
            }
            Err(e) => {
                let kept = self.kept;
                self.refused(what, &e);
                if had && !self.too_long && !kept {
                    let holds = self.writer_reads();
                    if holds == batch && holds != self.committed {
                        if whole {
                            self.trail
                                .wrong(&format!("{what} failed and its batch is read"));
                        }
                        self.left.push(Left {
                            state: batch.clone(),
                            failed: false,
                        });
                        self.committed = batch;
                    } else if holds != self.committed {
                        self.trail.wrong(&format!(
                            "after {what} failed the store holds neither side of it: {}",
                            diff(&holds, &self.committed)
                        ));
                    } else if self.kept {
                        self.left.push(Left {
                            state: batch,
                            failed: true,
                        });
                    }
                }
            }
        }
        self.staged = self.committed.clone();
        self.n = 0;
        self.too_long = false;
        self.waits = false;
        self.answered(what);
        self.reads(what);
    }

    /// What the writer itself reads, by a scan and key by key.
    fn writer_reads(&self) -> Model {
        let mut m = Model::new();
        let each = &mut |k: &[u8], v: &[u8]| m.entry(key_of(k)).or_default().push(id_of(v));
        self.db.scan(b"", WHOLE, kv(each)).unwrap();
        for k in 0..KEYS {
            let mut ids = Vec::new();
            self.db
                .read_all(&self.keys.key(k), vf(&mut |v| ids.push(id_of(v))))
                .unwrap();
            if ids != m.get(&k).cloned().unwrap_or_default() {
                let scanned = m.get(&k);
                self.trail.wrong(&format!(
                    "the writer reads key {k} as {ids:?} and scans {scanned:?}"
                ));
            }
        }
        m
    }

    /// Holds the writer and the three handles to what each is to read.
    fn reads(&mut self, what: &str) {
        if !self.too_long {
            let m = self.writer_reads();
            if m != self.staged {
                let d = diff(&m, &self.staged);
                self.trail
                    .wrong(&format!("after {what} the writer reads {d}"));
            }
        }
        if self.below(5) == 0 {
            self.handles[2].release();
            self.handles[2].snapshot();
            self.snap = self.committed.clone();
        }
        for i in 0..self.handles.len() {
            if i == 1 && self.too_long {
                continue;
            }
            let k = self.rng.below(KEYS);
            let (r, want) = (
                &self.handles[i],
                [&self.committed, &self.staged, &self.snap][i],
            );
            let who = ["Latest", "Dirty", "Snapshot"][i];
            let m = scan_of(r);
            if m != *want {
                let d = diff(&m, want);
                self.trail
                    .wrong(&format!("after {what} a {who} handle scans {d}"));
            }
            let ids = read_of(r, &self.keys.key(k));
            if ids != want.get(&k).cloned().unwrap_or_default() {
                let want = want.get(&k);
                self.trail.wrong(&format!(
                    "after {what} a {who} handle reads key {k} as {ids:?} for {want:?}"
                ));
            }
        }
    }

    fn step(&mut self) -> Step {
        let ordered = self.ordered > 0;
        if !ordered && self.below(12) == 0 {
            // A flush of nothing, and an ordered stretch over what it left.
            self.ordered = 5 + self.below(60);
            return Step::Flush;
        }
        if ordered {
            return match self.below(20) {
                0 | 1 => Step::Commit,
                2 => Step::Transaction,
                3 if self.below(8) == 0 => Step::Rollback,
                4 if self.ordered < 4 => Step::OnCondition { delete: false },
                5 if self.below(3) == 0 => Step::FailTheLog,
                _ => Step::Write,
            };
        }
        match self.below(100) {
            0..=34 => Step::Write,
            35..=48 => Step::OnCondition { delete: false },
            49..=54 => Step::OnCondition { delete: true },
            55..=66 => Step::Transaction,
            67..=74 => Step::Rollback,
            75..=88 => Step::Commit,
            89..=91 => Step::Sync,
            92..=93 => Step::Flush,
            94 => Step::KeyTooLong,
            95 => Step::FailTheLog,
            _ => Step::Nothing,
        }
    }

    fn turn(&mut self) {
        match self.step() {
            Step::Write => self.write(),
            Step::OnCondition { delete } if !self.too_long => self.on_condition(delete),
            Step::Transaction => self.transaction(),
            Step::Rollback => self.rollback(),
            Step::Commit => {
                self.begins("a commit");
                let e = self.db.commit();
                self.ended("a commit", e, true, false);
            }
            Step::Sync => {
                self.begins("a sync");
                let e = self.db.sync();
                self.ended("a sync", e, false, true);
            }
            Step::Flush => {
                self.begins("a flush");
                let e = self.db.flush();
                self.ended("a flush", e, false, true);
            }
            Step::KeyTooLong if self.below(4) == 0 && !self.kept => {
                self.db.append(&vec![b'k'; TOO_LONG], b"v");
                self.too_long = true;
                self.n += 1;
                self.trail.say("a key too long".to_string());
            }
            Step::FailTheLog => self.fail_the_log(),
            _ => {}
        }
    }

    fn write(&mut self) {
        let w = self.draw();
        let was = self.staged.clone();
        apply(&mut self.staged, w);
        self.moment("a write", &[&self.committed], &[&was, &self.staged], None);
        let run = self.n > 0
            && !self.too_long
            && !self.kept
            && !self.committed.is_empty()
            && self.db.live_ordered();
        match w {
            Write::Append(k, id) => self.db.append(&self.keys.key(k), &value(id)),
            Write::Put(k, id) => self.db.put(&self.keys.key(k), &value(id)),
            Write::Delete(k) => self.db.delete(&self.keys.key(k)),
        };
        if run && !self.db.live_ordered() {
            self.counts.cuts += 1;
        }
        self.moment("after a write", &[&self.committed], &[&self.staged], None);
        self.n += 1;
        self.trail.say(format!("{w:?}"));
    }

    fn on_condition(&mut self, delete: bool) {
        let k = self.below(KEYS);
        let last = last_of(&self.staged, k);
        let expected = if self.below(3) != 0 {
            last
        } else if self.below(2) == 0 {
            None
        } else {
            first_of(&self.staged, k).or(Some(1))
        };
        self.id += 1;
        let (id, key, old) = (self.id, self.keys.key(k), expected.map(value));
        let w = if delete {
            Write::Delete(k)
        } else {
            Write::Put(k, id)
        };
        let mut now = self.staged.clone();
        apply(&mut now, w);
        let dirty = [&self.staged, &now];
        self.moment("a write on a condition", &[&self.committed], &dirty, None);
        let e = if delete {
            self.db.delete_if(&key, old.as_deref())
        } else {
            self.db.put_if(&key, old.as_deref(), &value(id))
        };
        self.trail
            .say(format!("{w:?} if {expected:?}: {:?}", e.as_ref().ok()));
        match e {
            Ok(_) if self.kept => self
                .trail
                .wrong("a write on a condition answered behind a failed sync"),
            Ok(wrote) if wrote != (last == expected) => self.trail.wrong(&format!(
                "{w:?} if {expected:?} answered {wrote} where the key's last is {last:?}"
            )),
            Ok(true) => {
                self.staged = now;
                self.n += 1;
            }
            Ok(false) => {}
            // What an earlier write of the batch met, and the batch's end
            // answers.
            Err(e) if self.armed == Armed::Write => {
                if self.db.fail_no_wal_write() {
                    self.trail.wrong(&format!(
                        "a write on a condition failed before any write did: {e}"
                    ));
                }
                self.trail
                    .say(format!("a write on a condition behind a failure: {e}"));
                self.waits = true;
            }
            Err(e) => self.refused("a write on a condition", &e),
        }
        let after = "after a write on a condition";
        self.moment(after, &[&self.committed], &[&self.staged], None);
    }

    fn rollback(&mut self) {
        self.counts.rollbacks += u64::from(self.n > 0);
        self.too_long = false;
        self.begins("a rollback");
        let e = self.db.rollback();
        self.trail
            .say(format!("a rollback of {}: {}", self.n, e.is_ok()));
        self.staged = self.committed.clone();
        self.n = 0;
        self.answered("a rollback");
        match e {
            Err(e) => self.refused("a rollback", &e),
            Ok(()) if self.waits => self
                .trail
                .wrong("a rollback answered Ok over a failure that waited"),
            Ok(()) => {}
        }
        self.waits = false;
        self.reads("a rollback");
    }

    fn fail_the_log(&mut self) {
        if self.armed != Armed::Nothing || self.kept || self.below(2) != 0 {
            return;
        }
        if self.below(2) == 0 {
            let after = self.below(3) as usize * 40;
            self.db.fail_next_wal_write(after);
            self.armed = Armed::Write;
        } else {
            self.db.fail_next_wal_sync();
            self.armed = Armed::Sync;
        }
        self.trail
            .say(format!("the log's next {:?} fails", self.armed));
    }

    /// A transaction over what is staged, read back inside it, then
    /// committed, aborted or dropped.
    fn transaction(&mut self) {
        let writes = 1 + self.below(12);
        // The state the transaction makes, and its operations.
        let mut m = self.staged.clone();
        let mut ops = 0;
        let mut too_long = false;
        let mut t = self.db.begin();
        for _ in 0..writes {
            let k = self.rng.below(KEYS);
            self.id += 1;
            let (id, key) = (self.id, self.keys.key(k));
            let kind = if self.ordered > 0 && self.rng.below(2) == 0 {
                9
            } else {
                self.rng.below(9)
            };
            match kind {
                0 => {
                    t.delete(&key);
                    apply(&mut m, Write::Delete(k));
                    ops += 1;
                }
                1 | 2 => {
                    t.append(&key, &value(id));
                    apply(&mut m, Write::Append(k, id));
                    ops += 1;
                }
                3 | 4 => {
                    t.put(&key, &value(id));
                    apply(&mut m, Write::Put(k, id));
                    ops += 2;
                }
                5 | 6 if !self.too_long => {
                    let last = last_of(&m, k);
                    let expected = match self.rng.below(4) {
                        0 => None,
                        1 => first_of(&m, k),
                        _ => last,
                    };
                    let old = expected.map(value);
                    let delete = self.rng.below(3) == 0;
                    let wrote = if delete {
                        t.delete_if(&key, old.as_deref())
                    } else {
                        t.put_if(&key, old.as_deref(), &value(id))
                    };
                    let wrote = wrote.unwrap();
                    if wrote != (expected == last) {
                        self.trail.wrong(&format!(
                            "in a transaction a write of key {k} if {expected:?} answered \
                             {wrote} where its last is {last:?}"
                        ));
                    }
                    if wrote && delete {
                        apply(&mut m, Write::Delete(k));
                        ops += 1;
                    } else if wrote {
                        apply(&mut m, Write::Put(k, id));
                        ops += 2;
                    }
                }
                7 if !self.too_long => {
                    let mut ids = Vec::new();
                    let read = t.read_all(&key, vf(&mut |v| ids.push(id_of(v)))).unwrap();
                    let counted = t.count(&key).unwrap();
                    let want = m.get(&k).cloned().unwrap_or_default();
                    if ids != want || read != ids.len() as u64 || counted != read {
                        self.trail.wrong(&format!(
                            "in a transaction key {k} reads {ids:?}, {read} and counted \
                             {counted}, for {want:?}"
                        ));
                    }
                }
                8 if self.rng.below(60) == 0 => {
                    t.append(&vec![b'k'; TOO_LONG], b"v");
                    too_long = true;
                    ops += 1;
                }
                9 => {
                    self.high += 1;
                    t.put(&self.keys.key(self.high), &value(id));
                    apply(&mut m, Write::Put(self.high, id));
                    ops += 2;
                }
                _ => {}
            }
        }
        if t.len() != ops {
            let len = t.len();
            self.trail
                .wrong(&format!("a transaction of {ops} operations says {len}"));
        }
        let end = self.rng.below(6);
        self.trail.say(format!(
            "a transaction of {ops}, too long {too_long}, end {end}, ids to {}",
            self.id
        ));
        if end < 2 {
            if end == 0 {
                t.abort();
            } else {
                drop(t);
            }
            if !self.too_long {
                self.reads("a transaction given up");
            }
            return;
        }
        let state = Arc::new(m.clone());
        let committed = Arc::new(self.committed.clone());
        self.ledger.moments.lock().unwrap().push(Moment {
            what: "a transaction".to_string(),
            latest: vec![committed.clone()],
            dirty: vec![Arc::new(self.staged.clone()), state.clone(), committed],
            pending: (!too_long && !self.too_long).then_some(state),
            pending_read: false,
        });
        let e = t.commit();
        self.counts.transactions += u64::from(e.is_ok());
        self.staged = m;
        self.n += ops as u64;
        self.too_long |= too_long;
        self.ended("a transaction", e, true, false);
    }

    /// A scan, reads inside it and a cursor, each across turns of the
    /// writer: every one answers the state it began at.
    fn stand(&mut self) {
        let h = self.db.reader().unwrap();
        let kind = self.below(4);
        let snapshot = kind % 2 == 1;
        if snapshot {
            h.set_isolation(Isolation::Snapshot);
        }
        // The staged writes too, where there are some to read.
        let dirty = kind == 2 && !self.too_long && !self.staged.is_empty();
        if dirty {
            h.set_isolation(Isolation::Dirty);
            self.counts.staged += u64::from(self.staged != self.committed);
        }
        let want = if dirty { &self.staged } else { &self.committed }.clone();
        if kind == 1 {
            // A snapshot is of the call that set it, not of its first read.
            for _ in 0..3 {
                self.turn();
            }
        }
        let at = self.below(want.len() as u64);
        let mut seen = Model::new();
        let mut key = None;
        let mut met = 0;
        h.scan(
            b"",
            WHOLE,
            kv(&mut |k, v| {
                let k = key_of(k);
                if key != Some(k) {
                    if met == at {
                        self.inside(&h, &want);
                    }
                    met += 1;
                    key = Some(k);
                }
                seen.entry(k).or_default().push(id_of(v));
            }),
        )
        .unwrap();
        // A write too long since is staged, and in no model.
        let dirty = dirty && !self.too_long;
        if !dirty && !snapshot {
            h.set_isolation(Isolation::Latest);
        }
        let now = match (snapshot, dirty) {
            (true, _) => &want,
            (_, true) => &self.staged,
            _ => &self.committed,
        };
        self.cursor(&h, now.clone());
        if seen != want {
            let d = diff(&seen, &want);
            self.trail
                .wrong(&format!("a scan across the writer's turns: {d}"));
        }
        self.counts.stood += 1;
    }

    /// Turns of the writer in a scan's callback, and reads through the
    /// scan's own handle after them.
    fn inside(&mut self, h: &Reader, want: &Model) {
        for _ in 0..12 {
            self.turn();
        }
        let got = scan_of(h);
        if got != *want {
            let d = diff(&got, want);
            self.trail.wrong(&format!("a scan inside a scan: {d}"));
        }
        let nth = self.below(want.len() as u64) as usize;
        let k = *want.keys().nth(nth).unwrap();
        let key = self.keys.key(k);
        let ids = read_of(h, &key);
        if ids != want[&k] || h.count(&key).unwrap() != ids.len() as u64 {
            let want = &want[&k];
            self.trail
                .wrong(&format!("key {k} inside a scan reads {ids:?} for {want:?}"));
        }
    }

    fn cursor(&mut self, h: &Reader, want: Model) {
        let mut c = h.cursor(b"", WHOLE);
        let at = self.below(want.len() as u64 + 1);
        let mut got = Model::new();
        let mut i = 0;
        loop {
            if i == at {
                for _ in 0..12 {
                    self.turn();
                }
            }
            i += 1;
            let Some((k, v)) = c.next_value().unwrap() else {
                break;
            };
            got.entry(key_of(k)).or_default().push(id_of(v));
        }
        if got != want {
            let d = diff(&got, &want);
            self.trail
                .wrong(&format!("a cursor across turns before its value {at}: {d}"));
        }
    }
}

/// How a life ends.
#[derive(Clone, Copy, PartialEq, Debug)]
enum End {
    Crash,
    Drop,
    Close,
}

/// What a store is between two lives.
struct Between {
    left: Vec<Left>,
    state: Model,
    high: u64,
    id: u64,
}

/// One life: an open store's turns, its end, the open after it and what
/// that is to hold.
fn live(
    db: Db,
    open: &dyn Fn() -> supdb::Result<Db>,
    sync: SyncPolicy,
    keys: Keys,
    was: Between,
    rng: &mut Rng,
    counts: &mut Counts,
) -> (Db, Between) {
    let handles: Vec<Reader> = (0..3).map(|_| db.reader().unwrap()).collect();
    handles[1].set_isolation(Isolation::Dirty);
    handles[2].set_isolation(Isolation::Snapshot);
    handles[2].snapshot();
    let ledger = Arc::new(Ledger::default());
    let mut watchers = Watchers {
        ledger: ledger.clone(),
        threads: Vec::new(),
    };
    let watched = rng.below(2) == 0;
    let seeds = if watched {
        [rng.next(), rng.next()]
    } else {
        [0; 2]
    };
    let mut life = Life {
        db,
        keys,
        rng: Rng(rng.0),
        counts,
        trail: Trail(vec![format!("an open under {sync:?}")]),
        ledger,
        handles,
        snap: was.state.clone(),
        committed: was.state.clone(),
        staged: was.state,
        n: 0,
        too_long: false,
        left: was.left.clone(),
        armed: Armed::Nothing,
        waits: false,
        kept: false,
        ordered: 0,
        high: was.high,
        id: was.id,
    };
    life.moment("the open", &[&life.committed], &[&life.committed], None);
    if watched {
        for (seed, dirty) in seeds.into_iter().zip([false, true]) {
            let (h, l) = (life.db.reader().unwrap(), life.ledger.clone());
            if dirty {
                h.set_isolation(Isolation::Dirty);
            }
            let read = move || watch(&h, dirty, &l, keys, Rng(seed));
            watchers.threads.push(std::thread::spawn(read));
        }
    }
    life.reads("the open");
    for _ in 0..life.below(400) {
        if life.below(25) == 0 && !life.committed.is_empty() {
            life.stand();
        } else {
            life.turn();
        }
        if life.kept && life.below(12) == 0 {
            break;
        }
    }
    let ledger = life.ledger.clone();
    watchers.end();
    life.counts.beside += ledger.beside.load(Relaxed);
    life.counts.halves += ledger.halves.load(Relaxed);

    // The state the open showed, where no sync has covered it since: no
    // process's death takes it back.
    let shown = was.left.len() - 1;
    let shown = life
        .left
        .get(shown)
        .is_some_and(|l| l.state == was.left[shown].state)
        .then_some(shown);
    if life.below(2) == 0 {
        life.handles.clear();
    }
    let end = [End::Crash, End::Drop, End::Close][life.below(3) as usize];
    let Life {
        db,
        rng: after,
        counts,
        trail,
        committed,
        staged,
        n,
        too_long,
        mut left,
        armed,
        waits,
        kept,
        high,
        id,
        ..
    } = life;
    *rng = after;
    let mut closed = false;
    match end {
        End::Crash => {
            db.crash();
            counts.crashes += 1;
        }
        End::Drop => drop(db),
        End::Close => match db.close() {
            Ok(()) if kept => trail.wrong("a close answered Ok behind a failed sync"),
            Ok(()) if too_long => trail.wrong("a close answered Ok over a key too long"),
            Ok(()) if waits => trail.wrong("a close answered Ok over a failure that waited"),
            Ok(()) => closed = true,
            Err(e) if !kept && !too_long && armed == Armed::Nothing => {
                trail.wrong(&format!("a close failed with nothing the matter: {e}"))
            }
            Err(_) => {}
        },
    }
    let db = match open() {
        Ok(db) => db,
        Err(e) => trail.wrong(&format!("the open after a {end:?} failed: {e}")),
    };
    let mut m = Model::new();
    let each = &mut |k: &[u8], v: &[u8]| m.entry(key_of(k)).or_default().push(id_of(v));
    db.scan(b"", WHOLE, kv(each)).unwrap();
    let calm = !kept && armed == Armed::Nothing;
    let holds_all = end == End::Drop || (end == End::Crash && sync != SyncPolicy::Explicit);
    if closed {
        if m != staged {
            let d = diff(&m, &staged);
            trail.wrong(&format!("the open after a close: {d}"));
        }
        left = vec![Left {
            state: m.clone(),
            failed: false,
        }];
    } else if calm && holds_all {
        if m != committed {
            let d = diff(&m, &committed);
            trail.wrong(&format!("the open after a {end:?}: {d}"));
        }
    } else if let Some(p) = left.iter().rposition(|l| l.state == m) {
        if !kept && shown.is_some_and(|s| p < s) {
            trail.wrong(&format!(
                "a {end:?} took a commit the open before it had replayed: {p} of {}",
                left.len()
            ));
        }
        let lost = left[p..].iter().skip(1).filter(|l| !l.failed).count();
        if let SyncPolicy::EveryN(every) = sync {
            // The n-th of them syncs before it returns.
            if lost >= every as usize {
                trail.wrong(&format!("a {end:?} took {lost} commits under {sync:?}"));
            }
        }
        left.truncate(p + 1);
        left[p].failed = false;
    } else if end == End::Close && !kept && n > 0 && m == staged {
        // A close that failed past its commit.
        left.push(Left {
            state: m.clone(),
            failed: false,
        });
    } else {
        trail.wrong(&format!(
            "the open after a {end:?} holds none of the {} states it may: {}",
            left.len(),
            diff(&m, &committed)
        ));
    }
    let state = m;
    (
        db,
        Between {
            left,
            state,
            high,
            id,
        },
    )
}

/// The lives of `stores` stores drawn from `seed`, each under `EveryN` of a
/// drawn count or under `Explicit`, and what they met.
fn lives(dir: &Path, stores: u32, seed: u64, every: bool, opts: &Options) -> Counts {
    let mut counts = Counts::default();
    let mut rng = Rng(seed);
    let mut id = 1;
    for _ in 0..stores {
        let keys = Keys {
            top: rng.below(5) == 0,
        };
        let sync = if every {
            SyncPolicy::EveryN([1, 3, 16][rng.below(3) as usize])
        } else {
            SyncPolicy::Explicit
        };
        let opts = Options {
            sync,
            ..opts.clone()
        };
        let _ = std::fs::remove_dir_all(dir);
        let mut db = Db::create(dir, opts.clone()).unwrap();
        let mut between = Between {
            left: vec![Left {
                state: Model::new(),
                failed: false,
            }],
            state: Model::new(),
            high: ORDERED,
            id,
        };
        let open = || Db::open(dir, opts.clone());
        for _ in 0..1 + rng.below(6) {
            (db, between) = live(db, &open, sync, keys, between, &mut rng, &mut counts);
        }
        id = between.id;
        db.crash();
    }
    let _ = std::fs::remove_dir_all(dir);
    counts
}

/// Runs a mode's lives and holds them to having met what they are for.
fn mode(name: &str, seed: u64, every: bool, opts: &Options) {
    let c = lives(&scratch(name), 4, seed, every, opts);
    println!("{name}, seed {seed}: {c:?}");
    for (what, n) in [
        ("runs cut with writes staged", c.cuts),
        ("failed writes of the log", c.failed_writes),
        ("failed syncs of the log", c.failed_syncs),
        ("transactions committed", c.transactions),
        ("batches rolled back", c.rollbacks),
        ("crashes", c.crashes),
        ("scans across turns", c.stood),
        ("scans of staged writes across turns", c.staged),
        ("reads across a step", c.beside),
    ] {
        assert!(n > 0, "{name}, seed {seed}: no {what}: {c:?}");
    }
}

/// Puts in key order are ordered ingest here, as the default has them.
fn clear() -> Options {
    Options {
        direct_puts: true,
        ..common::machine_options()
    }
}

#[test]
fn each_isolation_reads_what_it_says_under_every_n() {
    for seed in [3, 8, 12] {
        mode("isolation-every", seed, true, &clear());
    }
}

#[test]
fn each_isolation_reads_what_it_says_under_explicit() {
    for seed in [2, 13] {
        mode("isolation-explicit", seed, false, &clear());
    }
}

#[cfg(all(feature = "cipher", target_os = "linux"))]
mod cipher {
    use super::*;
    use common::Gcm;
    use supdb::{Encryption, StoreCipher};

    fn sealed() -> Options {
        Options {
            encryption: Encryption::Cipher(StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new)),
            memory_budget: Some(64 << 20),
            ..clear()
        }
    }

    #[test]
    fn each_isolation_reads_what_it_says_under_every_n_and_a_cipher() {
        for seed in [3, 8, 12] {
            mode("isolation-every-cipher", seed, true, &sealed());
        }
    }

    #[test]
    fn each_isolation_reads_what_it_says_under_explicit_and_a_cipher() {
        for seed in [2, 13] {
            mode("isolation-explicit-cipher", seed, false, &sealed());
        }
    }
}
