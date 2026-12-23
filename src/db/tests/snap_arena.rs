use super::*;

/// A reservation of no bytes -- the empty key, a value of none -- takes
/// no block whichever way it is reserved, and the read and the write of
/// none at its offset ask for none: the first version answered the
/// batched reservation of none with the tail and no block, and the
/// read of the empty key at that offset asked for the block.
#[test]
fn no_bytes_take_no_block_and_read_as_none() {
    let a = SnapArena::default();
    let (off, room) = a.reserve_bytes(0).unwrap();
    assert!(room.is_empty());
    assert_eq!(a.slice(off, 0), b"");
    let off2 = a.append(b"").unwrap();
    assert_eq!(off2, off, "no bytes move the tail nowhere");
    a.write(off2, b"");
    assert_eq!(a.slice(off2, 0), b"");
    assert_eq!(a.census(), (0, 0), "nothing written, no block allocated");
    // Real bytes after them share the offset and read back whole.
    let off3 = a.append(b"abc").unwrap();
    assert_eq!(off3, off);
    assert_eq!(a.slice(off3, 3), b"abc");
    assert_eq!(a.slice(off, 0), b"");
    assert!(a.census().1 > 0);
}

/// An arena at the end of what its offsets name refuses, by one key's bytes
/// and by many keys', and what it holds reads.
#[test]
fn an_arena_past_its_offsets_refuses_and_reads_on() {
    let a = SnapArena::default();
    let held = a.append(b"held").unwrap();
    let end = u32::MAX as usize - 8;
    a.tail.store(end, AtomicOrdering::Relaxed);
    assert!(a.append(b"past the end").is_err());
    a.tail.store(end, AtomicOrdering::Relaxed);
    assert!(a.reserve_bytes(9).is_err());
    assert_eq!(a.census().1, a.cap(0) as u64, "no block made for either");
    assert_eq!(a.slice(held, 4), b"held");
}

#[test]
fn offsets_cross_blocks_and_two_threads_append_without_overlap() {
    let a = std::sync::Arc::new(SnapArena::with_capacity(100, true, None));
    assert_eq!(a.base_shift, SNAP_BASE_SHIFT);
    // Block edges: a reservation that would cross one moves whole
    // into the next block, and every offset locates back to it.
    let mut got: Vec<(u32, Vec<u8>)> = Vec::new();
    for i in 0..2000u32 {
        let bytes: Vec<u8> = (0..(i % 37 + 1) as u8)
            .map(|b| b.wrapping_mul(i as u8))
            .collect();
        got.push((a.append(&bytes).unwrap(), bytes));
    }
    for (off, bytes) in &got {
        assert_eq!(a.slice(*off, bytes.len() as u32), &bytes[..]);
    }
    assert!(
        a.len() > (1 << SNAP_BASE_SHIFT),
        "the base block was outgrown"
    );
    let (b, w) = a.locate((1 << SNAP_BASE_SHIFT) + 5);
    assert_eq!((b, w), (1, 5));
    let (b, w) = a.locate(3 << SNAP_BASE_SHIFT);
    assert_eq!((b, w), (2, 0));
    // Two threads appending at once: nothing overlaps, everything
    // reads back.
    let mut hs = Vec::new();
    for t in 0..2u8 {
        let a = a.clone();
        hs.push(std::thread::spawn(move || {
            let mut mine = Vec::new();
            for i in 0..20_000u32 {
                let bytes = [t, (i & 0xff) as u8, (i >> 8) as u8, 7];
                mine.push((a.append(&bytes).unwrap(), bytes));
            }
            mine
        }));
    }
    for h in hs {
        for (off, bytes) in h.join().unwrap() {
            assert_eq!(a.slice(off, 4), &bytes[..]);
        }
    }
}

/// An arena that maps its blocks, over a pool whose next `times` mappings
/// and allocations for a snapshot are refused by `ways`.
fn refusing(ways: u8, times: u64) -> SnapArena {
    let pool = std::sync::Arc::new(blocks::BlockPool::new(0, false));
    pool.refusal.arm(blocks::FOR_SNAP, ways, 0, times);
    SnapArena::with_capacity(blocks::MAP_FROM, true, Some(pool))
}

/// Whether the arena's first block is a mapping of the kernel's.
fn first_is_mapped(a: &SnapArena) -> bool {
    let p = a.blocks[0].load(AtomicOrdering::Relaxed) as usize;
    blocks::live().iter().any(|b| b.0 == p)
}

/// A block refused by the kernel and by the allocator leaves nothing said of
/// how it was made: made again, mapped, it is freed as a mapping.
#[test]
fn a_block_refused_both_ways_and_made_again_is_freed_as_it_was_made() {
    let a = refusing(blocks::BY_MAP | blocks::BY_HEAP, 2);
    a.append(b"refused").unwrap_err();
    let off = a.append(b"mapped").unwrap();
    assert!(first_is_mapped(&a), "the premise");
    assert_eq!(a.heaped.load(AtomicOrdering::Relaxed), 0);
    assert_eq!(a.slice(off, 6), b"mapped");
}

/// Two threads make one block, the kernel refusing one of them: whichever
/// the arena takes is freed as it was made, and so is the other.
#[test]
fn two_makers_of_a_block_each_free_their_own_as_it_was_made() {
    // The thread that loses was refused: the arena's block is mapped.
    let a = refusing(blocks::BY_MAP, 1);
    BEFORE_TAKEN.set(Some(|a| {
        a.append(b"other").unwrap();
    }));
    a.append(b"mine").unwrap();
    assert!(first_is_mapped(&a), "the premise");
    assert_eq!(a.heaped.load(AtomicOrdering::Relaxed), 0);
    drop(a);
    // The thread that wins was refused: the arena's block is the heap's,
    // and the loser's a mapping, which goes.
    let a = refusing(blocks::BY_MAP, 0);
    BEFORE_TAKEN.set(Some(|a| {
        let pool = a.pool.as_ref().unwrap();
        pool.refusal.arm(blocks::FOR_SNAP, blocks::BY_MAP, 0, 1);
        a.append(b"other").unwrap();
    }));
    a.append(b"mine").unwrap();
    assert!(!first_is_mapped(&a), "the premise");
    assert_eq!(a.heaped.load(AtomicOrdering::Relaxed), 1);
}
