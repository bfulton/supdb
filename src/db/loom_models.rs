//! The pins, the publish and a stripe's hold under the model checker: the
//! engine's own `Readers`, `RetireList`, `publish_over`, `retire_in`,
//! `shared_lock`, `seq_begin`, `seq_kept` and the stripe's releases, over `loom`'s
//! atomics (`crate::sync`), explored by `loom` across every interleaving
//! its bounds admit. Built only with `--cfg loom` (`sh scripts/check.sh
//! loom`), where nothing else of the engine runs.
//!
//! What each model takes from its caller -- the reader's operation, the
//! publishers' loop, a writer's store between its hold's two halves -- is
//! the few lines the engine's callers make around these, and what a model
//! asserts is the protocol's promise, not the code's shape:
//! - a reader pinned before a publish never reads what the publish
//!   retires after it is freed, and everything retired is freed once the
//!   last pin that held it has left (`a_pin_holds_*`, `two_publishers_*`);
//! - a stripe's holds exclude each other, and a reader keeps a copy made
//!   beside another reader's hold and never one a writer's overlapped
//!   (`a_stripe_*`);
//! - a read under a commit's mark finds what was stored in the table before
//!   that mark (`a_read_beside_a_dropped_batch_*`);
//! - the writer's upkeep is one side's at a time, and neither side sleeps
//!   through the other's hand-over (`a_lent_upkeep_*`);
//! - a slot that says it holds nothing of the store's files, and then that
//!   it holds again, holds what it reads from there past an eviction
//!   (`a_hold_taken_again_*`).
//!
//! A state a model frees is not given back to the allocator until the
//! model's run ends, so that a protocol the model breaks is reported by
//! loom's check of the payload's cell -- a read beside a free, ordered by
//! nothing -- or by the read's own assertion, and never by a read of freed
//! memory.

use super::{
    asleep_seen, close_to_writes, cursor_end_gone, cut_leaving, drop_unread, lend_back, lend_home,
    lend_out, lend_posts, lend_rouses, lend_sleeps, lend_taken, lend_wants, look_lives,
    look_stands, move_and_sweep, name_and_read, own_write_begins, publish_over, put_where_empty,
    raise_asleep, read_again, release_and_sweep, retire_bumped, retire_in, seq_begin, seq_kept,
    seq_write_begin, shared_lock, shared_release, shared_unlock, stop_over, sweep_quiet_lists,
    take_waiting, takes_staged, tell_and_take, unless_leaving, waiter_named, waiter_out,
    write_begins, write_is_out, write_nests, write_reads_closed, CommitMarks, Freer, HeldBy,
    QuietEnd, QuietList, Readers, RetireList, RetireNode, IN_PLACE, LEND_BUSY, LOCK_STEP,
};
use crate::sync::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, LockWord};
use loom::cell::UnsafeCell;
use loom::sync::Arc;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};

/// What readers follow: a payload whose cell is 1 while it stands and 0
/// once a sweep has freed it.
struct Payload {
    cell: UnsafeCell<u32>,
    /// The epoch it was published at, as `State::born`: no word of the
    /// model's, being written before the publish and read past it.
    born: std::sync::atomic::AtomicU64,
}

fn payload() -> *mut Payload {
    Box::into_raw(Box::new(Payload {
        cell: UnsafeCell::new(1),
        born: std::sync::atomic::AtomicU64::new(0),
    }))
}

/// A replaced payload in a retire list: dropping it, which a sweep does
/// past every pin, is the free, a write of the cell.
struct Gone(*mut Payload);

// SAFETY: a pointer handed from the publisher to whichever thread sweeps.
unsafe impl Send for Gone {}

impl Drop for Gone {
    fn drop(&mut self) {
        // SAFETY: the model keeps every payload until its run ends.
        unsafe { &*self.0 }.cell.with_mut(|v| unsafe {
            assert_eq!(*v, 1, "a state freed twice");
            *v = 0
        });
    }
}

/// A reader's read of a payload it reached through the pointer.
fn read(p: *mut Payload) {
    // SAFETY: the model keeps every payload until its run ends.
    unsafe { &*p }
        .cell
        .with(|v| assert_eq!(unsafe { *v }, 1, "a pinned reader read a freed state"));
}

fn dead(p: *mut Payload) -> bool {
    // SAFETY: the model keeps every payload until its run ends.
    unsafe { &*p }.cell.with(|v| unsafe { *v == 0 })
}

/// A store as the models make it: the reader table with a slot for each of
/// the model's threads, the state pointer and its retire list, and every
/// payload made, given back when the run ends.
struct World {
    readers: Readers,
    state: AtomicPtr<Payload>,
    /// Dropped before the payloads its items free (`World`'s drop).
    retired: std::mem::ManuallyDrop<RetireList<Gone>>,
    /// A list no operation's leave sweeps, as the forms' and the
    /// snapshots' are not: its keeper's sweep or the quiet sweep frees
    /// what it holds (`retire_bumped`).
    forms: std::mem::ManuallyDrop<RetireList<Gone>>,
    made: std::sync::Mutex<Vec<usize>>,
    /// Each slot's snapshot flag (`WriteCount`'s), for the quiet sweep's
    /// look at the pins.
    snapshots: Vec<AtomicBool>,
    log: std::sync::Mutex<Vec<String>>,
}

