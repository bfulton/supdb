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
                let may = crate::bytes::may_be_resident(p, BLOCK, 0..0);
                let came = blocks::resident_of(p, BLOCK);
                assert!(may.contains(&came), "at {end}: {came} of {may:?}");
            }
        }
    }
}

/// The blocks a run's helper makes (`blocks::BlockPool::stock`) are the ones
/// its stream takes next, its first among them where they are there: each is
/// in memory to its last page, mapped for the kernel to back with one, and the
/// stream asks for none of its pages. Past them it maps a fresh one, which it
/// is given a step at a time. The kernel's flags are not read under qemu-user
/// (`supdb_emulated`), which passes the advice to no kernel.
#[cfg(target_os = "linux")]
#[test]
fn a_stream_takes_the_blocks_made_for_it_and_asks_for_none_of_their_pages() {
    let thp = std::path::Path::new("/sys/kernel/mm/transparent_hugepage/enabled").exists();
    let pool = std::sync::Arc::new(blocks::BlockPool::new(64 << 20, true));
    pool.set_large(false);
    let src = blocks::Source::new(true, Some(pool.clone()));
    let a = ByteArena::with_shift(STREAM_SHIFT, src);
    let block = a.block_len();
    pool.stock(block, 2, || true);
    assert_eq!(
        (pool.counts().0, pool.made()),
        (2 * block, 2),
        "the premise"
    );
    // SAFETY: the arena is this test's own, written on its thread.
    let writing = || unsafe { Writing::for_test() };
    for (i, n) in [1, block, block].into_iter().enumerate() {
        a.reserve_contig(writing(), n).unwrap();
        let p = a.blocks[i].load(AtomicOrdering::Relaxed);
        let ahead = i < 2;
        let ready = a.tail.with(writing(), |t| t.ready) - i * block;
        assert_eq!(ready, if ahead { block } else { STREAM_STEP }, "block {i}");
        if !cfg!(supdb_emulated) {
            let huge = blocks::vm_flags(p).split_whitespace().any(|f| f == "hg");
            assert_eq!(huge, ahead && thp, "block {i}");
        }
        if ahead {
            assert!(
                (p as usize).is_multiple_of(blocks::HUGE),
                "block {i}: {p:?}"
            );
            if !cfg!(supdb_emulated) {
                assert_eq!(blocks::resident_of(p, block), block, "block {i}");
            }
        }
    }
    assert_eq!(
        (pool.counts().1, pool.misses().0),
        (2, 1),
        "taken, and mapped"
    );
}

/// Past its first block a run's writer maps the next for a huge page where its
/// pool says one is quick to come (`blocks::BlockPool::large`), and for small
/// ones where not; the first, which may hold a few records and no more, for
/// small ones always. A block the kernel gave one page is ready from its first
/// byte to where the next is made (`STREAM_AHEAD`), and one it did not a step at
/// a time. A mapping refused is the reservation's error, with the tail where it
/// was.
#[cfg(all(target_os = "linux", feature = "testing"))]
#[test]
fn a_writer_maps_a_block_past_its_first_for_a_huge_page_where_one_is_quick() {
    let thp = std::path::Path::new("/sys/kernel/mm/transparent_hugepage/enabled").exists();
    for large in [false, true] {
        let pool = std::sync::Arc::new(blocks::BlockPool::new(64 << 20, true));
        pool.set_large(large);
        let src = blocks::Source::new(true, Some(pool.clone())).role(blocks::FOR_ARENA);
        let a = ByteArena::with_shift(STREAM_SHIFT, src);
        let block = a.block_len();
        // SAFETY: the arena is this test's own, written on its thread.
        let writing = || unsafe { Writing::for_test() };
        for (i, n) in [1, block, block].into_iter().enumerate() {
            let huge = large && i > 0;
            // One of the other kind refused is nobody's: what is asked is
            // this kind, which is refused once.
            let (this, other) = match huge {
                true => (blocks::BY_HUGE, blocks::BY_MAP),
                false => (blocks::BY_MAP, blocks::BY_HUGE),
            };
            let before = a.tail.with(writing(), |t| (t.at, t.ready));
            pool.refusal.arm(blocks::FOR_ARENA, this, 0, 1);
            a.reserve_contig(writing(), n).expect_err("a block refused");
            assert_eq!(a.tail.with(writing(), |t| (t.at, t.ready)), before);
            pool.refusal.arm(blocks::FOR_ARENA, other, 0, u64::MAX);
            a.reserve_contig(writing(), n).unwrap();
            if cfg!(supdb_emulated) {
                continue;
            }
            let p = a.blocks[i].load(AtomicOrdering::Relaxed);
            let flags = blocks::vm_flags(p);
            let advised = flags.split_whitespace().any(|f| f == "hg");
            assert_eq!(advised, huge && thp, "block {i} of {large}: {flags}");
            let ready = a.tail.with(writing(), |t| t.ready) - i * block;
            // The kernel may give small pages for the one asked for.
            let whole = huge && blocks::resident_of(p, block) == block;
            let to = if whole {
                block - STREAM_AHEAD
            } else {
                STREAM_STEP
            };
            assert_eq!(ready, to, "block {i} of {large}");
        }
        assert_eq!((pool.made(), pool.misses().0), (0, 3), "each the writer's");
    }
}

