use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
use std::sync::Arc;

use super::beside::Beside;

/// An item that records its own drop, so a double free or a leak is a
/// count that is not one.
struct Tracked(Arc<Vec<AtomicU8>>, usize);

impl Drop for Tracked {
    fn drop(&mut self) {
        self.0[self.1].fetch_add(1, SeqCst);
    }
}

/// Pins that are one oldest epoch, with no end, answered by a function,
/// and never remembered.
struct Oldest<F>(F);

impl<F: Fn() -> u64> super::PinTable for Oldest<F> {
    fn stands(&self, _by: usize, _at: u64, _born: u64) -> bool {
        false
    }
    fn pins_for(&self, _lowest: u64) -> super::Pins {
        super::Pins::open((self.0)(), 0)
    }
}

/// Four threads push while two sweep with an oldest epoch that moves
/// forward: nothing is dropped before the epoch passes it, nothing
/// twice, and everything by the last sweep or the list's own drop. The
/// pushes and the epoch's moves wait for the sweeps (`Beside`).
#[test]
fn a_retire_list_frees_each_item_once_and_never_early() {
    const PER: usize = 20_000;
    let drops: Arc<Vec<AtomicU8>> = Arc::new((0..4 * PER).map(|_| AtomicU8::new(0)).collect());
    let list = Arc::new(super::RetireList::<Tracked>::new());
    let oldest = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let beside = Arc::new(Beside::new(2));
    let mut pushers = Vec::new();
    for t in 0..4 {
        let (list, drops, beside) = (list.clone(), drops.clone(), beside.clone());
        pushers.push(std::thread::spawn(move || {
            for i in 0..PER {
                let id = t * PER + i;
                // Epochs from 1 up, so the item for `id` may go once
                // the oldest pinned epoch reaches `i + 1`.
                list.push(0, i as u64 + 1, Tracked(drops.clone(), id));
                if (i + 1) % (PER / 8) == 0 {
                    beside.through();
                }
            }
        }));
    }
    let mut sweepers = Vec::new();
    for s in 0..2 {
        let (list, drops, oldest) = (list.clone(), drops.clone(), oldest.clone());
        let (stop, beside) = (stop.clone(), beside.clone());
        sweepers.push(std::thread::spawn(move || {
            let _reading = beside.reader(s, &stop);
            let mut sweeps = 0;
            while !stop.load(SeqCst) {
                let o = oldest.load(SeqCst);
                list.sweep(&Oldest(|| o));
                // Nothing retired past what this sweep was told is
                // dropped, by it or by another sweep told less.
                for (id, d) in drops.iter().enumerate() {
                    let epoch = (id % PER) as u64 + 1;
                    let n = d.load(SeqCst);
                    assert!(n <= 1, "item {id} dropped {n} times");
                    if epoch > oldest.load(SeqCst) {
                        assert_eq!(n, 0, "item {id} dropped before its epoch");
                    }
                }
                sweeps += 1;
                beside.read(s, sweeps);
            }
            sweeps
        }));
    }
    for e in (0..=PER as u64).step_by(997) {
        oldest.store(e, SeqCst);
        beside.through();
    }
    for p in pushers {
        p.join().unwrap();
    }
    stop.store(true, SeqCst);
    for s in sweepers {
        assert!(s.join().unwrap() > 0, "a sweeper swept nothing");
    }
    list.sweep(&Oldest(|| PER as u64 / 2));
    let live = list.len();
    let dropped = drops.iter().filter(|d| d.load(SeqCst) == 1).count();
    assert_eq!(
        live + dropped,
        4 * PER,
        "every item is in the list or dropped"
    );
    drop(list);
    assert!(
        drops.iter().all(|d| d.load(SeqCst) == 1),
        "the list's drop frees the rest, once each"
    );
}

