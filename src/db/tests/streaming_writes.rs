use super::*;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A segment longer than `sync_ahead` is synced behind its writer at
/// least once -- the thread cannot exit while an `ahead`'s worth is
/// unsynced -- and reads back whole, the thread's syncs changing
/// nothing a reader sees.
#[test]
fn a_long_segment_is_synced_behind_its_writer() {
    let dir = fresh("sync-ahead");
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    let (flushes, hashed) = w.helper_counts();
    for i in 0..2000u32 {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i:0100}").as_bytes());
        w.end_with(false).unwrap();
        // The thread syncs once an `ahead` is unsynced on the file and
        // begins no sync once the finish asks it to stop, and a writer
        // this fast finishes before the thread's first turn: on one
        // host the test read no sync at all. Held here, with several
        // `ahead`s on the file, until the thread has had its turn.
        if i == 600 {
            let t = std::time::Instant::now();
            while flushes.load(AtomicOrdering::Relaxed) == 0 {
                assert!(
                    t.elapsed() < std::time::Duration::from_secs(10),
                    "the helper never synced the pieces on the file"
                );
                std::thread::yield_now();
            }
        }
    }
    w.finish(1).unwrap();
    assert!(
        flushes.load(AtomicOrdering::Relaxed) >= 1,
        "a segment of a quarter megabyte was synced behind its writer"
    );
    assert!(
        hashed.load(AtomicOrdering::Relaxed) >= 8,
        "the helper hashed most of a quarter megabyte of section in 16 KB pieces, not {}",
        hashed.load(AtomicOrdering::Relaxed)
    );
    let blob =
        crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap()).unwrap();
    assert_eq!(blob.count(b"key-00000000").unwrap(), 1);
    assert_eq!(blob.count(b"key-00001999").unwrap(), 1);
    assert_eq!(blob.count(b"key-00002000").unwrap(), 0);
    let mut got = Vec::new();
    blob.read_all(b"key-00001234", |v| got.push(v.to_vec()))
        .unwrap();
    assert_eq!(got, vec![format!("value-{:0100}", 1234).into_bytes()]);
}

/// A seamed helper's syncs that succeed count as no failure: the seam
/// counts a sync only once its error is stored, so a test that waits
/// for the count waits for a failure.
#[test]
fn an_unarmed_seams_helper_counts_no_failure() {
    let dir = fresh("unarmed-helper");
    let fault = std::sync::Arc::new(HelperFault::default());
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    let (flushes, _) = w.helper_counts();
    for i in 0..3000u32 {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i:0100}").as_bytes());
        w.end_with(false).unwrap();
        if i == 1000 || i == 2000 {
            let t = std::time::Instant::now();
            let want = if i == 1000 { 1 } else { 2 };
            while flushes.load(AtomicOrdering::Relaxed) < want {
                assert!(
                    t.elapsed() < std::time::Duration::from_secs(10),
                    "the helper never synced the pieces on the file"
                );
                std::thread::yield_now();
            }
        }
    }
    assert_eq!(
        fault.failed(),
        0,
        "the helper's {} syncs succeeded",
        flushes.load(AtomicOrdering::Relaxed)
    );
    w.finish(1).unwrap();
    assert_eq!(fault.failed(), 0, "nor did the finish count one");
}

/// A writer whose helper cannot open the file goes on hashing its own
/// row, so the finish has nothing of the section to read back.
#[test]
fn a_writer_with_no_helper_keeps_its_own_row() {
    let dir = fresh("no-helper-row");
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.refuse_reopen(true);
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    for i in 0..3000u32 {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i:0100}").as_bytes());
        w.end_with(false).unwrap();
    }
    assert_eq!(fault.refused(), 1, "the helper's open was asked for");
    assert!(w.out.helper.is_none(), "no helper runs");
    assert!(w.out.own_on, "the writer hashes its own row still");
    assert!(
        w.out.own_row.len() >= 8,
        "the writer's row holds the section's pieces so far, not {}",
        w.out.own_row.len()
    );
    w.finish(1).unwrap();
    let blob =
        crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap()).unwrap();
    assert_eq!(blob.count(b"key-00002999").unwrap(), 1);
}