impl World {
    fn new(slots: usize) -> Arc<World> {
        let first = payload();
        Arc::new(World {
            readers: Readers::with_slots(false, slots),
            state: AtomicPtr::new(first),
            retired: std::mem::ManuallyDrop::new(RetireList::new()),
            forms: std::mem::ManuallyDrop::new(RetireList::new()),
            made: std::sync::Mutex::new(vec![first as usize]),
            snapshots: (0..slots).map(|_| AtomicBool::new(false)).collect(),
            log: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn make(&self) -> *mut Payload {
        let p = payload();
        self.made.lock().unwrap().push(p as usize);
        p
    }

    fn claim(&self) -> usize {
        self.readers
            .claim_in(0..self.readers.slots.first().len())
            .expect("a slot for each of the model's threads")
    }

    /// A reader's operation, as `Reader::enter` and `leave` make it: pin,
    /// take the state once, read it, unpin, and sweep where something is
    /// retired.
    fn read_once(&self, slot: usize) {
        self.readers.pin(slot);
        self.log.lock().unwrap().push(format!("slot {slot} pinned"));
        read(self.state.load(Acquire));
        self.leave(slot);
    }

    /// An engine thread's operation's end (`Reader::leave_by`): the
    /// unpin, and the gates with their sweep (`Reader::sweep_retired_states`).
    fn leave(&self, slot: usize) {
        self.readers.unpin(slot);
        if self.retired.len() > 0 && !self.readers.blocks(&self.retired) {
            self.retired.sweep(&self.readers);
            let len = self.retired.len();
            self.log
                .lock()
                .unwrap()
                .push(format!("slot {slot} swept, len {len}"));
        }
    }

    /// A publisher's operation, as the writer's (`try_publish_writer_away`)
    /// and the segment work's (`publish_segs_with`) make it: pinned, a new
    /// state made over the current one and published over it, made again
    /// over a state another publisher put there first, and the replaced
    /// one retired (`Db::published`); then the operation's end.
    fn publish(&self, slot: usize) {
        self.replace(slot);
        self.leave(slot);
    }

    /// `publish` with a sweep at its end whatever its list waits for: the
    /// gate that leaves one out (`Readers::blocks`) is held by the models
    /// that go through `leave`, and beside it the two publishers are not
    /// explored to three preemptions within a job.
    fn publish_and_sweep(&self, slot: usize) {
        self.replace(slot);
        self.readers.unpin(slot);
        if self.retired.len() > 0 {
            self.retired.sweep(&self.readers);
        }
    }

    /// A publisher's operation up to its end.
    fn replace(&self, slot: usize) {
        self.readers.pin(slot);
        let next = self.make();
        loop {
            let cur = self.state.load(Acquire);
            read(cur);
            // As `Db::swap_state` stamps the state it publishes.
            // SAFETY: the model keeps every payload until its run ends.
            unsafe { &*next }.born.store(self.readers.birth(), Relaxed);
            if publish_over(&self.state, cur, next) {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("slot {slot} published"));
                // SAFETY: as above.
                let born = unsafe { &*cur }.born.load(Relaxed);
                retire_in(&self.readers, &self.retired, born, Gone(cur));
                let len = self.retired.len();
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("slot {slot} retired, len {len}"));
                break;
            }
        }
    }

    /// A form's publish (`Reader::publish_form`): pinned, the state
    /// replaced and retired to the list no leave sweeps (`retire_bumped`),
    /// then the operation's end, whose sweep is of the other list.
    fn publish_form(&self, slot: usize) {
        self.readers.pin(slot);
        let next = self.make();
        let cur = self.state.load(Acquire);
        read(cur);
        assert!(publish_over(&self.state, cur, next), "the one publisher");
        retire_bumped(&self.readers, &self.forms, IN_PLACE, Gone(cur));
        self.leave(slot);
    }

    /// The thread that retires going quiet (`Shared::sweep_quiet`, as the
    /// segment work's sleep calls it).
    /// A quiet sweep that finds a read in flight holding what is left
    /// looks again (`Maint::fall_asleep`'s look at the floor) until it can
    /// sleep. No pin of the models is a snapshot's.
    fn quiet(&self) {
        loop {
            let lists: [&dyn QuietList; 2] = [&*self.retired, &*self.forms];
            // A slot past the model's flags, in a chunk the table made, is
            // no snapshot's.
            let snapshot = |i: usize| self.snapshots.get(i).is_some_and(|f| f.load(SeqCst));
            match sweep_quiet_lists(&self.readers, &lists, snapshot, || {}) {
                QuietEnd::Nothing | QuietEnd::Sleep => return,
                QuietEnd::Floor => crate::sync::spin_loop(),
            }
        }
    }

    /// A handle's snapshot and its release (`Reader::snapshot`,
    /// `Reader::release`): pinned, the state loaded, the pin given its end
    /// (`Readers::close_at`) and flagged, and the state read; then the end
    /// taken away, the flag down, and the release's unpin and sweep
    /// (`release_and_sweep`).
    fn snapshot_read(&self, slot: usize) {
        let s = &self.readers.slots[slot];
        self.readers.pin(slot);
        let held = self.state.load(Acquire);
        self.readers.close_at(s);
        self.snapshots[slot].store(true, SeqCst);
        read(held);
        self.release(slot);
    }

    /// A snapshot and two looks of its handle at a word that is replaced in
    /// place in the state it holds (`Reader::reach`): each a pin of the
    /// slot `look`, the word loaded and what it named read, and the unpin,
    /// the snapshot standing on. The model's one pointer is that word here,
    /// so the snapshot loads nothing by it as it is taken.
    fn snapshot_looks(&self, slot: usize, look: usize) {
        self.readers.pin(slot);
        self.readers.close_at(&self.readers.slots[slot]);
        self.snapshots[slot].store(true, SeqCst);
        self.handle_read(look);
        self.handle_read(look);
    }

    /// A handle's operation that takes a snapshot inside itself, over no
    /// snapshot or, `under` one, over the one it began under: the state it
    /// walks taken, the end taken away where there is one, the state the
    /// snapshot is of loaded between the two reads of the epoch
    /// (`Readers::pin_over`), twice, as a store that takes each write by
    /// itself loads it (`Reader::move_to`, `Reader::dirty_at`), what the
    /// operation walks and the later of the two read, and at the operation's
    /// end the slot moved to the snapshot (`Reader::snapshot_ends`), which
    /// stands on.
    fn snapshot_inside(&self, slot: usize, under: bool) {
        let (rd, s) = (&self.readers, &self.readers.slots[slot]);
        rd.pin(slot);
        let walked = self.state.load(Acquire);
        if under {
            rd.close_at(s);
            self.snapshots[slot].store(true, SeqCst);
            rd.reopen_at(s);
        }
        let (taken, to) = rd.pin_over(|| {
            let _ = self.state.load(Acquire);
            self.state.load(Acquire)
        });
        read(walked);
        let lists: [&dyn QuietList; 2] = [&*self.retired, &*self.forms];
        move_and_sweep(rd, s, to, &lists);
        self.snapshots[slot].store(true, SeqCst);
        read(taken);
    }

    /// Two cursors dropped inside a read of their handle's that goes on
    /// (`Reader::cursor_gone`), and that read's looks, one after each, at a
    /// word replaced in place in the state all three hold: under a pin of
    /// the slot `look` while the handle's own has its end, and under the
    /// handle's own from there. Then the read's end.
    fn cursors_gone(&self, slot: usize, look: usize) {
        let (rd, s) = (&self.readers, &self.readers.slots[slot]);
        rd.pin(slot);
        rd.close_at(s);
        for left in [1, 0] {
            if cursor_end_gone(rd, s, left) {
                read(self.state.load(Acquire));
            } else {
                self.handle_read(look);
            }
        }
        rd.unpin(slot);
    }

    fn release(&self, slot: usize) {
        self.snapshots[slot].store(false, SeqCst);
        let lists: [&dyn QuietList; 2] = [&*self.retired, &*self.forms];
        release_and_sweep(&self.readers, &self.readers.slots[slot], &lists);
    }

    /// A handle's read (`Reader::leave_by`'s second branch): pinned, the
    /// state read, unpinned, and no sweep, a handle's leave sweeping
    /// nothing.
    fn handle_read(&self, slot: usize) {
        self.readers.pin(slot);
        read(self.state.load(Acquire));
        self.readers.unpin(slot);
    }

    /// After every thread has ended: what is retired has all been freed,
    /// the current state stands, and the replaced ones are freed.
    fn settled(&self, replaced: usize) {
        assert_eq!(
            self.retired.len() + self.forms.len(),
            0,
            "a retired state left behind past every pin: {:#?}",
            self.log.lock().unwrap()
        );
        let cur = self.state.load(Acquire);
        assert!(!dead(cur), "the current state was freed");
        let made = self.made.lock().unwrap();
        let gone = made.iter().filter(|&&p| dead(p as *mut Payload)).count();
        assert_eq!(gone, replaced, "states freed");
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // SAFETY: dropped once, here, and not used after.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.retired) };
        // SAFETY: as `retired`.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.forms) };
        for &p in self.made.get_mut().unwrap().iter() {
            // SAFETY: made by `payload`, and every thread of the run ended.
            drop(unsafe { Box::from_raw(p as *mut Payload) });
        }
    }
}

fn model(threads_preempted: usize, f: impl Fn() + Sync + Send + 'static) {
    let mut b = loom::model::Builder::new();
    // A red input is explored under a smaller bound first (`scripts/loom.sh`):
    // what fails there is an interleaving this bound has as well.
    let most = std::env::var("SUPDB_LOOM_PREEMPTIONS").ok();
    let most = most.map_or(threads_preempted, |m| m.parse().expect("a count"));
    b.preemption_bound = Some(threads_preempted.min(most));
    b.max_branches = 100_000;
    b.check(f);
}

/// The pin against a publish: a reader that takes the state while a
/// publisher replaces and retires it reads what it took until it leaves;
/// and the state is freed, by the reader's leave or, where the reader's
/// leave read the list empty past its unpin while the publisher's sweep
/// read its pin, by the publisher going quiet (`sweep_quiet_lists`), which
/// looks again while the pin stands.
#[test]
fn a_pin_holds_what_it_read_past_a_publish() {
    model(3, || {
        let w = World::new(2);
        let (rs, ws) = (w.claim(), w.claim());
        let r = w.clone();
        let reader = loom::thread::spawn(move || r.read_once(rs));
        w.publish(ws);
        w.quiet();
        reader.join().unwrap();
        w.settled(1);
    });
}

/// A retirement beside the thread going quiet: the segment work raises
/// its flag and sweeps (`raise_asleep`, `sweep_quiet_lists`, as
/// `Maint::fall_asleep` calls them), while a publish retires a state a
/// reader's pin holds and reads the flag after its push (`asleep_seen`, as
/// `Shared::owe` reads it), waking the quiet thread to go quiet again where
/// it is up. Whichever way the two cross -- the flag seen by the
/// retirement, or the push by the quiet sweep's read of the list -- nothing
/// is left once every thread has ended.
#[test]
fn a_retirement_beside_a_thread_going_quiet_leaves_nothing_behind() {
    model(2, || {
        let w = World::new(3);
        let (rs, ws) = (w.claim(), w.claim());
        let asleep = Arc::new(AtomicBool::new(false));
        let r = w.clone();
        let reader = loom::thread::spawn(move || r.read_once(rs));
        let (p, a) = (w.clone(), asleep.clone());
        let publisher = loom::thread::spawn(move || {
            p.publish(ws);
            asleep_seen(&a)
        });
        raise_asleep(&asleep);
        w.quiet();
        reader.join().unwrap();
        if publisher.join().unwrap() {
            // Woken: the thread turns, and goes quiet again.
            w.quiet();
        }
        w.settled(1);
    });
}

/// A handle's read against the thread going quiet: the read's pin holds
/// what a publish retired, the quiet sweep keeps it and
/// looks at the pins, and the read's unpin, which sweeps nothing, comes
/// before that look, after it, or between the look and the sleep. The
/// thread looks again while the read stands (`QuietEnd::Floor`) and, once
/// it does not, sweeps again before it sleeps: nothing is left once both
/// have ended, though no sweep follows the read's.
#[test]
fn a_handles_read_ending_beside_a_quiet_sweep_leaves_nothing_behind() {
    model(3, || {
        let w = World::new(2);
        let (rs, ws) = (w.claim(), w.claim());
        let r = w.clone();
        let reader = loom::thread::spawn(move || r.handle_read(rs));
        w.publish(ws);
        w.quiet();
        reader.join().unwrap();
        w.settled(1);
    });
}

/// A snapshot's release beside the thread going quiet: the quiet sweep
/// finds the snapshot's pin holding what a publish retired, and sleeps, its
/// release being the holder's own sweep. The release's unpin then its read
/// of the list, against the publish's push then the quiet sweep's read of
/// the pins, are a store-buffering pair, each side sequentially consistent
/// (`Readers::unpin_snapshot`, `Readers::read_in_flight`): either the
/// release sees what waits and frees it, or the look sees the pin gone and
/// sweeps again. Nothing is left once both have ended.
#[test]
fn a_snapshots_release_beside_a_quiet_sweep_leaves_nothing_behind() {
    model(3, || {
        let w = World::new(2);
        let (rs, ws) = (w.claim(), w.claim());
        let r = w.clone();
        let reader = loom::thread::spawn(move || r.snapshot_read(rs));
        w.publish(ws);
        w.quiet();
        reader.join().unwrap();
        w.settled(1);
    });
}

/// Two snapshots of one handle, one after the other, beside two publishes:
/// each reads the state it loaded until its release. The first's end goes
/// before its pin (`Readers::unpin_snapshot`): the second's pin stands with
/// its own end or none, never the first's, which is short of the state the
/// second loads.
#[test]
fn a_snapshots_end_is_gone_before_the_next_ones_pin() {
    model(2, || {
        let w = World::new(2);
        let (rs, ws) = (w.claim(), w.claim());
        let r = w.clone();
        let reader = loom::thread::spawn(move || {
            r.snapshot_read(rs);
            r.snapshot_read(rs);
        });
        w.publish(ws);
        w.publish(ws);
        w.quiet();
        reader.join().unwrap();
        w.settled(2);
    });
}

/// A snapshot's looks at a word a publish replaces in place, published past
/// the snapshot's end: each under a pin of its own, at the epoch as it
/// stands, so that either the sweep of what was replaced finds that pin, or
/// the look loads what replaced it. And what a look held is freed though
/// its end sweeps nothing, the handle looks again and the snapshot stands
/// on: a look begun since the quiet sweep did holds nothing that waits.
#[test]
fn a_snapshots_looks_at_what_is_replaced_in_place_hold_what_they_load() {
    model(2, || {
        let w = World::new(3);
        let (rs, ls, ws) = (w.claim(), w.claim(), w.claim());
        let r = w.clone();
        let reader = loom::thread::spawn(move || r.snapshot_looks(rs, ls));
        w.publish_form(ws);
        w.quiet();
        reader.join().unwrap();
        w.settled(1);
        w.release(rs);
    });
}

/// A form replaced beside two cursors of one handle that go inside its
/// read: each look of the read's at the form's word holds what it loads,
/// under a pin of its own while either cursor stands and under the handle's
/// once both are gone.
#[test]
fn a_look_past_a_cursors_going_holds_what_it_loads() {
    model(3, || {
        let w = World::new(3);
        let (cursors, look, writer) = (w.claim(), w.claim(), w.claim());
        let w2 = w.clone();
        let t = loom::thread::spawn(move || w2.cursors_gone(cursors, look));
        w.publish_form(writer);
        w.quiet();
        t.join().unwrap();
        w.quiet();
        w.settled(1);
    });
}

/// A snapshot taken inside an operation of its handle's holds the state it
/// loaded from that load on, through the operation's end, which moves the
/// slot's pin and its end to the snapshot's; and what the operation alone
/// held is freed there though the snapshot stands on.
#[test]
fn a_snapshot_taken_inside_an_operation_holds_its_own_state_alone() {
    for under in [false, true] {
        model(2, move || {
            let w = World::new(2);
            let (rs, ws) = (w.claim(), w.claim());
            let r = w.clone();
            let reader = loom::thread::spawn(move || r.snapshot_inside(rs, under));
            w.publish(ws);
            w.publish(ws);
            w.quiet();
            reader.join().unwrap();
            // The snapshot's words hold all that waits: a sweep with nobody
            // else about frees nothing.
            let waits = w.retired.len();
            w.retired.sweep(&w.readers);
            assert_eq!(w.retired.len(), waits, "left behind past the move");
            w.release(rs);
            w.settled(2);
        });
    }
}

/// A handle's read against a retirement to a list no leave sweeps, pushed
/// at the epoch its bump makes (`retire_bumped`): the quiet sweep counts
/// the read's pin, below the epoch the sweep began at, as holding what
/// waits and looks again until the read ends (`QuietEnd::Floor`), though
/// neither the read's leave nor the publisher's sweeps that list. Pushed
/// at the epoch past the current one before any bump, the pin is at the
/// sweep's epoch, uncounted, and the thread sleeps on what it holds.
#[test]
fn a_retirement_no_leave_sweeps_beside_a_quiet_sweep_leaves_nothing_behind() {
    model(3, || {
        let w = World::new(2);
        let (rs, ws) = (w.claim(), w.claim());
        let r = w.clone();
        let reader = loom::thread::spawn(move || r.handle_read(rs));
        w.publish_form(ws);
        w.quiet();
        reader.join().unwrap();
        w.settled(1);
    });
}

/// A reader table grown past its first array: a reader claims a slot in
/// a chunk the table makes for it (`Readers::claim_past`), the chunk
/// published before the slot is claimed (`Grown::chunk_made`), and pins
/// and reads, while a publisher retires the state and sweeps, its walk
/// asking whether the table grew (`Grown::grew`) and walking the chunk
/// where it did. The reader's pin holds the state whichever way the two
/// cross. A model's first array of one slot, which the publisher takes.
#[test]
fn a_pin_in_a_chunk_made_beside_a_sweep_holds_what_it_read() {
    model(2, || {
        let w = World::new(1);
        let ws = w.claim();
        let r = w.clone();
        let reader = loom::thread::spawn(move || {
            let slot = r.readers.claim_past().expect("a slot of the first chunk");
            r.read_once(slot);
        });
        w.publish(ws);
        w.quiet();
        reader.join().unwrap();
        w.settled(1);
    });
}

/// Two readers' pins against one publish: the oldest pin holds the state
/// whichever reader the sweep finds first (`Readers::pins_for`'s
/// remembered pin).
#[test]
fn a_pin_holds_what_it_read_beside_another_reader() {
    model(2, || {
        let w = World::new(3);
        let (r1, r2, ws) = (w.claim(), w.claim(), w.claim());
        let a = w.clone();
        let ra = loom::thread::spawn(move || a.read_once(r1));
        let b = w.clone();
        let rb = loom::thread::spawn(move || b.read_once(r2));
        w.publish(ws);
        w.quiet();
        ra.join().unwrap();
        rb.join().unwrap();
        w.settled(1);
    });
}

/// The two publishers, one pointer: the writer and the segment work each
/// publish over whatever the other left, the loser made again over the
/// winner's, each reading the state it publishes over under its own pin;
/// each replaced state is retired once and freed once, and the one that
/// stands is never freed.
#[test]
fn two_publishers_retire_each_replaced_state_once() {
    model(3, || {
        let w = World::new(2);
        let (a, b) = (w.claim(), w.claim());
        let m = w.clone();
        let maint = loom::thread::spawn(move || m.publish_and_sweep(b));
        w.publish_and_sweep(a);
        maint.join().unwrap();
        w.quiet();
        w.settled(2);
    });
}

/// The same two past the gate each has in front of its sweep (`leave`),
/// under a bound of one less: either may find it shut by the other's pin, or
/// both, and what is left is the quiet sweep's.
#[test]
fn two_publishers_that_find_the_gate_shut_leave_nothing_behind() {
    model(2, || {
        let w = World::new(2);
        let (a, b) = (w.claim(), w.claim());
        let m = w.clone();
        let maint = loom::thread::spawn(move || m.publish(b));
        w.publish(a);
        maint.join().unwrap();
        w.quiet();
        w.settled(2);
    });
}

/// A stripe as a shared table keeps it: its lock word, two words of a
/// value a hold rewrites in place, and a count only a hold may touch.
struct Stripe {
    lock: AtomicU32,
    lo: AtomicU64,
    hi: AtomicU64,
    held: UnsafeCell<u32>,
}

impl Stripe {
    /// A writer's in-place rewrite (`MemTable::lean_overwrite`): the hold,
    /// the fence before the first store over what readers copy, the value
    /// in two relaxed stores (`racy_copy_in`'s), the release past the
    /// change.
    fn rewrite(&self, to: u64) {
        let v = shared_lock(&self.lock, HeldBy::Writer);
        self.held.with_mut(|n| unsafe { *n += 1 });
        seq_write_begin();
        self.lo.store(to, Relaxed);
        self.hi.store(to, Relaxed);
        shared_release(&self.lock, v);
    }

