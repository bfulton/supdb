//! What a seal's and a merge's writer holds in memory: the smaller of its
//! blocks and its records (`SegmentWriter::hold_records`).

use super::*;
use crate::blob::{Blob, SparseBlob};
use crate::bytes::{Bytes, MmapBytes};

const BLOCK: usize = 1024;
/// What stands held before the writer asks which to hold.
const LEAST: usize = BLOCK * HELD_BLOCKS;

fn fresh(name: &str) -> PathBuf {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

type Rows = Vec<(Vec<u8>, Vec<Vec<u8>>)>;

fn key(i: usize) -> Vec<u8> {
    format!("key-{i:07}").into_bytes()
}

fn rows(n: usize, of: impl Fn(usize) -> Vec<usize>) -> Rows {
    let value = |i: usize, j: usize, len: usize| -> Vec<u8> {
        (0..len).map(|b| (i * 31 + j * 7 + b * 13) as u8).collect()
    };
    (0..n)
        .map(|i| {
            let lens = of(i);
            let vals = lens.iter().enumerate().map(|(j, &l)| value(i, j, l));
            (key(i), vals.collect())
        })
        .collect()
}

/// The segment finished and its file synced.
fn finish(w: PieceWriter) -> Result<crate::ordindex::IndexBytes> {
    let (file, ord) = w.finish_unsynced()?;
    file.sync_all()?;
    Ok(ord)
}

/// A segment's settings under which a small file does what a large one
/// does at the defaults: pieces that reach the file, and the helper thread
/// behind them.
fn small() -> SegmentOptions {
    SegmentOptions {
        block_size: BLOCK,
        write_piece: 4096,
        sync_ahead: 32 << 10,
        seed: Some(flatindex::Seed::draw()),
        ..Default::default()
    }
}

fn write(w: &mut PieceWriter, rows: &Rows) -> Result<()> {
    for (k, vals) in rows {
        w.begin(k)?;
        for v in vals {
            w.value(v);
        }
        w.end_with(false)?;
    }
    Ok(())
}

/// Records a spread sync covered (`SegmentWriter::set_sync_every`) and a
/// turn took back count as synced no more: what is written over them has yet
/// to be.
#[test]
fn a_turn_counts_no_sync_of_what_it_took_back() {
    let dir = fresh("held-part-synced");
    let o = SegmentOptions {
        sync_ahead: 0,
        ..small()
    };
    let mut w = PieceWriter::create(&dir.join("s.sup"), &o, 8 << 10, 256).unwrap();
    let rows = rows(1200, |i| vec![if i < 1000 { 100 } else { 2000 }]);
    write(&mut w, &rows[..1000].to_vec()).unwrap();
    let at = w.0.section_at;
    assert!(w.0.out.synced > at, "premise: the records were synced");
    // No sync of its own from here, to cover what the turn writes.
    w.0.set_sync_every(0);
    write(&mut w, &rows[1000..].to_vec()).unwrap();
    assert_eq!(w.0.turns, 1, "premise");
    assert!(w.0.out.synced <= at, "{} of {at}", w.0.out.synced);
    finish(w).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a writer of `rows` held at the most, how many times it went from
/// one side to the other, and its file.
fn written(path: &Path, o: &SegmentOptions, rows: &Rows, bounded: bool, lz4: bool) -> (usize, u64) {
    let mut w = PieceWriter::create(path, o, 0, 256).unwrap();
    if !bounded {
        w.0.pending_blocks.holds = Holds::All;
    }
    w.0.compress = lz4;
    let mut turns = 0u64;
    let mut was = None;
    for r in rows.chunks(1) {
        write(&mut w, &r.to_vec()).unwrap();
        if was.is_some() && w.0.mode != was {
            turns += 1;
        }
        was = w.0.mode;
    }
    let held = w.0.held_most;
    finish(w).unwrap();
    (held, turns)
}

/// A source that lends nothing: the copying reader's.
struct Copying(Vec<u8>);

impl Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        let from = off as usize;
        let part = self.0.get(from..from + dst.len());
        dst.copy_from_slice(part.ok_or(std::io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
}

fn reads<B: Bytes>(b: &Blob<B>, rows: &Rows, what: &str) {
    assert_eq!(b.keys(), rows.len(), "{what}");
    let mut scanned: Rows = Vec::new();
    b.scan(b"", usize::MAX, |k, v| match scanned.last_mut() {
        Some((last, vals)) if last == k => vals.push(v.to_vec()),
        _ => scanned.push((k.to_vec(), vec![v.to_vec()])),
    })
    .unwrap();
    assert!(scanned == *rows, "{what}: a scan");
    for (rank, (k, vals)) in rows.iter().enumerate() {
        assert_eq!(b.seek(k), rank, "{what}");
        let mut got = Vec::new();
        b.values_at(rank, |v| got.push(v.to_vec())).unwrap();
        assert!(got == *vals, "{what}: the values at rank {rank}");
        let mut cat = Vec::new();
        b.read_concat(k, &mut cat).unwrap();
        assert!(
            cat == vals.concat(),
            "{what}: the point read of rank {rank}"
        );
    }
}

/// The file read by the mapped, the copying and the sparse reader against
/// what was written.
fn read_by_all(path: &Path, rows: &Rows, what: &str) {
    reads(
        &Blob::open(MmapBytes::open_store(path).unwrap()).unwrap(),
        rows,
        what,
    );
    let bytes = std::fs::read(path).unwrap();
    reads(&Blob::open(Copying(bytes.clone())).unwrap(), rows, what);
    let s = SparseBlob::open(Copying(bytes)).unwrap();
    let mut at = 0;
    s.dictionary_walk(b"", None, |k, exts, tail| {
        assert_eq!(k, rows[at].0, "{what}");
        let mut got = Vec::new();
        s.read_exts(exts, tail, |v| got.push(v.to_vec())).unwrap();
        assert!(got == rows[at].1, "{what}: the sparse reader's {at}");
        at += 1;
        true
    })
    .unwrap();
    assert_eq!(at, rows.len(), "{what}");
}

/// The stored bytes of a file's blocks, within the padding ahead of their
/// table, and of its records.
fn parts(path: &Path) -> (usize, usize) {
    let b = Blob::open(MmapBytes::open_store(path).unwrap()).unwrap();
    let recs = b.record_region_bytes();
    let table = 4096 + 16 + 96 * b.blocks();
    let blocks = (b.block_region_most() as usize).saturating_sub(table);
    (blocks, recs)
}

/// Whatever the order of a segment's runs, inline and in blocks, its writer
/// holds no more than the smaller of the two and what stands before it
/// asks, and every reader reads the file as it reads the one whose blocks
/// were all held.
#[test]
fn a_writer_holds_the_smaller_of_its_blocks_and_its_records() {
    let dir = fresh("held-part");
    // The runs' lengths by key, whether the writer must have turned, and a
    // name.
    type Of = Box<dyn Fn(usize) -> Vec<usize>>;
    let half = |i: usize| {
        if i.is_multiple_of(6) {
            vec![1200]
        } else {
            vec![200]
        }
    };
    let shapes: Vec<(&str, usize, u64, Of)> = vec![
        ("inline", 3000, 0, Box::new(|_| vec![100])),
        ("eight values", 700, 1, Box::new(|_| vec![100; 8])),
        ("a kilobyte", 700, 1, Box::new(|_| vec![1024])),
        ("longer than a block", 200, 1, Box::new(|_| vec![5000])),
        ("half and half", 3000, 0, Box::new(half)),
        (
            "blocks, then inline",
            4000,
            2,
            Box::new(|i| vec![if i < 200 { 1024 } else { 200 }]),
        ),
        (
            "a few blocks behind",
            4000,
            2,
            Box::new(|i| vec![if (200..3980).contains(&i) { 200 } else { 1024 }]),
        ),
        (
            "inline, then blocks",
            1500,
            1,
            Box::new(|i| vec![if i < 1000 { 200 } else { 1024 }]),
        ),
        (
            "turn after turn",
            3830,
            5,
            // Each stretch outweighs what the ones before it left held.
            Box::new(|i| match i {
                30..430 | 630..3130 => vec![200],
                _ => vec![1024],
            }),
        ),
        (
            "few blocks among inline",
            3000,
            0,
            Box::new(|i| vec![if i.is_multiple_of(500) { 1024 } else { 100 }]),
        ),
    ];
    for (name, n, turns, of) in &shapes {
        for lz4 in [false, true] {
            let what = format!("{name}, compressed {lz4}");
            let rows = rows(*n, of);
            let o = small();
            let (a, b) = (dir.join("bounded.sup"), dir.join("held.sup"));
            let (held, turned) = written(&a, &o, &rows, true, lz4);
            let (all, none) = written(&b, &o, &rows, false, lz4);
            let (blocks, recs) = parts(&a);
            let (others, same) = parts(&b);
            assert_eq!(recs, same, "{what}: the two files' records");
            assert!(blocks.abs_diff(others) < 8, "{what}: and their blocks");
            assert_eq!(none, 0, "{what}: a writer that is not asked never turns");
            // The one block still in the builder at the last key is not
            // counted there.
            assert!(
                all + 8192 >= blocks,
                "{what}: premise: the other writer held its {blocks} bytes of blocks, not {all}"
            );
            assert!(
                // Compressed, the blocks may never outweigh the records.
                lz4 || turned >= *turns,
                "{what}: premise: turned {turned} times of {turns}"
            );
            // A turn holds a part of the records, and what of them was in
            // the piece not yet written, beside the blocks (`hold_records`).
            let most = blocks.min(recs).max(LEAST) + LEAST + 8192;
            assert!(
                held <= most,
                "{what}: held {held} bytes of {blocks} in blocks and {recs} in records"
            );
            read_by_all(&a, &rows, &what);
            read_by_all(&b, &rows, &what);
            if blocks == 0 {
                // Past the first page, which holds the time.
                let (a, b) = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
                assert!(a[4096..] == b[4096..], "{what}: the same file");
                assert_eq!(held, 0, "{what}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same over runs drawn at random, in stretches of random length, with
/// tombstones among them and keys whose runs are cut into several extents.
#[test]
fn a_writer_that_turns_writes_what_it_was_given_whatever_the_order() {
    let dir = fresh("held-part-drawn");
    let mut turned = 0;
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut draw = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for round in 0..150 {
        let mut o = small();
        o.sync_ahead = [0, 32 << 10, 128 << 10][draw(3) as usize];
        o.write_piece = [4096, 16 << 10, 1 << 20][draw(3) as usize];
        o.compact_records = draw(2) == 0;
        let mut lens: Vec<Vec<usize>> = Vec::new();
        while lens.len() < 1500 {
            let kind = draw(4);
            for _ in 0..1 + draw(700) {
                lens.push(match kind {
                    0 => vec![draw(200) as usize],
                    1 => vec![300 + draw(2000) as usize],
                    2 => vec![draw(120) as usize; 1 + draw(9) as usize],
                    _ => vec![1 + draw(600) as usize; 1 + draw(2) as usize],
                });
            }
        }
        let rows = rows(lens.len(), |i| lens[i].clone());
        let path = dir.join("drawn.sup");
        let mut w = PieceWriter::create(&path, &o, 0, 256).unwrap();
        w.0.set_sync_every([0, 24 << 10][draw(2) as usize]);
        w.0.max_extent = [u32::MAX as usize, 700][draw(2) as usize];
        let mut was = None;
        for (i, (k, vals)) in rows.iter().enumerate() {
            w.begin(k).unwrap();
            for v in vals {
                w.value(v);
            }
            w.end_with(i % 97 == 5).unwrap();
            // A turn takes the file back: a spread sync covers none of what
            // is written there after it.
            assert!(
                w.0.out.synced <= w.0.out.written,
                "round {round}, key {i}: more is synced than was written"
            );
            turned += u64::from(was.is_some() && was != w.0.mode);
            was = w.0.mode;
        }
        let (held, turns, twice) = (w.0.held_most, w.0.turns, w.0.rewritten);
        finish(w).unwrap();
        let (blocks, recs) = parts(&path);
        // A turn to the records doubles the blocks before it, and is paid
        // by those since.
        let most = 2 * (1 + (blocks / LEAST).max(1).ilog2() as u64);
        assert!(
            turns <= most && (twice < blocks || twice == 0),
            "round {round}: {turns} turns of {most}, {twice} bytes twice of {blocks} in blocks"
        );
        assert!(
            held <= blocks.min(recs).max(LEAST) + LEAST + 8192 + o.write_piece,
            "round {round}: held {held} of {blocks} in blocks and {recs} in records"
        );
        read_by_all(&path, &rows, &format!("round {round}"));
    }
    assert!(turned > 150, "premise: the writers turned {turned} times");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write that fails as the writer turns, either way, is the answer of the
/// key that met it, and the finish refuses the file.
#[test]
fn a_turn_whose_write_fails_leaves_no_file_to_finish() {
    let dir = fresh("held-part-fails");
    let rows = rows(6000, |i| vec![if i < 400 { 1024 } else { 200 }]);
    for turn in [Layout::RecordsHeld, Layout::RecordsFirst] {
        let mut w = PieceWriter::create(&dir.join("seg.sup"), &small(), 0, 256).unwrap();
        // Up to the key before the one that turns it, found by a first
        // writer of the same keys.
        let mut probe = PieceWriter::create(&dir.join("probe.sup"), &small(), 0, 256).unwrap();
        let mut seen = false;
        let at = rows
            .iter()
            .position(|r| {
                write(&mut probe, &vec![r.clone()]).unwrap();
                seen |= probe.0.mode == Some(Layout::RecordsHeld);
                seen && probe.0.mode == Some(turn)
            })
            .expect("premise: the writer turns");
        write(&mut w, &rows[..at].to_vec()).unwrap();
        assert!(
            w.0.mode != Some(turn),
            "premise: the turn is the next key's"
        );
        w.0.fail_next_write();
        let e = write(&mut w, &rows[at..at + 1].to_vec()).unwrap_err();
        assert!(!e.to_string().is_empty());
        assert!(finish(w).is_err(), "a file with a hole in it finished");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A turn joins the helper: a sync of the helper's that failed before it is
/// the turn's answer and the finish's, and past a turn a helper runs again
/// and hashes the section that starts anew.
#[test]
fn a_turn_hears_the_helper_and_starts_another() {
    let dir = fresh("held-part-helper");
    let rows = rows(4000, |i| vec![if i < 1500 { 200 } else { 1024 }]);
    for (ahead, fails) in [(0, false), (32 << 10, false), (32 << 10, true)] {
        let what = format!("a sync ahead of {ahead}, failing: {fails}");
        let failed = std::sync::Arc::new(AtomicU64::new(0));
        let o = SegmentOptions {
            sync_ahead: ahead,
            fail_helper_syncs: fails.then(|| failed.clone()),
            ..small()
        };
        let path = dir.join("seg.sup");
        let mut w = PieceWriter::create(&path, &o, 0, 256).unwrap();
        let (inline, blocks) = (rows[..1500].to_vec(), rows[1500..].to_vec());
        write(&mut w, &inline).unwrap();
        assert_eq!(
            w.0.out.helper.is_some(),
            ahead > 0,
            "{what}: premise: the helper"
        );
        if fails {
            crate::bytes::wait_for("a sync of the helper's failed", || {
                failed.load(AtomicOrdering::Acquire) > 0
            });
        }
        let mut turned = Ok(());
        for r in blocks.chunks(1) {
            turned = write(&mut w, &r.to_vec());
            if turned.is_err() || w.0.mode == Some(Layout::RecordsHeld) {
                break;
            }
        }
        if fails {
            assert!(turned.is_err(), "{what}: the turn lost the failure");
            // No later sync says so again: the failure was told once.
            w.0.out.fail_helper = None;
            assert!(finish(w).is_err(), "{what}: the file finished");
            continue;
        }
        turned.unwrap();
        assert!(
            w.0.turns == 1 && w.0.out.section.is_none() && w.0.out.helper.is_some() == (ahead > 0),
            "{what}: past the turn"
        );
        let n = w.0.rec_offs.len();
        write(&mut w, &rows[n..].to_vec()).unwrap();
        finish(w).unwrap();
        read_by_all(&path, &rows, &what);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The seal a flush is answered over before its sync has no helper, whose
/// sync the finish would wait for, whichever part of it streams and whether
/// the log owed a sync the flush paid beside it. The same seal has one where
/// the flush waits for its sync, or a checkpoint does, and where a `sync`
/// hands it over and waits for nothing.
#[test]
fn a_flush_answered_unsynced_waits_for_no_helper() {
    let dir = fresh("held-part-flush");
    for (shape, turns, len, vals) in [("blocks", 1, 200, 8), ("records", 0, 100, 1)] {
        let rows = rows(2000, |_| vec![len; vals]);
        let ours = Options::default;
        let owed = || Options {
            sync: SyncPolicy::EveryN(1 << 20),
            ..ours()
        };
        let strict = Options {
            drain_answers_readable: false,
            ..ours()
        };
        let explicit = Options {
            sync: SyncPolicy::Explicit,
            ..ours()
        };
        let unpaid = Options {
            drain_syncs_beside: false,
            ..owed()
        };
        let unowed = Options {
            drain_syncs_beside: false,
            ..ours()
        };
        let inline = Options {
            publish_in_background: false,
            ..ours()
        };
        let handed = Options {
            adaptive_shape: true,
            ..ours()
        };
        for (way, helper, of) in [
            ("synced", false, ours()),
            ("paid beside", false, owed()),
            ("unowed", false, unowed),
            ("strict", true, strict),
            ("explicit", true, explicit),
            ("unpaid", true, unpaid),
            ("inline", true, inline),
            ("checkpoint", true, ours()),
            ("handed", true, handed),
        ] {
            let what = format!("{shape}, {way}");
            // Each writer that asks for a helper is refused it and counted,
            // whatever the threads' timing, and goes on without.
            let asks = std::sync::Arc::new(HelperFault::default());
            asks.refuse_thread(true);
            let opts = Options {
                segment: SegmentOptions {
                    helper_fault: Some(asks.clone()),
                    ..small()
                },
                // A machine short of memory seals no table at the commit, with a
                // helper of its own.
                seal_room: false,
                ..of
            };
            let mut db = Db::create(dir.join(&what), opts).unwrap();
            // Out of key order, so that a hashed table takes them and no run.
            for (k, vals) in rows.iter().rev() {
                for v in vals {
                    db.append(k, v);
                }
            }
            db.commit().expect(&what);
            let done = match way {
                "handed" => db.sync(),
                "checkpoint" => db.checkpoint(dir.join(format!("{shape}-copy"))),
                _ => db.flush(),
            }
            .and_then(|_| db.settle());
            done.expect(&what);
            assert_eq!(asks.refused(), u64::from(helper), "{what}: helpers asked");
            assert_eq!(db.writer_turns(), turns, "{what}: the premise: its shape");
            let r = db.reader().unwrap();
            for (k, vals) in &rows {
                let mut got = Vec::new();
                r.read_all(k, |v| got.push(v.to_vec())).unwrap();
                assert_eq!(&got, vals);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What stands held is bounded in bytes whatever the block's size, and a
/// run larger than that leaves no copy of itself in the writer.
#[test]
fn a_large_block_or_run_does_not_stand_to_the_output_end() {
    let dir = fresh("held-part-large");
    let path = dir.join("seg.sup");
    let o = SegmentOptions {
        block_size: 4 << 20,
        ..small()
    };
    let large = rows(60, |_| vec![1 << 20]);
    let mut w = PieceWriter::create(&path, &o, 0, 256).unwrap();
    write(&mut w, &large).unwrap();
    assert_eq!(w.0.turns, 1, "to the records, once");
    assert!(w.0.held_most < 8 << 20, "held {}", w.0.held_most);
    finish(w).unwrap();
    read_by_all(&path, &large, "blocks of 4 MiB");
    let one = rows(3, |i| vec![if i == 1 { 8 << 20 } else { 100 }]);
    let mut w = PieceWriter::create(&path, &small(), 0, 256).unwrap();
    write(&mut w, &one).unwrap();
    let kept = w.0.raw.capacity() + w.0.run.capacity();
    assert!(kept < 1 << 20, "{kept} bytes of a run written");
    finish(w).unwrap();
    read_by_all(&path, &one, "a run of 8 MiB");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A writer whose helper is refused while it holds its records hashes the
/// section itself once the records stream.
#[test]
fn a_section_started_with_no_helper_is_hashed_by_the_writer() {
    let dir = fresh("held-part-own");
    let path = dir.join("seg.sup");
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.refuse_thread(true);
    let o = SegmentOptions {
        helper_fault: Some(fault.clone()),
        ..small()
    };
    let rows = rows(6000, |i| vec![if i < 100 { 1000 } else { 200 }]);
    let mut w = PieceWriter::create(&path, &o, 0, 256).unwrap();
    write(&mut w, &rows[..100].to_vec()).unwrap();
    assert_eq!(fault.refused(), 1, "premise: refused");
    assert!(
        w.0.mode == Some(Layout::RecordsHeld) && w.0.out.section.is_none(),
        "premise: while no section stood"
    );
    write(&mut w, &rows[100..].to_vec()).unwrap();
    assert!(w.0.turns == 2 && w.0.out.helper.is_none(), "premise");
    let whole = (w.0.out.own_at - w.0.out.own_from) >> flatindex::PIECE_SHIFT;
    assert!(whole >= 8, "pieces of the section: {whole}");
    assert_eq!(w.0.out.own_row.len() as u64, whole, "the writer's own row");
    finish(w).unwrap();
    read_by_all(&path, &rows, "a helper refused");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The page at 96 KiB of the file `w` is writing zeroed where `lost`, once
/// its piece is hashed: what a writeback that failed leaves when the page
/// is dropped.
fn lose_a_page(w: &PieceWriter, path: &Path, lost: bool, what: &str) {
    use std::os::unix::fs::FileExt;
    let at = 96 << 10;
    assert!(
        w.0.out.file_written() > 2 * at,
        "{what}: premise: the records are on the file"
    );
    if let Some(h) = &w.0.out.helper {
        crate::bytes::wait_for("the page's piece hashed by the helper", || {
            h.shared.hashed_to.load(AtomicOrdering::Acquire) > 2 * at
        });
    }
    if lost {
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.write_all_at(&[0; 4096], at).unwrap();
    }
}

/// The records a turn reads back are held to what was hashed as they were
/// written, by the writer or by its helper: a page of them that the file
/// lost since is refused, and not hashed anew as it is.
#[test]
fn a_turn_refuses_records_the_file_no_longer_holds() {
    let dir = fresh("held-part-lost");
    let rows = rows(6000, |i| vec![if i < 4000 { 100 } else { 1000 }]);
    for (ahead, lost) in [(0, false), (0, true), (32 << 10, false), (32 << 10, true)] {
        let what = format!("a sync ahead of {ahead}, a page lost: {lost}");
        let path = dir.join("seg.sup");
        let o = SegmentOptions {
            sync_ahead: ahead,
            ..small()
        };
        let mut w = PieceWriter::create(&path, &o, 0, 256).unwrap();
        write(&mut w, &rows[..4000].to_vec()).unwrap();
        assert_eq!(w.0.turns, 0, "{what}: premise: no turn yet");
        lose_a_page(&w, &path, lost, &what);
        let mut turned = Ok(());
        for r in rows[4000..].chunks(1) {
            turned = write(&mut w, &r.to_vec());
            if turned.is_err() || w.0.turns > 0 {
                break;
            }
        }
        assert_eq!(w.0.turns, 1, "{what}: premise: the writer turned");
        assert_eq!(turned.is_err(), lost, "{what}: {turned:?}");
        if lost {
            assert!(finish(w).is_err(), "{what}: the file finished");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A finish that finds a piece of its records lost since it was hashed
/// answers an error where the build reads the pieces back, and asserts
/// nothing: a device that loses a page is no fault of the writer's.
#[cfg(debug_assertions)]
#[test]
fn a_finish_refuses_a_piece_the_file_no_longer_holds() {
    let dir = fresh("held-part-finish");
    let rows = rows(4000, |_| vec![100]);
    for (ahead, lost) in [(0, false), (0, true), (32 << 10, false), (32 << 10, true)] {
        let what = format!("a sync ahead of {ahead}, a page lost: {lost}");
        let path = dir.join("seg.sup");
        let o = SegmentOptions {
            sync_ahead: ahead,
            ..small()
        };
        let mut w = PieceWriter::create(&path, &o, 0, 256).unwrap();
        write(&mut w, &rows).unwrap();
        lose_a_page(&w, &path, lost, &what);
        let ended = finish(w);
        assert_eq!(ended.is_err(), lost, "{what}: {:?}", ended.err());
        if let Err(e) = ended {
            assert!(e.to_string().contains("no longer holds"), "{what}: {e}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store's seals and merges hold the smaller part too, whatever its keys
/// hold: eight values each of an append at a time, which no input of the
/// first merges has a block for; one value of a kilobyte; and a key of
/// each in turn, shuffled and in order. The room a merge is left counts it
/// (`merge_reserve`).
#[test]
fn a_store_whose_values_lie_in_blocks_merges_without_holding_them() {
    for (name, each, rounds, ordered, direct) in [
        ("eight", 1, 8, false, true),
        ("kilobyte", 2, 3, false, true),
        ("half", 3, 3, false, true),
        ("kilobyte in order", 2, 3, true, true),
        ("kilobyte in order with no runs", 2, 3, true, false),
        ("half in order", 3, 3, true, true),
    ] {
        let dir = fresh(&format!("held-part-{}", name.replace(' ', "-")));
        let mut opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(4 << 20),
            l0_trigger: 2,
            publish_in_background: false,
            upkeep: Upkeep::Inline,
            sync: SyncPolicy::Explicit,
            direct_ingest: direct,
            direct_puts: direct,
            ..Options::default()
        };
        opts.segment.block_size = 4096;
        let least = 4096 * HELD_BLOCKS;
        let mut db = Db::create(&dir, opts).unwrap();
        let keys = 4000usize;
        let value = |i: usize, r: usize| match each {
            1 => vec![(i + r) as u8; 100],
            2 => vec![(i + r) as u8; 1024],
            _ if i.is_multiple_of(4) => vec![(i + r) as u8; 2000],
            _ => vec![(i + r) as u8; 60],
        };
        for r in 0..rounds {
            for i in 0..keys {
                let k = key(if ordered { i } else { i * 7919 % keys });
                if each == 1 {
                    db.append(&k, &value(i, r));
                } else {
                    db.put(&k, &value(i, r));
                }
                if i % 500 == 499 {
                    db.commit().unwrap();
                }
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
        let held = db.shared.writer_held.load(AtomicOrdering::Relaxed) as usize;
        let (mut blocks, mut most, mut recs) = (0, 0, 0);
        let reserve = db
            .with_maint(|m| {
                for s in m.segs() {
                    let (b, r) = parts(&m.dir.join(&s.name));
                    blocks += b;
                    recs += r;
                    most = most.max(b.min(r));
                }
                Ok(merge_reserve(m.segs(), 4 << 20, 3))
            })
            .unwrap();
        assert!(
            blocks > 1 << 20 && held > 0,
            "{name}: premise: {blocks} bytes in blocks, held {held}"
        );
        // Of eight values a key, the outputs between hold some keys' runs
        // still inline: more in records than the last ones, and a small part
        // of the blocks still.
        let bound = if each == 1 {
            blocks / 4
        } else {
            2 * most.max(least) + least
        };
        assert!(
            held <= bound && bound < blocks / 2,
            "{name}: held {held}, of {blocks} in blocks and {recs} in records"
        );
        assert!(
            reserve >= (most * 3) as u64,
            "{name}: a reserve of {reserve} for merges that hold {most} each"
        );
        for i in (0..keys).step_by(37) {
            let k = key(if ordered { i } else { i * 7919 % keys });
            let mut got = Vec::new();
            db.read_all(&k, |v| got.push(v.to_vec())).unwrap();
            let want: Vec<Vec<u8>> = if each == 1 {
                (0..rounds).map(|r| value(i, r)).collect()
            } else {
                vec![value(i, rounds - 1)]
            };
            assert!(got == want, "{name}: key {i}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
