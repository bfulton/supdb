//! The segment writer's two layouts against each other.
//!
//! `SegmentWriter` emits one format in two shapes: short runs inline in their
//! index record with the key section laid out records-first, or every run in a
//! block with the section built at the end. A layout fails the way a second
//! reader does -- not by crashing but by producing a file that opens and
//! answers differently -- so the same data is written both ways and the two
//! files are required to agree on every key, every value, every count, and
//! the scan order.

use std::path::Path;
use supdb::bytes::MmapBytes;
use supdb::SegmentWriter;
use supdb::{Blob, SegmentOptions, SparseBlob};

/// The seed every writer here keys its index by: two writers of the same
/// records are compared byte for byte, and each would draw its own.
const SEED: Option<supdb::flatindex::Seed> = Some(supdb::flatindex::Seed::from_words([1, 2]));

mod common;
use common::{kv, vf, without_the_clock};

fn splitmix(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Keys of uneven length, values of uneven length and count, a few values
/// larger than a whole block so a run has to become a block by itself, and a
/// first key whose first value is long enough to corrupt in the middle.
/// Sorted by key, as both writers require of a seal.
fn varlen(keys: usize, seed: u64) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut r = seed;
    let mut out: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::with_capacity(keys + 1);
    out.push((b"\x00first".to_vec(), vec![vec![0xA5u8; 50]]));
    for _ in 0..keys {
        let klen = 1 + (splitmix(&mut r) % 40) as usize;
        let key: Vec<u8> = (0..klen)
            .map(|_| b'a' + (splitmix(&mut r) % 26) as u8)
            .collect();
        let n = 1 + (splitmix(&mut r) % 12) as usize;
        let vals = (0..n)
            .map(|_| {
                let roll = splitmix(&mut r) % 100;
                let vlen = match roll {
                    0 => 9_000,
                    1..=5 => 0,
                    _ => (splitmix(&mut r) % 300) as usize,
                };
                (0..vlen)
                    .map(|_| splitmix(&mut r) as u8)
                    .collect::<Vec<u8>>()
            })
            .collect();
        out.push((key, vals));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// Every value the same width, so `count_fixed` has something to claim.
fn fixed(keys: usize, width: usize, seed: u64) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut r = seed;
    let mut out: Vec<(Vec<u8>, Vec<Vec<u8>>)> = (0..keys)
        .map(|i| {
            let n = 1 + (splitmix(&mut r) % 40) as usize;
            let vals = (0..n)
                .map(|_| {
                    (0..width)
                        .map(|_| splitmix(&mut r) as u8)
                        .collect::<Vec<u8>>()
                })
                .collect();
            (format!("term={i:08}").into_bytes(), vals)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn opts() -> SegmentOptions {
    SegmentOptions {
        // Small blocks, so a few thousand keys span many of them and the
        // 9,000-byte values overflow one.
        block_size: 4096,
        checksums: true,
        seed: SEED,
        ..SegmentOptions::default()
    }
}

/// Runs up to this many bytes go inline in the index record; the fixture's
/// 9,000-byte values stay in blocks, so one store exercises both paths.
const INLINE: usize = 256;

fn write_bulk(path: &Path, data: &[(Vec<u8>, Vec<Vec<u8>>)], o: SegmentOptions) {
    write_bulk_with(path, data, o, INLINE)
}

fn write_bulk_with(
    path: &Path,
    data: &[(Vec<u8>, Vec<Vec<u8>>)],
    o: SegmentOptions,
    inline: usize,
) {
    let mut w = SegmentWriter::create(path, &o).expect("create");
    w.set_inline_max(inline);
    for (k, vals) in data {
        w.begin(k).expect("begin");
        for v in vals {
            w.value(v);
        }
        w.end().expect("end");
    }
    assert_eq!(w.keys(), data.len());
    w.finish(1).expect("finish");
}

fn open(path: &Path) -> Blob<MmapBytes> {
    Blob::open(unsafe { MmapBytes::open(path) }.expect("map")).expect("open")
}

/// Everything a reader can ask, asked of both and compared.
/// Two layouts of one format, against each other and against what was
/// written. `a` puts every run in a block and builds its key section at the
/// end; `b` inlines the short runs and lays the section out records-first.
/// Two layouts that answered differently would be the second-reader failure
/// mode arriving through a second writer instead.
fn agree(a: &Blob<MmapBytes>, b: &Blob<MmapBytes>, data: &[(Vec<u8>, Vec<Vec<u8>>)]) {
    assert_eq!(a.keys(), data.len(), "block-layout key count");
    assert_eq!(b.keys(), data.len(), "bulk key count");
    assert!(
        b.zero_copy(),
        "the bulk segment must still be read without copying"
    );
    for (rank, (key, vals)) in data.iter().enumerate() {
        let mut ga = Vec::new();
        let na = a
            .read_all(key, vf(&mut |v| ga.push(v.to_vec())))
            .expect("block-layout read_all");
        let mut gb = Vec::new();
        let nb = b
            .read_all(key, vf(&mut |v| gb.push(v.to_vec())))
            .expect("bulk read_all");
        assert_eq!(
            na,
            vals.len() as u64,
            "block-layout value count for {key:?}"
        );
        assert_eq!(nb, na, "value count differs for {key:?}");
        assert_eq!(&ga, vals, "block-layout values for {key:?}");
        assert_eq!(gb, ga, "values differ for {key:?}");
        assert_eq!(b.count(key).expect("count"), a.count(key).expect("count"));
        let mut cat = Vec::new();
        let nc = b.read_concat(key, &mut cat).expect("read_concat");
        assert_eq!(nc, vals.len() as u64);
        assert_eq!(
            cat,
            vals.concat(),
            "read_concat is the values back to back for {key:?}"
        );
        assert_eq!(
            b.stored_bytes(key),
            a.stored_bytes(key),
            "stored bytes for {key:?}"
        );
        assert_eq!(b.key_at(rank), Some(key.as_slice()), "rank {rank}");
        assert_eq!(
            a.key_at(rank),
            Some(key.as_slice()),
            "rank {rank} in the block layout"
        );
        assert_eq!(b.seek(key), rank);
        let mut by_rank = Vec::new();
        b.values_at(rank, |v| by_rank.push(v.to_vec()))
            .expect("values_at");
        assert_eq!(&by_rank, vals, "values by rank for {key:?}");
    }
    assert_eq!(a.read_all(b"no such key", vf(&mut |_| {})).unwrap(), 0);
    assert_eq!(b.read_all(b"no such key", vf(&mut |_| {})).unwrap(), 0);
    assert_eq!(b.count(b"no such key").unwrap(), 0);

    let mut sa = Vec::new();
    a.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| sa.push((k.to_vec(), v.to_vec()))),
    )
    .expect("block-layout scan");
    let mut sb = Vec::new();
    b.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| sb.push((k.to_vec(), v.to_vec()))),
    )
    .expect("bulk scan");
    let want: Vec<(Vec<u8>, Vec<u8>)> = data
        .iter()
        .flat_map(|(k, vals)| vals.iter().map(move |v| (k.clone(), v.clone())))
        .collect();
    assert_eq!(sa.len(), want.len(), "block-layout scan length");
    assert_eq!(sa, want, "block-layout scan order");
    assert_eq!(sb, want, "bulk scan order");
}

#[test]
fn the_two_segment_layouts_read_identically() {
    let dir = common::scratch("varlen");
    let data = varlen(3_000, 7);
    write_bulk_with(&dir.join("blocks.sup"), &data, opts(), 0);
    write_bulk(&dir.join("bulk.sup"), &data, opts());
    let a = open(&dir.join("blocks.sup"));
    let b = open(&dir.join("bulk.sup"));
    assert!(
        b.blocks() > 0,
        "the long runs still need blocks, got {}",
        b.blocks()
    );
    agree(&a, &b, &data);
    assert!(a
        .lookup(&data[0].0)
        .expect("present")
        .iter()
        .all(|e| !e.is_inline()));
    // Which runs went inline is decided by their byte length, and an inline
    // run plans no fetch: the extent names no block and the read touches
    // the record alone.
    let mut inline = 0usize;
    for (key, vals) in &data {
        // The run's stored size decides: format v6 stores a uniform-width
        // run without prefixes, a mixed one with a varint prefix per value.
        let uniform = !vals.is_empty()
            && vals
                .iter()
                .all(|v| v.len() == vals[0].len() && !v.is_empty());
        let run: usize = vals
            .iter()
            .map(|v| v.len() + if uniform { 0 } else { varint_len(v.len()) })
            .sum();
        let exts = b.lookup(key).expect("present");
        assert_eq!(exts.len(), 1, "one run per key in a bulk segment");
        if run <= INLINE {
            assert!(
                exts[0].is_inline(),
                "a {run}-byte run must be inline for {key:?}"
            );
            assert!(
                b.ranges_for(key).expect("plan").is_empty(),
                "an inline run fetches nothing"
            );
            inline += 1;
        } else {
            assert!(
                !exts[0].is_inline(),
                "a {run}-byte run must be in a block for {key:?}"
            );
            assert!(!b.ranges_for(key).expect("plan").is_empty());
        }
        assert!(
            a.lookup(key)
                .expect("present")
                .iter()
                .all(|e| !e.is_inline()),
            "the block layout never inlines"
        );
    }
    // Both paths well exercised: the fixture's uneven run lengths put a
    // minority of keys under the threshold and the rest in blocks.
    assert!(
        inline > data.len() / 10,
        "too few inline runs to test: {inline}"
    );
    assert!(
        data.len() - inline > data.len() / 10,
        "too few block runs to test: {inline} inline"
    );
}

fn varint_len(n: usize) -> usize {
    let mut n = n as u64;
    let mut l = 1;
    while n >= 0x80 {
        n >>= 7;
        l += 1;
    }
    l
}

#[test]
fn the_two_segment_layouts_agree_with_checksums_off_too() {
    let dir = common::scratch("nocrc");
    let data = varlen(1_000, 11);
    let o = SegmentOptions {
        checksums: false,
        ..opts()
    };
    write_bulk_with(&dir.join("blocks.sup"), &data, o.clone(), 0);
    write_bulk(&dir.join("bulk.sup"), &data, o);
    agree(
        &open(&dir.join("blocks.sup")),
        &open(&dir.join("bulk.sup")),
        &data,
    );
}

