use super::*;

/// A process the tests free, trim and take again by hand: the bytes the
/// allocator has in use, and the pages resident beyond them, which a trim
/// takes to none and an allocation takes before it faults more in.
#[derive(Default)]
struct Heap {
    used: std::cell::Cell<usize>,
    beyond: std::cell::Cell<usize>,
}

impl Heap {
    fn take(&self, n: usize) {
        self.used.set(self.used.get() + n);
        self.beyond.set(self.beyond.get().saturating_sub(n));
    }
    fn free(&self, n: usize) {
        self.used.set(self.used.get() - n);
        self.beyond.set(self.beyond.get() + n);
    }
    fn read(&self) -> Resident {
        Resident {
            beyond: self.beyond.get(),
            anon: self.used.get() + self.beyond.get(),
        }
    }
    fn look(&self, t: &mut Trim, stride: usize, of: TrimFor) -> Option<usize> {
        let now = std::time::Instant::now();
        t.look(
            stride,
            MOST,
            of,
            || Some((self.read(), 0, now)),
            || self.beyond.set(0),
        )
    }
}

const MOST: usize = 800;

/// A trim is due once a stride more is resident beyond use than the last
/// one left, and not a byte before; one not due trims nothing.
#[test]
fn a_trim_is_due_at_a_stride_over_the_floor() {
    let (h, mut t) = (Heap::default(), Trim::default());
    h.take(1000);
    h.free(99);
    assert_eq!(h.look(&mut t, 100, TrimFor::Stride), None);
    assert_eq!(h.beyond.get(), 99);
    h.free(1);
    assert_eq!(h.look(&mut t, 100, TrimFor::Stride), Some(100));
    assert_eq!((h.beyond.get(), t.floor), (0, 0));
    // What stands after a trim that gave nothing back is the floor.
    let mut t = Trim::default();
    let read =
        |beyond| move || Some((Resident { beyond, anon: 500 }, 0, std::time::Instant::now()));
    assert_eq!(
        t.look(100, MOST, TrimFor::Stride, read(150), || {}),
        Some(0)
    );
    for (beyond, trims) in [(249, false), (250, true), (349, false)] {
        let mut trimmed = false;
        t.look(100, MOST, TrimFor::Stride, read(beyond), || trimmed = true);
        assert_eq!(trimmed, trims, "{beyond}");
    }
    // Lowered to what stands where that is less, and no stride wraps.
    t.look(100, MOST, TrimFor::Stride, read(40), || panic!("trimmed"));
    assert_eq!(t.floor, 40);
    t.floor = usize::MAX - 1;
    t.look(10, MOST, TrimFor::Stride, read(usize::MAX - 1), || {
        panic!("trimmed")
    });
    // Where the allocator cannot say, nothing is.
    assert_eq!(
        t.look(0, MOST, TrimFor::Room, || None, || panic!("trimmed")),
        None
    );
}

/// Pages given back, taken again and freed again are due again: the second
/// time and every one after, while what turns over is past what may stand.
#[test]
fn what_was_given_back_is_due_again_once_it_was_taken_and_freed() {
    let (h, mut t) = (Heap::default(), Trim::default());
    for round in 0..8 {
        h.take(1000);
        h.free(1000);
        assert_eq!(
            h.look(&mut t, 100, TrimFor::Stride),
            Some(1000),
            "round {round}"
        );
    }
    assert_eq!(t.rest, MOST, "and no more than that stands");
}

/// What a trim gave back and is taken again by the next time one is due
/// doubles what may stand, so memory that turns over within the bound
/// comes to be left to it; and a store gone quiet that gives back what
/// nothing took halves it again, where one at work leaves it.
#[test]
fn memory_in_turnover_comes_to_be_let_stand() {
    let (h, mut t) = (Heap::default(), Trim::default());
    let mut trims = 0;
    for _ in 0..100 {
        h.take(500);
        h.free(500);
        trims += u32::from(h.look(&mut t, 100, TrimFor::Stride).is_some());
    }
    assert_eq!((trims, t.rest), (4, 800));
    // A landing short of room is held to it too, and a store going quiet
    // is not.
    assert_eq!(h.look(&mut t, 100, TrimFor::Room), None);
    assert_eq!(h.look(&mut t, 100, TrimFor::Quiet), Some(500));
    // Freed out of what was in use, with nothing taken since.
    for rest in [400, 200, 100, 50, 25] {
        h.used.set(1000);
        h.look(&mut t, 100, TrimFor::Stride);
        t.gave = Some((500, 1000, 1000));
        h.free(900);
        h.look(&mut t, 100, TrimFor::Quiet);
        assert_eq!(t.rest, rest);
    }
    t.gave = Some((500, 1000, 1000));
    h.used.set(1000);
    h.free(900);
    assert!(h.look(&mut t, 100, TrimFor::Stride).is_some());
    assert_eq!(t.rest, 25);
}