/// The row the helper hashes as the pieces land is the row a re-read
/// of the finished section gives: a segment written with the helper
/// verifies, and is byte-identical past the superblock, whose
/// timestamp differs, to the same data written without one.
#[test]
fn the_helpers_row_is_the_re_reads() {
    let dir = fresh("helper-row");
    let write = |path: &Path, ahead: u64| {
        let sopts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: ahead,
            // One seed for both bodies, which are compared byte for byte.
            seed: Some(test_seed()),
            ..Default::default()
        };
        let mut w = SegmentWriter::create(path, &sopts).unwrap();
        w.set_inline_max(256);
        for i in 0..3000u32 {
            let key = format!("key-{i:08}");
            w.begin(key.as_bytes()).unwrap();
            w.value(format!("value-{i:0100}").as_bytes());
            w.end_with(false).unwrap();
        }
        w.finish(1).unwrap();
    };
    let helped = dir.join("helped.sup");
    let alone = dir.join("alone.sup");
    write(&helped, 16384);
    write(&alone, 0);
    for p in [&helped, &alone] {
        crate::blob::Blob::open_with(
            crate::bytes::MmapBytes::open_store(p).unwrap(),
            crate::blob::BlobOptions {
                verify_index: true,
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    }
    let (a, b) = (
        std::fs::read(&helped).unwrap(),
        std::fs::read(&alone).unwrap(),
    );
    assert_eq!(a.len(), b.len());
    let body = crate::format::SUPER as usize;
    assert!(
        a[body..] == b[body..],
        "the body written with the helper is the body without"
    );
}

/// What a marker names is the end of the last marker a returned sync
/// covered (`DIRECT_MARK`), and not records a sync wrote ahead of
/// their own marker: those are no commit until the marker is behind a
/// sync too, and a marker after it that named them would have the
/// open refuse the file a crash leaves with that marker's page gone.
#[test]
fn a_marker_names_the_markers_a_sync_covered_and_no_record_past_them() {
    let dir = fresh("mark-names-marks");
    let path = dir.join("direct-00000001.tmp");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_inline_max(256);
    w.set_marks(true);
    let put = |w: &mut SegmentWriter, i: u32| {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i}").as_bytes());
        w.end_with(false).unwrap();
    };
    (0..100).for_each(|i| put(&mut w, i));
    w.mark().unwrap();
    w.sync().unwrap();
    // Records behind a sync, their marker after it; then a batch and
    // its marker with no sync.
    (100..200).for_each(|i| put(&mut w, i));
    w.sync().unwrap();
    w.mark().unwrap();
    (200..300).for_each(|i| put(&mut w, i));
    w.mark().unwrap();
    w.write_out().unwrap();
    drop(w);
    let file = std::fs::read(&path).unwrap();
    let mut head = [0u8; 8];
    head[4..].copy_from_slice(&DIRECT_MARK_NAMED);
    let marks: Vec<usize> = (0..file.len() - 7)
        .filter(|&q| file[q..q + 8] == head)
        .collect();
    assert_eq!(marks.len(), 3);
    let names = |q: usize| u32::from_le_bytes(file[q + 20..q + 24].try_into().unwrap());
    let first_end = (marks[0] + DIRECT_MARK_LEN - RunWalk::BASE) as u32;
    assert_eq!(
        [names(marks[0]), names(marks[1]), names(marks[2])],
        [0, first_end, first_end],
        "each marker names the end of the last marker a sync covered"
    );
    let walk = SegmentWriter::walk_run(&path).unwrap();
    assert_eq!((walk.len(), walk.named), (300, 0));
    drop(walk);
    // The second marker's bytes never on the device, the third's
    // there: the walk ends at the first, which is all the third names.
    let mut torn = file.clone();
    torn[marks[1]..marks[1] + DIRECT_MARK_LEN].fill(0);
    std::fs::write(&path, &torn).unwrap();
    let walk = SegmentWriter::walk_run(&path).unwrap();
    assert_eq!(walk.len(), 100);
    assert_eq!(
        walk.named, walk.end,
        "the third marker stands and names the first"
    );
    assert!(walk.whole(&path).is_ok());
    drop(walk);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Records a sync wrote ahead of their marker are in that marker's
/// CRC: the recovery walk hashes every record since the last marker,
/// and a marker whose CRC left the synced records out would cut the
/// walk before the batch it covers.
#[test]
fn a_sync_before_the_marker_keeps_its_records_recoverable() {
    let dir = fresh("sync-then-mark");
    let path = dir.join("direct-00000001.tmp");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_inline_max(256);
    w.set_marks(true);
    let put = |w: &mut SegmentWriter, i: u32| {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i}").as_bytes());
        w.end_with(false).unwrap();
    };
    for i in 0..100 {
        put(&mut w, i);
    }
    w.sync().unwrap();
    for i in 100..200 {
        put(&mut w, i);
    }
    w.mark().unwrap();
    w.sync().unwrap();
    drop(w);
    let recs = SegmentWriter::recover_direct(&path).unwrap();
    assert_eq!(recs.len(), 200, "both batches are behind the one marker");
    assert_eq!(recs[150].0, b"key-00000150".to_vec());
    assert_eq!(recs[150].1, b"value-150".to_vec());
}