/// The writer's piece decides how the file is written, never what it
/// holds: the same keys written in pieces of 4 KB, of a megabyte and of
/// 2 MB make the same bytes, so the piece is priced as a write path alone,
/// and a size no buffer can have is brought to one that can.
#[test]
fn the_write_piece_changes_how_a_segment_is_written_and_not_what() {
    let dir = common::scratch("piece");
    let data = varlen(4_000, 23);
    let files: Vec<Vec<u8>> = [4096usize, 1 << 20, 2 << 20, 0, usize::MAX]
        .iter()
        .map(|&piece| {
            let path = dir.join(format!("piece-{piece}.sup"));
            write_bulk(
                &path,
                &data,
                SegmentOptions {
                    write_piece: piece,
                    ..opts()
                },
            );
            without_the_clock(&std::fs::read(&path).unwrap())
        })
        .collect();
    assert!(
        files[0].len() > 2 * (2 << 20),
        "the segment spans several 2 MB pieces, or the pieces were never tested"
    );
    for (a, b, what) in [
        (0, 1, "4 KB and 1 MB"),
        (1, 2, "1 MB and 2 MB"),
        (0, 3, "4 KB and no"),
        (0, 4, "4 KB and the largest"),
    ] {
        let first = files[a].iter().zip(&files[b]).position(|(x, y)| x != y);
        assert!(
            files[a].len() == files[b].len() && first.is_none(),
            "{what} pieces wrote different segments: lengths {} and {}, first difference at {first:?}",
            files[a].len(),
            files[b].len()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the writer's per-key arrays and its trailer live
/// (`SegmentOptions::set_buffers_mapped`) changes nothing of the segment: in
/// either layout, with enough keys that every one of the arrays is a
/// mapping where the option says so, the file is the same bytes; and the
/// arrays did become mappings there, and none anywhere else in this
/// binary, whose other tests leave the option off.
#[test]
fn where_the_writers_arrays_live_changes_nothing_of_the_segment() {
    let dir = common::scratch("buffers");
    let data = fixed(40_000, 8, 31);
    for (layout, inline) in [("records first", INLINE), ("blocks first", 0)] {
        let mut files: Vec<Vec<u8>> = Vec::new();
        for mapped in [false, true] {
            let path = dir.join(format!("buffers-{inline}-{mapped}.sup"));
            let count = |site: &str| -> usize {
                supdb::Db::job_buffers_mapped()
                    .iter()
                    .find(|(s, _)| *s == site)
                    .map(|&(_, n)| n)
                    .unwrap_or_else(|| panic!("no site {site}"))
            };
            // The keys' copy and their spans in either layout; the
            // offsets, the hashes and the trailer beside them where the
            // records stream.
            let sites: &[&str] = if inline > 0 {
                &[
                    "writer keys",
                    "writer spans",
                    "writer offsets",
                    "writer hashes",
                    "trailer",
                ]
            } else {
                &["writer keys", "writer spans"]
            };
            let before: Vec<usize> = sites.iter().map(|s| count(s)).collect();
            write_bulk_with(
                &path,
                &data,
                {
                    let mut o = opts();
                    o.set_buffers_mapped(mapped);
                    o
                },
                inline,
            );
            for (site, was) in sites.iter().zip(before) {
                let made = count(site) - was;
                // Off, the count is the process's, and the stores of the
                // tests beside this one map theirs.
                if mapped {
                    assert_eq!(made, 1, "{layout}: the {site} array a mapping");
                }
            }
            files.push(without_the_clock(&std::fs::read(&path).unwrap()));
        }
        let first = files[0].iter().zip(&files[1]).position(|(x, y)| x != y);
        assert!(
            files[0].len() == files[1].len() && first.is_none(),
            "{layout}: the mapped arrays wrote another segment: lengths {} and {}, first difference at {first:?}",
            files[0].len(),
            files[1].len()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_record_put_in_one_call_is_the_record_the_three_calls_write() {
    // `put_one` streams a one-value record from the caller's slices;
    // `begin`, `value` and `end` stage the value, encode the run and
    // build the record first. The file must not know which was used:
    // over values inline and in blocks, empty and not, and with the batch
    // markers over the inline ones, which alone a marker stands behind, the
    // two segments are byte for byte the same.
    let dir = common::scratch("putone");
    let mut x = 7u64;
    let mut data: Vec<(Vec<u8>, Vec<u8>)> = (0..3_000u32)
        .map(|i| {
            let len = match i % 7 {
                0 => 0,
                1 => 1,
                2 => 255,
                3 => 256,
                4 => 257,
                5 => 9_000,
                _ => 100,
            };
            let v: Vec<u8> = (0..len).map(|_| splitmix(&mut x) as u8).collect();
            (format!("key-{i:06}").into_bytes(), v)
        })
        .collect();
    for marks in [false, true] {
        if marks {
            data.retain(|(_, v)| v.len() < INLINE);
        }
        let steps = dir.join(format!("steps-{marks}.sup"));
        let one = dir.join(format!("one-{marks}.sup"));
        {
            let mut w = SegmentWriter::create(&steps, &opts()).expect("create");
            w.set_inline_max(INLINE);
            w.set_marks(marks);
            for (k, v) in &data {
                w.begin(k).expect("begin");
                w.value(v);
                w.end().expect("end");
                if marks {
                    w.mark().expect("mark");
                }
            }
            w.finish(1).expect("finish");
        }
        {
            let mut w = SegmentWriter::create(&one, &opts()).expect("create");
            w.set_inline_max(INLINE);
            w.set_marks(marks);
            for (k, v) in &data {
                w.put_one(k, v).expect("put_one");
                if marks {
                    w.mark().expect("mark");
                }
            }
            assert_eq!(w.keys(), data.len());
            w.finish(1).expect("finish");
        }
        let a = without_the_clock(&std::fs::read(&steps).unwrap());
        let b = without_the_clock(&std::fs::read(&one).unwrap());
        let first = a.iter().zip(&b).position(|(x, y)| x != y);
        assert!(
            a.len() == b.len() && first.is_none(),
            "marks {marks}: the one-call record differs: lengths {} and {}, first difference at {first:?}",
            a.len(),
            b.len()
        );
        let blob = open(&one);
        for (k, v) in &data {
            let mut got = Vec::new();
            let n = blob
                .read_all(k, vf(&mut |x| got.push(x.to_vec())))
                .expect("read_all");
            assert_eq!(n, 1, "one value for {}", String::from_utf8_lossy(k));
            assert_eq!(&got[0], v);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fixed_width_counts_come_from_the_extent_alone() {
    let dir = common::scratch("fixed");
    let data = fixed(2_000, 4, 3);
    write_bulk_with(&dir.join("blocks.sup"), &data, opts(), 0);
    write_bulk(&dir.join("bulk.sup"), &data, opts());
    let a = open(&dir.join("blocks.sup"));
    let b = open(&dir.join("bulk.sup"));
    agree(&a, &b, &data);
    for (key, vals) in &data {
        assert_eq!(
            b.count_fixed(key, 4),
            Some(vals.len() as u64),
            "count_fixed for {key:?}"
        );
        assert_eq!(b.count_fixed(key, 4), a.count_fixed(key, 4));
        // The wrong stride must be refused, not answered.
        assert_eq!(b.count_fixed(key, 3), a.count_fixed(key, 3));
    }
    let mut seen = 0usize;
    b.scan_counts_fixed(b"term=", usize::MAX, 4, |k, n| {
        assert_eq!(
            n,
            Some(data[seen].1.len() as u64),
            "scan_counts_fixed for {k:?}"
        );
        seen += 1;
        true
    })
    .expect("scan_counts_fixed");
    assert_eq!(seen, data.len());
}

#[test]
fn the_checksum_recorded_is_the_one_the_reader_checks() {
    let dir = common::scratch("crc");
    let data = varlen(200, 9);
    let path = dir.join("bulk.sup");
    // Block-backed, because the byte this test flips is in the first block
    // and the first key's 50-byte value would otherwise be inline in the
    // index record, where the block checksum does not reach.
    write_bulk_with(&path, &data, opts(), 0);
    // Intact first.
    let b = open(&path);
    assert_eq!(
        b.read_all(b"\x00first", vf(&mut |_| {})).expect("intact"),
        1
    );
    drop(b);
    // The first key is the first record of the first block, which starts
    // right after the header region; flip a byte inside its 50-byte value.
    let mut bytes = std::fs::read(&path).expect("read");
    let at = 4096 + 1 + 20;
    bytes[at] ^= 0xFF;
    std::fs::write(&path, &bytes).expect("write");
    let b = open(&path);
    let e = b
        .read_all(b"\x00first", vf(&mut |_| {}))
        .expect_err("a corrupted block must not be served");
    assert!(
        e.to_string().contains("checksum"),
        "expected a checksum error, got: {e}"
    );
}

#[test]
fn keys_out_of_order_are_refused() {
    let dir = common::scratch("order");
    let mut w = SegmentWriter::create(dir.join("bulk.sup"), &opts()).expect("create");
    w.begin(b"b").unwrap();
    w.value(b"1");
    w.end().unwrap();
    assert!(w.begin(b"a").is_err(), "a smaller key must be refused");
    assert!(w.begin(b"b").is_err(), "a duplicate key must be refused");
    w.begin(b"c").unwrap();
    assert!(
        w.begin(b"d").is_err(),
        "begin while a key is open must be refused"
    );
    w.end().unwrap();
    w.finish(1).unwrap();
    let b = open(&dir.join("bulk.sup"));
    assert_eq!(b.keys(), 2);
    assert_eq!(
        b.count(b"c").unwrap(),
        0,
        "a key closed with no values has none"
    );
}

/// A write that fails part way through a record or a block leaves the file
/// and the writer's count of it apart, and every offset past it wrong: the
/// caller that goes on, trying the key again or passing it over, is refused
/// at the finish, in both layouts and at the head's reserve. A `sync` that
/// failed at its write, with no marked batch part way in it, kept every byte
/// and is made again.
#[test]
fn a_writer_whose_put_failed_part_way_finishes_no_file() {
    let dir = common::scratch("failed-put");
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let make = |name: &str, inline: usize| {
        let o = SegmentOptions {
            write_piece: 4096,
            sync_ahead: 0,
            block_size: 4096,
            ..opts()
        };
        let mut w = SegmentWriter::create(dir.join(name), &o).unwrap();
        w.set_inline_max(inline);
        w
    };
    for (name, inline, reserve, before, again) in [
        ("again", 256, 0, 100, true),
        ("passed-over", 256, 0, 100, false),
        ("blocks", 0, 0, 100, true),
        ("reserve", 256, 16384, 0, true),
        ("reserve-blocks", 0, 16384, 0, true),
    ] {
        let mut w = make(name, inline);
        w.set_head_reserve(reserve);
        let v = vec![b'v'; if inline == 0 { 1000 } else { 100 }];
        let mut i = 0;
        while i < before {
            w.put_one(&key(i), &v).unwrap();
            i += 1;
        }
        w.fail_next_write();
        while w.put_one(&key(i), &v).is_ok() {
            i += 1;
            assert!(i < 1000, "{name}: premise: a write is met");
        }
        if again {
            w.put_one(&key(i), &v)
                .unwrap_or_else(|e| panic!("{name}: premise: the key is taken again: {e}"));
        }
        for j in i + 1..i + 100 {
            w.put_one(&key(j), &v).unwrap();
        }
        let e = w.finish(1).expect_err(name);
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{name}: {e}");
    }
    for inline in [256, 0] {
        let mut w = make("synced", inline);
        for i in 0..100 {
            w.put_one(&key(i), &[b'v'; 100]).unwrap();
        }
        w.fail_next_write();
        w.sync().expect_err("the write under the sync");
        w.sync().unwrap();
        w.put_one(&key(100), &[b'v'; 100]).unwrap();
        w.finish(1).unwrap();
        let b = open(&dir.join("synced"));
        assert_eq!(b.keys(), 101);
        assert_eq!(b.count(&key(100)).unwrap(), 1);
    }
}

/// A write that fails in the middle of a marked batch, under the `sync` or
/// the `mark` that writes it, or under the marker: the file holds part of
/// the batch, no marker makes the rest whole, and every call after it is
/// refused. What the marker before it stands behind is recovered. A failure
/// with the whole batch buffered loses nothing, and the call is made again.
#[test]
fn a_marked_batch_cut_by_a_failed_write_is_no_later_calls_ok() {
    let dir = common::scratch("cut-batch");
    let path = dir.join("s.sup");
    let refused = |r: supdb::Result<()>, what: &str| {
        let e = r.expect_err(what);
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {e}");
    };
    let (mut cut, mut again, mut marker) = (0, 0, 0);
    // Batches of many records and of one, whose length moves where the piece
    // ends: in the batch, in the marker behind it, or behind both.
    let many = [(150u32, 100usize), (20, 100)];
    let one = (0..4096).step_by(8).map(|len| (1, len));
    for (more, len) in many.into_iter().chain(one) {
        let mut sync_went_on = false;
        for by_mark in [false, true] {
            let what = format!("{more} of {len} by mark {by_mark}");
            let o = SegmentOptions {
                write_piece: 4096,
                sync_ahead: 0,
                ..opts()
            };
            let mut w = SegmentWriter::create(&path, &o).unwrap();
            w.set_inline_max(4096);
            w.set_marks(true);
            let key = |i: u32| format!("key-{i:06}").into_bytes();
            for i in 0..50 {
                w.put_one(&key(i), &[b'v'; 100]).unwrap();
            }
            w.mark().unwrap();
            w.sync().unwrap();
            for i in 50..50 + more {
                w.put_one(&key(i), &vec![b'v'; len]).unwrap();
            }
            w.fail_next_write();
            let first = if by_mark { w.mark() } else { w.sync() };
            assert!(by_mark || first.is_err(), "{what}: a sync writes");
            // A mark the buffer took whole, whose failure the sync after it
            // meets; or a sync that had the batch buffered whole.
            let whole = if first.is_ok() {
                w.sync().expect_err(&what);
                true
            } else {
                w.sync().is_ok()
            };
            if whole {
                again += 1;
                w.mark().unwrap();
                w.sync().unwrap();
            } else {
                cut += 1;
                // The batch goes in whole and the marker does not.
                marker += u32::from(by_mark && sync_went_on);
                refused(w.sync(), &what);
                refused(w.mark(), &what);
                refused(w.sync(), &what);
            }
            sync_went_on = whole;
            let got = SegmentWriter::recover_direct(&path).unwrap();
            let behind = if whole { 50 + more } else { 50 };
            assert_eq!(got.len(), behind as usize, "{what}: recovered");
            assert_eq!(w.finish(1).is_ok(), whole, "{what}: the finish");
            if whole {
                assert_eq!(open(&path).keys(), 50 + more as usize, "{what}");
            }
        }
    }
    assert!(
        cut > 0 && again > 0 && marker > 0,
        "premise: {cut} {again} {marker}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A marker stands behind records the recovery answers and behind no other: a
/// `mark` over one it cannot, whether a `sync` had it written before or not,
/// is refused, and what the last marker stands behind is recovered. The file
/// finishes with every key all the same.
#[test]
fn a_mark_over_a_record_the_recovery_cannot_read_is_refused() {
    let dir = common::scratch("unread-mark");
    let path = dir.join("s.sup");
    let long = [b'v'; 400];
    type Shape<'a> = (&'a str, &'a [&'a [u8]], bool, usize, bool);
    let shapes: [Shape; 9] = [
        ("one value", &[b"aa"], false, 0, true),
        ("an empty value", &[b""], false, 0, true),
        ("two of a width", &[b"aa", b"bb"], false, 0, false),
        ("two of two widths", &[b"a", b"bbb"], false, 0, false),
        ("two empty", &[b"", b""], false, 0, false),
        ("no value", &[], false, 0, false),
        ("a delete", &[b"aa"], true, 0, false),
        ("a value in a block", &[&long], false, 0, false),
        ("a head reserve", &[b"aa"], false, 4096, false),
    ];
    for (what, values, delete, reserve, read) in shapes {
        for synced in [false, true] {
            let what = format!("{what}, synced {synced}");
            let mut w = SegmentWriter::create(&path, &opts()).unwrap();
            w.set_inline_max(256);
            w.set_marks(true);
            w.set_head_reserve(reserve);
            let first = usize::from(reserve == 0);
            if first == 1 {
                w.put_one(b"a", b"first").unwrap();
                w.mark().unwrap();
            }
            w.begin(b"k").unwrap();
            for v in values {
                w.value(v);
            }
            w.end_with(delete).unwrap();
            if synced {
                w.sync().unwrap();
            }
            for key in [&b"y"[..], b"z"] {
                let m = w.mark();
                assert_eq!(m.is_ok(), read, "{what}: {m:?}");
                if let Err(e) = m {
                    assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {e}");
                }
                w.put_one(key, b"plain").unwrap();
            }
            w.sync().unwrap();
            let got = SegmentWriter::recover_direct(&path).unwrap();
            if read {
                let kv = |k: &[u8], v: &[u8]| (k.to_vec(), v.to_vec());
                let want = [kv(b"a", b"first"), kv(b"k", values[0]), kv(b"y", b"plain")];
                assert_eq!(got, want, "{what}");
            } else {
                assert_eq!(got.len(), first, "{what}: {got:?}");
            }
            w.finish(1).unwrap();
            assert_eq!(open(&path).keys(), first + 3, "{what}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write refused at each place a caller can meet one, over the shapes a
/// writer takes: a file whose finish answers `Ok` holds every key given to
/// it, the one whose call failed included, or the finish is refused. With
/// nothing refused it is `Ok`.
#[test]
fn a_finish_answers_ok_over_every_key_or_not_at_all() {
    let dir = common::scratch("short-file");
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let (mut refused, mut whole) = (0, 0);
    // A piece a write is made for at once, and one only a sync writes.
    let shapes = [0, 256, 4096].map(|inline| [(inline, 4096), (inline, 1 << 20)]);
    for (inline, piece) in shapes.into_iter().flatten() {
        for sync_every in [0, 4096, 16384] {
            for reserve in [0, 16384] {
                // The last put refused, with nothing after it to answer, among
                // them.
                let last = (50..60).map(|n| (n - 1, n));
                let within = [0u32, 1, 7, 8, 40, u32::MAX].map(|at| (at, 60));
                for (at, n) in within.into_iter().chain(last) {
                    let what = format!("{inline} {piece} {sync_every} {reserve} {at} of {n}");
                    let o = SegmentOptions {
                        write_piece: piece,
                        sync_ahead: 0,
                        block_size: 4096,
                        ..opts()
                    };
                    let p = dir.join("s.sup");
                    let mut w = SegmentWriter::create(&p, &o).unwrap();
                    w.set_inline_max(inline);
                    w.set_sync_every(sync_every);
                    w.set_head_reserve(reserve);
                    let mut failed = 0;
                    for i in 0..n {
                        if i == at {
                            w.fail_next_write();
                        }
                        failed += u32::from(w.put_one(&key(i), &[b'v'; 1000]).is_err());
                    }
                    assert!(failed == 0 || at != u32::MAX, "{what}: nothing failed");
                    match w.finish(1) {
                        Err(e) => {
                            assert!(at != u32::MAX, "{what}: {e}");
                            refused += 1;
                        }
                        Ok(_) => {
                            whole += 1;
                            assert_eq!(open(&p).keys(), n as usize, "{what}: Ok over a short file");
                        }
                    }
                }
            }
        }
    }
    assert!(refused > 0 && whole > 0, "premise: {refused} and {whole}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An fdatasync of `set_sync_every`'s that failed is kept as `sync`'s own
/// is: Linux answers it once, so a finish that synced again over the blocks
/// it lost would answer `Ok`.
#[test]
fn a_spread_sync_that_failed_is_every_later_answer() {
    let dir = common::scratch("spread-sync");
    for inline in [0, 1000] {
        let o = SegmentOptions {
            write_piece: 4096,
            ..opts()
        };
        let mut w = SegmentWriter::create(dir.join("s.sup"), &o).unwrap();
        w.set_inline_max(inline);
        w.set_sync_every(4096);
        w.fail_next_sync();
        let mut failed = false;
        for i in 0..200u32 {
            let r = w.put_one(format!("key-{i:06}").as_bytes(), &[b'v'; 1000]);
            failed |= r.is_err();
        }
        assert!(failed, "premise: a spread sync failed under a put");
        w.sync().expect_err("a sync after it");
        w.finish(1).expect_err("the finish");
    }
}

/// A value given with no key open, or behind a `begin` that was refused,
/// is no key's: the next call says so, and no key is written with it. A
/// writer that heard the refusal goes on.
#[test]
fn a_value_outside_a_key_is_refused_and_no_key_takes_it() {
    let dir = common::scratch("stray-value");
    let refused = |r: supdb::Result<()>, what: &str| {
        let e = r.expect_err(what);
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {e}");
    };
    for inline in [256, 0] {
        let path = dir.join(format!("s-{inline}.sup"));
        let make = || {
            let mut w = SegmentWriter::create(&path, &opts()).unwrap();
            w.set_inline_max(inline);
            w
        };
        // Ahead of a key, by either call that writes one.
        let mut w = make();
        w.value(b"x");
        refused(w.begin(b"k"), "a begin behind a stray value");
        w.value(b"y");
        refused(w.end(), "the end of the key refused");
        w.put_one(b"k", b"y").unwrap();
        // Behind a refused begin.
        refused(w.begin(b"k"), "a duplicate");
        w.value(b"longer");
        refused(w.end(), "its end");
        w.begin(b"m").unwrap();
        w.value(b"z");
        w.end().unwrap();
        w.finish(1).unwrap();
        let b = open(&path);
        for (k, v) in [(b"k", b"y"), (b"m", b"z")] {
            let mut got = Vec::new();
            b.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
            assert_eq!(got, vec![v.to_vec()], "inline {inline}");
            assert_eq!(b.count(k).unwrap(), 1);
        }
        // Behind the last key, and ahead of one put in one call.
        for more in [false, true] {
            let mut w = make();
            w.put_one(b"k", b"y").unwrap();
            w.value(b"x");
            if more && w.put_one(b"m", b"z").is_err() {
                // Refused at the put itself, which dropped the value.
                assert_eq!(inline, 0);
                w.finish(1).unwrap();
                continue;
            }
            refused(w.finish(1), "the finish");
        }
    }
}

/// The inline limit, the head reserve and the markers are laid by from the
/// first key on: one changed after it leaves the file's offsets another's,
/// and the finish is refused. Set again to what it was, it changed nothing.
#[test]
fn a_setting_changed_after_the_first_key_refuses_the_finish() {
    let dir = common::scratch("late-setting");
    let make = |inline: usize| {
        let mut w = SegmentWriter::create(dir.join("s.sup"), &opts()).unwrap();
        w.set_inline_max(inline);
        w.set_head_reserve(4096);
        w.put_one(b"k", b"v").unwrap();
        w
    };
    // As it was: nothing changed, and the file reads.
    let mut w = make(256);
    w.set_inline_max(256);
    w.set_head_reserve(4096);
    w.set_marks(false);
    w.finish(1).unwrap();
    assert_eq!(open(&dir.join("s.sup")).count(b"k").unwrap(), 1);
    for (late, inline) in [
        ("reserve", 256),
        ("marks", 256),
        ("inline", 0),
        ("inline", 256),
    ] {
        let mut w = make(inline);
        match late {
            "reserve" => w.set_head_reserve(8192),
            "inline" => {
                w.set_inline_max(256 - inline);
                for i in 0..1000 {
                    w.put_one(format!("l{i:04}").as_bytes(), &[b'v'; 100])
                        .unwrap();
                }
            }
            _ => w.set_marks(true),
        }
        let e = w.finish(1).expect_err(late);
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{late}: {e}");
    }
}

#[test]
fn a_run_of_one_width_is_stored_without_prefixes_and_reads_the_same() {
    // Format v6: a run whose values share a width carries Ext::FIXED and no
    // per-value length prefix; a mixed run keeps the prefixes. Both must
    // read identically through every path, and the fixed one must be
    // smaller by exactly the prefixes.
    let dir = common::scratch("one-width");
    let path = dir.join("seg.sup");
    let o = opts();
    let mut w = SegmentWriter::create(&path, &o).expect("create");
    w.set_inline_max(0);
    // 1,000 four-byte values: fixed.
    w.begin(b"fixed").unwrap();
    for i in 0u32..1000 {
        w.value(&i.to_be_bytes());
    }
    w.end().unwrap();
    // Mixed widths: prefixed.
    w.begin(b"mixed").unwrap();
    for i in 0u32..1000 {
        w.value(format!("{i}").as_bytes());
    }
    w.end().unwrap();
    // One value: fixed too (a single width).
    w.begin(b"one").unwrap();
    w.value(b"solo");
    w.end().unwrap();
    w.finish(1).unwrap();

    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).unwrap();
    let ef = blob.lookup(b"fixed").unwrap();
    assert_eq!(ef.len(), 1);
    assert!(ef[0].is_fixed(), "a uniform run must be flagged fixed");
    assert_eq!(ef[0].fixed_width(), Some(4));
    assert_eq!(ef[0].len, 4000, "no prefixes: 1,000 x 4 bytes");
    assert_eq!(ef[0].records(), 1000);
    assert_eq!(ef[0].last, 3996);
    let em = blob.lookup(b"mixed").unwrap();
    assert!(!em[0].is_fixed(), "a mixed run stays prefixed");
    let eo = blob.lookup(b"one").unwrap();
    assert!(eo[0].is_fixed());

    let mut got = Vec::new();
    blob.read_all(b"fixed", vf(&mut |v| got.push(v.to_vec())))
        .unwrap();
    assert_eq!(got.len(), 1000);
    for (i, v) in got.iter().enumerate() {
        assert_eq!(v.as_slice(), (i as u32).to_be_bytes());
    }
    let mut got = Vec::new();
    blob.read_all(b"mixed", vf(&mut |v| got.push(v.to_vec())))
        .unwrap();
    assert_eq!(got.len(), 1000);
    assert_eq!(got[999], b"999".to_vec());
    // Counts: exact from the flag, and a wrong width is refused outright.
    assert_eq!(blob.count(b"fixed").unwrap(), 1000);
    assert_eq!(blob.count_fixed(b"fixed", 4), Some(1000));
    assert_eq!(
        blob.count_fixed(b"fixed", 2),
        None,
        "a fixed run of 4 is not a run of 2"
    );
    assert_eq!(blob.count_fixed(b"one", 4), Some(1));
    // The scan agrees.
    let mut pairs = 0usize;
    blob.scan(b"", usize::MAX, kv(&mut |_, _| pairs += 1))
        .unwrap();
    assert_eq!(pairs, 2001);
    // read_concat of a fixed run is the bytes back to back.
    let mut out = Vec::new();
    assert_eq!(blob.read_concat(b"fixed", &mut out).unwrap(), 1000);
    assert_eq!(out.len(), 4000);
    assert_eq!(&out[..8], &[0, 0, 0, 0, 0, 0, 0, 1]);
    // And the in-place intersection over fixed runs matches the naive one.
    let mut w2 = SegmentWriter::create(dir.join("seg2.sup"), &o).expect("create");
    w2.set_inline_max(0);
    w2.begin(b"a").unwrap();
    for i in (0u32..3000).step_by(3) {
        w2.value(&i.to_be_bytes());
    }
    w2.end().unwrap();
    w2.begin(b"b").unwrap();
    for i in (0u32..3000).step_by(5) {
        w2.value(&i.to_be_bytes());
    }
    w2.end().unwrap();
    w2.finish(1).unwrap();
    let b2 = Blob::open(unsafe { MmapBytes::open(dir.join("seg2.sup")) }.unwrap()).unwrap();
    let common = (0u32..3000).filter(|i| i % 15 == 0).count() as u64;
    assert_eq!(b2.intersect_fixed(b"a", b"b", 4).unwrap(), common);
    assert_eq!(b2.intersect_fixed(b"a", b"missing", 4).unwrap(), 0);
}

/// Every byte of a segment's key index is covered by its checksum row, so a
/// flip anywhere in the section fails the open rather than changing an
/// answer. Format v6 made this the difference between an error and a quiet
/// misread: a flipped FIXED bit re-decodes a run under the other encoding.
#[test]
fn every_flip_in_the_key_section_fails_the_open() {
    for compact in [false, true] {
        every_flip_in_the_key_section_fails_the_open_with(compact);
    }
}

fn every_flip_in_the_key_section_fails_the_open_with(compact: bool) {
    let dir = common::scratch(if compact {
        "segwriter-indexsum-compact"
    } else {
        "segwriter-indexsum"
    });
    let path = dir.join("seg.sup");
    let data = fixed(1500, 4, 0x1D5);
    write_bulk(
        &path,
        &data,
        SegmentOptions {
            compact_records: compact,
            ..opts()
        },
    );
    let clean = std::fs::read(&path).unwrap();
    let (key_off, key_len) = {
        let b = open(&path);
        assert!(
            b.index_checksummed(),
            "a segment's index carries a checksum row"
        );
        (b.index_offset() as usize, b.index_bytes())
    };
    assert!(
        key_len > 4096,
        "the fixture's index spans several pieces: {key_len}"
    );
    let mut tried = 0usize;
    for at in (key_off..key_off + key_len).step_by(7) {
        let mut bytes = clean.clone();
        bytes[at] ^= 0x40;
        std::fs::write(&path, &bytes).unwrap();
        tried += 1;
        assert!(
            Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).is_err(),
            "a flip at section offset {} opened cleanly",
            at - key_off
        );
    }
    assert!(tried > 500);
    // And with verification off the same file opens, which is the arm f64
    // prices the check against.
    let mut bytes = clean.clone();
    bytes[key_off + key_len / 2] ^= 0x40;
    std::fs::write(&path, &bytes).unwrap();
    let opts = supdb::BlobOptions {
        verify_checksums: true,
        verify_index: false,
        ..Default::default()
    };
    assert!(Blob::open_with(unsafe { MmapBytes::open(&path) }.unwrap(), opts).is_ok());
    std::fs::write(&path, &clean).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A segment's superblock page carries an extension -- a copy of the key
/// header and every offset a sparse open needs -- and, with a head reserve,
/// the block table and a copy of the fence right after the page. A source
/// that serves only the first probe then opens the sparse reader with no
/// second round trip, and it agrees with the whole reader.
#[test]
fn a_head_reserve_opens_the_sparse_reader_from_the_probe_alone() {
    use std::cell::RefCell;
    struct Ensured {
        data: Vec<u8>,
        allowed: RefCell<Vec<(u64, u64)>>,
    }
    impl supdb::Bytes for Ensured {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
            let end = off + dst.len() as u64;
            let ok = self
                .allowed
                .borrow()
                .iter()
                .any(|&(a, l)| a <= off && end <= a + l);
            if !ok {
                return Err(std::io::Error::other(format!(
                    "read outside the probe: {off}+{}",
                    dst.len()
                )));
            }
            dst.copy_from_slice(&self.data[off as usize..end as usize]);
            Ok(())
        }
    }
    let dir = common::scratch("segwriter-reserve");
    let path = dir.join("seg.sup");
    let data = fixed(1200, 4, 0x7E5);
    let reserve = 128 << 10;
    {
        let mut w = SegmentWriter::create(&path, &opts()).expect("create");
        w.set_inline_max(INLINE);
        w.set_head_reserve(reserve);
        for (k, vals) in &data {
            w.begin(k).expect("begin");
            for v in vals {
                w.value(v);
            }
            w.end().expect("end");
        }
        w.finish(1).expect("finish");
    }
    let whole = open(&path);
    assert!(whole.index_checksummed());
    let bytes = std::fs::read(&path).unwrap();

    // The first plan, made from the page alone, lies inside the probe.
    let probe = 4096 + reserve as u64;
    let head = bytes[..4096].to_vec();
    let p1 = supdb::blob::open_sparse_ranges(&head, bytes.len() as u64).unwrap();
    for &(o, l) in &p1 {
        assert!(
            o + l <= probe,
            "plan {o}+{l} reaches past the {probe}-byte probe"
        );
    }
    let src = Ensured {
        data: bytes.clone(),
        allowed: RefCell::new(vec![(0, probe)]),
    };
    let sparse = SparseBlob::open(src).expect("open from the probe alone");
    assert!(sparse.opened_from_extension());
    assert_eq!(sparse.keys(), data.len());
    assert!(sparse.has_fence());

    // And the dictionary agrees with the whole reader once its plans are
    // ensured, through the same source.
    let lo = data[300].0.clone();
    let hi = data[340].0.clone();
    let d = sparse.dictionary_plan(&lo, Some(&hi));
    sparse
        .source()
        .allowed
        .borrow_mut()
        .extend(d.iter().copied());
    let r = sparse
        .dictionary_plan_records(&lo, Some(&hi))
        .expect("records plan");
    sparse
        .source()
        .allowed
        .borrow_mut()
        .extend(r.iter().copied());
    let mut got = Vec::new();
    sparse
        .dictionary_counts(&lo, Some(&hi), |k, n| {
            got.push((k.to_vec(), n));
            true
        })
        .expect("walk");
    let mut want = Vec::new();
    whole
        .scan_counts(&lo, 40, |k, n| {
            want.push((k.to_vec(), n));
            true
        })
        .expect("scan counts");
    assert_eq!(got, want);

    // Without a reserve the extension still plans the open in one dependent
    // read after the probe: the second plan is empty.
    let path2 = dir.join("seg2.sup");
    write_bulk(&path2, &data, opts());
    let bytes2 = std::fs::read(&path2).unwrap();
    let head2 = bytes2[..4096].to_vec();
    let p1 = supdb::blob::open_sparse_ranges(&head2, bytes2.len() as u64).unwrap();
    let hdr_off = {
        let b = open(&path2);
        b.index_offset() as usize
    };
    let p2 = supdb::blob::open_sparse_fence_ranges(
        &head2,
        bytes2.len() as u64,
        &bytes2[hdr_off..hdr_off + 192],
    )
    .unwrap();
    assert!(
        p2.is_empty(),
        "with an extension the second plan is empty: {p2:?}"
    );
    let src = Ensured {
        data: bytes2,
        allowed: RefCell::new(p1),
    };
    let sparse = SparseBlob::open(src).expect("open over the first plan");
    assert!(sparse.opened_from_extension());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Values with structure, so compression has something to find: four-byte
/// posting *deltas*, which LZ4 halves -- small numbers, so three bytes in
/// four are zero and the matches are long.
/// Absolute ordinals do not compress, which the first version of this test
/// discovered by shrinking nothing.
fn postings(keys: usize, seed: u64) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut r = seed;
    let mut out: Vec<(Vec<u8>, Vec<Vec<u8>>)> = (0..keys)
        .map(|i| {
            let n = match splitmix(&mut r) % 20 {
                0 => 4_000,
                1..=3 => 1,
                _ => 1 + (splitmix(&mut r) % 60) as usize,
            };
            let vals = (0..n)
                .map(|_| (1 + (splitmix(&mut r) % 250) as u32).to_le_bytes().to_vec())
                .collect();
            (format!("term={i:08}").into_bytes(), vals)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// A compressed segment answers exactly what an uncompressed one does, on
/// every key, and its inline runs are untouched because they live in the key
/// section rather than in a block.
#[test]
fn a_compressed_segment_agrees_with_an_uncompressed_one() {
    let dir = common::scratch("segwriter-compress");
    let data = postings(900, 0xC0FFEE);
    // 64 KiB blocks, so a block passes `block::CHUNK` and takes the chunked
    // path rather than being compressed whole.
    let o = SegmentOptions {
        block_size: 64 << 10,
        checksums: true,
        seed: SEED,
        ..SegmentOptions::default()
    };
    let plain = dir.join("plain.sup");
    let packed = dir.join("packed.sup");
    for (path, compress) in [(&plain, false), (&packed, true)] {
        let mut w = SegmentWriter::create(path, &o).expect("create");
        w.set_inline_max(INLINE);
        w.set_compress(compress);
        for (k, vals) in &data {
            w.begin(k).expect("begin");
            for v in vals {
                w.value(v);
            }
            w.end().expect("end");
        }
        w.finish(1).expect("finish");
    }
    let a = open(&plain);
    let b = open(&packed);
    agree(&a, &b, &data);

    // The compression is real, and it did not come out of the key section:
    // the index is the same size and the file is smaller.
    let (sa, sb) = (
        std::fs::metadata(&plain).unwrap().len(),
        std::fs::metadata(&packed).unwrap().len(),
    );
    assert_eq!(
        a.index_bytes(),
        b.index_bytes(),
        "the key section is untouched"
    );
    assert!(sb < sa, "compressed {sb} against plain {sa}");

    // An uncompressed segment's blocks now carry per-chunk checksums, so a
    // run read plans the chunks it spans rather than the block; a compressed
    // one carries them inside its own chunk directory instead.
    let key = data
        .iter()
        .find(|(k, _)| {
            a.lookup(k)
                .is_some_and(|e| e.iter().any(|x| !x.is_inline()))
        })
        .expect("a key whose run went to a block")
        .0
        .clone();
    let plan = a.ranges_for(&key).expect("plan");
    let whole: u64 = a
        .lookup(&key)
        .unwrap()
        .iter()
        .filter(|e| !e.is_inline())
        .map(|_| o.block_size as u64)
        .sum();
    let planned: u64 = plan.iter().map(|r| r.1).sum();
    assert!(
        planned <= whole,
        "chunk plan {planned} against block plan {whole}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The reserve estimator against the writer it estimates for: a segment
/// written with exactly `reserve::for_lengths` opens, plans and walks from a
/// probe of that size, with every read outside it an error.
///
/// This is the check the estimator needs, because neither way of being wrong
/// is a fault. A reserve too small does not fail; the pieces that do not fit
/// go after the data and the sparse reader quietly takes a second round trip.
/// A reserve too large does not fail either; it is file size. So the test
/// makes the second round trip impossible instead of looking for an error.
#[test]
fn the_computed_reserve_is_what_a_segment_actually_needs() {
    use std::cell::RefCell;
    struct Probe {
        data: Vec<u8>,
        allowed: RefCell<Vec<(u64, u64)>>,
    }
    impl supdb::Bytes for Probe {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
            let end = off + dst.len() as u64;
            let ok = self
                .allowed
                .borrow()
                .iter()
                .any(|&(a, l)| a <= off && end <= a + l);
            if !ok {
                return Err(std::io::Error::other(format!(
                    "read outside the probe: {off}+{}",
                    dst.len()
                )));
            }
            dst.copy_from_slice(&self.data[off as usize..end as usize]);
            Ok(())
        }
    }

    let dir = common::scratch("segwriter-computed-reserve");

    // Four shapes, because the pieces the reserve holds are sized by
    // different things: the fence by the sampled keys' lengths, the table by
    // how the runs cut into blocks, the directory by the key count alone.
    // A uniform fixture would hide an error in any of the three.
    let shapes: [(&str, usize, usize, bool); 4] = [
        ("tiny", 100, 4, false),
        ("small-inline", 900, 4, true),
        ("many-keys", 5000, 4, false),
        ("wide-runs", 400, 900, false),
    ];
    for (name, keys, width, inline) in shapes {
        let data = fixed(keys, width, 0x9E5 + keys as u64);
        let inline_max = if inline { INLINE } else { 0 };
        let o = opts();

        // What the caller knows before writing a byte: the lengths.
        let lengths: Vec<(usize, usize)> = data
            .iter()
            .map(|(k, vals)| {
                let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
                (k.len(), supdb::reserve::run_len(&lens))
            })
            .collect();
        let need = supdb::reserve::for_lengths(&lengths, o.block_size, inline_max)
            .unwrap_or_else(|| panic!("{name}: not plannable"))
            .bytes();

        let path = dir.join(format!("{name}.sup"));
        {
            let mut w = SegmentWriter::create(&path, &o).expect("create");
            w.set_inline_max(inline_max);
            w.set_head_reserve(need);
            for (k, vals) in &data {
                w.begin(k).expect("begin");
                for v in vals {
                    w.value(v);
                }
                w.end().expect("end");
            }
            w.finish(1).expect("finish");
        }

        let bytes = std::fs::read(&path).unwrap();
        let probe = 4096 + need as u64;
        assert!(
            (bytes.len() as u64) > probe,
            "{name}: the whole file fits in the probe, so this proves nothing"
        );

        // Everything the first plan names lies inside the probe.
        let head = bytes[..4096].to_vec();
        let p1 = supdb::blob::open_sparse_ranges(&head, bytes.len() as u64).unwrap();
        for &(off, len) in &p1 {
            assert!(
                off + len <= probe,
                "{name}: the open plan reaches {off}+{len}, past a {probe}-byte probe"
            );
        }

        // And the reader opens and walks through a source that refuses every
        // byte outside it.
        let src = Probe {
            data: bytes.clone(),
            allowed: RefCell::new(vec![(0, probe)]),
        };
        let sparse = SparseBlob::open(src).unwrap_or_else(|e| panic!("{name}: open: {e}"));
        assert!(sparse.opened_from_extension(), "{name}: two waves to open");
        assert_eq!(sparse.keys(), data.len(), "{name}: key count");
        assert!(sparse.has_fence(), "{name}: no fence copy in the reserve");

        let lo = data[data.len() / 4].0.clone();
        let hi = data[data.len() / 2].0.clone();
        let d = sparse.dictionary_plan(&lo, Some(&hi));
        sparse
            .source()
            .allowed
            .borrow_mut()
            .extend(d.iter().copied());
        let r = sparse
            .dictionary_plan_records(&lo, Some(&hi))
            .unwrap_or_else(|e| panic!("{name}: no records plan: {e}"));
        sparse
            .source()
            .allowed
            .borrow_mut()
            .extend(r.iter().copied());
        let mut got = 0usize;
        sparse
            .dictionary_counts(&lo, Some(&hi), |_, _| {
                got += 1;
                true
            })
            .unwrap_or_else(|e| panic!("{name}: walk: {e}"));
        assert!(got > 0, "{name}: walked nothing");
    }
}

/// The estimator earns its keep on small segments: the reserve a hundred
/// kilobytes of data needs is kilobytes, not the tens of kilobytes a fixed
/// floor spends, and it grows with the key count rather than sitting still.
#[test]
fn the_reserve_tracks_the_segment_instead_of_a_floor() {
    let o = opts();
    let mut last = 0usize;
    for keys in [100usize, 1000, 10_000] {
        let data = fixed(keys, 4, 0x11);
        let lengths: Vec<(usize, usize)> = data
            .iter()
            .map(|(k, vals)| {
                let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
                (k.len(), supdb::reserve::run_len(&lens))
            })
            .collect();
        let need = supdb::reserve::for_lengths(&lengths, o.block_size, 0)
            .expect("plannable")
            .bytes();
        assert!(need > last, "{keys} keys wants {need}, no more than {last}");
        last = need;
    }
    // A hundred keys of four-byte values is about 100 KB of segment once the
    // runs and the index are counted; its reserve is a few KB.
    let data = fixed(100, 4, 0x11);
    let lengths: Vec<(usize, usize)> = data
        .iter()
        .map(|(k, vals)| {
            let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
            (k.len(), supdb::reserve::run_len(&lens))
        })
        .collect();
    let need = supdb::reserve::for_lengths(&lengths, o.block_size, 0)
        .expect("plannable")
        .bytes();
    assert!(need < 32 << 10, "a 100-key segment wants {need} bytes");
}

/// The estimate is minimal, not merely sufficient.
///
/// Sufficiency alone is satisfied by any number large enough, which is what a
/// floor was. So this searches for the smallest reserve the reader can still
/// open and seek from, and holds the estimate to it. The search's own target
/// stops before the directory copy -- a reader opens and seeks without it and
/// only a lookup pays -- so what it finds is `without_directory`, and the
/// difference between the two is the four bytes a key that copy costs.
#[test]
fn the_computed_reserve_is_the_smallest_one_that_works() {
    let dir = common::scratch("segwriter-reserve-minimal");
    let o = opts();
    for (name, keys, width) in [("small", 200usize, 4usize), ("bigger", 2000, 4)] {
        let data = fixed(keys, width, 0x5A1 + keys as u64);
        let lengths: Vec<(usize, usize)> = data
            .iter()
            .map(|(k, vals)| {
                let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
                (k.len(), supdb::reserve::run_len(&lens))
            })
            .collect();
        let r = supdb::reserve::for_lengths(&lengths, o.block_size, 0).expect("plannable");

        // A source that refuses every byte outside the probe, so "it opened"
        // cannot quietly mean "it fetched more".
        struct Only {
            data: Vec<u8>,
            probe: u64,
        }
        impl supdb::Bytes for Only {
            fn len(&self) -> u64 {
                self.data.len() as u64
            }
            fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
                let end = off + dst.len() as u64;
                if end > self.probe {
                    return Err(std::io::Error::other("outside the probe"));
                }
                dst.copy_from_slice(&self.data[off as usize..end as usize]);
                Ok(())
            }
        }

        let opens = |reserve: usize| -> bool {
            let path = dir.join(format!("{name}-{reserve}.sup"));
            let _ = std::fs::remove_file(&path);
            {
                let mut w = SegmentWriter::create(&path, &o).expect("create");
                w.set_head_reserve(reserve);
                for (k, vals) in &data {
                    w.begin(k).expect("begin");
                    for v in vals {
                        w.value(v);
                    }
                    w.end().expect("end");
                }
                w.finish(1).expect("finish");
            }
            let bytes = std::fs::read(&path).unwrap();
            let probe = 4096 + reserve as u64;
            let head = bytes[..4096].to_vec();
            let Ok(plan) = supdb::blob::open_sparse_ranges(&head, bytes.len() as u64) else {
                return false;
            };
            let _ = std::fs::remove_file(&path);
            if plan.iter().any(|&(off, len)| off + len > probe) {
                return false;
            }
            match SparseBlob::open(Only { data: bytes, probe }) {
                Ok(s) => s.opened_from_extension() && s.has_fence(),
                Err(_) => false,
            }
        };

        // The smallest reserve whose open plan stays inside the probe.
        let (mut lo, mut hi) = (0usize, r.bytes());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if opens(mid) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        // Twelve bytes: the checksum row is taken at its worst page
        // alignment, which is four, and the 8-aligned boundary behind it can
        // move by eight because of them. Nothing else in the layout rounds,
        // so a bigger gap than this means a piece is being mis-sized.
        let slack = r.without_directory().saturating_sub(lo);
        assert!(
            r.without_directory() >= lo && slack <= 12,
            "{name}: the reader needs {lo}, the estimate reserves {} for the same pieces",
            r.without_directory()
        );
        assert_eq!(
            r.directory,
            keys * 4,
            "{name}: the directory copy is four bytes a key"
        );
    }
}

/// The batch entry point writes the same segment the streaming one does, and
/// sizes the reserve itself.
#[test]
fn write_sorted_matches_the_streaming_writer_and_reserves_exactly() {
    // And with compact records, whose length the planner takes from the
    // same rule the writer applies: a reserve short by sixteen bytes a key
    // would fail the equality below.
    for compact in [false, true] {
        write_sorted_matches_with(compact);
    }
    // A varying width, whose compact record rebuilds `last` from the
    // prefixes, through the same two writers.
    write_sorted_matches_on(varlen(900, 0xBA8), true, "segwriter-batch-varlen");
}

fn write_sorted_matches_with(compact: bool) {
    write_sorted_matches_on(
        fixed(1500, 4, 0xBA7),
        compact,
        if compact {
            "segwriter-batch-compact"
        } else {
            "segwriter-batch"
        },
    );
}

fn write_sorted_matches_on(data: Vec<(Vec<u8>, Vec<Vec<u8>>)>, compact: bool, name: &str) {
    let dir = common::scratch(name);
    let o = SegmentOptions {
        compact_records: compact,
        ..opts()
    };

    let streamed = dir.join("streamed.sup");
    let batched = dir.join("batched.sup");

    let lengths: Vec<(usize, usize)> = data
        .iter()
        .map(|(k, vals)| {
            let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
            (k.len(), supdb::reserve::run_len(&lens))
        })
        .collect();
    let want = supdb::reserve::for_lengths_as(&lengths, o.block_size, INLINE, compact)
        .expect("plannable")
        .bytes();
    let write = supdb::SegmentWrite {
        inline_max: INLINE,
        ..Default::default()
    };

    {
        let mut w = SegmentWriter::create(&streamed, &o).expect("create");
        w.set_inline_max(INLINE);
        w.set_head_reserve(want);
        for (k, vals) in &data {
            w.begin(k).expect("begin");
            for v in vals {
                w.value(v);
            }
            w.end().expect("end");
        }
        w.finish(7).expect("finish");
    }

    let borrowed: Vec<(&[u8], Vec<&[u8]>)> = data
        .iter()
        .map(|(k, vals)| (k.as_slice(), vals.iter().map(|v| v.as_slice()).collect()))
        .collect();
    let items: Vec<(&[u8], &[&[u8]])> = borrowed
        .iter()
        .map(|(k, vals)| (*k, vals.as_slice()))
        .collect();
    let used = SegmentWriter::write_sorted(&batched, &o, &write, 7, &items).expect("write_sorted");

    assert_eq!(used, want, "the batch writer sized the reserve differently");
    assert_eq!(
        without_the_clock(&std::fs::read(&streamed).unwrap()),
        without_the_clock(&std::fs::read(&batched).unwrap()),
        "the two writers produced different bytes"
    );

    // And it reads: same keys, same values, through the whole reader.
    let blob = open(&batched);
    assert_eq!(blob.keys(), data.len());
    for (k, vals) in data.iter().take(50) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        blob.read_all(k, vf(&mut |v| got.push(v.to_vec())))
            .expect("read");
        assert_eq!(&got, vals, "values differ for a key");
    }
}

/// A segment's bytes with the wall clock taken out of them.
///
/// Values that compress: the same few bytes over and over, so LZ4 has
/// something to find. `fixed`'s random values deliberately have none, which
/// makes them the wrong fixture for asking whether compression happened.
fn compressible(keys: usize, seed: u64) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut r = seed;
    let mut out: Vec<(Vec<u8>, Vec<Vec<u8>>)> = (0..keys)
        .map(|i| {
            let n = 1 + (splitmix(&mut r) % 8) as usize;
            let vals = (0..n)
                .map(|j| {
                    let byte = b'a' + ((i + j) % 4) as u8;
                    vec![byte; 512]
                })
                .collect();
            (format!("term={i:08}").into_bytes(), vals)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Every per-file setting reaches the writer, and compression is the one the
/// test exists for.
///
/// `SegmentOptions` refuses a compression field because a setting nothing
/// reads does nothing quietly, and that is how a test once checked the plain
/// path while claiming to check the compressed one. `write_sorted` took
/// `inline_max` as a bare argument and reproduced it exactly: compression was
/// unreachable and the segments came out plain. So this does not ask whether
/// the flag was passed, it asks the file whether it is smaller.
#[test]
fn write_sorted_applies_every_per_file_setting() {
    let dir = common::scratch("segwriter-batch-settings");
    let o = opts();
    let data = compressible(600, 0xC0FFEE);

    let borrowed: Vec<(&[u8], Vec<&[u8]>)> = data
        .iter()
        .map(|(k, vals)| (k.as_slice(), vals.iter().map(|v| v.as_slice()).collect()))
        .collect();
    let items: Vec<(&[u8], &[&[u8]])> = borrowed
        .iter()
        .map(|(k, vals)| (*k, vals.as_slice()))
        .collect();

    let plain_path = dir.join("plain.sup");
    let squeezed_path = dir.join("squeezed.sup");
    let plain = supdb::SegmentWrite::default();
    let squeezed = supdb::SegmentWrite {
        compress: true,
        ..Default::default()
    };
    SegmentWriter::write_sorted(&plain_path, &o, &plain, 3, &items).expect("plain");
    SegmentWriter::write_sorted(&squeezed_path, &o, &squeezed, 3, &items).expect("squeezed");

    let plain_len = std::fs::metadata(&plain_path).unwrap().len();
    let squeezed_len = std::fs::metadata(&squeezed_path).unwrap().len();
    assert!(
        squeezed_len < plain_len,
        "compression did nothing: {squeezed_len} bytes against {plain_len}"
    );

    // And the compressed segment still answers with the values that went in.
    let blob = open(&squeezed_path);
    assert_eq!(blob.keys(), data.len());
    for (k, vals) in data.iter().take(40) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        blob.read_all(k, vf(&mut |v| got.push(v.to_vec())))
            .expect("read");
        assert_eq!(&got, vals, "a compressed key read back differently");
    }

    // Each setting produces the same bytes the streaming writer does with the
    // same setters, which is what says they were applied and nothing else was.
    // `sync_every` changes no byte: its syncs are counted in
    // `tests/everysync.rs`.
    for (name, w) in [
        (
            "compress",
            supdb::SegmentWrite {
                compress: true,
                ..Default::default()
            },
        ),
        (
            "inline",
            supdb::SegmentWrite {
                inline_max: INLINE,
                ..Default::default()
            },
        ),
    ] {
        let batch_path = dir.join(format!("batch-{name}.sup"));
        let stream_path = dir.join(format!("stream-{name}.sup"));
        let used = SegmentWriter::write_sorted(&batch_path, &o, &w, 3, &items).expect("batch");
        {
            let mut sw = SegmentWriter::create(&stream_path, &o).expect("create");
            sw.set_inline_max(w.inline_max);
            sw.set_compress(w.compress);
            sw.set_sync_every(w.sync_every);
            sw.set_head_reserve(used);
            for (k, vals) in &data {
                sw.begin(k).expect("begin");
                for v in vals {
                    sw.value(v);
                }
                sw.end().expect("end");
            }
            sw.finish(3).expect("finish");
        }
        assert_eq!(
            without_the_clock(&std::fs::read(&batch_path).unwrap()),
            without_the_clock(&std::fs::read(&stream_path).unwrap()),
            "{name}: the batch writer and the streaming one disagree"
        );
    }

    // Dropping the directory copy is worth four bytes a key and nothing else.
    let lengths: Vec<(usize, usize)> = data
        .iter()
        .map(|(k, vals)| {
            let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
            (k.len(), supdb::reserve::run_len(&lens))
        })
        .collect();
    let r = supdb::reserve::for_lengths(&lengths, o.block_size, 0).expect("plannable");
    assert_eq!(r.directory, data.len() * 4);
}

/// The reserve is right whether or not the blocks are compressed.
///
/// It is computed before a byte is written and compression happens after the
/// cut, so it should not enter the answer at all -- but "should not" is the
/// kind of claim that is worth a file on disk, since being wrong here costs a
/// round trip and raises nothing.
#[test]
fn compression_does_not_move_the_reserve() {
    let dir = common::scratch("segwriter-reserve-compressed");
    let o = opts();
    let data = compressible(700, 0x5EED5);

    let borrowed: Vec<(&[u8], Vec<&[u8]>)> = data
        .iter()
        .map(|(k, vals)| (k.as_slice(), vals.iter().map(|v| v.as_slice()).collect()))
        .collect();
    let items: Vec<(&[u8], &[&[u8]])> = borrowed
        .iter()
        .map(|(k, vals)| (*k, vals.as_slice()))
        .collect();

    let plain = SegmentWriter::write_sorted(
        &dir.join("p.sup"),
        &o,
        &supdb::SegmentWrite::default(),
        1,
        &items,
    )
    .expect("plain");
    let path = dir.join("c.sup");
    let squeezed = SegmentWriter::write_sorted(
        &path,
        &o,
        &supdb::SegmentWrite {
            compress: true,
            ..Default::default()
        },
        1,
        &items,
    )
    .expect("compressed");
    assert_eq!(plain, squeezed, "compression changed the reserve");

    // And the compressed file still opens from its own probe.
    let bytes = std::fs::read(&path).unwrap();
    let probe = 4096 + squeezed as u64;
    let head = bytes[..4096].to_vec();
    let plan = supdb::blob::open_sparse_ranges(&head, bytes.len() as u64).unwrap();
    for &(off, len) in &plan {
        assert!(
            off + len <= probe,
            "the compressed segment's open plan reaches {off}+{len}, past {probe}"
        );
    }
}

/// `create_with` applies every per-file setting and the reserve it is given,
/// so a streaming caller has nothing to remember.
///
/// Each of those settings must be set before the first key and each is silent
/// when forgotten, which is why they belong on the constructor rather than in
/// four calls a caller can get wrong. The check is against the four setters
/// called by hand: same bytes, or the constructor is not doing what it says.
/// `sync_every` changes no byte, and its syncs are counted in
/// `tests/everysync.rs`.
#[test]
fn create_with_applies_the_settings_and_the_reserve() {
    let dir = common::scratch("segwriter-create-with");
    let o = opts();
    let data = compressible(500, 0xC0DE);

    let write = supdb::SegmentWrite {
        inline_max: INLINE,
        compress: true,
        sync_every: 8192,
    };
    let lengths: Vec<(usize, usize)> = data
        .iter()
        .map(|(k, vals)| {
            let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
            (k.len(), supdb::reserve::run_len(&lens))
        })
        .collect();
    let r =
        supdb::reserve::for_lengths(&lengths, o.block_size, write.inline_max).expect("plannable");

    let fill = |w: &mut SegmentWriter| {
        for (k, vals) in &data {
            w.begin(k).expect("begin");
            for v in vals {
                w.value(v);
            }
            w.end().expect("end");
        }
    };

    for (name, reserve) in [
        ("whole", r.bytes()),
        ("no-directory", r.without_directory()),
    ] {
        let via_ctor = dir.join(format!("ctor-{name}.sup"));
        let via_setters = dir.join(format!("setters-{name}.sup"));
        {
            let mut w =
                SegmentWriter::create_with(&via_ctor, &o, &write, reserve).expect("create_with");
            fill(&mut w);
            w.finish(11).expect("finish");
        }
        {
            let mut w = SegmentWriter::create(&via_setters, &o).expect("create");
            w.set_inline_max(write.inline_max);
            w.set_compress(write.compress);
            w.set_sync_every(write.sync_every);
            w.set_head_reserve(reserve);
            fill(&mut w);
            w.finish(11).expect("finish");
        }
        assert_eq!(
            without_the_clock(&std::fs::read(&via_ctor).unwrap()),
            without_the_clock(&std::fs::read(&via_setters).unwrap()),
            "{name}: create_with and the setters disagree"
        );

        // The reserve it was handed is the reserve the file has: the open
        // plan fits the probe for it, and the smaller one is smaller.
        let bytes = std::fs::read(&via_ctor).unwrap();
        let probe = 4096 + reserve as u64;
        let head = bytes[..4096].to_vec();
        let plan = supdb::blob::open_sparse_ranges(&head, bytes.len() as u64).unwrap();
        for &(off, len) in &plan {
            assert!(
                off + len <= probe,
                "{name}: the open plan reaches {off}+{len}, past a {probe}-byte probe"
            );
        }
        let blob = open(&via_ctor);
        assert_eq!(blob.keys(), data.len(), "{name}: key count");
    }
    assert!(
        r.without_directory() < r.bytes(),
        "dropping the directory copy saved nothing"
    );

    // And the batch writer is this constructor: same file, same reserve.
    let borrowed: Vec<(&[u8], Vec<&[u8]>)> = data
        .iter()
        .map(|(k, vals)| (k.as_slice(), vals.iter().map(|v| v.as_slice()).collect()))
        .collect();
    let items: Vec<(&[u8], &[&[u8]])> = borrowed
        .iter()
        .map(|(k, vals)| (*k, vals.as_slice()))
        .collect();
    let batched = dir.join("batched.sup");
    let used = SegmentWriter::write_sorted(&batched, &o, &write, 11, &items).expect("write_sorted");
    assert_eq!(
        used,
        r.bytes(),
        "write_sorted sized the reserve differently"
    );
    assert_eq!(
        without_the_clock(&std::fs::read(&batched).unwrap()),
        without_the_clock(&std::fs::read(dir.join("ctor-whole.sup")).unwrap()),
        "write_sorted and create_with disagree"
    );
}

/// A segment written without ever holding its records.
///
/// This is the shape the reserve estimator exists for. The caller streams its
/// input twice: once through `reserve::Planner`, which keeps aggregates and
/// one `u32` per sixteenth key, and once through `create_with`, which already
/// knows the reserve. Nothing in the test holds a key or a value beyond the
/// one it is looking at, which is the property under test -- a version that
/// collected the records into a Vec first would pass every assertion below
/// and prove nothing.
#[test]
fn a_segment_can_be_written_without_holding_its_records() {
    let dir = common::scratch("segwriter-streaming");
    let o = opts();
    let n = 20_000usize;

    // The source: `i` in, one key and its values out, nothing retained.
    let key_of = |i: usize| format!("term={i:08}").into_bytes();
    let values_of = |i: usize| -> Vec<Vec<u8>> {
        let count = 1 + (i * 7) % 6;
        (0..count)
            .map(|j| vec![b'a' + ((i + j) % 5) as u8; 40 + (i % 3) * 30])
            .collect()
    };

    // Pass one: lengths only.
    let mut planner = supdb::reserve::Planner::new(o.block_size, INLINE);
    for i in 0..n {
        let lens: Vec<u32> = values_of(i).iter().map(|v| v.len() as u32).collect();
        planner.push(key_of(i).len(), supdb::reserve::run_len(&lens));
    }
    let r = planner.finish().expect("plannable");
    let reserve = r.bytes();
    assert_eq!(planner.keys(), n);
    // What it held, against what the records would have been.
    let record_bytes: usize = (0..n)
        .map(|i| key_of(i).len() + values_of(i).iter().map(|v| v.len()).sum::<usize>())
        .sum();
    assert!(
        planner.retained_bytes() * 100 < record_bytes,
        "the planner held {} bytes against {record_bytes} of records",
        planner.retained_bytes()
    );

    // Pass two: the records, streamed, with the reserve already known.
    let path = dir.join("streamed.sup");
    let write = supdb::SegmentWrite {
        inline_max: INLINE,
        ..Default::default()
    };
    {
        let mut w = SegmentWriter::create_with(&path, &o, &write, reserve).expect("create_with");
        for i in 0..n {
            let k = key_of(i);
            w.begin(&k).expect("begin");
            for v in values_of(i) {
                w.value(&v);
            }
            w.end().expect("end");
        }
        w.finish(5).expect("finish");
    }

    // The reserve computed without the records is the reserve the file needs:
    // its open plan fits the probe, and the reader answers from it.
    let bytes = std::fs::read(&path).unwrap();
    let probe = 4096 + reserve as u64;
    assert!(
        (bytes.len() as u64) > probe,
        "the file fits the probe; proves nothing"
    );
    let head = bytes[..4096].to_vec();
    let plan = supdb::blob::open_sparse_ranges(&head, bytes.len() as u64).unwrap();
    for &(off, len) in &plan {
        assert!(
            off + len <= probe,
            "the open plan reaches {off}+{len}, past a {probe}-byte probe"
        );
    }

    let blob = open(&path);
    assert_eq!(blob.keys(), n);
    for i in (0..n).step_by(997) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        blob.read_all(&key_of(i), vf(&mut |v| got.push(v.to_vec())))
            .expect("read");
        assert_eq!(got, values_of(i), "key {i} read back differently");
    }

    // And it agrees with the batch writer, which holds everything.
    let held: Vec<(Vec<u8>, Vec<Vec<u8>>)> = (0..n).map(|i| (key_of(i), values_of(i))).collect();
    let borrowed: Vec<(&[u8], Vec<&[u8]>)> = held
        .iter()
        .map(|(k, vals)| (k.as_slice(), vals.iter().map(|v| v.as_slice()).collect()))
        .collect();
    let items: Vec<(&[u8], &[&[u8]])> = borrowed
        .iter()
        .map(|(k, vals)| (*k, vals.as_slice()))
        .collect();
    let batched = dir.join("batched.sup");
    let used = SegmentWriter::write_sorted(&batched, &o, &write, 5, &items).expect("write_sorted");
    assert_eq!(
        used, reserve,
        "streaming and batch sized the reserve differently"
    );
    assert_eq!(
        without_the_clock(&std::fs::read(&path).unwrap()),
        without_the_clock(&std::fs::read(&batched).unwrap()),
        "streaming and batch produced different segments"
    );
}

/// A byte source that cannot lend: every read a copy, as the browser's
/// cache and an envelope's reader are.
struct Copying(Vec<u8>);

impl supdb::Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        let end = (off as usize)
            .checked_add(dst.len())
            .filter(|&e| e <= self.0.len())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short"))?;
        dst.copy_from_slice(&self.0[off as usize..end]);
        Ok(())
    }
}

/// A key with no values, written with nothing inline (`set_inline_max(0)`),
/// is a run of no bytes in a block: the writer names an extent of length
/// zero, and a block with per-chunk checksums asked for no chunks has none
/// to check. Every reader reads it as no values -- the mapped `Blob`, the
/// copying one and `SparseBlob` over the copying source, each against the
/// others and against what was written -- where each refused the key with
/// "a partial block read needs per-chunk checksums", on a file exactly as
/// the public writer wrote it. Keys with no values sit first, last, between
/// keys with values, at a block's start and inside it.
#[test]
fn a_key_with_no_values_and_nothing_inline_reads_in_every_reader() {
    let mut data: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    for i in 0..400u32 {
        let vals = match i % 5 {
            0 | 3 => Vec::new(),
            1 => vec![vec![i as u8; 1 + i as usize % 40]],
            2 => (0..3).map(|j| vec![j as u8; 700]).collect(),
            _ => vec![vec![0xa5; 5000]],
        };
        data.push((format!("k{i:05}").into_bytes(), vals));
    }
    data.push((vec![0xff; 33], Vec::new()));
    let empty = data.iter().filter(|(_, v)| v.is_empty()).count();
    assert!(empty > 100, "premise: keys with no values");
    for (block_size, compress) in [(4096, false), (64 << 10, false), (64 << 10, true)] {
        let dir = common::scratch(&format!("segw-empty-run-{block_size}-{compress}"));
        let path = dir.join("seg.sup");
        let o = SegmentOptions {
            block_size,
            checksums: true,
            seed: SEED,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &o).expect("create");
        w.set_inline_max(0);
        w.set_compress(compress);
        for (k, vals) in &data {
            w.begin(k).expect("begin");
            for v in vals {
                w.value(v);
            }
            w.end().expect("end");
        }
        w.finish(1).expect("finish");
        let mapped = open(&path);
        let bytes = std::fs::read(&path).unwrap();
        let copying = Blob::open(Copying(bytes.clone())).expect("open copying");
        let sparse = SparseBlob::open(Copying(bytes)).expect("open sparse");
        assert!(mapped.zero_copy() && !copying.zero_copy());
        let mut in_blocks = 0;
        let mut walked = Vec::new();
        sparse
            .dictionary_walk(b"", None, |k, exts, tail| {
                in_blocks += exts.iter().filter(|e| !e.is_inline() && e.len == 0).count();
                let mut got = Vec::new();
                let n = sparse
                    .read_exts(exts, tail, |v| got.push(v.to_vec()))
                    .unwrap_or_else(|e| panic!("{block_size}/{compress}: sparse {k:?}: {e}"));
                assert_eq!(n, got.len() as u64);
                walked.push((k.to_vec(), got));
                true
            })
            .expect("dictionary walk");
        assert!(
            in_blocks >= empty,
            "{block_size}/{compress}: premise: the empty runs are extents of no bytes in a block, {in_blocks}"
        );
        assert_eq!(
            walked, data,
            "{block_size}/{compress}: the sparse reader against what was written"
        );
        for (key, vals) in &data {
            let read = |b: &dyn Fn(&mut Vec<Vec<u8>>) -> supdb::Result<u64>| {
                let mut got = Vec::new();
                let n =
                    b(&mut got).unwrap_or_else(|e| panic!("{block_size}/{compress}: {key:?}: {e}"));
                assert_eq!(n, got.len() as u64);
                got
            };
            let a = read(&|g| mapped.read_all(key, vf(&mut |v| g.push(v.to_vec()))));
            let b = read(&|g| copying.read_all(key, vf(&mut |v| g.push(v.to_vec()))));
            assert_eq!(&a, vals, "{block_size}/{compress}: mapped {key:?}");
            assert_eq!(
                b, a,
                "{block_size}/{compress}: copying against mapped, {key:?}"
            );
            assert_eq!(mapped.count(key).unwrap(), vals.len() as u64);
            assert_eq!(copying.count(key).unwrap(), vals.len() as u64);
        }
        let mut sa = Vec::new();
        mapped
            .scan(
                b"",
                usize::MAX,
                kv(&mut |k, v| sa.push((k.to_vec(), v.to_vec()))),
            )
            .expect("mapped scan");
        let mut sb = Vec::new();
        copying
            .scan(
                b"",
                usize::MAX,
                kv(&mut |k, v| sb.push((k.to_vec(), v.to_vec()))),
            )
            .expect("copying scan");
        assert_eq!(sa, sb, "{block_size}/{compress}: the two scans");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Every head reserve is read as written, by a reader that maps the file and
/// by one that copies ranges out of it: one the writer rounded, and one an
/// earlier release's did not.
#[test]
fn a_head_reserve_of_any_length_reads_back() {
    struct Ranges(Vec<u8>);
    impl supdb::Bytes for Ranges {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
            dst.copy_from_slice(&self.0[off as usize..off as usize + dst.len()]);
            Ok(())
        }
    }
    let path = common::scratch("reserve-any").join("seg.sup");
    let value = vec![7u8; 1000];
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    fn sparse_reads<B: supdb::Bytes>(sparse: &SparseBlob<B>, what: &str) {
        let mut walked = 0;
        sparse
            .dictionary_walk(b"", None, |k, exts, tail| {
                let want: &[u8] = if walked % 2 == 0 {
                    &[7; 1000]
                } else {
                    b"short"
                };
                assert_eq!(k, format!("key-{walked:05}").as_bytes(), "{what}, sparse");
                let mut got = Vec::new();
                sparse
                    .read_exts(exts, tail, vf(&mut |v| got.push(v.to_vec())))
                    .unwrap();
                assert_eq!(got, [want], "{what}: key {walked}, sparse");
                walked += 1;
                true
            })
            .unwrap();
        assert_eq!(walked, 50, "{what}, sparse");
    }
    for reserve in (1..=8).chain([10_001]) {
        for rounded in [true, false] {
            let _ = std::fs::remove_file(&path);
            let mut w = SegmentWriter::create(&path, &opts()).expect("create");
            w.set_inline_max(256);
            if rounded {
                w.set_head_reserve(reserve);
                w.set_head_reserve(reserve);
            } else {
                w.set_head_reserve_unrounded(reserve);
            }
            for k in 0..50 {
                w.begin(&key(k)).unwrap();
                // One in a block, one inline.
                w.value(if k % 2 == 0 { &value } else { b"short" });
                if rounded {
                    w.set_head_reserve(reserve);
                }
                w.end().unwrap();
            }
            w.finish(1)
                .expect("the reserve set again is the one there was");
            let what = format!("reserve {reserve}, rounded {rounded}");
            let blob = open(&path);
            assert_eq!(
                blob.index_offset().is_multiple_of(8),
                rounded || reserve.is_multiple_of(8),
                "{what}"
            );
            let mut scanned = 0;
            for k in 0..50 {
                let want: &[u8] = if k % 2 == 0 { &value } else { b"short" };
                let mut got = Vec::new();
                blob.read_all(&key(k), vf(&mut |v| got.push(v.to_vec())))
                    .unwrap();
                assert_eq!(got, [want], "{what}: key {k}");
                got.clear();
                assert_eq!(blob.count(&key(k)).unwrap(), 1, "{what}: key {k}");
                assert!(blob.lookup(&key(k)).is_some(), "{what}: key {k}");
            }
            blob.scan(b"", usize::MAX, kv(&mut |_, _| scanned += 1))
                .unwrap();
            assert_eq!(scanned, 50, "{what}");
            let copies = Ranges(std::fs::read(&path).unwrap());
            sparse_reads(&SparseBlob::open(copies).unwrap(), &what);
            let lends = unsafe { MmapBytes::open(&path) }.unwrap();
            sparse_reads(&SparseBlob::open(lends).unwrap(), &what);
        }
    }
}

/// The values two keys have in common, whatever order they were put in and
/// whatever their widths: little-endian integers in value order, which do not
/// ascend as bytes, inline and in blocks, over a mapping and a copy.
#[test]
fn an_intersection_of_values_in_any_order_is_theirs() {
    let path = common::scratch("intersect-any").join("seg.sup");
    type Values = Vec<Vec<u8>>;
    let le4 = |step: usize| -> Values {
        (0u32..3000)
            .step_by(step)
            .map(|i| i.to_le_bytes().to_vec())
            .collect()
    };
    let le8 = |step: usize| -> Values {
        (0u64..3000)
            .step_by(step)
            .map(|i| i.to_le_bytes().to_vec())
            .collect()
    };
    let le3 = |step: usize| -> Values {
        (0u32..3000)
            .step_by(step)
            .map(|i| i.to_le_bytes()[..3].to_vec())
            .collect()
    };
    let words = |w: &[&str]| -> Values { w.iter().map(|w| w.as_bytes().to_vec()).collect() };
    for (what, width, a, b, common) in [
        ("four", 4, le4(3), le4(5), 200),
        ("eight", 8, le8(3), le8(5), 200),
        ("three", 3, le3(3), le3(5), 200),
        (
            "one side out of order",
            4,
            words(&["bbbb", "aaaa"]),
            words(&["aaaa", "bbbb"]),
            2,
        ),
        // Two values a run in blocks: each run ascends, and the next starts
        // below where it ended.
        (
            "runs out of order",
            4,
            words(&["aaaa", "cccc", "bbbb", "dddd"]),
            words(&["aaaa", "bbbb", "cccc", "dddd"]),
            4,
        ),
        (
            "mixed widths",
            4,
            words(&["pear", "fig", "apple"]),
            words(&["fig", "date", "apple"]),
            2,
        ),
        (
            "a value held twice",
            4,
            words(&["bbbb", "aaaa", "bbbb"]),
            words(&["bbbb", "bbbb", "bbbb"]),
            2,
        ),
    ] {
        for inline in [0, 60_000] {
            let _ = std::fs::remove_file(&path);
            let mut w = SegmentWriter::create(&path, &opts()).expect("create");
            w.set_inline_max(inline);
            w.set_max_extent(8);
            for (key, values) in [(b"a", &a), (b"b", &b)] {
                w.begin(key).unwrap();
                values.iter().for_each(|v| w.value(v));
                w.end().unwrap();
            }
            w.finish(1).unwrap();
            for (x, y) in [(b"a", b"b"), (b"b", b"a")] {
                let got = open(&path).intersect_fixed(x, y, width).unwrap();
                assert_eq!(got, common, "{what}, inline up to {inline}");
            }
        }
    }
}