    /// A writer that changes nothing (`MemTable::chain_shared_if` refused):
    /// the hold, what it covers read as it lies, the word given back as it
    /// was. How many holds changed the value before this one.
    fn look(&self) -> u32 {
        let v = shared_lock(&self.lock, HeldBy::Writer);
        let n = self.held.with(|n| unsafe { *n });
        shared_unlock(&self.lock, v);
        n
    }

    /// The value as a reader copies it: two relaxed loads (`racy_copy_out`'s).
    fn value(&self) -> (u64, u64) {
        (self.lo.load(Relaxed), self.hi.load(Relaxed))
    }

    /// A reader's copy (`MemTable::lean_read`): inside the sequence lock's
    /// read, and made again past a hold that came into it (`copy_again`). And
    /// how many it made.
    fn copy(&self, tries: u32) -> ((u64, u64), u32) {
        let mut made = 0;
        if let Some(v) = seq_begin::<false, _>(&self.lock, 1) {
            let pair = self.value();
            made += 1;
            if seq_kept::<false, _>(&self.lock, v) {
                return (pair, made);
            }
        }
        let (pair, again) = self.copy_again(&self.lock, tries);
        (pair, made + again)
    }

    /// The copy past a first look, as `read_again` makes it: `tries` times by
    /// `lock`, the stripe's own or what stands before it (`Looked`), and then
    /// under the reader's hold. And how many it made.
    fn copy_again(&self, lock: &impl LockWord, tries: u32) -> ((u64, u64), u32) {
        let mut made = 0;
        let take = || shared_lock(&self.lock, HeldBy::Reader);
        let pair = read_again(lock, tries, take, || {
            made += 1;
            (self.value(), true)
        });
        (pair, made)
    }
}

/// A stripe's lock as the looks of one reader's try find it: whether the one
/// that began its copy, and the one that ended it, found another reader's hold.
struct Looked<'a> {
    lock: &'a AtomicU32,
    begun: std::cell::Cell<bool>,
    ended: std::cell::Cell<bool>,
}

