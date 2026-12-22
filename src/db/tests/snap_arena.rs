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