/// Where its next block is one page, a writer makes it `STREAM_AHEAD` before the
/// end of the one it fills, page and all, so that no commit waits for a huge page
/// and for a write piece at once; and where it is not, at the end. One the kernel
/// refuses ahead fails nothing, and is asked for again at the end.
#[cfg(all(target_os = "linux", feature = "testing"))]
#[test]
fn a_huge_page_is_made_ahead_of_the_blocks_end() {
    for large in [false, true] {
        let pool = std::sync::Arc::new(blocks::BlockPool::new(64 << 20, true));
        pool.set_large(large);
        let src = blocks::Source::new(true, Some(pool.clone())).role(blocks::FOR_ARENA);
        let a = ByteArena::with_shift(STREAM_SHIFT, src);
        let block = a.block_len();
        // SAFETY: the arena is this test's own, written on its thread.
        let writing = || unsafe { Writing::for_test() };
        let to = |at: usize| {
            let was = a.tail(writing());
            a.reserve_contig(writing(), at - was)
                .map(|_| pool.misses().0)
        };
        let there = |b: usize| !a.blocks[b].load(AtomicOrdering::Relaxed).is_null();
        // Twice: out of the first block, whose pages come a step at a time,
        // and out of one that is one page.
        for i in 0..2 {
            let (end, had) = ((i + 1) * block, i + 1);
            assert_eq!(
                to(end - STREAM_AHEAD).unwrap(),
                had,
                "{large} {i}: short of it"
            );
            assert!(!there(i + 1), "{large} {i}");
            assert_eq!(
                to(end - STREAM_AHEAD + 1).unwrap(),
                had + usize::from(large)
            );
            assert_eq!(there(i + 1), large, "{large} {i}");
            // Nothing is left to ask on the way to the end.
            let (ready, whole) = a.tail.with(writing(), |t| (t.ready, t.whole));
            assert!(!whole || ready == end, "{large} {i}: {ready} of {end}");
            if large && !cfg!(supdb_emulated) {
                let p = a.blocks[i + 1].load(AtomicOrdering::Relaxed);
                let came = blocks::resident_of(p, block);
                let step = crate::bytes::may_be_resident(p, block, 0..STREAM_STEP);
                assert!(
                    came == block || step.contains(&came),
                    "{i}: {came} of it came"
                );
                let left = a.tail.with(writing(), |t| t.fresh.clone());
                let owed = if came == block { vec![] } else { vec![i + 1] };
                assert_eq!(left, owed, "{i}: whose pages the tail is to make");
            }
            assert_eq!(to(end).unwrap(), had + usize::from(large), "one, once");
            assert_eq!(to(end + 1).unwrap(), had + 1, "{large} {i}: taken up");
        }
        // The third block's end, with every mapping refused, and then none.
        let end = 3 * block;
        pool.refusal.arm(
            blocks::FOR_ARENA,
            blocks::BY_HUGE | blocks::BY_MAP,
            0,
            u64::MAX,
        );
        assert_eq!(to(end).unwrap(), 3, "{large}: refused ahead of the end");
        assert_eq!(
            pool.refusal.refused() > 0,
            large,
            "{large}: and asked for there"
        );
        to(end + 1).expect_err("the reservation that needs it answers");
        assert_eq!(a.tail(writing()), end);
        pool.refusal.arm(blocks::FOR_ARENA, 0, 0, 0);
        assert_eq!(to(end + 1).unwrap(), 4, "{large}");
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
    a.rewind(writing(), block / 2);
    let again = (block / 2 + 2 * STREAM_STEP, block);
    assert_eq!(take(2 * STREAM_STEP), again, "in the block it went back to");
    a.rewind(writing(), 10);
    assert_eq!(take(block), (block + 10, 2 * block), "come to again");
    assert_eq!(a.recycle_below(writing(), block, &rd, 0), 1);
    assert_eq!(take(block), (2 * block + 10, 3 * block), "recycled");
    let fresh = (3 * block + 10, 3 * block + STREAM_STEP);
    assert_eq!(take(block), fresh, "no memory left to take");
}