impl LockWord for Looked<'_> {
    fn load(&self, order: std::sync::atomic::Ordering) -> u32 {
        let v = self.lock.load(order);
        // The look that begins a copy acquires, and the one that ends it
        // stands behind a fence.
        let look = match order {
            Acquire => &self.begun,
            _ => &self.ended,
        };
        look.set(v % LOCK_STEP == HeldBy::Reader as u32);
        v
    }
    fn store(&self, v: u32, order: std::sync::atomic::Ordering) {
        self.lock.store(v, order)
    }
    fn compare_exchange_weak(
        &self,
        current: u32,
        new: u32,
        success: std::sync::atomic::Ordering,
        failure: std::sync::atomic::Ordering,
    ) -> Result<u32, u32> {
        self.lock
            .compare_exchange_weak(current, new, success, failure)
    }
}

fn stripe() -> Arc<Stripe> {
    Arc::new(Stripe {
        lock: AtomicU32::new(0),
        lo: AtomicU64::new(0),
        hi: AtomicU64::new(0),
        held: UnsafeCell::new(0),
    })
}

/// A stripe's hold against a reader: a reader beside a writer rewriting
/// the value in place keeps only a copy no hold overlapped, the value
/// before the write or after it, whole.
#[test]
fn a_stripe_reader_never_keeps_a_torn_copy() {
    model(3, || {
        let s = stripe();
        let r = s.clone();
        let reader = loom::thread::spawn(move || r.copy(1));
        s.rewrite(1);
        let ((lo, hi), _) = reader.join().unwrap();
        assert_eq!(lo, hi, "a kept copy that a hold overlapped");
        assert_eq!(
            s.lock.load(Acquire),
            LOCK_STEP,
            "a hold released past its change"
        );
    });
}

/// A reader whose one try a write came into holds the stripe for the next
/// copy, against the write after it: the copy is whole, and the stripe is given
/// back as the last write left it.
#[test]
fn a_stripe_reader_past_its_tries_copies_under_a_hold() {
    use std::sync::atomic::AtomicUsize;
    static HELD: AtomicUsize = AtomicUsize::new(0);
    model(3, || {
        let s = stripe();
        let r = s.clone();
        let reader = loom::thread::spawn(move || r.copy(0));
        s.rewrite(1);
        s.rewrite(2);
        let ((lo, hi), made) = reader.join().unwrap();
        assert_eq!(
            lo, hi,
            "a copy under the reader's hold that a write overlapped"
        );
        assert_eq!(
            s.lock.load(Acquire),
            2 * LOCK_STEP,
            "the reader's hold changed nothing"
        );
        HELD.fetch_add(usize::from(made == 2), std::sync::atomic::Ordering::Relaxed);
    });
    let held = HELD.load(std::sync::atomic::Ordering::Relaxed);
    assert!(held > 0, "premise: an order in which the reader held it");
}