/// A store at work lets the least stand, whatever the option's stride, and
/// what it lets stand doubles from there; one gone quiet and a landing
/// short of room do not wait for it.
#[test]
fn a_store_at_work_lets_the_least_stand() {
    let (h, mut t) = (
        Heap::default(),
        Trim {
            least: 200,
            ..Trim::default()
        },
    );
    h.take(1000);
    h.free(199);
    assert_eq!(h.look(&mut t, 100, TrimFor::Stride), None);
    assert_eq!(h.look(&mut t, 100, TrimFor::Quiet), Some(199));
    h.take(199);
    h.free(200);
    assert_eq!(h.look(&mut t, 100, TrimFor::Stride), Some(200));
    assert_eq!(t.rest, 200);
    h.take(200);
    h.free(400);
    assert_eq!(h.look(&mut t, 100, TrimFor::Stride), Some(400));
    assert_eq!(t.rest, 400);
}

/// A trim nothing took from grows nothing, though the process stood higher
/// before it.
#[test]
fn a_trim_nothing_took_from_leaves_what_may_stand() {
    let (h, mut t) = (Heap::default(), Trim::default());
    h.take(1000);
    for _ in 0..4 {
        h.free(200);
        assert_eq!(h.look(&mut t, 100, TrimFor::Stride), Some(200));
        assert_eq!(t.rest, 0);
    }
}

/// What was given back is taken again where the process stood as high at
/// any look since, whatever has gone by the time a trim is next due.
#[test]
fn what_was_taken_again_counts_though_it_went_since() {
    for (saw, rest) in [(1249, 0), (1250, 100)] {
        let mut t = Trim {
            gave: Some((500, 1000, 1000)),
            ..Trim::default()
        };
        t.saw(saw);
        t.saw(900);
        let read = || {
            let r = Resident {
                beyond: 100,
                anon: 900,
            };
            Some((r, 0, std::time::Instant::now()))
        };
        t.look(100, MOST, TrimFor::Stride, read, || {});
        assert_eq!(t.rest, rest);
    }
}

/// A landing whose room fell short waits for no stride where no trim has
/// yet shown its memory taken again.
#[test]
fn a_landing_short_of_room_trims_what_there_is() {
    let (h, mut t) = (Heap::default(), Trim::default());
    h.take(10);
    h.free(10);
    assert_eq!(h.look(&mut t, 100, TrimFor::Quiet), None);
    assert_eq!(h.look(&mut t, 100, TrimFor::Room), Some(10));
}

/// What is freed while a trim runs is not counted as left by it, more or
/// less of it than the trim gave back: the next look is due by it.
#[test]
fn what_is_freed_while_a_trim_runs_counts_toward_the_next() {
    for during in [100, 150, 700] {
        let (h, mut t) = (Heap::default(), Trim::default());
        h.take(1000);
        h.free(150);
        let gave = t.look(
            100,
            MOST,
            TrimFor::Stride,
            || Some((h.read(), 0, std::time::Instant::now())),
            || {
                h.beyond.set(20);
                h.free(during);
            },
        );
        assert_eq!((gave, t.floor), (Some(130), 20), "{during}");
        assert_eq!(h.look(&mut t, 80, TrimFor::Stride), Some(during + 20));
    }
    // Where what is in use did not move, no more than stood before counts.
    let beyond = std::cell::Cell::new(100);
    let mut t = Trim::default();
    let read = || {
        let beyond = beyond.get();
        Some((
            Resident {
                beyond,
                anon: 900 + beyond,
            },
            0,
            std::time::Instant::now(),
        ))
    };
    t.look(100, MOST, TrimFor::Stride, read, || beyond.set(220));
    assert_eq!(t.floor, 100);
}

