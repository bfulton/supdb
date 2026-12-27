//! A store some of whose pieces are cut at fences a merge has replaced, so
//! that they reach over several partitions (`State::placed`): what every read
//! asks of it, and what it answers.

use super::*;
use std::collections::BTreeMap;

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

struct Straddled {
    db: Db,
    model: Model,
    dir: std::path::PathBuf,
}

impl Straddled {
    fn put(&mut self, k: &[u8], v: &str) {
        self.db.put(k, v.as_bytes());
        self.model.insert(k.to_vec(), vec![v.into()]);
    }

    fn append(&mut self, k: &[u8], v: &str) {
        self.db.append(k, v.as_bytes());
        self.model.entry(k.to_vec()).or_default().push(v.into());
    }

    fn delete(&mut self, k: &[u8]) {
        self.db.delete(k);
        self.model.remove(k);
    }

    fn seal_lands(&mut self) {
        self.db.commit().unwrap();
        self.db.seal().unwrap();
        let db = &mut self.db;
        crate::bytes::wait_for("the seal's landing", || {
            db.commit().unwrap();
            db.frozen_tables() == 0
        });
    }

    fn end(self) {
        self.db.hold_merge_start(false);
        self.db.hold_merge_landing(false);
        drop(self.db);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// So many that a merge's outputs, of a thousand keys at the least, split
/// each partition a quarter of them made.
const KEYS: u32 = 24_000;

/// Partitions, two pieces cut at the fences those had before a merge split
/// them, and a piece cut at the new ones over each, with no merge let begin.
/// The older two hold values and tombstones over values of the partitions'
/// and of each other's, and the newer ones values and tombstones over theirs,
/// at the fences and beside them among the rest.
fn straddled(name: &str, opts: Options) -> Straddled {
    straddled_of(name, opts, key)
}

fn straddled_of(name: &str, opts: Options, key: fn(u32) -> Vec<u8>) -> Straddled {
    let dir = crate::scratch::path(&format!("strad-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        partition_bytes: Some(64 << 10),
        seal_bytes: 64 << 20,
        l0_trigger: 1,
        merge_plan_idle: false,
        direct_ingest: false,
        ..opts
    };
    let db = Db::create(&dir, opts).unwrap();
    let model = Model::new();
    let mut s = Straddled { db, model, dir };
    for i in (0..KEYS).step_by(4) {
        s.put(&key(i), &format!("base-{i:060}"));
    }
    s.db.commit().unwrap();
    s.db.flush().unwrap();
    s.db.settle().unwrap();
    let before = s.db.levels().0;
    // The merge that splits them, held before it reads.
    s.db.hold_merge_start(true);
    for i in 0..KEYS {
        s.append(&key(i), &format!("split-{i:060}"));
    }
    s.seal_lands();
    let db = &s.db;
    crate::bytes::wait_for("the merge its landing plans", || {
        db.stats().merges_in_flight > 0
    });
    // Two seals cut at the fences that stand, which it will replace.
    for round in 0..2 {
        for i in (round..KEYS).step_by(3) {
            match i % 5 {
                0 => s.delete(&key(i)),
                1 => s.put(&key(i), &format!("old-{round}-{i}")),
                _ => s.append(&key(i), &format!("old-{round}-{i}")),
            }
        }
        s.seal_lands();
    }
    // It lands, and none after it begins.
    let landed = s.db.seal_waits().merges;
    s.db.hold_merge_landing(true);
    s.db.hold_merge_start(false);
    let db = &s.db;
    crate::bytes::wait_for("the merge at its landing", || {
        db.shared.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_WAITING != 0
    });
    s.db.hold_merge_start(true);
    s.db.hold_merge_landing(false);
    let db = &mut s.db;
    crate::bytes::wait_for("the merge's landing", || {
        db.commit().unwrap();
        db.seal_waits().merges > landed && db.levels().0 > before
    });
    for i in (0..KEYS).step_by(7) {
        match i % 4 {
            0 => s.delete(&key(i)),
            1 => s.put(&key(i), &format!("new-{i}")),
            _ => s.append(&key(i), &format!("new-{i}")),
        }
    }
    // Each fence, and the keys on both sides of it.
    for (at, lo) in fences(&s.db).into_iter().enumerate() {
        match at % 3 {
            0 => s.delete(&lo),
            1 => s.append(&lo, "at the fence"),
            _ => {}
        }
    }
    s.seal_lands();
    let (parts, pieces) = s.db.levels();
    assert!(
        parts > before && pieces > parts,
        "premise: {parts} {pieces}"
    );
    assert!(
        !s.db.pieces_aligned(),
        "premise: pieces over two partitions"
    );
    s
}

/// The partitions' lower fences but the first, which is open.
fn fences(db: &Db) -> Vec<Vec<u8>> {
    let los = db.partition_ranges().into_iter().map(|p| p.lo);
    los.filter(|lo| !lo.is_empty()).collect()
}

fn arms() -> Vec<(&'static str, Options)> {
    let plain = || Options {
        zpages: ZPages::Off,
        ..Options::default()
    };
    vec![
        ("forms", plain()),
        (
            "merged",
            Options {
                scan_block_cache: false,
                ..plain()
            },
        ),
        (
            "zpages",
            Options {
                zpages: ZPages::Always,
                ..Options::default()
            },
        ),
    ]
}

/// Every read of a store with pieces over several partitions answers what
/// was written, by point, count and scan, through the writer and a handle:
/// scans from keys inside such a piece, at every fence and beside it, ending
/// there by their limits; and again over a live table.
#[test]
fn a_store_with_pieces_over_two_partitions_reads_what_was_written() {
    for (name, opts) in arms() {
        reads_what_was_written(name, opts);
    }
}

pub(super) fn reads_what_was_written(name: &str, opts: Options) {
    let mut s = straddled(&format!("reads-{name}"), opts);
    for live in [false, true] {
        if live {
            for i in (0..KEYS).step_by(11) {
                match i % 3 {
                    0 => s.delete(&key(i)),
                    _ => s.append(&key(i), &format!("live-{i}")),
                }
            }
            s.db.commit().unwrap();
        }
        let h = s.db.reader().unwrap();
        for r in [&*s.db, &h] {
            holds(r, &s.model, &fences(&s.db), &format!("{name} live {live}"));
        }
        drop(h);
    }
    assert!(!s.db.pieces_aligned(), "premise: as it was");
    s.end();
}

fn holds(r: &Reader, model: &Model, fences: &[Vec<u8>], what: &str) {
    for i in (0..KEYS).step_by(5) {
        let k = key(i);
        let want = model.get(&k).cloned().unwrap_or_default();
        let mut got = Vec::new();
        r.read_all(&k, |v| got.push(v.to_vec())).unwrap();
        assert_eq!(got, want, "{what}: {i}");
        assert_eq!(r.count(&k).unwrap(), want.len() as u64, "{what}: {i}");
    }
    let mut froms: Vec<Vec<u8>> = vec![vec![], key(1), key(KEYS)];
    for f in fences {
        let above = [f.as_slice(), b"\0"].concat();
        let below = model.range(..f.clone()).next_back().unwrap().0.clone();
        froms.extend([f.clone(), above, below]);
    }
    for (at, from) in froms.iter().enumerate() {
        for limit in [1, 2, 3, 200, usize::MAX] {
            if limit == usize::MAX && at % 8 != 0 {
                continue;
            }
            for merged in [false, true] {
                let mut want = model
                    .range(from.clone()..)
                    .take(limit)
                    .flat_map(|(k, vs)| vs.iter().map(move |v| (&k[..], &v[..])));
                let what = || format!("{what}: from {from:?}, {limit}, {merged}");
                let mut got = 0;
                let mut see = |k: &[u8], v: &[u8]| {
                    assert_eq!(Some((k, v)), want.next(), "{}: value {got}", what());
                    got += 1;
                };
                if merged {
                    let _in = r.entered();
                    r.scan_body::<_, true>(from, limit, limit, &mut see)
                        .unwrap();
                } else {
                    r.scan(from, limit, &mut see).unwrap();
                }
                // The walk that counts rests after its bytes, at a key's end.
                let all = got + want.count();
                let upto = match merged && limit == usize::MAX {
                    true => got.max(1000).min(all),
                    false => all,
                };
                assert_eq!(got, upto, "{}", what());
            }
        }
    }
}

/// A read asks the pieces over its key's partition and no other, in their
/// order by age, and a scan of a few keys seeks those alone, where some of
/// the store's pieces are cut at no partition's fences.
#[test]
fn a_read_beside_pieces_over_two_partitions_asks_those_over_its_range() {
    use super::memtable::PIECES_ASKED;
    use crate::ordindex::SEARCHED;
    let opts = Options {
        zpages: ZPages::Off,
        scan_block_cache: false,
        ..Options::default()
    };
    let s = straddled("asks", opts);
    let over = |k: &[u8]| {
        let _in = s.db.r.entered();
        let st = s.db.r.state();
        segment_walks::found_right(st);
        let (parts, l0) = st.segs.split_at(st.parts);
        let p = &parts[st.part_of(k)];
        let met = l0
            .iter()
            .filter(|q| fences_overlap(&q.lo, &q.hi, &p.lo, &p.hi));
        (met.count(), l0.len())
    };
    for i in (0..KEYS).step_by(211) {
        let k = key(i);
        let (met, all) = over(&k);
        assert!(met >= 1 && met * 6 < all, "premise: {met} of {all}");
        let asked = PIECES_ASKED.with(|n| n.get());
        s.db.read_all(&k, |_| ()).unwrap();
        let asked = PIECES_ASKED.with(|n| n.get()) - asked;
        // A read may ask them again where it goes on by another of its ways.
        assert!((1..=3 * met).contains(&asked), "{asked} asked of {met} met");
        let seeks = SEARCHED.with(|n| n.get());
        s.db.scan(&k, 1, |_, _| ()).unwrap();
        let seeks = SEARCHED.with(|n| n.get()) - seeks;
        // The partition's, and each piece's at the key and at the range's end;
        // the range after it, where the key is the last of its own.
        assert!(seeks <= 2 * (2 * met + 3), "{seeks} seeks of {met} met");
    }
    s.end();
}

/// A state's second hold on the pieces that reach over partitions hides none
/// of the segments that end with it from what its freeing is weighed by.
#[test]
fn a_state_with_pieces_over_two_partitions_is_weighed_with_its_segments() {
    let s = straddled("weighed", Options::default());
    s.db.hold_merge_start(false);
    let mut last = {
        let _op = s.db.op();
        let cur = s.db.r.state();
        assert!(!cur.placed.is_empty(), "premise");
        State {
            forms: Reader::forms_for(&cur.segs),
            snap: AtomicPtr::new(std::ptr::null_mut()),
            reader_scans: AtomicU64::new(0),
            forms_at: AtomicUsize::new(FORMS_AT_NONE),
            forms_complete: std::sync::atomic::AtomicBool::new(false),
            scans: AtomicU64::new(0),
            forms_bytes: AtomicUsize::new(0),
            forms_carried: AtomicUsize::new(0),
            segs: cur.segs.clone(),
            mem: cur.mem.clone(),
            frozen: cur.frozen.clone(),
            gen: cur.gen + 1,
            forms_gen: cur.gen + 1,
            lives: cur.lives,
            born: 0,
            replaced: std::sync::Mutex::new(Vec::new()),
            mean_key_bytes: cur.mean_key_bytes,
            data_bytes: cur.data_bytes,
            l0_aligned: cur.l0_aligned,
            parts: cur.parts,
            part_totals: cur.part_totals,
            piece_runs: cur.piece_runs.clone(),
            placed: cur.placed.clone(),
            fence_words: cur.fence_words.clone(),
            segs_tombs: cur.segs_tombs,
            segs_bare: cur.segs_bare,
            parts_scan: cur.parts_scan,
            layout: cur.layout.clone(),
        }
    };
    s.end();
    let all: u64 = last.segs.iter().map(|g| g.file_bytes()).sum();
    let mut room = usize::MAX;
    last.hand_parts(&Freer::default(), &mut room);
    assert_eq!(
        (usize::MAX - room) as u64,
        all,
        "every segment ends with it"
    );
}

/// The pieces over a partition stand by age in its run where the newer of
/// two begins below the older, and not by where they begin: a read takes
/// the later of its sources for the newer.
#[test]
fn a_newer_piece_that_begins_below_an_older_one_stands_after_it() {
    let s = straddled("aged", Options::default());
    s.db.hold_merge_start(false);
    let (mut segs, np) = {
        let _op = s.db.op();
        let cur = s.db.r.state();
        (cur.segs.clone(), cur.parts)
    };
    s.end();
    let fence = |p: &Seg| (p.lo.clone(), p.hi.clone());
    let (first, second) = (fence(&segs[0]), fence(&segs[1]));
    let newest = segs[np..].iter().map(|p| p.seq).max().unwrap();
    // One over the second partition alone, and a newer one over both.
    segs.truncate(np + 2);
    let made = [(second.clone(), newest), ((first.0, second.1), newest + 1)];
    for (seg, ((lo, hi), seq)) in segs[np..].iter_mut().zip(made) {
        let seg = std::sync::Arc::get_mut(seg).expect("the store's end left one");
        (seg.lo, seg.hi, seg.seq) = (lo, hi, seq);
    }
    segs[np..].reverse();
    assert!(!sort_segs(&mut segs), "premise: one is aligned to none");
    let (_, runs, placed, _) = State::placing(&segs, false);
    let run = &placed[runs[1].0 as usize..runs[1].1 as usize];
    let ages: Vec<u64> = run.iter().map(|p| p.seq).collect();
    assert_eq!(ages, [newest, newest + 1], "oldest first");
    assert!(run[1].lo < run[0].lo, "premise: the newer begins below");
}

/// Keys no head tells apart from the five hundred of their group, and of two
/// lengths: a search among them asks the records.
fn tied(k: u32) -> Vec<u8> {
    let long = if k % 500 == 7 { "x" } else { "" };
    format!("{:02}-of-a-group-{:03}{long}", k / 500, k % 500).into_bytes()
}

/// A scan over a piece that reaches past its range, a record of which just
/// below the range's end does not read, is refused or whole, whichever
/// record it is and wherever the scan ends: never one that lacks what the
/// piece holds between that record and the end.
#[test]
fn a_lost_record_below_a_range_end_is_no_end_of_the_piece() {
    use std::os::unix::fs::FileExt;
    let opts = Options {
        zpages: ZPages::Off,
        scan_block_cache: false,
        one_file: false,
        key_check: KeyCheck::Never,
        ..Options::default()
    };
    let s = straddled_of("lost", opts, tied);
    let (mut refused, mut whole) = (0, 0);
    let all = fences(&s.db);
    for fence in all.iter().step_by(all.len() / 4) {
        // The oldest piece on both sides of the fence.
        let (seg, end) = {
            let _in = s.db.r.entered();
            let st = s.db.r.state();
            let on_both = |q: &&std::sync::Arc<Seg>| q.lo < *fence && q.may_reach(fence);
            let Some(q) = st.segs[st.parts..].iter().find(on_both) else {
                continue;
            };
            (q.clone(), q.raw().seek(fence))
        };
        let path = s.dir.join(&seg.name);
        let bytes = std::fs::read(&path).unwrap();
        let dir = directory(&bytes);
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        for lost in end - 6..end {
            let slot = dir + 4 * lost;
            let gone = 0xffff_fff0u32.to_le_bytes();
            file.write_all_at(&gone, slot as u64).unwrap();
            assert!(seg.raw().key_at(lost).is_none(), "premise: it is lost");
            let below = s.model.range(..fence.clone()).rev().take(12);
            let froms: Vec<Vec<u8>> = below.map(|(k, _)| k.clone()).collect();
            for from in &froms {
                for limit in 1..14 {
                    let want: Vec<(Vec<u8>, Vec<u8>)> = s
                        .model
                        .range(from.clone()..)
                        .take(limit)
                        .flat_map(|(k, vs)| vs.iter().map(|v| (k.clone(), v.clone())))
                        .collect();
                    let mut got = Vec::new();
                    match s
                        .db
                        .scan(from, limit, |k, v| got.push((k.to_vec(), v.to_vec())))
                    {
                        Ok(_) => {
                            assert!(got == want, "rank {lost} of {end} lost, {from:?}, {limit}");
                            whole += 1;
                        }
                        Err(_) => refused += 1,
                    }
                }
            }
            file.write_all_at(&bytes[slot..slot + 4], slot as u64)
                .unwrap();
        }
    }
    assert!(refused > 100 && whole > 100, "premise: {refused}, {whole}");
    s.end();
}

/// Where the key section's directory lies in a segment's file
/// (`docs/layout.md`).
fn directory(bytes: &[u8]) -> usize {
    let word = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap()) as usize;
    word(24) + word(word(24) + 80)
}