/// A reader's hold of a stripe between two writes, beside a second reader: the
/// second keeps a copy begun and ended beside that hold, under which nothing is
/// written, whole as the write before the hold left it; and throws away one the
/// write behind the hold came into. One thread writes and holds: two that wait
/// for a third's hold can wait by turns for as long as the model looks.
#[test]
fn a_stripe_reader_keeps_a_copy_made_beside_another_readers_hold() {
    use std::sync::atomic::AtomicUsize;
    static KEPT: AtomicUsize = AtomicUsize::new(0);
    static CAME: AtomicUsize = AtomicUsize::new(0);
    model(3, || {
        let s = stripe();
        let r = s.clone();
        let second = loom::thread::spawn(move || {
            let looked = Looked {
                lock: &r.lock,
                begun: Default::default(),
                ended: Default::default(),
            };
            let (pair, made) = r.copy_again(&looked, 1);
            (pair, made, looked.begun.get(), looked.ended.get())
        });
        s.rewrite(1);
        let (held, _) = s.copy_again(&s.lock, 0);
        s.rewrite(2);
        let (pair, made, begun, ended) = second.join().unwrap();
        for (lo, hi) in [held, pair] {
            assert_eq!(lo, hi, "a kept copy that a write overlapped");
        }
        assert_eq!(s.lock.load(Acquire), 2 * LOCK_STEP, "each write's word");
        let counted = |n: &AtomicUsize, met: bool| {
            n.fetch_add(usize::from(met), std::sync::atomic::Ordering::Relaxed)
        };
        let kept = made == 1 && begun && ended;
        assert!(!kept || pair == (1, 1), "a copy short of the last write");
        counted(&KEPT, kept);
        counted(&CAME, made == 2 && begun);
    });
    let count = |n: &AtomicUsize| n.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        count(&KEPT) > 0,
        "no copy made beside a reader's hold was kept"
    );
    assert!(
        count(&CAME) > 0,
        "premise: a write came into a copy begun beside a reader's hold"
    );
}

/// A stripe's hold against another: two writers rewriting one value in
/// place exclude each other, and each hold is released past its change.
#[test]
fn a_stripe_hold_excludes_another() {
    model(3, || {
        let s = stripe();
        let a = s.clone();
        let wa = loom::thread::spawn(move || a.rewrite(1));
        s.rewrite(2);
        wa.join().unwrap();
        assert_eq!(s.held.with(|n| unsafe { *n }), 2);
        assert_eq!(
            s.lock.load(Acquire),
            2 * LOCK_STEP,
            "two holds, each released past a change"
        );
        let (lo, hi) = (s.lo.load(Acquire), s.hi.load(Acquire));
        assert_eq!(lo, hi, "the value as one hold left it");
    });
}

/// A stripe given back with nothing changed, beside a writer: what the
/// hold read lies before the write of the hold after it, which the release
/// of the unchanged word orders and nothing else does.
#[test]
fn a_stripe_given_back_unchanged_has_read_before_the_next_hold_writes() {
    model(3, || {
        let s = stripe();
        let a = s.clone();
        let wa = loom::thread::spawn(move || a.rewrite(1));
        let n = s.look();
        assert!(n <= 1);
        wa.join().unwrap();
        assert_eq!(s.look(), 1);
        assert_eq!(
            s.lock.load(Acquire),
            LOCK_STEP,
            "one hold of the two changed it"
        );
    });
}

/// A stripe changed and then held again with nothing changed, beside a
/// reader: the unchanged word is the change's own number, and a reader that
/// takes it from the second hold keeps the change.
#[test]
fn a_stripe_given_back_unchanged_still_says_what_changed_before_it() {
    model(3, || {
        let s = stripe();
        let r = s.clone();
        let reader = loom::thread::spawn(move || loop {
            if let Some(v) = seq_begin::<false, _>(&r.lock, 1) {
                return (v, r.lo.load(Relaxed));
            }
        });
        s.rewrite(1);
        s.look();
        let (v, lo) = reader.join().unwrap();
        assert!(
            v == 0 || lo == 1,
            "the word of a change, and the value before it"
        );
    });
}

/// Two sweeps of one list, as a publish's and a reader's leave make them,
/// with nothing after (no quiet sweep): the list holds an item a reader's
/// pin holds; one sweep keeps it on that pin and puts it back, while the
/// reader unpins and its leave's sweep finds the list in the first one's
/// hands and leaves its part to it (`RetireList::asks`). The first reads
/// the count of sweeps again after its put back and sweeps again: the
/// item is freed whichever way the two cross.
#[test]
fn a_sweep_that_keeps_an_item_beside_a_leaves_sweep_leaves_nothing_behind() {
    model(2, || {
        let rd = Arc::new(Readers::with_slots(false, 1));
        let list = Arc::new(RetireList::<u64>::new());
        let slot = rd.claim_in(0..1).expect("a slot");
        rd.pin(slot);
        list.push(0, rd.bump(), 0);
        let (r, l) = (rd.clone(), list.clone());
        let leaver = loom::thread::spawn(move || {
            r.unpin(slot);
            l.sweep(&*r);
        });
        list.sweep(&*rd);
        leaver.join().unwrap();
        assert_eq!(list.len(), 0, "an item left behind past every pin");
    });
}

/// Two readers leaving at once, each with its leave's sweep, over an item
/// both their pins hold and a sweep has kept past the older: the one whose
/// sweep finds that pin standing leaves the list as it is
/// (`RetireList::kept_by`), and the item is freed all the same, by the
/// other's sweep, which reads the first one's unpin.
#[test]
fn a_leave_that_reads_no_list_beside_another_leaves_nothing_behind() {
    model(2, || {
        let rd = Arc::new(Readers::with_slots(false, 2));
        let list = Arc::new(RetireList::<u64>::new());
        let old = rd.claim_in(0..2).expect("a slot");
        rd.pin(old);
        let young = rd.claim_in(0..2).expect("a slot");
        rd.pin(young);
        list.push(0, rd.bump(), 0);
        list.sweep(&*rd);
        assert_eq!(list.len(), 1, "premise: kept past the pins");
        let (r, l) = (rd.clone(), list.clone());
        let leaver = loom::thread::spawn(move || {
            r.unpin(young);
            l.sweep(&*r);
        });
        rd.unpin(old);
        list.sweep(&*rd);
        leaver.join().unwrap();
        assert_eq!(list.len(), 0, "an item left behind past every pin");
    });
}

/// The same of two snapshots let go at once, whose pins have an end: a sweep
/// has kept the item by the older's, and the release whose sweep finds that
/// pin standing leaves the list as it is.
#[test]
fn two_snapshots_let_go_beside_each_other_leave_nothing_behind() {
    model(2, || {
        let rd = Arc::new(Readers::with_slots(false, 2));
        let list = Arc::new(RetireList::<u64>::new());
        let [old, young] = [(); 2].map(|()| {
            let slot = rd.claim_in(0..2).expect("a slot");
            rd.pin(slot);
            rd.close_at(&rd.slots[slot]);
            slot
        });
        list.push(0, rd.bump(), 0);
        list.sweep(&*rd);
        assert!(list.kept_stands(&*rd), "premise: kept by a pin with an end");
        let (r, l) = (rd.clone(), list.clone());
        let release = loom::thread::spawn(move || {
            r.unpin_snapshot(&r.slots[young]);
            l.sweep(&*r);
        });
        rd.unpin_snapshot(&rd.slots[old]);
        list.sweep(&*rd);
        release.join().unwrap();
        assert_eq!(list.len(), 0, "an item left behind past every pin");
    });
}