/// The question asked without the allocator: no where the process has not
/// as many bytes resident as would be due, or where it and its caches have
/// not moved by half of what the last look was short; and yes once they
/// have, or where that look is old, or there was none.
#[test]
fn a_look_is_worth_it_only_where_something_moved() {
    let now = std::time::Instant::now();
    let mut t = Trim::default();
    let worth = |t: &Trim, anon, cached, of, at| t.worth(anon, cached, 100, of, at);
    assert!(!worth(&t, 99, 0, TrimFor::Stride, now));
    assert!(worth(&t, 100, 0, TrimFor::Stride, now));
    let was = Resident {
        beyond: 40,
        anon: 1000,
    };
    t.looked = Some((was, 500, now));
    for (anon, cached, is) in [
        (1000, 500, false),
        (1029, 500, false),
        (1030, 500, true),
        (1000, 471, false),
        (1000, 470, true),
        (1015, 485, true),
        // Taken from what stood: no nearer.
        (900, 600, false),
    ] {
        assert_eq!(
            worth(&t, anon, cached, TrimFor::Stride, now),
            is,
            "{anon} {cached}"
        );
    }
    // What handles freed as they went, their memos in no cache's count.
    for (left, is) in [(29, false), (1, true)] {
        t.freed += left;
        assert_eq!(worth(&t, 1000, 500, TrimFor::Stride, now), is, "{left}");
    }
    t.freed_then = t.freed;
    assert!(
        !worth(&t, 1000, 500, TrimFor::Stride, now),
        "seen by a look"
    );
    let old = now + TRIM_LOOK_AGAIN;
    assert!(worth(&t, 1000, 500, TrimFor::Stride, old));
    // What may stand past the stride counts for the stride's asker alone.
    t.rest = 400;
    assert!(!worth(&t, 1030, 500, TrimFor::Stride, now));
    assert!(worth(&t, 1030, 500, TrimFor::Quiet, now));
}

/// A store's own count for its trims (`Shared::own_bytes`) is the most it
/// held since its last trim.
#[test]
fn a_stores_own_bytes_are_the_most_since_its_last_trim() {
    if !Db::trim_supported() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("supdb-next-own-bytes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = Db::create(
        &dir,
        Options {
            upkeep: Upkeep::Inline,
            publish_in_background: false,
            // No look but the test's.
            forms_trim_bytes: 0,
            ..Options::default()
        },
    )
    .unwrap();
    let sh = db.shared.clone();
    sh.retired_forms
        .bytes
        .fetch_add(300, AtomicOrdering::Relaxed);
    assert_eq!(sh.own_bytes(), 300);
    sh.retired_forms
        .bytes
        .fetch_sub(200, AtomicOrdering::Relaxed);
    assert_eq!(sh.own_bytes(), 300, "the most, with 100 held now");
    trim_free_memory(&sh, 0, TrimFor::Quiet);
    assert_eq!(sh.trims.load(AtomicOrdering::Relaxed), 1, "premise");
    assert_eq!(sh.own_bytes(), 100, "after a trim");
    sh.retired_forms
        .bytes
        .fetch_sub(100, AtomicOrdering::Relaxed);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the segment work's look tells the shared count while the trim
/// thread looks at its copy is kept: a peak that says the last trim's pages
/// were taken again, of a look that found nothing due.
#[test]
fn a_peak_told_beside_a_look_is_kept() {
    let shared = std::sync::Mutex::new(Trim {
        gave: Some((500, 1000, 1000)),
        ..Trim::default()
    });
    let most = AtomicUsize::new(MOST);
    let read = |beyond, told| {
        let shared = &shared;
        move || {
            if told > 0 {
                shared.lock().unwrap().saw(told);
            }
            let r = Resident { beyond, anon: 1000 };
            Some((r, 0, std::time::Instant::now()))
        }
    };
    let look = |beyond, told| {
        Trim::look_of(
            &shared,
            100,
            &most,
            TrimFor::Stride,
            read(beyond, told),
            || {},
        )
    };
    assert_eq!(look(50, 1400), None);
    assert_eq!(shared.lock().unwrap().gave, Some((500, 1000, 1400)));
    // And so are the least a moved limit sets, with the rest held to its
    // most, and what handles free.
    {
        let mut t = shared.lock().unwrap();
        (t.least, t.rest) = (9, 300);
    }
    let moved = || {
        let mut t = shared.lock().unwrap();
        most.store(160, AtomicOrdering::Relaxed);
        (t.least, t.rest, t.freed) = (7, 160, t.freed + 30);
        let r = Resident {
            beyond: 50,
            anon: 1000,
        };
        Some((r, 0, std::time::Instant::now()))
    };
    let none = Trim::look_of(&shared, 100, &most, TrimFor::Stride, moved, || {});
    assert_eq!(none, None);
    let t = *shared.lock().unwrap();
    assert_eq!((t.least, t.rest), (7, 160));
    assert_eq!(t.memos_left(), 30, "the next look's");
    *shared.lock().unwrap() = Trim {
        least: 0,
        rest: 0,
        ..t
    };
    // The look that judges it finds the pages taken again.
    assert!(look(600, 0).is_some());
    assert_eq!(shared.lock().unwrap().rest, 100);
}
