use super::*;
use std::sync::Arc;

/// What a run of the litmus counted: its rounds; those in which one
/// side read for both; those in which an ask came after the holder's
/// last look inside the order and before its look after letting go,
/// the window the fences close (the holder found the ask and went back
/// for the order, or the round missed); and those missed. A round can
/// miss only in the window.
#[derive(Default)]
struct Rounds {
    rounds: usize,
    left: usize,
    window: usize,
    missed: usize,
}

/// The lags one side waits after the start, swept round by round
/// (`room_rounds`): steps of a few cycles each, so the sweep covers a
/// holder's whole pass through the order whatever the two threads'
/// cores and the latency between them.
const LAGS: usize = 1024;

/// The rounds in the window a run that showed no miss must have reached
/// before that is a verdict: on the fences, and, of the bare pair, on the
/// processors.
const WINDOW_FLOOR: usize = 1000;

/// A wait of a round's: spun, and past a while yielded, so that a box with
/// more threads than cores runs a round in a few turns of its scheduler and
/// not in a few of its quanta.
fn spin_until(mut met: impl FnMut() -> bool) {
    for n in 0u32.. {
        if met() {
            return;
        }
        if n < 10_000 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
}

/// The store-buffering litmus of `Room::ordered`: two threads each
/// change what a reading reads and ask for one, started together round
/// after round; a thread that finds the order held leaves its ask to
/// the holder. The outcome the fences forbid is a round whose last
/// reading read before both changes: an asker found the order held and
/// the holder found no ask as it let go. Whole sweeps of the lags until
/// `window` rounds have reached the window or one missed, however long the
/// box takes; a round that does not end in a minute is a hang.
///
/// The outcome needs the ask to land in a window a few tens of
/// nanoseconds wide, after the holder's last look inside the order,
/// and two threads started together reach it only where their cores
/// put one that far behind the other. So one side, by turns, waits a
/// lag swept over `LAGS` steps before it starts, and the run counts
/// the rounds that reached the window. `FENCED` false runs the bare
/// copy (`Room::ordered_in`).
fn room_rounds<const FENCED: bool>(window: usize) -> Rounds {
    const STOP: usize = usize::MAX;
    let room = Arc::new(Room::default());
    let input = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(AtomicUsize::new(0));
    let go = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let side = |id: usize| {
        let (room, input, seen, go, done) = (
            room.clone(),
            input.clone(),
            seen.clone(),
            go.clone(),
            done.clone(),
        );
        std::thread::spawn(move || {
            for r in 1.. {
                let mut g = 0;
                spin_until(|| {
                    g = go.load(AtomicOrdering::Acquire);
                    g == r || g == STOP
                });
                if g == STOP {
                    return;
                }
                if (r / LAGS) % 2 == id {
                    let mut x = 0usize;
                    for i in 0..r % LAGS {
                        x = std::hint::black_box(x.wrapping_add(i));
                    }
                }
                input.fetch_add(1, AtomicOrdering::SeqCst);
                room.ordered_in::<FENCED>(&mut || {
                    seen.store(input.load(AtomicOrdering::SeqCst), AtomicOrdering::SeqCst)
                });
                done.fetch_add(1, AtomicOrdering::AcqRel);
            }
        })
    };
    let (a, b) = (side(0), side(1));
    let mut run = Rounds::default();
    let (mut reads, mut again) = (0usize, 0usize);
    for r in 1.. {
        if r % (2 * LAGS) == 1 && (run.window >= window || run.missed > 0) {
            break;
        }
        run.rounds = r;
        done.store(0, AtomicOrdering::Relaxed);
        go.store(r, AtomicOrdering::Release);
        let mut since = None;
        spin_until(|| {
            let t = *since.get_or_insert_with(std::time::Instant::now);
            assert!(t.elapsed().as_secs() < 60, "round {r} did not end");
            done.load(AtomicOrdering::Acquire) >= 2
        });
        let missed = seen.load(AtomicOrdering::SeqCst) != 2 * r;
        run.missed += usize::from(missed);
        // A round in which one side read for both: the two raced.
        let (made, taken) = (room.reads_made(), room.taken_again());
        run.left += usize::from(made - reads < 2);
        run.window += usize::from(missed || taken > again);
        (reads, again) = (made, taken);
    }
    go.store(STOP, AtomicOrdering::Release);
    a.join().unwrap();
    b.join().unwrap();
    run
}

#[test]
fn a_reading_begins_after_every_ask() {
    let _alone = crate::db::spin_alone();
    let run = room_rounds::<true>(WINDOW_FLOOR);
    litmus_line(&format!(
        "room order: {} rounds, {} missed, {} with an ask left to the holder, {} in the window",
        run.rounds, run.missed, run.left, run.window
    ));
    assert_eq!(run.missed, 0, "a round's last reading began before an ask");
}

/// The pair without its fences (`Room::ordered_in`): the holder's
/// release of the order is a store its load of the ask may pass, and
/// the asker's ask one its try of the order may pass. On x86-64 every
/// lock operation is a full barrier and the outcome cannot show; on
/// arm64 the holder's load passed its release of the order on Apple's
/// processors, where the lock's release is not followed by the order
/// an acquiring load after a release store has (Linux's futex lock
/// gives back with a releasing exchange, which ARMv8 orders before the
/// load). Rounds until one shows it, or until twenty times
/// `WINDOW_FLOOR` have reached the window, the outcome asked for on
/// Apple's alone; its line read elsewhere.
#[test]
fn a_reading_and_an_ask_without_the_fences_can_miss_each_other() {
    let _alone = crate::db::spin_alone();
    let all = room_rounds::<false>(20 * WINDOW_FLOOR);
    litmus_line(&format!(
        "room order bare: {} rounds, {} missed, {} with an ask left to the holder, {} in the window{}",
        all.rounds,
        all.missed,
        all.left,
        all.window,
        if cfg!(target_arch = "x86_64") {
            " (x86-64 cannot show it: its lock operations are full barriers)"
        } else {
            ""
        }
    ));
    #[cfg(all(
        not(any(supdb_emulated, supdb_cover)),
        target_arch = "aarch64",
        target_os = "macos"
    ))]
    assert!(
        all.missed > 0,
        "the processors never showed the pair's outcome"
    );
}