/// The syncs a writer is told to spread (`set_sync_every`) are made in the
/// layout inline values take as in the one values in blocks do, with no
/// helper thread to make them, and a writer told of none makes none before
/// its finish.
#[test]
fn a_writers_syncs_are_spread_in_either_layout() {
    let dir = fresh("spread");
    let write = |inline: usize, every: usize| {
        let sopts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: 0,
            ..Default::default()
        };
        let path = dir.join(format!("{inline}-{every}.sup"));
        let mut w = SegmentWriter::create(&path, &sopts).unwrap();
        w.set_inline_max(inline);
        w.set_sync_every(every);
        // The bytes ahead of the sync that covered them, at their most.
        let (mut synced, mut most) = (0, 0);
        for i in 0..4000u32 {
            w.begin(format!("key-{i:08}").as_bytes()).unwrap();
            w.value(format!("value-{i:0100}").as_bytes());
            w.end().unwrap();
            most = most.max(w.out.written - w.out.synced);
            synced = w.out.synced;
        }
        let ahead = w.out.written;
        assert!(ahead > 256 << 10, "inline {inline}: {ahead} bytes streamed");
        w.finish(1).unwrap();
        (synced, most)
    };
    for inline in [0, 256] {
        assert_eq!(
            write(inline, 0).0,
            0,
            "inline {inline}: a sync nobody asked"
        );
        let (synced, most) = write(inline, 64 << 10);
        assert!(synced > 0, "inline {inline}: no sync was spread");
        assert!(
            most < (64 << 10) + (64 << 10),
            "inline {inline}: {most} bytes went unsynced"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The blocks a records-first writer holds until its finish are held to a
/// bound: past it they go to a file with no name, and the segment is byte
/// for byte what a writer that held them all in memory makes. A store's own
/// writer (`PieceWriter`) is the one that holds them all.
#[test]
fn a_records_first_writers_blocks_are_held_to_a_bound() {
    let dir = fresh("held-blocks");
    const VALUE: usize = 1 << 20;
    let sopts = SegmentOptions {
        seed: Some(flatindex::Seed::draw()),
        ..Default::default()
    };
    let value = |i: u32| -> Vec<u8> {
        (0..VALUE as u32)
            .map(|b| (b.wrapping_mul(2654435761) >> 13) as u8 ^ i as u8)
            .collect()
    };
    let write = |name: &str, bound: bool| {
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let path = sub.join("seg.sup");
        let mut w = SegmentWriter::create(&path, &sopts).unwrap();
        w.set_inline_max(256);
        if !bound {
            w.pending_blocks.beside = None;
        }
        let mut most = 0;
        for i in 0..40u32 {
            w.begin(format!("key-{i:08}").as_bytes()).unwrap();
            w.value(&value(i));
            w.end().unwrap();
            assert_eq!(
                w.pending_blocks.bytes,
                w.pending_blocks.mem.iter().map(Vec::len).sum::<usize>()
            );
            most = most.max(w.pending_blocks.bytes);
            assert_eq!(
                std::fs::read_dir(&sub).unwrap().count(),
                1,
                "a second name beside the segment"
            );
        }
        let spilled = w.pending_blocks.spilled;
        w.finish(1).unwrap();
        (path, most, spilled)
    };
    let (a, most, spilled) = write("bound", true);
    assert!(most <= HOLD_BLOCKS, "{most} bytes of blocks in memory");
    assert!(spilled > 0 && (spilled as usize) < 40 * VALUE, "{spilled}");
    let (b, all, none) = write("all", false);
    assert_eq!((all, none), (40 * VALUE, 0));
    // Past the superblock, which says the second each was made in.
    let body = |p: &Path| {
        std::fs::read(p)
            .unwrap()
            .split_off(crate::format::SUPER as usize)
    };
    assert!(body(&a) == body(&b), "the two segments differ");
    let blob = crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&a).unwrap()).unwrap();
    for i in 0..40u32 {
        let mut got = Vec::new();
        blob.read_all(format!("key-{i:08}").as_bytes(), |v| got.push(v.to_vec()))
            .unwrap();
        assert!(got == [value(i)], "key {i} reads another value");
    }
    let own = PieceWriter::create(&dir.join("own.sup"), &sopts, 0, 256).unwrap();
    assert!(
        own.0.pending_blocks.beside.is_none(),
        "a store's writer spills"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A memtable entry is three words: a load first-touches one per key,
/// and the row's faults priced the fourth.
#[test]
fn an_entry_is_twenty_four_bytes() {
    assert_eq!(std::mem::size_of::<MemEntry>(), 24);
}

/// A streamed table reading its keys in place (`keys_in_stream`)
/// names each key where its record holds it, and the one whose record
/// runs across two of the arena's blocks with the key on the seam is
/// a copy marked `KEYS_BIAS`: every key reads back as written, and
/// every record's offset is the key's less its header, or found from
/// the head where the key is the copy.
#[test]
fn a_streamed_tables_keys_read_in_place_and_across_a_seam() {
    for compact in [false, true] {
        let mem = MemTable::new_ordered(
            BlockShape {
                index_populated: true,
                seed: crate::db::test_seed(),
                pool: None,
                tables: None,
            },
            compact,
        );
        let block = mem.vals.block_len();
        let value = vec![b'v'; 10];
        let (ext, tail) = MemTable::stream_ext(value.len());
        // A key length whose records, back to back from zero, put the
        // first seam inside a key: past the key's first byte and
        // before its last.
        let at = flatindex::RECORD_KEY_AT;
        let mut klen = 1000usize;
        let rec_len = loop {
            let l = flatindex::record_len_for(klen, &[ext], tail, compact).unwrap();
            let into = block % l;
            if into > at && into < at + klen {
                break l;
            }
            klen += 1;
        };
        let seam = block / rec_len;
        let key = |i: usize| {
            let mut k = vec![b'k'; klen];
            k[..8].copy_from_slice(&(i as u64).to_be_bytes());
            k
        };
        let n = seam + 3;
        for i in 0..n {
            let k = key(i);
            mem.append_ordered(unsafe { super::Writing::for_test() }, &k, &value)
                .unwrap();
            if i % 97 == 0 {
                mem.commit(unsafe { super::Writing::for_test() });
            }
        }
        mem.commit(unsafe { super::Writing::for_test() });
        let mut biased = 0;
        for i in 0..n {
            let e = mem.entry(i);
            assert_eq!(mem.key_of(e), key(i), "key {i} of {n}, compact {compact}");
            assert_eq!(
                mem.stream_rec_off(i),
                i * rec_len,
                "record {i}'s offset, compact {compact}"
            );
            if e.key_off & KEYS_BIAS != 0 {
                biased += 1;
                assert_eq!(i, seam, "the copied key is the one on the seam");
            } else {
                assert_eq!(e.key_off as usize, i * rec_len + at);
            }
        }
        assert_eq!(biased, 1, "one key crosses the seam, compact {compact}");
    }
}
