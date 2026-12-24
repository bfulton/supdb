//! When the pages of a record stream's blocks are made
//! (`ByteArena::pages_to`).

use super::*;

/// A stream's arena, its blocks mapped from the kernel.
fn stream() -> ByteArena {
    ByteArena::with_shift(STREAM_SHIFT, blocks::Source::new(true, None))
}

/// A fresh block is given its pages a step at a time, as the tail comes to
/// each and before a byte of it is written; the arena's first step is left to
/// its writes. Nothing is written here, so a page the kernel has is one that
/// was asked for, or a neighbour of one: a kernel may map a few pages at a
/// touch, so of what lies past the pages made, nothing is said but before the
/// first is. Not under qemu-user, which answers the advice and passes it to
/// no kernel.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_streams_fresh_blocks_are_given_their_pages_a_step_at_a_time() {
    const STEP: usize = STREAM_STEP;
    const BLOCK: usize = 1 << STREAM_SHIFT;
    let a = stream();
    let mut end = 0;
    for (n, made) in [
        (1, STEP),
        (STEP - 1, STEP),
        // A byte past a step, and the rest of the one it brought.
        (1, 2 * STEP),
        (STEP - 1, 2 * STEP),
        // A byte into the third step after.
        (2 * STEP + 1, 5 * STEP),
        // A byte into the next block, and over two whole ones.
        (BLOCK - 4 * STEP, BLOCK + STEP),
        (2 * BLOCK, 3 * BLOCK + STEP),
    ] {
        // SAFETY: the arena is this test's own, written on its thread.
        let writing = || unsafe { Writing::for_test() };
        assert_eq!(a.reserve_contig(writing(), n).unwrap(), end, "no gap");
        end += n;
        assert_eq!(a.tail.with(writing(), |t| t.ready), made, "at {end}");
        for (i, p) in a.blocks[..=(end - 1) / BLOCK].iter().enumerate() {
            let p = p.load(AtomicOrdering::Relaxed);
            let from = if i == 0 { STEP } else { 0 };
            let to = (made - i * BLOCK).min(BLOCK);
            // SAFETY: inside the block.
            let there = blocks::resident_of(unsafe { p.add(from) }, to - from);
            assert_eq!(there, to - from, "block {i} at {end}");
            if made == STEP {
                assert_eq!(blocks::resident_of(p, BLOCK), 0, "at {end}");
            }
        }
    }
}

/// What is made is past everything reserved before, whatever the lengths, so
/// that a kernel without the call (`blocks::populate_write`), whose pages are
/// made by a store on each, loses no byte; and it reaches past the tail.
#[test]
fn the_pages_made_are_past_what_was_reserved() {
    let block = 1 << STREAM_SHIFT;
    let mut t = ArenaTail {
        block_end: block,
        ..ArenaTail::default()
    };
    let (mut steps, mut i) = (0, 0);
    while t.at < block {
        let before = t.at;
        i += 1;
        t.at = (before + 1 + i * 7919 % 9000).min(block);
        if t.at <= t.ready {
            continue;
        }
        let step = ByteArena::step(&t);
        assert!(step.start >= before, "{step:?} under a tail at {before}");
        assert!(step.start >= t.ready, "{step:?} made to {} before", t.ready);
        assert!(step.end >= t.at, "{step:?} short of {}", t.at);
        t.ready = step.end;
        steps += 1;
    }
    assert_eq!((steps, t.ready), (block / STREAM_STEP, block));
}

/// A block used before is asked for nothing: one the tail comes to again past
/// a rewind, and one made of the memory a recycle gave back. The next fresh
/// one is asked for as the first was.
#[test]
fn a_block_used_before_is_given_no_pages() {
    let (a, rd) = (stream(), Readers::new(false));
    let block = a.block_len();
    // SAFETY: the arena is this test's own, written on its thread.
    let writing = || unsafe { Writing::for_test() };
    let take = |n: usize| {
        a.reserve_contig(writing(), n).unwrap();
        a.tail.with(writing(), |t| (t.at, t.ready))
    };
    assert_eq!(take(block + 1), (block + 1, block + STREAM_STEP));
    a.rewind(writing(), 10);
    assert_eq!(take(block), (block + 10, 2 * block), "come to again");
    assert_eq!(a.recycle_below(writing(), block, &rd, 0), 1);
    assert_eq!(take(block), (2 * block + 10, 3 * block), "recycled");
    let fresh = (3 * block + 10, 3 * block + STREAM_STEP);
    assert_eq!(take(block), fresh, "no memory left to take");
}