/// A sweep that put an item back looks at the pins again where another
/// sweep came while it held the list. The first sweep here reads the
/// one reader pinned before the item's epoch and is held with the list
/// in hand; the reader leaves and sweeps for itself, which finds
/// nothing; the first, let go, puts the item back, reads that a sweep
/// was counted meanwhile and sweeps again, past the unpin. Put back
/// and left, the item stood until the next sweep of anyone, and a
/// store gone quiet makes none.
#[test]
fn a_sweep_looks_again_where_another_came_while_it_held_the_list() {
    use std::sync::atomic::AtomicBool;
    let wait = std::time::Duration::from_secs(60);
    let drops: Arc<Vec<AtomicU8>> = Arc::new(vec![AtomicU8::new(0)]);
    let list = Arc::new(super::RetireList::<Tracked>::new());
    list.push(0, 5, Tracked(drops.clone(), 0));
    // The one reader, pinned at 4: before the item's epoch.
    let pinned = Arc::new(AtomicBool::new(true));
    fn oldest(pinned: &AtomicBool) -> u64 {
        if pinned.load(SeqCst) {
            4
        } else {
            u64::MAX
        }
    }
    let (held, is_held) = std::sync::mpsc::channel();
    let (go, gone) = std::sync::mpsc::channel::<()>();
    let looks = Arc::new(AtomicU8::new(0));
    let first = {
        let (list, pinned, looks) = (list.clone(), pinned.clone(), looks.clone());
        std::thread::spawn(move || {
            list.sweep(&Oldest(|| {
                let seen = oldest(&pinned);
                // Held with the list in hand and the pins read, at
                // the first look alone.
                if looks.fetch_add(1, SeqCst) == 0 {
                    held.send(()).unwrap();
                    gone.recv_timeout(wait).expect("let go");
                }
                seen
            }));
        })
    };
    is_held
        .recv_timeout(wait)
        .expect("the first sweep read the pins");
    // The reader leaves, and sweeps for itself.
    pinned.store(false, SeqCst);
    list.sweep(&Oldest(|| oldest(&pinned)));
    assert_eq!(
        (list.len(), drops[0].load(SeqCst)),
        (1, 0),
        "premise: the item is in the first sweep's hands, and the reader's own sweep freed nothing"
    );
    assert_eq!(
        list.found_taken.load(SeqCst),
        1,
        "the reader's sweep counted that it found the list taken"
    );
    go.send(()).unwrap();
    first.join().unwrap();
    assert_eq!(looks.load(SeqCst), 2, "the first sweep read the pins again");
    assert_eq!(
        (list.len(), drops[0].load(SeqCst)),
        (0, 1),
        "the item is freed, with no sweep after the two"
    );
}

/// A sweep that takes what was pushed while another has the rest in its
/// hands says that an item it asks of may be left: the other's are in the
/// list as much as its own, whether it kept what it took or freed it.
#[test]
fn a_sweep_answers_for_what_another_has_in_its_hands() {
    for (pin, what) in [(4, "kept"), (u64::MAX, "freed")] {
        let drops: Arc<Vec<AtomicU8>> = Arc::new((0..2).map(|_| AtomicU8::new(0)).collect());
        let list = super::RetireList::<Tracked>::new();
        list.push(0, 5, Tracked(drops.clone(), 0));
        let (looks, first) = (AtomicU8::new(0), |t: &Tracked| t.1 == 0);
        list.sweep(&Oldest(|| {
            // The first item in this sweep's hands, at its first look.
            if looks.fetch_add(1, SeqCst) == 0 {
                list.push(0, 5, Tracked(drops.clone(), 1));
                assert!(
                    list.sweep_holding(&Oldest(|| pin), first),
                    "the second item {what}, the first in another's hands"
                );
                assert_eq!(drops[1].load(SeqCst), u8::from(pin > 5), "premise: {what}");
            }
            4
        }));
        assert_eq!(drops[0].load(SeqCst), 0, "premise: the first is held");
        assert!(list.sweep_holding(&Oldest(|| 4), first), "in the list");
        assert!(!list.sweep_holding(&Oldest(|| u64::MAX), first), "freed");
    }
}

/// Four threads look up and fill the same ids at once: every lookup
/// that finds an entry finds that id's value, and the cache's drop
/// frees every entry, the duplicates two misses made included.
#[test]
fn an_id_cache_answers_each_id_with_its_own_value() {
    let cache = Arc::new(super::IdCache::<(u64, Vec<u8>)>::default());
    let mut hs = Vec::new();
    for t in 0..4u64 {
        let cache = cache.clone();
        hs.push(std::thread::spawn(move || {
            for round in 0..2000u64 {
                let id = (round * 7 + t) % 97;
                match cache.get(id) {
                    Some(v) => assert_eq!(v.0, id, "id {id} answered with {}", v.0),
                    None => cache.put(id, Arc::new((id, vec![id as u8; 16]))),
                }
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    for id in 0..97 {
        assert_eq!(cache.get(id).map(|v| v.0), Some(id));
    }
    let probe = cache.get(3).unwrap();
    drop(cache);
    assert_eq!(
        Arc::strong_count(&probe),
        1,
        "the cache's drop gave up its references"
    );
}