/// Two threads that each retire an item published past the end of the
/// snapshot that holds what the list had (`RetireList::kept_to`), each with
/// its sweep, which may have a part of the list: both items go under the
/// snapshot's pin, and what it holds stays.
#[test]
fn what_two_retire_past_a_snapshots_end_goes_under_its_pin() {
    model(2, || {
        let rd = Arc::new(Readers::with_slots(false, 1));
        let list = Arc::new(RetireList::<u64>::new());
        let slot = rd.claim_in(0..1).expect("a slot");
        rd.pin(slot);
        rd.close_at(&rd.slots[slot]);
        list.push(0, rd.bump(), 0);
        list.sweep(&*rd);
        assert!(list.kept_stands(&*rd), "premise: kept by a pin with an end");
        let (r, l) = (rd.clone(), list.clone());
        let other = loom::thread::spawn(move || retire_in(&r, &l, r.birth(), 1));
        retire_in(&rd, &list, rd.birth(), 2);
        other.join().unwrap();
        assert_eq!(list.len(), 1, "an item left behind past every pin");
        rd.unpin_snapshot(&rd.slots[slot]);
        list.sweep(&*rd);
        assert_eq!(list.len(), 0, "the snapshot's");
    });
}

/// An item taken back (`RetireList::take_back`) beside a leave whose pin
/// held another: the take has the whole list in hand, so the leave's sweep
/// finds it taken and leaves its part, and the sweep after the take frees
/// it. The wanted item comes back, or the leave has freed it first, and
/// nothing waits behind either.
#[test]
fn an_item_taken_back_beside_a_leaves_sweep_leaves_nothing_behind() {
    model(3, || {
        let rd = Arc::new(Readers::with_slots(false, 1));
        let list = Arc::new(RetireList::<u64>::new());
        let slot = rd.claim_in(0..1).expect("a slot");
        rd.pin(slot);
        list.push(0, rd.bump(), 1);
        list.push(0, rd.bump(), 2);
        let (r, l) = (rd.clone(), list.clone());
        let leaver = loom::thread::spawn(move || {
            r.unpin(slot);
            l.sweep(&*r);
        });
        let back = list.take_back(&*rd, 0, |&v| v == 1);
        leaver.join().unwrap();
        assert!(matches!(back, None | Some(1)), "{back:?}");
        assert_eq!(list.len(), 0, "an item left behind past every pin");
    });
}

/// What an older segment gave up, asked for by the one returned in its place
/// (`z_take_back`, `Seg::own_heads`) and given up again from there, beside a
/// snapshot's read of it: the snapshot's pin ends before the second was
/// published and holds what was retired as published before that end, so
/// the item stays with the birth it waits under, or is freed by its last
/// pin's leave, and never while the read stands.
#[test]
fn an_item_a_later_owner_asks_for_is_held_for_the_readers_of_the_first() {
    model(3, || {
        let w = World::new(1);
        let slot = w.claim();
        let p = w.make();
        let first = w.readers.birth();
        w.readers.pin(slot);
        w.readers.close_at(&w.readers.slots[slot]);
        retire_in(&w.readers, &w.retired, first, Gone(p));
        assert_eq!(w.retired.len(), 1, "premise: the snapshot holds it");
        let second = w.readers.birth();
        let (r, walked) = (w.clone(), p as usize);
        let reader = loom::thread::spawn(move || {
            read(walked as *mut Payload);
            r.leave(slot);
        });
        if let Some(back) = w.retired.take_back(&w.readers, second, |_| true) {
            retire_in(&w.readers, &w.retired, second, back);
        }
        reader.join().unwrap();
        w.retired.sweep(&w.readers);
        assert_eq!(w.retired.len(), 0, "an item left behind past every pin");
    });
}

/// What a sweep hands over (`RetireList::hand`) beside the store's close:
/// the giver puts it and reads whether the store is open, the close says it
/// is not and then looks at what was put. One of them frees it, whichever
/// way the two cross.
#[test]
fn what_is_handed_over_beside_a_close_is_freed_by_one_of_the_two() {
    model(3, || {
        let w = World::new(1);
        let freer = Arc::new(Freer::default());
        freer.open.store(true, Release);
        let p = w.make();
        let (l, f, given) = (w.clone(), freer.clone(), p as usize);
        let giver = loom::thread::spawn(move || {
            let node = RetireNode::alone(Gone(given as *mut Payload));
            l.retired.hand(node, &f);
        });
        freer.close(|| w.retired.free_given());
        giver.join().unwrap();
        assert!(dead(p), "handed over and freed by neither");
    });
}

/// A write beside a scan's close of its shared table (`close_to_writes`,
/// `write_reads_closed`, as `Reader::leave_idle` and a handle's write make
/// them): the write pins and reads the flag, while the close writes the
/// flag, bumps the epoch and reads the write's pin as the close's settle
/// does. Either the write reads the table closed, or the close reads its
/// pin below the tag and waits it out. The write keeps its pin to the end.
#[test]
fn a_write_beside_a_close_reads_it_closed_or_is_waited_for() {
    model(2, || {
        let rd = Arc::new(Readers::with_slots(false, 1));
        let closed = Arc::new(AtomicBool::new(false));
        let slot = rd.claim_in(0..1).expect("a slot");
        let (r, c) = (rd.clone(), closed.clone());
        let writer = loom::thread::spawn(move || {
            r.pin(slot);
            !write_reads_closed(&c)
        });
        let tag = close_to_writes(&closed, &rd);
        let e = rd.slots[slot].epoch.load(SeqCst);
        let out = e == 0 || e >= tag;
        let open = writer.join().unwrap();
        assert!(
            !(open && out),
            "a write read the table open while the close found its pin out"
        );
    });
}

/// A write beside a freeze's close of its shared table: the write says it
/// is in flight, pins and reads the flag (`Reader::write_entered`), while
/// the freeze writes the flag, bumps the epoch and asks whether the write
/// is out (`Db::wait_shared_writers_out`). Either the write reads the table
/// closed, or the freeze finds it in flight. The write is in flight to the
/// end of the run.
#[test]
fn a_write_beside_a_freeze_reads_it_closed_or_is_waited_for() {
    write_beside_a_freeze(Written::ByAHandle);
}

/// The same of a write made inside an operation of its handle's, whose pin
/// is older than its word and orders nothing of it (`write_nests`).
#[test]
fn a_write_inside_a_read_beside_a_freeze_reads_it_closed_or_is_waited_for() {
    write_beside_a_freeze(Written::InsideARead);
}

