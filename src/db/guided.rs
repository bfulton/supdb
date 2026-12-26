//! The parsers no public function reaches alone, for the fuzzers under
//! `fuzz/`: compiled under `supdb_guided` and nowhere else, where every
//! checksum of the engine matches.
use super::zlz4::{self, FlatIsa};
use super::zpages::{self, Dec, FenceEntry, GroupBuf};

/// LZ4's block format read a byte at a time: what a decoder answers over
/// `src` with `room` bytes to write in.
fn reference(src: &[u8], room: usize) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    loop {
        let t = *src.get(i)?;
        i += 1;
        let mut l = usize::from(t >> 4);
        if l == 15 {
            loop {
                let b = *src.get(i)?;
                i += 1;
                l += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        let lit = src.get(i..i + l)?;
        i += l;
        if out.len() + l > room {
            return None;
        }
        out.extend_from_slice(lit);
        if i == src.len() {
            return Some(out);
        }
        let off = usize::from(u16::from_le_bytes(src.get(i..i + 2)?.try_into().unwrap()));
        i += 2;
        if off == 0 || off > out.len() {
            return None;
        }
        let mut m = usize::from(t & 15);
        if m == 15 {
            loop {
                let b = *src.get(i)?;
                i += 1;
                m += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        m += 4;
        if out.len() + m > room {
            return None;
        }
        for _ in 0..m {
            out.push(out[out.len() - off]);
        }
    }
}

/// Every decoder of the engine's over one block, in buffers of the exact
/// size, against the reference.
pub fn lz4(d: &[u8]) {
    if d.len() < 4 {
        return;
    }
    let room = usize::from(u16::from_le_bytes([d[0], d[1]])) % 9000;
    let pad = usize::from(d[2]) % 80;
    let step = 1 + usize::from(d[3]) * 7;
    let block = &d[4..];
    let mut src = block.to_vec();
    src.extend((0..pad).map(|i| (i as u8).wrapping_mul(37) ^ d[3]));
    let src = src.into_boxed_slice();
    let want = reference(block, room);
    for slack in [0, zlz4::DECODE_SLACK, zlz4::FLAT_SLACK] {
        for isa in [
            None,
            Some(FlatIsa::Base),
            Some(FlatIsa::Avx2),
            Some(FlatIsa::Avx512),
        ] {
            let mut dst = vec![0xeeu8; room + slack].into_boxed_slice();
            let n = match isa {
                None => zlz4::decompress_in(&src, block.len(), &mut dst),
                Some(isa) => zlz4::decompress_in_flat_on(isa, &src, block.len(), &mut dst),
            };
            let got = n.ok().filter(|&n| n <= room).map(|n| dst[..n].to_vec());
            assert_eq!(got, want, "whole, slack {slack}, {isa:?}");
            let mut dst = vec![0xeeu8; room + slack].into_boxed_slice();
            let mut st = zlz4::Part::default();
            let mut stop = 0;
            let mut turns = 0usize;
            let ok = loop {
                let r = match isa {
                    None => zlz4::decompress_more(&src, block.len(), &mut dst, &mut st, stop),
                    Some(isa) => zlz4::decompress_more_flat_on(
                        isa,
                        &src,
                        block.len(),
                        &mut dst,
                        &mut st,
                        stop,
                    ),
                };
                if r.is_err() {
                    break false;
                }
                if st.done {
                    break true;
                }
                turns += 1;
                assert!(turns < 1 << 20, "a decode by parts does not end");
                stop = st.op + step;
            };
            let got = (ok && st.op <= room).then(|| dst[..st.op].to_vec());
            assert_eq!(got, want, "by parts, slack {slack}, {isa:?}");
        }
    }
}

fn records(group: &[u8], count: usize) -> Option<Vec<(Vec<u8>, usize, usize)>> {
    let mut at = 0;
    let mut out = Vec::new();
    for _ in 0..count {
        let (k, _, _, n) = crate::flatindex::parse_record(group, at)?;
        out.push((k.to_vec(), at, n));
        at += n;
    }
    Some(out)
}

/// A page of the compact form with its checksum made to match: held to what
/// a first decode checks, and where it passes, read in every way a reader
/// reads a page that has.
pub fn page(d: &[u8]) {
    const Z: usize = zpages::ZPAGE;
    let mut page = vec![0u8; Z].into_boxed_slice();
    let n = d.len().min(Z);
    page[..n].copy_from_slice(&d[..n]);
    let crc = zpages::page_crc((&*page).try_into().expect("a page"), 0);
    page[zpages::P_CRC..zpages::P_CRC + 4].copy_from_slice(&crc.to_le_bytes());
    let _ = zpages::page_view(&page).map(|_| ());
    trusted(&page);
    let Ok(view) = zpages::parse_page(&page, 0) else {
        return;
    };
    let decs = [
        Dec::of(false, false),
        Dec::of(true, false),
        Dec::of(true, true),
        Dec::of(true, true).with_slack(true),
        Dec::of(true, false).with_slack(true),
    ];
    let mut groups: Vec<Option<Vec<u8>>> = Vec::new();
    for j in 0..view.groups() {
        let all: Vec<_> = decs
            .iter()
            .map(|&dec| {
                let mut buf = GroupBuf::new();
                zpages::decode_group_with(&view, j, &mut buf, dec)
                    .ok()
                    .map(|b| b.to_vec())
            })
            .collect();
        for a in &all[2..] {
            assert_eq!(a, &all[1], "the engine's decoders differ over group {j}");
        }
        if let (Some(a), Some(b)) = (&all[0], &all[1]) {
            assert_eq!(a, b, "the two decoders differ over group {j}");
        }
        groups.push(all.into_iter().nth(1).unwrap());
    }
    let Some(Some(g0)) = groups.first() else {
        return;
    };
    let Some((first, _, _, _)) = crate::flatindex::parse_record(g0, 0) else {
        return;
    };
    let first = first.to_vec();
    let entry = FenceEntry {
        index: 0,
        first_rank: view.header.first_rank,
        count: u32::from(view.header.count),
        page: 0,
        key: &first,
    };
    let mut buf = GroupBuf::new();
    if zpages::verify_page_with(&page, 0, &entry, &mut buf, true).is_err() {
        return;
    }
    // A page every check has passed: each way to find a key answers as the
    // records say.
    let view = zpages::view_trusted(&page).expect("a verified page has a view");
    for (j, whole) in groups.iter().enumerate().take(view.groups()) {
        let g = view.group(j).unwrap();
        let whole = whole.as_ref().expect("a verified group decodes");
        let recs = records(whole, usize::from(g.count)).expect("a verified group's records");
        let mut probes: Vec<Vec<u8>> = vec![Vec::new(), vec![0xff; 40]];
        for (k, _, _) in recs.iter().take(24) {
            probes.push(k.clone());
            let mut b = k.clone();
            b.push(0);
            probes.push(b);
            if let Some(last) = k.last() {
                let mut b = k.clone();
                *b.last_mut().unwrap() = last.wrapping_sub(1);
                probes.push(b);
            }
        }
        for k in &probes {
            let want = recs.iter().position(|r| r.0.as_slice() >= k.as_slice());
            let found = want.is_some_and(|i| &recs[i].0 == k);
            let p = zpages::group_seek(whole, recs.len(), k).expect("a verified group is searched");
            assert_eq!(
                (p.index, p.found),
                (want.unwrap_or(recs.len()), found),
                "group_seek"
            );
            if g.coded {
                let payload = view.payload(j).unwrap();
                let p = zpages::record_group_seek(payload, recs.len(), k).expect("coded seek");
                assert_eq!(
                    (p.index, p.found),
                    (want.unwrap_or(recs.len()), found),
                    "record_group_seek"
                );
            }
            for dec in &decs[1..] {
                let mut buf = GroupBuf::new();
                match zpages::seek_group_partly_with(&view, j, &mut buf, k, *dec) {
                    Ok(None) => assert!(g.coded || g.stored),
                    Ok(Some(p)) => {
                        let at = found.then(|| recs[want.unwrap()].1);
                        assert_eq!(p.off, at, "seek_group_partly");
                        assert_eq!(&buf.bytes(p.len)[..p.len], &whole[..p.len], "its bytes");
                    }
                    Err(e) => panic!("a verified group is not read by parts: {e:?}"),
                }
            }
        }
        if g.coded {
            let payload = view.payload(j).unwrap();
            zpages::check_coded_group(payload, &view, j, &entry).ok();
            for (i, r) in recs.iter().enumerate() {
                let mut buf = GroupBuf::new();
                let one =
                    zpages::decode_record(payload, recs.len(), i, &mut buf).expect("a record");
                assert_eq!(one, &whole[r.1..r.1 + r.2], "decode_record");
            }
        }
    }
}

/// The reads of a page no check has passed: the views a read of a page
/// verified once takes, over bytes changed since.
fn trusted(page: &[u8]) {
    let Ok(view) = zpages::view_trusted(page) else {
        return;
    };
    for j in 0..view.groups() + 1 {
        let _ = (
            view.key(j),
            view.payload(j),
            view.payload_and_rest(j).map(|r| r.1),
        );
        let Some(g) = view.group(j) else { continue };
        let count = usize::from(g.count);
        for dec in [Dec::of(true, true).with_slack(true), Dec::of(false, false)] {
            let mut buf = GroupBuf::new();
            if let Ok(b) = zpages::decode_group_with(&view, j, &mut buf, dec) {
                let _ = zpages::group_seek(b, count, b"k00042");
            }
            let mut buf = GroupBuf::new();
            let _ = zpages::seek_group_partly_with(&view, j, &mut buf, b"k00042", dec);
        }
        if let (true, Some(p)) = (g.coded, view.payload(j)) {
            let _ = zpages::record_group_seek(p, count, b"k00042");
            let mut buf = GroupBuf::new();
            let _ = zpages::decode_record(p, count, count / 2, &mut buf);
        }
    }
    let _ = view.group_of_key(b"k00042");
    let _ = view.group_of_index(3);
}

/// A manifest slot, and the one-file store's table behind it.
pub fn manifest(d: &[u8]) {
    if let Ok(m) = super::manifest::manifest_parse(d) {
        std::hint::black_box(&m);
    }
    for at in [0usize, 100, 113, 173] {
        if let Some(s) = d.get(at..) {
            let _ = super::onefile::One::section_len(s);
            if let Ok(r) = super::onefile::One::parse(9, s) {
                std::hint::black_box(r.len());
            }
        }
    }
}

/// An ordered index's file, `d` at `path`.
pub fn ordindex(d: &[u8], path: &std::path::Path) {
    let n = d
        .get(8..16)
        .map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()) as usize)
        & 0xffff;
    let Ok(ix) = crate::ordindex::OrdIndex::open_bound(path, n, crate::block::GUIDED_SUM as u32)
    else {
        return;
    };
    let keys: Vec<Vec<u8>> = (0..n).map(|i| format!("k{i:05}").into_bytes()).collect();
    let key_at = |r: usize| keys.get(r).map(|k| k.as_slice());
    for k in [
        &b""[..],
        b"k",
        b"k00000",
        b"k00042",
        b"k00130",
        b"k01299",
        b"zz",
        &[0xff; 30],
    ] {
        let r = ix.seek(k, key_at);
        assert!(r <= n, "a seek past the keys: {r} of {n}");
        let _ = ix.stride_window(k);
        let _ = ix.floor_stride(k);
    }
    let mut b = Vec::new();
    for r in (0..n + 2).step_by(1 + n / 40) {
        let _ = ix.whole_key_at(r, &mut b);
        let _ = ix.whole_key_at(r, &mut b);
        let (mut lo, mut hi) = (Vec::new(), Vec::new());
        let _ = ix.head_bracket(r, &mut lo, &mut hi);
    }
}

/// A form file's resident part with its trailer: the block form's and the
/// stride form's.
pub fn resident(d: &[u8]) {
    if d.len() < zpages::ZTRAILER {
        return;
    }
    let (res, tr) = d.split_at(d.len() - zpages::ZTRAILER);
    if let Ok(t) = zpages::Trailer::decode(tr) {
        if let Ok((mut f, _)) = zpages::ZFence::decode_resident(res, &t) {
            f.index_words();
            for k in [&b""[..], b"k00042", b"k01299", &[0xff; 30]] {
                let a = f.entry_of(k);
                let _ = a.map(|i| f.entry(i, t.nkeys as u32).map(|e| e.count));
            }
        }
    }
    if let Ok(t) = zpages::StrideTrailer::decode(tr) {
        let _ = t.layout();
        let _ = t.expected_file_len();
    }
}