/// The same of the writer's own write beside a snapshot's close
/// (`Reader::still`), whose operation pinned before the write knew its table
/// was a shared one (`own_write_begins`).
#[test]
fn the_writers_own_write_beside_a_snapshots_close() {
    write_beside_a_freeze(Written::ByTheWriter);
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
enum Written {
    ByAHandle,
    InsideARead,
    ByTheWriter,
}

#[cfg(test)]
fn write_beside_a_freeze(by: Written) {
    model(3, move || {
        let rd = Arc::new(Readers::with_slots(false, 1));
        let closed = Arc::new(AtomicBool::new(false));
        let word = Arc::new(AtomicBool::new(false));
        let slot = rd.claim_in(0..1).expect("a slot");
        if by != Written::ByAHandle {
            rd.pin(slot);
        }
        let (r, c, w) = (rd.clone(), closed.clone(), word.clone());
        let writer = loom::thread::spawn(move || {
            match by {
                Written::ByAHandle => {
                    std::mem::forget(write_begins(&w));
                    r.pin(slot);
                }
                Written::InsideARead => {
                    std::mem::forget(write_begins(&w));
                    write_nests();
                }
                Written::ByTheWriter => std::mem::forget(own_write_begins(&w, &r)),
            }
            !write_reads_closed(&c)
        });
        close_to_writes(&closed, &rd);
        let out = write_is_out(&rd.slots[slot], &word);
        let open = writer.join().unwrap();
        assert!(
            !(open && out),
            "a write read the table open while the freeze found it out"
        );
    });
}

/// The writer's upkeep's look beside a publish (`look_stands`,
/// `look_lives`, as `Reader::note_over` and `Db::swap_state` make them):
/// the look stores where it stands and reads the state; the publish swaps
/// a state in and reads where the look stands. Either the look reads the
/// state swapped in and trims its list, or the publish reads the look's
/// position and trims its own.
#[test]
fn a_look_beside_a_publish_trims_what_it_read() {
    model(2, || {
        let lives = Arc::new(AtomicU64::new(1));
        let state = Arc::new(AtomicPtr::new(std::ptr::null_mut::<u8>()));
        let swapped_in = std::ptr::NonNull::<u8>::dangling().as_ptr();
        let (l, st) = (lives.clone(), state.clone());
        let publisher = loom::thread::spawn(move || {
            assert!(publish_over(&st, std::ptr::null_mut(), swapped_in));
            look_lives(&l)
        });
        let read = look_stands(&lives, 2, || {}, &state);
        let seen = publisher.join().unwrap();
        assert!(
            read == swapped_in || seen == 2,
            "a look and a publish that missed each other"
        );
    });
}

/// The upkeep thread's word that a commit's writes are filed, beside the
/// commit that comes to wait for it (`tell_and_take`, `name_and_read`, as
/// `Lend::tell_filed` and `Db::hold_within` make them): either the thread
/// takes the waiter, and wakes it, or the commit reads what was told and
/// does not wait.
#[test]
fn a_commit_that_waits_beside_the_word_of_its_filing_is_woken_or_reads_it() {
    model(2, || {
        let filed = Arc::new(AtomicU64::new(3));
        let waiter = Arc::new(AtomicPtr::new(std::ptr::null_mut::<u8>()));
        let (f, w) = (filed.clone(), waiter.clone());
        let thread = loom::thread::spawn(move || tell_and_take(&f, 4, &w));
        let read = name_and_read(&filed, &waiter, 7u8);
        let took = thread.join().unwrap();
        assert!(
            !took.is_null() || read == 4,
            "a commit left waiting for a word already told"
        );
        let left = waiter_out(&waiter);
        assert!(left.is_some() == took.is_null());
        if !took.is_null() {
            // SAFETY: made by `waiter_named`, and swapped out once.
            drop(unsafe { Box::from_raw(took) });
        }
    });
}

/// The segment work's stop beside an error that waits (`stop_over`,
/// `put_where_empty`, `take_waiting`, as `Shared::wedge`,
/// `Shared::put_maint_err` and a commit make them): a merge's error lies in
/// the slot as the stop is raised, and a commit beside the stop takes what
/// it finds there and, having taken an error, reads the flag (`Db::heard`).
/// Either that commit keeps the failure, or the stop's answer is left for
/// the next one.
#[test]
fn a_stop_beside_an_error_that_waits_is_heard() {
    model(2, || {
        let stopped = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(AtomicPtr::new(std::ptr::null_mut::<u8>()));
        // The two errors: addresses told apart and never read.
        let merges = std::ptr::NonNull::<u8>::dangling().as_ptr();
        let stops = std::ptr::NonNull::<u64>::dangling().as_ptr().cast::<u8>();
        assert!(put_where_empty(&slot, merges));
        let (f, s) = (stopped.clone(), slot.clone());
        let commit = loom::thread::spawn(move || {
            let took = take_waiting(&s);
            assert!(took == merges || took == stops, "a commit found no error");
            f.load(Acquire)
        });
        let over = stop_over(&stopped, &slot, || stops);
        let kept = commit.join().unwrap();
        let left = take_waiting(&slot);
        assert!(
            kept || left == stops,
            "a stopped queue that no commit hears of"
        );
        assert!(over.is_null() || over == merges);
    });
}

/// A piece of a key section found damaged beside a read of it
/// (`flatindex::refuse_piece`, `flatindex::piece_refused`, as
/// `PieceChecks::verify` calls them): the read that finds the piece refused
/// hashes nothing, answers as if the key were not there, and asks the store
/// for its damage at its end (`Reader::lazy_end`), which stands by then.
#[test]
fn a_read_a_failed_piece_refuses_finds_the_damage() {
    model(2, || {
        let bad = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(AtomicU64::new(0));
        let damage = Arc::new(AtomicBool::new(false));
        let (b, d) = (bad.clone(), damage.clone());
        let read = loom::thread::spawn(move || {
            assert!(
                !crate::flatindex::piece_refused(&*b, 3) || d.load(Relaxed),
                "a read of a refused piece found no damage"
            );
        });
        crate::flatindex::refuse_piece(&*bad, &*failed, 3, || damage.store(true, Relaxed));
        read.join().unwrap();
        assert_eq!(failed.load(Relaxed), 4);
    });
}

/// A dropped batch taken out of a chain beside a read of its key
/// (`MemTable::unlink_staged`): the head put back and then the mark moved
/// past the batch's chunk, the next batch's commit behind it. The read
/// takes its mark and then the head, and skips a chunk at or past its
/// watermark (`MemTable::live_offs_into`), so it never reads the dropped
/// one: at 12, over the one a commit wrote at 5.
#[test]
fn a_read_beside_a_dropped_batch_never_reads_its_chunk() {
    model(2, || {
        let marks = Arc::new(CommitMarks::new());
        marks.put(1, 1, 10);
        // As an entry keeps it: the chunk's offset and one.
        let head = Arc::new(AtomicU64::new(12 + 1));
        let (m, h) = (marks.clone(), head.clone());
        let writer = loom::thread::spawn(move || {
            h.store(5 + 1, Release);
            m.put(3, 1, 20);
            h.store(22 + 1, Release);
            m.put(4, 1, 30);
        });
        let (_, _, wm) = marks.take();
        let at = head.load(Acquire) - 1;
        assert!(at != 12 || at >= wm, "a dropped chunk read as a commit's");
        writer.join().unwrap();
    });
}

/// A read under `Isolation::Dirty` beside the writer that leaves a run
/// (`cut_leaving`, `unless_leaving`, as `Db::close_direct_under` and
/// `Reader::dirty_at` make them), the run of one committed entry and one
/// staged: the read waits, or its position has both.
#[test]
fn a_read_beside_a_runs_cut_is_not_short() {
    model(2, || {
        let leaving = Arc::new(AtomicBool::new(false));
        let len = Arc::new(AtomicU64::new(2));
        let (l, n) = (leaving.clone(), len.clone());
        let writer = loom::thread::spawn(move || {
            cut_leaving(&l, || n.store(1, Release));
        });
        let at = unless_leaving(&leaving, || len.load(Acquire));
        assert!(at != Some(1), "a position short of the staged entry");
        writer.join().unwrap();
    });
}

/// A read under `Isolation::Dirty` beside the writer that takes the batch
/// out of its table where it lies (`drop_unread`, `takes_staged`, as
/// `Db::drop_where_it_lies` and `Reader::dirty_at` make them): the batch
/// stays under a read that took a position in it, and a read that took none
/// is of the commit, as is every one after it.
#[test]
fn a_batch_a_read_holds_is_not_dropped_under_it() {
    model(2, || {
        let dropping = Arc::new(AtomicBool::new(false));
        let staged = Arc::new(AtomicU64::new(0));
        let batch = Arc::new(AtomicU64::new(1));
        let (d, s, b) = (dropping.clone(), staged.clone(), batch.clone());
        let writer = loom::thread::spawn(move || {
            let gone = || {
                b.store(0, Release);
                Some(())
            };
            drop_unread(&d, || s.load(SeqCst) != 0, gone);
        });
        if takes_staged(&staged, 1, &dropping) {
            // Twice, as a read's later page looks again: dropped before it
            // began or not at all.
            let first = batch.load(Acquire);
            assert!(batch.load(Acquire) == first, "a batch gone under its read");
        } else if takes_staged(&staged, 1, &dropping) {
            // The next read, after one that was of the commit.
            assert!(batch.load(Acquire) == 0, "a batch back after it had gone");
        }
        writer.join().unwrap();
    });
}

/// Whoever waits for a pass: its thread, whose handle the waker reads as it
/// was written, which loom holds by the cell.
struct Waiter {
    thread: loom::thread::Thread,
    written: UnsafeCell<()>,
}

impl Waiter {
    fn me() -> Waiter {
        let w = Waiter {
            thread: loom::thread::current(),
            written: UnsafeCell::new(()),
        };
        w.written.with_mut(|_| ());
        w
    }

    fn wake(self) {
        self.written.with(|_| ());
        self.thread.unpark();
    }
}

/// The upkeep's cell and the word it is lent by, with the waiter's slot, as
/// `Lend` has them, over a cell of loom's: a thread that reads or writes the
/// cell beside the other, or not ordered after it, is loom's to report.
struct Lent {
    word: AtomicU32,
    waiter: AtomicPtr<Waiter>,
    /// The commits filed.
    cell: UnsafeCell<u32>,
    /// The commit named last.
    to: AtomicU32,
}

impl Lent {
    fn new() -> Arc<Lent> {
        Arc::new(Lent {
            word: AtomicU32::new(0),
            waiter: AtomicPtr::new(std::ptr::null_mut()),
            cell: UnsafeCell::new(0),
            to: AtomicU32::new(0),
        })
    }

    /// `Lend::lend`, to the commit `to`: whether the thread was asleep.
    fn lend(&self, to: u32) -> bool {
        // The writer's to fill, which loom holds as a write.
        self.cell.with_mut(|_| ());
        self.to.store(to, Relaxed);
        lend_out(&self.word)
    }

    /// A pass, where there is one to make (`Lend::take_out`,
    /// `Lend::put_back`): the commit it filed to.
    fn pass(&self) -> Option<u32> {
        if !lend_taken(&self.word) {
            return None;
        }
        let to = self.to.load(Relaxed);
        // SAFETY: the word names the thread, and loom holds the claim.
        self.cell.with_mut(|c| unsafe { *c = to });
        lend_back(&self.word);
        if let Some(w) = waiter_out(&self.waiter) {
            w.wake();
        }
        Some(to)
    }

    /// `Lend::take_back`: the commits filed. Its park has no deadline here,
    /// where the store's has one of a millisecond: a wake that is missed is
    /// a thread loom finds blocked for good.
    fn take_back(&self) -> u32 {
        loop {
            let s = self.word.load(Acquire);
            if s & LEND_BUSY == 0 {
                if !lend_home(&self.word, s) {
                    continue;
                }
                drop(waiter_out(&self.waiter));
                // SAFETY: the word is clear, and loom holds the claim.
                return self.cell.with_mut(|c| unsafe { *c });
            }
            waiter_named(&self.waiter, Waiter::me());
            if !lend_wants(&self.word) {
                continue;
            }
            loom::thread::park();
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        drop(waiter_out(&self.waiter));
    }
}

/// The upkeep lent, taken back beside the thread's pass and lent again: each
/// side has the cell alone while the word names it, sees what the other left
/// in it, and a writer that waits for a pass is woken by its end.
#[test]
fn a_lent_upkeep_is_one_sides_at_a_time() {
    model(3, || {
        let l = Lent::new();
        l.lend(1);
        let t = l.clone();
        let thread = loom::thread::spawn(move || t.pass());
        let filed = l.take_back();
        l.lend(2);
        let again = l.take_back();
        let passed = thread.join().unwrap();
        assert!(filed <= 1 && again >= filed, "the upkeep came back older");
        assert_eq!(
            passed.is_some(),
            again != 0,
            "a pass that filed nothing the writer sees"
        );
    });
}

/// The upkeep thread's turns (`Reader::keep_upkeep`), its sleep with no
/// deadline taken at once, until it has filed the commit `last`.
fn files_to(l: Arc<Lent>, last: u32) -> loom::thread::JoinHandle<()> {
    loom::thread::spawn(move || {
        while l.pass() != Some(last) {
            if lend_sleeps(&l.word) {
                loom::thread::park();
                lend_rouses(&l.word);
            }
            loom::thread::yield_now();
        }
    })
}

/// The thread going to its sleep beside a lend and a post: the last commit
/// named is filed, whichever way they cross, since the sleep is refused over
/// a post made before it and a post made after it wakes the thread. A wake
/// that is missed is two threads loom finds blocked.
#[test]
fn a_lent_upkeep_is_brought_to_the_last_commit_past_a_sleep() {
    model(3, || {
        let l = Lent::new();
        let thread = files_to(l.clone(), 2);
        if l.lend(1) {
            thread.thread().unpark();
        }
        l.to.store(2, Relaxed);
        if lend_posts(&l.word) && lend_rouses(&l.word) {
            thread.thread().unpark();
        }
        thread.join().unwrap();
        assert_eq!(l.take_back(), 2, "a commit named and never filed");
    });
}

/// The upkeep taken back from a thread that sleeps: the lend after still
/// finds the sleep and ends it.
#[test]
fn a_lent_upkeep_taken_back_past_a_sleep_wakes_at_the_next_lend() {
    model(3, || {
        let l = Lent::new();
        let thread = files_to(l.clone(), 2);
        for to in [1, 2] {
            if l.lend(to) {
                thread.thread().unpark();
            }
            if to == 1 {
                l.take_back();
            }
        }
        thread.join().unwrap();
        assert_eq!(l.take_back(), 2, "a commit named and never filed");
    });
}

/// A read over a cursor at rest beside an eviction (`Reader::enter_marked`,
/// `Reader::leave_marked`; `pager::Pager::give`): the slot stays pinned
/// and says it holds nothing of the store's files; each read says it holds
/// again, looks whether the unit is lent from, reads it where it is, and
/// says it holds nothing; the evictor marks the unit, moves the epoch on,
/// and frees the unit once no slot says it has held since before the move.
/// A reader that finds the unit marked reads nothing here, where the
/// engine's takes it back.
#[test]
fn a_hold_taken_again_over_a_cursor_holds_what_it_reads_beside_an_eviction() {
    model(3, || {
        let w = World::new(1);
        let slot = w.claim();
        let lent = Arc::new(AtomicBool::new(true));
        let unit = w.make() as usize;
        w.readers.pin(slot);
        w.readers.page_set_at(&w.readers.slots[slot], u64::MAX);
        let (r, l) = (w.clone(), lent.clone());
        let reader = loom::thread::spawn(move || {
            let s = &r.readers.slots[slot];
            for _ in 0..2 {
                r.readers.page_pin_at(s);
                if l.load(SeqCst) {
                    read(unit as *mut Payload);
                }
                r.readers.page_set_at(s, u64::MAX);
            }
        });
        lent.store(false, SeqCst);
        let era = w.readers.bump();
        while w.readers.oldest_lent() < era {
            loom::thread::yield_now();
        }
        drop(Gone(unit as *mut Payload));
        reader.join().unwrap();
        assert!(dead(unit as *mut Payload), "the unit was not freed");
    });
}
