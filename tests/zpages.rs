//! The z form's layout against the partitions the engine itself writes.
//!
//! The layout reads the records of a segment through its directory. Two
//! writers produce segments, and one of them, the close of a direct run,
//! keeps its commit markers inside the record region, between the batches'
//! records: a reader that took a record's length as the difference of two
//! directory words would read a marker as the end of a record. The unit
//! tests of the module build their segments with the sorted writer, which
//! leaves nothing between records, so this file loads a store through `Db`
//! the way the suite loads and holds the layout to what the engine wrote.
//!
//! It is a test of the crate's own and not one of the module's unit tests
//! because a `Db` is threads, a log and fsyncs, and the unit tests are what
//! the emulated ARM job runs (`cargo test --lib` under qemu-user), which has
//! not been asked to open a store; the native legs run this file.
//!
//! The controller (`ZPages::Auto`) runs on Linux alone and is inert anywhere
//! else, which `auto_degrades_where_it_cannot_run`
//! holds; the tests of what it does, and the helpers they share, are
//! Linux's, as are the ones that read what the kernel's page cache holds.

use std::path::{Path, PathBuf};
use supdb::db::zpages::{
    bind32, decode_group, fill_page, parse_page, verify_page, FenceEntry, Fill, FillScratch,
    GroupBuf, Images, SegImages, ZPAGE,
};
#[cfg(target_os = "linux")]
use supdb::flatindex::Header;
use supdb::flatindex::{record_key, stream_record_as, FlatIndex};
use supdb::{Blob, Bytes, Db, MmapBytes, Options};

mod common;
#[cfg(target_os = "linux")]
use common::cached_pages;
#[cfg(target_os = "linux")]
use common::zpg_mappings;
#[cfg(target_os = "linux")]
use common::Witness;
use common::{kv, vf};

/// A scratch directory (`common::scratch`), with this thread's witness made
/// beside it (`common::witness_here`): each store of this file stands beside
/// a witness made before the store was.
fn scratch(name: &str) -> PathBuf {
    #[cfg(target_os = "linux")]
    common::witness_here(name);
    common::scratch(&format!("zpages-{name}"))
}

/// A fixed xorshift stream: the values written and the shuffle.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// What the layout makes of one segment of the engine's.
struct Segment {
    /// Records, and how many of them are compact.
    records: usize,
    compact: usize,
    /// Bytes of the record region that lie between records.
    gap: usize,
    /// Pages built over the records, and records no page holds.
    pages: usize,
    declined: usize,
}

/// The records of the segment at `path` as images, each held to the bytes
/// the writer's own encoder makes of the record the reader reads back, and
/// the pages `fill_group` builds over them, each decoded and held to its
/// images and to the check a reader's first decode makes.
fn check_segment(path: &Path) -> Segment {
    let src = unsafe { MmapBytes::open(path) }.unwrap();
    let blob = Blob::open(unsafe { MmapBytes::open(path) }.unwrap()).unwrap();
    let off = blob.index_offset();
    let sec = src.slice_at(off, (src.len() - off) as usize).unwrap();
    let idx = FlatIndex::parse(sec).expect("a flat index");
    let (recs, dir) = idx.regions(sec).unwrap();
    let n = blob.keys();
    let images = SegImages::new(recs, dir, n);
    assert_eq!(images.records(), n);
    let (mut compact, mut gap, mut end) = (0usize, 0usize, None::<usize>);
    for r in 0..n {
        let stored = images.image(r);
        let (key, exts, tail) = blob.exts_at_full(r).expect("a record reads back");
        let mut made = Vec::new();
        stream_record_as(&mut made, key, &exts, tail, true)
            .expect("a record the engine read is one it can write");
        assert_eq!(
            stored,
            &made[..],
            "rank {r}: the stored record is the streamed one"
        );
        compact += usize::from(stored[3] & 0x80 != 0);
        let at = idx.record_off(dir, r).expect("a directory word");
        if let Some(e) = end {
            assert!(at >= e, "records ascend with rank in a segment");
            gap += at - e;
        }
        end = Some(at + stored.len());
    }
    let bind = bind32(77, 1, n as u64, 0);
    let (mut s, mut buf) = (FillScratch::new(), GroupBuf::new());
    let (mut rank, mut pages, mut declined) = (0usize, 0usize, 0usize);
    while rank < n {
        let mut page = [0u8; ZPAGE];
        match fill_page(&images, rank, bind, &mut s, &mut page) {
            Fill::Page(g) => {
                let group: Vec<u8> = (rank..rank + g.count)
                    .flat_map(|r| images.image(r).iter().copied())
                    .collect();
                let view = parse_page(&page, bind).expect("a page fill_page built");
                let mut decoded = Vec::new();
                for j in 0..view.groups() {
                    decoded.extend_from_slice(decode_group(&view, j, &mut buf).unwrap());
                }
                assert_eq!(
                    decoded, group,
                    "rank {rank}: the page holds the images, group after group"
                );
                let entry = FenceEntry {
                    index: pages,
                    first_rank: rank as u32,
                    count: g.count as u32,
                    page: pages as u32,
                    key: record_key(images.image(rank), 0).unwrap(),
                };
                assert_eq!(
                    verify_page(&page, bind, &entry, &mut buf).map(|h| usize::from(h.count)),
                    Ok(g.count),
                    "rank {rank}"
                );
                pages += 1;
                rank += g.count;
            }
            Fill::NoPage(_) => {
                declined += 1;
                rank += 1;
            }
            other => panic!("rank {rank} of {n}: {other:?}"),
        }
    }
    Segment {
        records: n,
        compact,
        gap,
        pages,
        declined,
    }
}

#[test]
fn the_images_of_partitions_the_engine_wrote_are_the_streamed_records() {
    for (name, shuffled) in [("ordered", false), ("shuffled", true)] {
        let dir = scratch(name);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let n = 6000usize;
        let mut order: Vec<usize> = (0..n).collect();
        if shuffled {
            for i in (1..n).rev() {
                order.swap(i, rng.below(i + 1));
            }
        }
        let mut db = Db::create(&dir, Options::default()).unwrap();
        for chunk in order.chunks(500) {
            for &i in chunk {
                let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
                db.append(format!("{i:016}").as_bytes(), &v);
            }
            db.commit().unwrap();
        }
        db.flush().unwrap();
        db.close().unwrap();
        let mut segs: Vec<PathBuf> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "sup"))
            .collect();
        segs.sort();
        assert!(!segs.is_empty(), "{name}: the flush left a segment");
        let (mut total, mut between) = (0, 0);
        for p in &segs {
            let seg = check_segment(p);
            eprintln!(
                "{name}: {} holds {} records, {} compact, {} bytes between records, {} pages, {} declined",
                p.file_name().unwrap().to_string_lossy(),
                seg.records,
                seg.compact,
                seg.gap,
                seg.pages,
                seg.declined
            );
            assert_eq!(seg.declined, 0);
            assert_eq!(seg.compact, seg.records, "the suite's records are compact");
            assert!(seg.pages > 0);
            total += seg.records;
            between += seg.gap;
        }
        assert_eq!(total, n);
        // The case this test exists for is a record region with something
        // other than records in it, and whether the engine leaves it there
        // is the engine's: say so when the fixture stops covering it. A
        // direct run's partitions keep a commit marker between batches; the
        // memtable's seal writes the records and nothing else.
        if shuffled {
            assert_eq!(between, 0, "{name}: a sealed memtable has no markers");
        } else {
            assert!(
                between > 0,
                "{name}: the direct run's markers are no longer in the record region, so \
                 this test no longer covers a directory that skips bytes between records"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---- the forced arm ---------------------------------------------------------
//
// A store under `ZPages::Always` and one under `Off`, fed the same operations,
// answer every read and count as a model of the operations does; and the one
// under `Always` answers the partitions' from its form files, which each test
// says by counting: a path only the arm exercises is a path nothing tests.

use std::collections::BTreeMap;
use supdb::db::zpages::{Trailer, ZFence, ZTRAILER};
use supdb::{Reader, ZPages};

/// A key's values, in the order the store hands them.
type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A store forced onto the second form, with the floor lowered so that the
/// partitions a test can afford to write are given form files.
///
/// On the nocache policy, which is the arm's (`supdb-nocachezpages`): a
/// point read, a count and a scan are the form file's own, with no block of
/// the cache's before them. A test that wants the cache says so, as the
/// oracle does (`oracle_opts`).
///
/// Under the stride switch (`common::stride_switch`) every build asks for
/// the stride form as well, before `extra`, so a test about the block form
/// says so by setting `zpages_stride` itself.
fn forced(extra: impl FnOnce(&mut Options)) -> Options {
    let mut o = common::with_stride(Options {
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        scan_block_cache: false,
        one_file: common::one_file_switch(),
        ..Options::default()
    });
    extra(&mut o);
    o
}

fn read_vec(r: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    let n = r.read_all(key, vf(&mut |x| v.push(x.to_vec()))).unwrap();
    assert_eq!(n as usize, v.len(), "the count read_all returns");
    v
}

/// Every key in `keys` read and counted through `r`, as `model` has it.
fn check(r: &Reader, model: &Model, keys: &[Vec<u8>], what: &str) {
    for k in keys {
        let want = model.get(k).cloned().unwrap_or_default();
        assert_eq!(
            read_vec(r, k),
            want,
            "{what}: read of {:?}",
            String::from_utf8_lossy(k)
        );
        assert_eq!(
            r.count(k).unwrap() as usize,
            want.len(),
            "{what}: count of {:?}",
            String::from_utf8_lossy(k)
        );
    }
}

/// As `check`, each key counted before it is read: the first touch of a
/// page that fails its checks is a count in some of a form file's flips and a
/// read in the others, and the two answer a failure by different arms.
fn check_counts_first(r: &Reader, model: &Model, keys: &[Vec<u8>], what: &str) {
    for k in keys {
        let want = model.get(k).cloned().unwrap_or_default();
        assert_eq!(
            r.count(k).unwrap() as usize,
            want.len(),
            "{what}: count of {:?}",
            String::from_utf8_lossy(k)
        );
        assert_eq!(
            read_vec(r, k),
            want,
            "{what}: read of {:?}",
            String::from_utf8_lossy(k)
        );
    }
}

/// Every key the model holds, scanned, is what the model says.
fn check_scan(r: &Reader, model: &Model, what: &str) {
    let mut scanned: Model = BTreeMap::new();
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    let live: Model = model
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(scanned, live, "{what}: the scan");
}

/// The form files in a store's directory, by name.
fn form_files(dir: &Path) -> Vec<PathBuf> {
    // The directory's own, and for a store in one file that is open here
    // the ones its data file keeps, each under the path it would have in a
    // store of files: a name to count and to read by (`common::store_file`)
    // and no file to open, so a test that opens, copies or changes a form
    // file by its path is a test of a store of files (`forced_files`).
    let mut v: Vec<PathBuf> = common::store_names(dir)
        .into_iter()
        .filter(|n| n.starts_with("zpg-"))
        .map(|n| dir.join(n))
        .collect();
    v.sort();
    v
}

/// The form files of the store's segments, as `form_files` lists them
/// less the names it has retired: a retired form file is renamed to a dead
/// name at the landing that retires its segment (`zfile::zpg_dead_name`)
/// and unlinked at the segment work's idle sweep, on its own thread, which
/// no wait for a merge or a build covers. A test that reads every file it
/// lists reads these, or the sweep between its listing and its reads takes
/// a file from under it -- and a dead name read before the sweep is an
/// old partition's form, which no claim about the store's files is about.
#[cfg(target_os = "linux")]
fn live_form_files(dir: &Path) -> Vec<PathBuf> {
    form_files(dir)
        .into_iter()
        .filter(|f| {
            !f.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("zpg-dead-"))
        })
        .collect()
}

/// The keys a form file's fence names, read out of its file by the layout's
/// own decoder.
fn fence_keys(path: &Path) -> Vec<Vec<u8>> {
    let bytes = common::store_file(path);
    let t = Trailer::decode(&bytes[bytes.len() - ZTRAILER..]).unwrap();
    let (fence, _) =
        ZFence::decode_resident(&bytes[t.res_off as usize..bytes.len() - ZTRAILER], &t).unwrap();
    (0..fence.len())
        .map(|i| fence.key(i).unwrap().to_vec())
        .collect()
}

fn apply(model: &mut Model, batch: &mut Vec<(Vec<u8>, Option<Vec<u8>>)>) {
    for (k, v) in batch.drain(..) {
        let e = model.entry(k).or_default();
        match v {
            Some(v) => e.push(v),
            None => e.clear(),
        }
    }
}

const ORACLE_KEYS: usize = 240;

/// `forced`, as a store of files whatever the one-file switch says
/// (`common::one_file_switch`): for a test that finds a store's form files
/// in its directory and opens, copies, changes or maps them by their
/// paths, which a store in one file has none of.
fn forced_files(extra: impl FnOnce(&mut Options)) -> Options {
    forced(|o| {
        o.one_file = false;
        extra(o);
    })
}

/// The oracle's stores, with the block cache on, as the engine's default has
/// it: over partitions of four kilobytes and a seal every eight, the cache's
/// forms are carried from one merge's partitions to the next's all along.
fn oracle_opts(z: bool, inline: bool, raw_tails: bool) -> Options {
    let o = Options {
        zpages: if z { ZPages::Always } else { ZPages::Off },
        zpages_raw_tails: raw_tails,
        scan_block_cache: true,
        zpages_min_bytes: 0,
        seal_bytes: 8 << 10,
        partition_bytes: Some(4 << 10),
        inline_bytes: if inline {
            1 << 16
        } else {
            Options::default().inline_bytes
        },
        l0_trigger: 2,
        ..Options::default()
    };
    // The `z` store asks for the stride form under the stride switch, as
    // `forced` does; the store it is compared with is the raw form's.
    if z {
        common::with_stride(o)
    } else {
        o
    }
}

fn oracle_keys() -> Vec<Vec<u8>> {
    // Past the keys written too: a key nobody wrote is absent.
    (0..ORACLE_KEYS + 20)
        .map(|i| format!("k{i:04}").into_bytes())
        .collect()
}

#[test]
fn the_oracle_holds_with_zpages_forced_on() {
    oracle(true, false);
}

/// The same under the record coding with raw tails, read in place: the
/// merge path's seek into a covered partition (`ZCursor::seek`) sought a
/// group read in place by the walk of its records, which such a group
/// answers no bytes for, failed the page and took the form file out of
/// service at the first scan over pieces -- every key still answered through
/// the raw form, and nothing of it in the tests, whose covered stores under
/// the raw tails had no pieces. The oracle's has them, and counts a fallback
/// and a damaged form file as failures.
#[test]
fn the_oracle_holds_with_the_raw_tails_read_in_place() {
    oracle(true, true);
}

#[test]
fn the_oracle_holds_when_runs_in_blocks_decline_the_partitions() {
    // The same operations at the engine's own inline limit: a key that has
    // collected a few hundred bytes of values has its run in a block, and a
    // partition with one is declined and read raw.
    oracle(false, false);
}

/// The second form's counters over the life of a test whose store is dropped
/// and opened again: what each instance counted, added up, since a counter is
/// an instance's and a failure counted by the one a crash ended is not one the
/// next instance's counters can show.
#[derive(Debug, Default)]
struct Life {
    reads: u64,
    counts: u64,
    /// Reads that went raw because a partition's form file was absent or out of
    /// service.
    rawserves: u64,
    /// Everything that is a failure of the form: a fallback, a refused file,
    /// a failed build, a form file out of service, a page that failed its checks.
    failures: u64,
}

impl Life {
    fn add(&mut self, c: &supdb::db::ZCounts) {
        self.reads += c.reads;
        self.counts += c.counts;
        self.rawserves += c.rawserves;
        self.failures += c.fallbacks
            + c.rejected_damage
            + c.rejected_identity
            + c.build_failed
            + c.damaged
            + c.bad_pages;
    }
}

fn oracle(inline: bool, raw_tails: bool) {
    // Puts, multi-value keys, deletes, seals, merges, promotions and
    // reopens, on a store under `Always` and a store under `Off`, each
    // checked against the model after every settle: through the writer, and
    // through a handle made for the purpose.
    //
    // At the engine's own inline limit the keys of the lowest tenth of the
    // range collect runs that go to blocks and the rest are rewritten as they
    // are written, a value at a time, so that the partitions over the low end
    // are declined and read raw and the ones above them are given form files:
    // a store with both, and merges between them.
    let tag = match (inline, raw_tails) {
        (true, false) => "inline",
        (true, true) => "inline-raw",
        (false, false) => "blocks",
        (false, true) => "blocks-raw",
    };
    let (dz, dr) = (
        scratch(&format!("oracle-z-{tag}")),
        scratch(&format!("oracle-raw-{tag}")),
    );
    let mut z = Db::create(&dz, oracle_opts(true, inline, raw_tails)).unwrap();
    let mut raw = Db::create(&dr, oracle_opts(false, inline, raw_tails)).unwrap();
    let mut model: Model = BTreeMap::new();
    let mut pending: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let mut rng = Rng(0x0AC1E);
    let keys = oracle_keys();
    let (mut life, mut crashes, mut settles) = (Life::default(), 0, 0);
    let both = |z: &mut Db, raw: &mut Db, f: &dyn Fn(&mut Db)| {
        f(z);
        f(raw);
    };
    for step in 0..3000u64 {
        let ix = rng.below(ORACLE_KEYS);
        let key = format!("k{ix:04}").into_bytes();
        let heavy = inline || ix < ORACLE_KEYS / 10;
        if !heavy {
            // The key's value replaced: it never collects a run.
            let v = format!("v{step}").into_bytes();
            both(&mut z, &mut raw, &|d| d.delete(&key));
            pending.push((key.clone(), None));
            both(&mut z, &mut raw, &|d| d.append(&key, &v));
            pending.push((key, Some(v)));
        } else {
            match rng.below(20) {
                0 => {
                    both(&mut z, &mut raw, &|d| d.delete(&key));
                    pending.push((key, None));
                }
                1..=3 => {
                    // A key with several values at once, some of them empty.
                    for j in 0..2 + rng.below(4) {
                        let v = if j == 1 {
                            Vec::new()
                        } else {
                            format!("m{step}.{j}").into_bytes()
                        };
                        both(&mut z, &mut raw, &|d| d.append(&key, &v));
                        pending.push((key.clone(), Some(v)));
                    }
                }
                _ => {
                    let pad = rng.below(80);
                    let v = format!("v{step}-{}", "p".repeat(pad)).into_bytes();
                    both(&mut z, &mut raw, &|d| d.append(&key, &v));
                    pending.push((key, Some(v)));
                }
            }
        }
        match rng.below(100) {
            0..=9 => {
                z.commit().unwrap();
                raw.commit().unwrap();
                apply(&mut model, &mut pending);
            }
            10..=12 => {
                z.commit().unwrap();
                raw.commit().unwrap();
                apply(&mut model, &mut pending);
                z.seal().unwrap();
                raw.seal().unwrap();
            }
            13 if step % 5 == 0 => {
                // A crash: what was not committed vanishes, on both.
                life.add(&z.zpage_counts());
                drop(z);
                drop(raw);
                pending.clear();
                z = Db::open(&dz, oracle_opts(true, inline, raw_tails)).unwrap();
                raw = Db::open(&dr, oracle_opts(false, inline, raw_tails)).unwrap();
                crashes += 1;
                check(&z, &model, &keys, "after a crash");
                check(&raw, &model, &keys, "after a crash, raw");
            }
            _ => {}
        }
        if step % 250 == 249 {
            z.commit().unwrap();
            raw.commit().unwrap();
            apply(&mut model, &mut pending);
            if step % 500 == 499 {
                // A drain: the memtable into partitions, by promotion where
                // the engine can.
                z.flush().unwrap();
                raw.flush().unwrap();
            }
            z.zpages_settle().unwrap();
            raw.settle().unwrap();
            settles += 1;
            check(&z, &model, &keys, "z, writer");
            check(&raw, &model, &keys, "raw, writer");
            let (hz, hr) = (z.reader().unwrap(), raw.reader().unwrap());
            check(&hz, &model, &keys, "z, handle");
            check(&hr, &model, &keys, "raw, handle");
            check_scan(&z, &model, "z");
        }
    }
    z.commit().unwrap();
    raw.commit().unwrap();
    apply(&mut model, &mut pending);
    z.zpages_settle().unwrap();
    raw.settle().unwrap();
    let before = z.zpage_counts();
    check(&z, &model, &keys, "z, at the end");
    check(&raw, &model, &keys, "raw, at the end");
    let snap = z.reader().unwrap();
    snap.snapshot();
    check(&snap, &model, &keys, "z, a snapshot");
    // The path was taken: the partitions' reads and counts were answered
    // from form files, every partition has one, and the store under `Off`
    // never touched the form.
    let c = z.zpage_counts();
    life.add(&c);
    assert!(c.partitions > 2, "the oracle made partitions: {c:?}");
    assert!(crashes > 0 && settles > 8);
    // No instance of the store, the ones a crash ended included, counted a
    // failure of the form.
    assert_eq!(life.failures, 0, "{life:?}");
    assert!(life.reads > 0 && life.counts > 0, "{life:?}");
    // No form file of the block body is counted a stride file, the
    // raw-tailed coding's among them: `ZCounts::stride_files` counts the
    // one kind, and under the raw tails every file here is the other
    // coding of the block body, a kind beside the block coding's. Under
    // the stride switch the `z` store asks for the stride form, and a
    // partition it holds is a stride file by right.
    assert!(
        c.form_files > 0 && (common::stride_switch() || c.stride_files == 0),
        "the block body's files are no stride files: {c:?}"
    );
    if inline {
        assert_eq!(
            c.form_files, c.partitions,
            "every partition has a form file: {c:?}"
        );
        assert_eq!(c.declined_block_backed, 0, "{c:?}");
        assert!(c.reads > before.reads && c.counts > before.counts, "{c:?}");
        // Reads made after a reopen and before the settle that follows it are
        // served raw where a partition has no form file yet; the reads at the
        // end, after the last settle, are not.
        assert_eq!(c.rawserves, before.rawserves, "{c:?}");
    } else {
        // Runs in blocks decline their partitions, and those are read raw
        // and counted; the partitions above them have form files, and answer
        // from them.
        assert!(c.declined_block_backed > 0, "{c:?}");
        assert!(c.rawserves > 0 && life.rawserves > 0, "{c:?}");
        assert!(c.form_files > 0 && c.form_files < c.partitions, "{c:?}");
        assert!(c.reads > before.reads && c.counts > before.counts, "{c:?}");
    }
    // The partitions are counted whichever form the store is in, and so are
    // the bounds a landing leaves the block cache; nothing else is, under
    // `Off`.
    let off = raw.zpage_counts();
    assert!(off.partitions > 0);
    assert_eq!(
        supdb::db::ZCounts {
            partitions: 0,
            land_bounds_left: 0,
            ..off
        },
        Default::default()
    );
    assert!(form_files(&dr).is_empty(), "the store under Off wrote none");
    let _ = std::fs::remove_dir_all(&dz);
    let _ = std::fs::remove_dir_all(&dr);
}

// ---- stores the tests below start from --------------------------------------

/// A value of the suite's shape: a hundred bytes, half a repeated phrase at
/// a phase drawn for each and half entropy.
fn suite_value(rng: &mut Rng) -> Vec<u8> {
    let motif = b"the quick brown fox jumps over the lazy dog 0123456789 ";
    let phase = rng.below(motif.len());
    let mut v: Vec<u8> = (0..50).map(|j| motif[(phase + j) % motif.len()]).collect();
    v.extend((0..50).map(|_| (rng.next() >> 24) as u8));
    v
}

fn spaced_key(i: usize) -> Vec<u8> {
    format!("key-{:08}", i * 3).into_bytes()
}

/// `n` keys of the suite's shape in ascending order, three apart so that
/// there is a key between any two, committed in batches and flushed into
/// partitions, and the model of them.
fn ordered_load(db: &mut Db, n: usize, seed: u64) -> Model {
    let mut rng = Rng(seed);
    let mut model = Model::new();
    for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let (k, v) = (spaced_key(i), suite_value(&mut rng));
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    model
}

/// A store of one partition, forced, loaded, given its form file, and closed:
/// its directory, the model, and the keys of the model.
fn one_partition(name: &str, n: usize, seed: u64) -> (PathBuf, Model, Vec<Vec<u8>>) {
    let dir = scratch(name);
    // A store handed over as its directory, for tests that change its one
    // form file by its path: a store of files.
    let mut db = Db::create(&dir, forced_files(|_| {})).unwrap();
    let model = ordered_load(&mut db, n, seed);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.partitions, c.form_files, c.builds), (1, 1, 1), "{c:?}");
    db.close().unwrap();
    let keys = model.keys().cloned().collect();
    (dir, model, keys)
}

fn copy_dir(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.file_type().unwrap().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// Keys around `k`: it, one byte either side of it, a proper prefix of it,
/// and two keys that extend it.
fn around(k: &[u8]) -> Vec<Vec<u8>> {
    let mut v = vec![
        k.to_vec(),
        [k, &[0u8][..]].concat(),
        [k, &[0xffu8][..]].concat(),
    ];
    if let Some((&last, head)) = k.split_last() {
        v.push(head.to_vec());
        v.push([head, &[last.wrapping_sub(1)][..]].concat());
        v.push([head, &[last.wrapping_add(1)][..]].concat());
    }
    v
}

#[test]
fn absent_keys_are_absent_through_the_form_file() {
    // Below the first key, above the last, between two records, one byte
    // either side of every fence key, a proper prefix of one, and a key
    // longer than a fence key that it extends: each answers as the model
    // does, from a partition that holds a form file.
    let dir = scratch("absent");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let n = 6000;
    let model = ordered_load(&mut db, n, 0xAB5E);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 3 && c.form_files == c.partitions, "{c:?}");
    let mut probes: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"\x00".to_vec(),
        b"a".to_vec(),
        b"key".to_vec(),
        b"key-".to_vec(),
        b"key-0".to_vec(),
        b"zzz".to_vec(),
        b"\xff\xff".to_vec(),
        format!("key-{:08}", n * 3).into_bytes(),
        format!("key-{:08}", n * 3 + 1).into_bytes(),
    ];
    for f in form_files(&dir) {
        for fk in fence_keys(&f) {
            probes.extend(around(&fk));
        }
    }
    for i in (0..n).step_by(37) {
        let k = spaced_key(i);
        probes.extend([[k.clone(), b"x".to_vec()].concat()]);
        probes.push(format!("key-{:08}", i * 3 + 1).into_bytes());
        probes.push(format!("key-{:08}", i * 3 + 2).into_bytes());
    }
    let absent = probes.iter().filter(|p| !model.contains_key(*p)).count();
    assert!(
        absent > probes.len() / 2 && absent < probes.len(),
        "present and absent both"
    );
    let before = db.zpage_counts();
    check(&db, &model, &probes, "absent keys");
    let after = db.zpage_counts();
    assert_eq!(after.reads - before.reads, probes.len() as u64, "{after:?}");
    assert_eq!(after.counts - before.counts, probes.len() as u64);
    assert_eq!(after.rawserves + after.fallbacks, 0);
    // The store reads the fence keys it was given: one more form file than
    // pages of one is not a fence.
    assert!(form_files(&dir).len() as u64 == c.form_files);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A handle read as its thread ends, by a local that outlived the buffers
/// the form's groups decode into, answers from the form.
#[test]
fn a_read_at_its_threads_end_answers_through_the_form_file() {
    let test = "a_read_at_its_threads_end_answers_through_the_form_file";
    common::a_read_at_the_threads_end(test, || {
        let mut db = Db::create(&scratch("at-exit"), forced(|_| {})).unwrap();
        let model = ordered_load(&mut db, 4000, 0x4AA);
        db.zpages_settle().unwrap();
        let r = db.reader().unwrap();
        // One key before the end, which makes the thread's buffers, and
        // every key at it.
        let first = std::sync::atomic::AtomicBool::new(true);
        Box::new(move || {
            let n = if first.swap(false, std::sync::atomic::Ordering::Relaxed) {
                1
            } else {
                model.len()
            };
            let was = db.zpage_counts().reads;
            model.iter().take(n).all(|(k, v)| read_vec(&r, k) == *v)
                && db.zpage_counts().reads > was
        })
    });
}

#[test]
fn the_filter_asked_ahead_turns_away_what_the_filter_asked_first_does() {
    // Asked ahead of the fence (`Options::zpages_filter_ahead`), the
    // filter turns away the same absent keys as the filter asked first,
    // so every answer and every decode is the same; without a filter
    // (`Options::zpages_point_filter` off) every answer is the same and
    // the absent keys in range are found absent at their page, which
    // decodes. The decode counts hold the order change to asking the
    // filter at all: a path that skipped it would decode as the third does.
    let n = 6000;
    let mut decodes = Vec::new();
    for (name, filter, ahead) in [
        ("first", true, false),
        ("ahead", true, true),
        ("none", false, false),
    ] {
        let dir = scratch(&format!("filter-{name}"));
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.partition_bytes = Some(160 << 10);
                o.zpages_point_filter = filter;
                o.zpages_filter_ahead = ahead;
                // One seed for the three stores, whose filters turn the
                // same absent keys away only where they are one filter.
                o.hash_seed = Some([1, 2]);
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, n, 0xF17E);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.partitions >= 3 && c.form_files == c.partitions, "{c:?}");
        // The absent keys first, one a group (fifty records apart, a
        // group holds about fourteen), so none is answered from a group a
        // read before it put in the memo; then the present keys.
        let mut absent: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"a".to_vec(),
            b"zzz".to_vec(),
            format!("key-{:08}", n * 3 + 1).into_bytes(),
        ];
        absent.extend(
            (0..n)
                .step_by(50)
                .map(|i| format!("key-{:08}", i * 3 + 1).into_bytes()),
        );
        assert!(absent.iter().all(|k| !model.contains_key(k)));
        let present: Vec<Vec<u8>> = (25..n).step_by(50).map(spaced_key).collect();
        let before = db.zpage_counts();
        check(&db, &model, &absent, name);
        let after = db.zpage_counts();
        decodes.push(after.decodes - before.decodes);
        check(&db, &model, &present, name);
        let after = db.zpage_counts();
        assert_eq!(after.rawserves + after.fallbacks, 0, "{name}: {after:?}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert_eq!(
        decodes[0], decodes[1],
        "{decodes:?}: the same keys turned away"
    );
    assert!(
        decodes[2] > decodes[0],
        "{decodes:?}: the filter turns keys away"
    );
}

#[test]
fn a_run_of_every_shape_reads_the_same() {
    // One value, two, seventeen, two hundred and fifteen hundred; a fixed
    // width and a prefixed run; zero-length values; a key deleted, and a key
    // deleted and written again. All inline, so the partition is given its
    // form file; the same operations on a store under `Off` and the model.
    let build = |z: bool, name: &str| -> (Db, PathBuf) {
        let dir = scratch(name);
        let mut o = forced(|o| o.inline_bytes = 1 << 16);
        if !z {
            o.zpages = ZPages::Off;
        }
        (Db::create(&dir, o).unwrap(), dir)
    };
    let (mut z, dz) = build(true, "shapes-z");
    let (mut raw, dr) = build(false, "shapes-raw");
    let mut model = Model::new();
    let mut rng = Rng(0x5A9E5);
    let mut put = |z: &mut Db, raw: &mut Db, k: &[u8], v: &[u8]| {
        z.append(k, v);
        raw.append(k, v);
        model.entry(k.to_vec()).or_default().push(v.to_vec());
    };
    for n in [1usize, 2, 17, 200, 1500] {
        for i in 0..n {
            put(
                &mut z,
                &mut raw,
                format!("fixed-{n:04}").as_bytes(),
                &[(i % 3) as u8, 0, 0, 7],
            );
            put(
                &mut z,
                &mut raw,
                format!("varied-{n:04}").as_bytes(),
                &vec![b'a' + (i % 3) as u8; i % 7],
            );
        }
    }
    for _ in 0..5 {
        put(&mut z, &mut raw, b"zeros", b"");
    }
    put(&mut z, &mut raw, b"zero", b"");
    for i in 0..400 {
        let v = suite_value(&mut rng);
        put(&mut z, &mut raw, format!("suite-{i:05}").as_bytes(), &v);
    }
    put(&mut z, &mut raw, b"gone", b"here once");
    put(&mut z, &mut raw, b"again", b"before the delete");
    z.commit().unwrap();
    raw.commit().unwrap();
    for d in [&mut z, &mut raw] {
        d.delete(b"gone");
        d.delete(b"again");
        d.append(b"again", b"after the delete");
    }
    model.remove(b"gone".as_slice());
    model.insert(b"again".to_vec(), vec![b"after the delete".to_vec()]);
    z.commit().unwrap();
    raw.commit().unwrap();
    z.flush().unwrap();
    raw.flush().unwrap();
    z.zpages_settle().unwrap();
    let c = z.zpage_counts();
    assert!(c.partitions >= 1 && c.form_files == c.partitions, "{c:?}");
    let mut keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    keys.extend([b"gone".to_vec(), b"nothing".to_vec(), b"zeros2".to_vec()]);
    check(&z, &model, &keys, "z");
    check(&raw, &model, &keys, "raw");
    check(&z.reader().unwrap(), &model, &keys, "z, a handle");
    // And through the scan, which walks every shape's record out of its
    // group and reads its run as the point read does.
    check_scan(&z, &model, "z, the scan");
    check_scan(&z.reader().unwrap(), &model, "z, a handle's scan");
    check_scan(&raw, &model, "raw, the scan");
    let after = z.zpage_counts();
    assert!(after.reads >= keys.len() as u64 * 2 && after.counts >= keys.len() as u64 * 2);
    assert_eq!(after.fallbacks + after.rawserves, 0, "{after:?}");
    assert_eq!(raw.zpage_counts().reads + raw.zpage_counts().counts, 0);
    // A run of fifteen hundred values is read whole.
    assert_eq!(read_vec(&z, b"fixed-1500").len(), 1500);
    let _ = std::fs::remove_dir_all(&dz);
    let _ = std::fs::remove_dir_all(&dr);
}

#[test]
fn a_direct_runs_segment_with_markers_inside_its_records_has_a_form_file() {
    // An ordered load closes into a partition whose record region keeps the
    // commit markers of its batches between records. A build that took a
    // record's length as the difference of two directory words would read a
    // marker as a record, and fail the page it is in.
    let dir = scratch("markers");
    let mut db = Db::create(&dir, forced(|_| {})).unwrap();
    let model = ordered_load(&mut db, 9000, 0x3A7);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 1 && c.form_files == c.partitions, "{c:?}");
    assert_eq!(
        c.build_failed + c.declined_unplaceable + c.declined_oversize,
        0,
        "{c:?}"
    );
    let mut markers = 0;
    for p in common::store_paths(&dir) {
        if p.extension().is_some_and(|x| x == "sup") {
            markers += check_segment(&p).gap;
        }
    }
    assert!(
        markers > 0,
        "the markers are no longer in the record region: this test no longer \
         covers a directory that skips bytes between records"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let before = db.zpage_counts();
    check(&db, &model, &keys, "markers");
    let after = db.zpage_counts();
    assert_eq!(after.reads - before.reads, keys.len() as u64);
    assert_eq!(after.fallbacks + after.rawserves, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- a form file that is damaged, or is another's ----------------------------------

/// A directory removed when it is dropped.
struct Scrap(PathBuf);

impl Drop for Scrap {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A store opened over a copy of another's directory, which goes when the
/// store does and not before.
struct Opened {
    db: Db,
    /// Declared after the store, so that it is closed before its files go.
    _copy: Scrap,
}

impl std::ops::Deref for Opened {
    type Target = Db;
    fn deref(&self) -> &Db {
        &self.db
    }
}

impl std::ops::DerefMut for Opened {
    fn deref_mut(&mut self) -> &mut Db {
        &mut self.db
    }
}

/// A copy of `dir` opened under `Always`, after `change` has been applied
/// to the copy's form file, with the builds left to the settle: what
/// the open found stands until a settle, where the eager build would
/// replace a refused form file on the segment work's first turn after the
/// open, racing the reads a test makes of what the open left (four runs
/// of twelve beside a build).
fn open_changed(dir: &Path, name: &str, change: impl FnOnce(&Path)) -> Opened {
    let copy = scratch(name);
    copy_dir(dir, &copy);
    let files = form_files(&copy);
    assert_eq!(files.len(), 1);
    change(&files[0]);
    let db = Db::open(&copy, forced(|o| o.zpages_eager = false)).unwrap();
    Opened {
        db,
        _copy: Scrap(copy),
    }
}

/// The keys of a one-partition store that a form file's page `p` holds, and a
/// few from elsewhere: the reads that tell a damaged page from a sound one.
fn keys_of_page(zfile: &Path, p: usize, all: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let fence = fence_keys(zfile);
    let (lo, hi) = (&fence[p], fence.get(p + 1));
    let mut v: Vec<Vec<u8>> = all
        .iter()
        .filter(|k| *k >= lo && hi.is_none_or(|h| *k < h))
        .cloned()
        .collect();
    assert!(!v.is_empty());
    v.extend(all.iter().step_by(41).cloned());
    v
}

#[test]
fn a_flipped_byte_in_a_form_file_is_never_an_answer() {
    // Bytes of the page region, one at a time, in a copy: a flip in a page
    // the attach samples is a refusal and the partition is read raw; a flip
    // in any other is met at the page's first decode, which reads the raw
    // form and counts it, marks the page bad and takes the form file out of
    // service. Either way every read answers as the model does, and the
    // rejection or the fallback is counted.
    let (dir, model, keys) = one_partition("flips-src", 4500, 0xF11B);
    let file = form_files(&dir).remove(0);
    let good = common::store_file(&file);
    let t = Trailer::decode(&good[good.len() - ZTRAILER..]).unwrap();
    let pages = t.n_pages as usize;
    assert!(pages > 40, "{pages} pages");
    let sampled = supdb::db::zpage_samples(pages);
    let work = scratch("flips-work");
    copy_dir(&dir, &work);
    let target = form_files(&work).remove(0);
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&target)
        .unwrap();
    use std::os::unix::fs::FileExt;
    let (mut refused, mut fell_back) = (0, 0);
    for at in (0..pages * ZPAGE).step_by(997) {
        let p = at / ZPAGE;
        f.write_at(&[good[at] ^ 0x40], at as u64).unwrap();
        let db = Db::open(&work, forced(|o| o.zpages_eager = false)).unwrap();
        let probe = keys_of_page(&target, p, &keys);
        // Half the flips are met by a count first and half by a read.
        if (at / 997) % 2 == 1 {
            check_counts_first(&db, &model, &probe, &format!("byte {at}"));
        } else {
            check(&db, &model, &probe, &format!("byte {at}"));
        }
        let c = db.zpage_counts();
        if sampled.contains(&p) {
            assert_eq!(
                (c.rejected_damage, c.form_files, c.reads),
                (1, 0, 0),
                "byte {at}: {c:?}"
            );
            assert_eq!(c.rawserves, 2 * probe.len() as u64, "byte {at}: {c:?}");
            assert!(
                db.zpage_last_reject().starts_with("damage:"),
                "{}",
                db.zpage_last_reject()
            );
            refused += 1;
        } else {
            assert_eq!(
                (c.rejected_damage, c.rejected_identity, c.form_files),
                (0, 0, 1),
                "byte {at}: {c:?}"
            );
            // One read met the page and fell back; the form file is out of
            // service for every read after it. The counts are the reads
            // and the counts of the probe, each of them one of the three.
            assert_eq!(
                (c.fallbacks, c.bad_pages, c.damaged),
                (1, 1, 1),
                "byte {at}: {c:?}"
            );
            assert_eq!(
                c.reads + c.counts + c.fallbacks + c.rawserves,
                2 * probe.len() as u64,
                "every read is served, a fallback or served raw: {c:?}"
            );
            fell_back += 1;
        }
        drop(db);
        f.write_at(&[good[at]], at as u64).unwrap();
    }
    assert!(refused > 3 && fell_back > 20, "{refused} {fell_back}");
    // And the sound file reads from the form file again.
    let db = Db::open(&work, forced(|o| o.zpages_eager = false)).unwrap();
    check(&db, &model, &keys[..300], "restored");
    let c = db.zpage_counts();
    assert_eq!(
        (c.rejected_damage, c.fallbacks, c.rawserves),
        (0, 0, 0),
        "{c:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn a_file_that_is_not_a_form_file_is_refused_and_the_partition_is_read_raw() {
    let (dir, model, keys) = one_partition("notside-src", 3000, 0x6001);
    let size = std::fs::metadata(&form_files(&dir)[0]).unwrap().len();
    type Change = Box<dyn Fn(&Path)>;
    let cases: Vec<(&str, Change)> = vec![
        ("empty", Box::new(|p| std::fs::write(p, b"").unwrap())),
        (
            "zeros",
            Box::new(move |p| std::fs::write(p, vec![0u8; size as usize]).unwrap()),
        ),
        (
            "a page short",
            Box::new(move |p| {
                let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.set_len(size - ZPAGE as u64).unwrap();
            }),
        ),
        (
            "a byte long",
            Box::new(move |p| {
                let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.set_len(size + 1).unwrap();
            }),
        ),
        (
            "text",
            Box::new(|p| std::fs::write(p, vec![b'x'; 8192]).unwrap()),
        ),
    ];
    for (name, change) in &cases {
        let db = open_changed(&dir, &format!("notside-{}", name.replace(' ', "-")), |p| {
            change(p)
        });
        let c = db.zpage_counts();
        assert_eq!(
            (c.rejected_damage, c.rejected_identity, c.form_files),
            (1, 0, 0),
            "{name}: {c:?}"
        );
        check(&db, &model, &keys[..400], name);
        let c = db.zpage_counts();
        assert_eq!((c.reads, c.counts, c.fallbacks), (0, 0, 0), "{name}: {c:?}");
        assert_eq!(
            c.rawserves, 800,
            "{name}: every read of the partition is counted raw"
        );
        // A settle gives the partition the form file it lacks.
        let mut db = db;
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!((c.form_files, c.builds), (1, 1), "{name}: {c:?}");
        check(&db, &model, &keys[..400], name);
        assert_eq!(
            db.zpage_counts().reads,
            400,
            "{name}: served from the new one"
        );
    }
    // No file at all is no rejection.
    let copy = scratch("notside-none");
    copy_dir(&dir, &copy);
    std::fs::remove_file(&form_files(&copy)[0]).unwrap();
    let db = Db::open(&copy, forced(|o| o.zpages_eager = false)).unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.rejected_damage,
            c.rejected_identity,
            c.attached,
            c.form_files
        ),
        (0, 0, 0, 0)
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&copy);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_field_of_the_trailer_wrong_is_refused_and_counted() {
    let (dir, model, keys) = one_partition("trailer-src", 3000, 0x7A11);
    type Edit = Box<dyn Fn(&mut Trailer)>;
    let wrong: Vec<(&str, Edit)> = vec![
        ("n_pages", Box::new(|t| t.n_pages += 1)),
        ("n_entries", Box::new(|t| t.n_entries += 1)),
        ("nkeys", Box::new(|t| t.nkeys += 1)),
        ("res_off", Box::new(|t| t.res_off += ZPAGE as u64)),
        ("res_len", Box::new(|t| t.res_len += 1)),
        ("keys_len", Box::new(|t| t.keys_len += 1)),
        ("filter_off", Box::new(|t| t.filter_off = 64)),
        ("filter_blocks", Box::new(|t| t.filter_blocks = 1)),
        ("res_crc", Box::new(|t| t.res_crc ^= 1)),
        ("filter", Box::new(|t| t.filter = false)),
        ("bloom_sig", Box::new(|t| t.bloom_sig = 5)),
        ("bloom_probes", Box::new(|t| t.bloom_probes = 5)),
        ("bloom_bits_per_key", Box::new(|t| t.bloom_bits_per_key = 5)),
        ("seg_recs_len", Box::new(|t| t.seg_recs_len += 4)),
        ("seg_crc_off", Box::new(|t| t.seg_crc_off += 4)),
        ("seg_key_off", Box::new(|t| t.seg_key_off += 4096)),
        ("seg_hash_cap", Box::new(|t| t.seg_hash_cap *= 2)),
        ("seg_file_len", Box::new(|t| t.seg_file_len += 4096)),
        ("seg_timestamp", Box::new(|t| t.seg_timestamp += 1)),
        ("seg_generation", Box::new(|t| t.seg_generation += 1)),
        ("seg_row_crc", Box::new(|t| t.seg_row_crc ^= 1)),
        ("rec_version", Box::new(|t| t.rec_version += 1)),
        ("rec_magic", Box::new(|t| t.rec_magic ^= 1)),
        ("seg_id", Box::new(|t| t.seg_id += 1)),
        ("seg_end_seq", Box::new(|t| t.seg_end_seq += 1)),
    ];
    let rewrite = |p: &Path, edit: &dyn Fn(&mut Trailer)| {
        let mut bytes = common::store_file(p);
        let at = bytes.len() - ZTRAILER;
        let mut t = Trailer::decode(&bytes[at..]).unwrap();
        edit(&mut t);
        bytes[at..].copy_from_slice(&t.encode());
        std::fs::write(p, bytes).unwrap();
    };
    for (field, edit) in &wrong {
        let mut db = open_changed(&dir, &format!("trailer-{field}"), |p| rewrite(p, edit));
        let c = db.zpage_counts();
        assert_eq!(c.rejected_damage + c.rejected_identity, 1, "{field}: {c:?}");
        assert_eq!((c.form_files, c.attached), (0, 0), "{field}: {c:?}");
        assert!(!db.zpage_last_reject().is_empty(), "{field}");
        check(&db, &model, &keys[..200], field);
        assert_eq!(db.zpage_counts().rawserves, 400, "{field}");
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!((c.form_files, c.builds), (1, 1), "{field}: {c:?}");
    }
    // The field no read depends on is accepted: the decoded bytes a trailer
    // sums for the ratio.
    let harmless: Vec<(&str, Edit)> = vec![("total_ulen", Box::new(|t| t.total_ulen += 1))];
    for (field, edit) in &harmless {
        let db = open_changed(&dir, &format!("trailer-ok-{field}"), |p| rewrite(p, edit));
        let c = db.zpage_counts();
        assert_eq!(
            (c.rejected_damage, c.rejected_identity, c.form_files),
            (0, 0, 1),
            "{field}: {c:?}"
        );
        check(&db, &model, &keys[..200], field);
        assert_eq!(db.zpage_counts().reads, 200, "{field}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_form_file_of_another_segment_is_refused() {
    // Two stores, the same operations, other values: the same names, ids,
    // end sequences and key counts, and different records. One's form file is
    // planted under the other's name, which is what a segment rewritten
    // under the same id and end sequence would meet, and what an id handed
    // out again after a crash would. The file passes its own checks; it is
    // not this segment's.
    let (d1, _, _) = one_partition("other-1", 3000, 0x0111);
    let (d2, m2, k2) = one_partition("other-2", 3000, 0x0222);
    let (f1, f2) = (form_files(&d1).remove(0), form_files(&d2).remove(0));
    assert_eq!(
        f1.file_name(),
        f2.file_name(),
        "the same operations name their segments alike"
    );
    assert_ne!(common::store_file(&f1), common::store_file(&f2));
    let mut db = open_changed(&d2, "other-planted", |p| {
        std::fs::copy(&f1, p).unwrap();
    });
    let c = db.zpage_counts();
    assert_eq!(
        (c.rejected_identity, c.rejected_damage, c.form_files),
        (1, 0, 0),
        "{c:?}"
    );
    let why = db.zpage_last_reject();
    assert!(
        why.starts_with("identity:") && why.contains("checksum row"),
        "{why}"
    );
    // The other store's values are never served: this one's are read, raw.
    check(&db, &m2, &k2[..300], "planted");
    let c = db.zpage_counts();
    assert_eq!((c.reads, c.counts, c.rawserves), (0, 0, 600), "{c:?}");
    // And a settle replaces the stranger with a form file of its own.
    db.zpages_settle().unwrap();
    check(&db, &m2, &k2[..300], "rebuilt");
    let c = db.zpage_counts();
    assert_eq!((c.builds, c.form_files, c.reads), (1, 1, 300), "{c:?}");
    let _ = std::fs::remove_dir_all(&d1);
    let _ = std::fs::remove_dir_all(&d2);
}

#[test]
fn a_form_file_under_another_partitions_name_is_refused() {
    // Two partitions, and the first's form file planted under the second's
    // name: the trailer names the segment it was made from.
    let dir = scratch("swapped");
    let mut db = Db::create(&dir, forced_files(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let model = ordered_load(&mut db, 6000, 0x51AB);
    db.zpages_settle().unwrap();
    assert!(db.zpage_counts().form_files >= 2);
    db.close().unwrap();
    let files = form_files(&dir);
    std::fs::copy(&files[0], &files[1]).unwrap();
    let db = Db::open(&dir, forced_files(|o| o.zpages_eager = false)).unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.rejected_identity, c.rejected_damage), (1, 0), "{c:?}");
    assert_eq!(c.form_files, c.partitions - 1);
    let keys: Vec<Vec<u8>> = model.keys().step_by(7).cloned().collect();
    check(&db, &model, &keys, "swapped");
    let c = db.zpage_counts();
    assert!(c.rawserves > 0 && c.reads > 0, "{c:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- opening, building, declining ---------------------------------------------------

#[test]
fn a_reopened_store_attaches_the_form_files_it_finds_and_off_leaves_them_alone() {
    let (dir, model, keys) = one_partition("reopen", 4000, 0x2E0);
    let file = form_files(&dir).remove(0);
    let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
    // Under `Always`: attached at open, with nothing built, and read from.
    let db = Db::open(&dir, forced(|_| {})).unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.attached, c.builds, c.form_files, c.rejected_damage),
        (1, 0, 1, 0),
        "{c:?}"
    );
    check(&db, &model, &keys[..500], "reopened");
    let c = db.zpage_counts();
    assert_eq!(
        (c.reads, c.counts, c.rawserves, c.fallbacks),
        (500, 500, 0, 0),
        "{c:?}"
    );
    db.close().unwrap();
    // Under `Off`: nothing attached, nothing read, the file untouched.
    let db = Db::open(&dir, off()).unwrap();
    check(&db, &model, &keys[..500], "reopened under Off");
    let c = db.zpage_counts();
    assert_eq!(
        supdb::db::ZCounts { partitions: 0, ..c },
        Default::default(),
        "{c:?}"
    );
    db.close().unwrap();
    assert_eq!(form_files(&dir), vec![file.clone()]);
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), stamp);
    // And a settle on a store that already holds its form files builds none.
    let mut db = Db::open(&dir, forced(|_| {})).unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.builds, c.attached, c.form_files), (0, 1, 1), "{c:?}");
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), stamp);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form file's build in flight at the tests' crash (`Db::crash`) is no
/// longer in the directory when the crash returns. It was: the dead
/// store's builder wrote on under its temp name while the store opened
/// again built the same partition under the same one, and the one reading
/// its own pages back through a mapping of a file the other had just
/// truncated took a bus error, one run of the run log's tests in sixty to a
/// hundred with every store's form forced. Let go as the crash is called,
/// the build has its file named when the crash returns; held at its start
/// it has written nothing, and held at its rename its file stays under
/// the temp name, the two states a crash at either place leaves. The
/// directory then stands as it is, and the store opened again builds the
/// partition's form file itself and reads every key.
#[test]
fn a_build_in_flight_at_a_crash_is_through_or_held_when_the_crash_returns() {
    for (name, at_rename, held, want) in [
        ("crash-build", false, false, (1usize, 0usize)),
        ("crash-build-held", false, true, (0, 0)),
        ("crash-rename-held", true, true, (0, 1)),
    ] {
        let dir = scratch(name);
        let mut db = Db::create(&dir, forced_files(|_| {})).unwrap();
        if at_rename {
            db.hold_zpage_rename(true);
        } else {
            db.hold_zpage_build(true);
        }
        let published = db.manifest_seq();
        let model = ordered_load(&mut db, 3000, 0xC4A5);
        common::wait_for(&format!("{name}: the build reaching its hold"), || {
            db.zpage_build_waiting()
        });
        // The load's flush is answered at its seal's readable landing
        // (`Options::drain_answers_readable`), ahead of the manifest that
        // names the partition, and the build starts at that landing too. A
        // crash inside the window leaves the run under its temp name, which
        // the open makes a piece: no partition and no form file, one run in
        // twenty here and every run with the seal held short of durable.
        // This test is of a build over a partition the manifest names.
        common::wait_past(
            &format!("{name}: the drain's manifest published"),
            published,
            || db.manifest_seq(),
        );
        if !held {
            db.hold_zpage_build(false);
        }
        db.crash();
        let listed = || -> Vec<(String, u64)> {
            let mut v: Vec<(String, u64)> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        e.metadata().unwrap().len(),
                    )
                })
                .collect();
            v.sort();
            v
        };
        let left = listed();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            listed(),
            left,
            "{name}: the directory moved after the crash returned"
        );
        let ends = |with: &str| left.iter().filter(|(n, _)| n.ends_with(with)).count();
        assert_eq!(
            (ends(".zpg"), ends(".zpg.tmp")),
            want,
            "{name}: the form file and its temp name, {left:?}"
        );
        let mut db = Db::open(&dir, forced(|_| {})).unwrap();
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!((c.partitions, c.form_files), (1, 1), "{name}: {c:?}");
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, name);
        db.close().unwrap();
        let left = listed();
        assert_eq!(
            left.iter().filter(|(n, _)| n.ends_with(".zpg.tmp")).count(),
            0,
            "{name}: a temp name past the reopened store's close, {left:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_build_that_fails_is_counted_and_the_store_reads_raw() {
    let dir = scratch("failed");
    let mut db = Db::create(&dir, forced(|o| o.zpages_eager = false)).unwrap();
    let model = ordered_load(&mut db, 3000, 0xFA11);
    db.fail_next_zpage_build();
    // Not an error for the store.
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.build_failed, c.builds, c.form_files), (1, 0, 0), "{c:?}");
    assert!(form_files(&dir).is_empty(), "no file and no temp file");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys[..300], "failed");
    let c = db.zpage_counts();
    assert_eq!((c.reads, c.rawserves), (0, 600), "{c:?}");
    // The segment is not tried again by this process; a flush is not failed
    // by it; the next open gives the partition its form file.
    db.zpages_settle().unwrap();
    db.flush().unwrap();
    assert_eq!(db.zpage_counts().build_failed, 1);
    assert_eq!(db.zpage_counts().form_files, 0);
    db.close().unwrap();
    let mut db = Db::open(&dir, forced(|_| {})).unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.builds, c.form_files, c.build_failed), (1, 1, 0), "{c:?}");
    check(&db, &model, &keys[..300], "built");
    assert_eq!(db.zpage_counts().reads, 300);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_default_floor_declines_a_small_partition_and_says_how_much() {
    // Under `Always` with the engine's own floor, a partition of under two
    // mebibytes of records gets no file: counted, with its bytes, and read
    // raw.
    let dir = scratch("floor");
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Always,
            ..Options::default()
        },
    )
    .unwrap();
    let model = ordered_load(&mut db, 5000, 0xF100);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 1 && c.form_files == 0, "{c:?}");
    assert_eq!(c.declined_small, c.partitions, "{c:?}");
    // The gauge a pass asks whether the store is covered by: the live
    // partitions left raw for their size.
    assert_eq!(c.small_partitions, c.partitions, "{c:?}");
    assert!(
        c.declined_small_bytes > 400_000 && c.declined_small_bytes < 2 << 20,
        "{c:?}"
    );
    assert_eq!(c.builds + c.build_failed + c.attached, 0);
    assert!(form_files(&dir).is_empty());
    let keys: Vec<Vec<u8>> = model.keys().step_by(5).cloned().collect();
    check(&db, &model, &keys, "small");
    let c = db.zpage_counts();
    assert_eq!((c.reads, c.counts), (0, 0));
    assert_eq!(c.rawserves, 2 * keys.len() as u64);
    // The engine's floor is the one the module names.
    assert_eq!(Options::default().zpages_min_bytes, 2 << 20);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_partition_with_a_run_in_a_block_is_declined_and_read_raw() {
    let dir = scratch("blocks");
    let mut db = Db::create(&dir, forced(|_| {})).unwrap();
    let mut model = ordered_load(&mut db, 2000, 0xB10C);
    // Above the engine's inline limit: this run goes to a block.
    let big = vec![b'z'; 2000];
    db.append(b"zzz-big", &big);
    model.insert(b"zzz-big".to_vec(), vec![big]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    // The run is in the last partition; that one is declined and the
    // others, which hold no run in a block, are given form files.
    let c = db.zpage_counts();
    assert_eq!(c.declined_block_backed, 1, "{c:?}");
    assert_eq!(c.form_files + 1, c.partitions, "{c:?}");
    // Left raw for what it holds, not for its size.
    assert_eq!(c.small_partitions, 0, "{c:?}");
    assert_eq!(form_files(&dir).len() as u64, c.form_files);
    let before = db.zpage_counts();
    check(&db, &model, &[b"zzz-big".to_vec()], "the big run");
    let after = db.zpage_counts();
    assert_eq!(
        after.rawserves - before.rawserves,
        2,
        "read raw, and counted"
    );
    assert_eq!(after.reads, before.reads);
    let keys: Vec<Vec<u8>> = model.keys().step_by(9).cloned().collect();
    check(&db, &model, &keys, "blocks");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The raw form alone: the engine's defaults with the second form off,
/// which is what every test that reads a store as "under `Off`" opens,
/// since the controller is the default.
fn off() -> Options {
    Options {
        zpages: ZPages::Off,
        ..Options::default()
    }
}

#[test]
fn the_default_is_the_controller_and_an_off_store_makes_nothing() {
    assert_eq!(Options::default().zpages, ZPages::Auto);
    assert_eq!(ZPages::default(), ZPages::Auto);
    let dir = scratch("off");
    let mut db = Db::create(&dir, off()).unwrap();
    let model = ordered_load(&mut db, 3000, 0x0FF);
    db.zpages_settle().unwrap();
    let keys: Vec<Vec<u8>> = model.keys().step_by(3).cloned().collect();
    check(&db, &model, &keys, "off");
    check_scan(&db, &model, "off");
    let c = db.zpage_counts();
    assert!(c.partitions >= 1);
    // Nothing made, read or asked. One count is of a thing left undone:
    // a landing with no block table standing leaves its pieces' bounds
    // to the table that comes (`land_bounds_left`). The fixture makes one
    // landing, the flush its load ends in, so it left its bounds once and
    // walked none, the walks being among the counts held to zero.
    assert_eq!(c.land_bounds_left, 1, "{c:?}");
    assert_eq!(
        supdb::db::ZCounts {
            partitions: 0,
            land_bounds_left: 0,
            ..c
        },
        Default::default(),
        "{c:?}"
    );
    assert!(form_files(&dir).is_empty());
    assert!(db.zpage_form_files().is_empty());
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- what stays raw, and what is shared ---------------------------------------

#[test]
fn a_scan_of_a_covered_partition_is_served_by_its_form_file_and_counted() {
    let dir = scratch("scans");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let model = ordered_load(&mut db, 6000, 0x5CA);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 3 && c.form_files == c.partitions, "{c:?}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let before = db.zpage_counts();
    let mut scans = 0;
    for start in (0..keys.len()).step_by(500) {
        let mut got: Model = BTreeMap::new();
        let n = db
            .scan(
                &keys[start],
                100,
                kv(&mut |k, v| got.entry(k.to_vec()).or_default().push(v.to_vec())),
            )
            .unwrap();
        let want: Model = model
            .range(keys[start].clone()..)
            .take(100)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!((n, &got), (100, &want), "scan from {start}");
        scans += 1;
    }
    check_scan(&db, &model, "all");
    scans += 1;
    // A walk a partition: each scan of a hundred is one, two where it
    // crosses a fence, and the whole scan one a partition; none goes raw,
    // and a scan reads no key through the point read's counters. Its
    // groups are decoded for the walk and verified as they are met, the
    // whole scan every page of every form file.
    let after = db.zpage_counts();
    assert!(after.scans - before.scans >= scans, "{after:?}");
    assert_eq!((after.raw_scans, after.fallbacks), (0, 0), "{after:?}");
    assert_eq!(after.reads, before.reads, "a scan is no point read");
    assert_eq!(after.decodes, before.decodes);
    assert!(after.scan_groups >= after.scans, "{after:?}");
    assert_eq!(
        after.verified_pages, after.pages,
        "the whole scan met every page"
    );
    // Under Off the scan is the same scan and nothing is counted.
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_promotion_that_closes_a_fence_keeps_the_form_file_of_the_partition_it_renames() {
    // The store's last partition has an open fence. Keys above it make more
    // partitions, and the promotion closes the first by linking it under a
    // new name that keeps its id and end sequence: the form file those two
    // fields name is the new name's as well, and the retirement of the old
    // name must not take it.
    let dir = scratch("promoted");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let mut model = ordered_load(&mut db, 3000, 0x9A0);
    db.zpages_settle().unwrap();
    let first = db.zpage_counts();
    assert!(
        first.form_files >= 2 && first.form_files == first.partitions,
        "{first:?}"
    );
    let before: Vec<String> = db.zpage_form_files().into_iter().map(|s| s.0).collect();
    // Keys above everything stored.
    let mut rng = Rng(0x9A01);
    for chunk in (3000..4800usize).collect::<Vec<_>>().chunks(300) {
        for &i in chunk {
            let (k, v) = (spaced_key(i), suite_value(&mut rng));
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(c.form_files, c.partitions, "{c:?}");
    let after: Vec<String> = db.zpage_form_files().into_iter().map(|s| s.0).collect();
    // A partition of the first load is live under a name it did not have,
    // and its form file is the file it had.
    let renamed: Vec<&String> = before.iter().filter(|n| !after.contains(n)).collect();
    assert!(
        !renamed.is_empty(),
        "no promotion closed a fence: {before:?} then {after:?}"
    );
    for old in &renamed {
        assert!(
            after.iter().any(|n| zpg_of(n) == zpg_of(old)),
            "{old} is gone, not renamed: {after:?}"
        );
    }
    // Nothing the promotion renamed was built again: the builds since are of
    // the partitions whose form files the first load did not make.
    let kept = after
        .iter()
        .filter(|n| before.iter().any(|b| zpg_of(b) == zpg_of(n)))
        .count();
    assert_eq!(
        c.builds - first.builds,
        (after.len() - kept) as u64,
        "{c:?}"
    );
    // And the files on disk are the live partitions' and no others.
    let mut on_disk: Vec<String> = form_files(&dir)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let mut want: Vec<String> = after.iter().map(|n| zpg_of(n)).collect();
    on_disk.sort();
    want.sort();
    assert_eq!(
        on_disk, want,
        "no form file lost to a rename, none left over"
    );
    let keys: Vec<Vec<u8>> = model.keys().step_by(7).cloned().collect();
    let before = db.zpage_counts();
    check(&db, &model, &keys, "after the promotion");
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.rawserves,
            c.fallbacks,
            c.rejected_damage,
            c.rejected_identity
        ),
        (0, 0, 0, 0),
        "{c:?}"
    );
    // And the reads were answered by the form files the promotion kept: a store
    // that read every key raw would pass every check above.
    let n = keys.len() as u64;
    assert_eq!(
        (c.reads - before.reads, c.counts - before.counts),
        (n, n),
        "{c:?}"
    );
    // Reopened, every partition attaches the file it has.
    db.close().unwrap();
    let db = Db::open(&dir, forced(|_| {})).unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.attached, c.rejected_damage), (c.partitions, 0), "{c:?}");
    check(&db, &model, &keys, "reopened");
    let after = db.zpage_counts();
    assert_eq!(
        (after.reads, after.counts, after.rawserves),
        (n, n, 0),
        "{after:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pages of the store's file at `path` dropped from the page cache, as
/// far as the cache lets a clean page go: the whole of a file of the
/// directory's own, and of a file a store in one file keeps the range of
/// its data file it lies in (`common::store_place`).
#[cfg(target_os = "linux")]
fn evict(path: &Path) {
    use std::os::unix::io::AsRawFd;
    let (file, at, len) = common::store_place(path);
    let f = std::fs::File::open(&file).unwrap();
    f.sync_all().unwrap();
    // The whole file where it is the path's own; else the pages the file
    // lies in, which are its alone: a file of the data file begins on a
    // page and no other begins before the page it ends in is over.
    let len = if file == path {
        0
    } else {
        len.div_ceil(4096) * 4096
    };
    // SAFETY: a hint about a file this function holds open.
    unsafe {
        libc::posix_fadvise(
            f.as_raw_fd(),
            at as libc::off_t,
            len as libc::off_t,
            libc::POSIX_FADV_DONTNEED,
        )
    };
}

/// The page-table entries of every read-only shared mapping this process has
/// of the store's file at `path` dropped, so that the cache is free to drop
/// the pages behind them: `posix_fadvise(DONTNEED)` leaves a page that is
/// still mapped, and the store holds its segment mapped for as long as it is
/// live. A file a store in one file keeps is mapped as a range of the data
/// file, so the mappings are found by the file and the range
/// (`common::store_place`).
#[cfg(target_os = "linux")]
fn unmap_pages(path: &Path) {
    let (file, at, len) = common::store_place(path);
    let whole = file == path;
    let real = std::fs::canonicalize(&file).unwrap();
    let (lo, hi) = (at as usize, (at + len) as usize);
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let mut zapped = 0;
    for line in maps.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 || f[1] != "r--s" || Path::new(f[5]) != real.as_path() {
            continue;
        }
        let (a, b) = f[0].split_once('-').unwrap();
        let (mut a, mut b) = (
            usize::from_str_radix(a, 16).unwrap(),
            usize::from_str_radix(b, 16).unwrap(),
        );
        if !whole {
            // The part of the mapping that is the file's range.
            let off = usize::from_str_radix(f[2], 16).unwrap();
            let (from, to) = (lo.max(off), hi.div_ceil(4096) * 4096);
            let to = to.min(off + (b - a));
            if from >= to {
                continue;
            }
            (a, b) = (a + (from - off), a + (to - off));
        }
        // SAFETY: a read-only shared mapping of a file: the call drops this
        // process's page-table entries for it and nothing else, and the next
        // touch faults the page back in from the cache.
        let r = unsafe { libc::madvise(a as *mut libc::c_void, b - a, libc::MADV_DONTNEED) };
        assert_eq!(r, 0, "madvise: {}", std::io::Error::last_os_error());
        zapped += 1;
    }
    assert!(zapped > 0, "no mapping of {} to zap", path.display());
}

/// The one partition file of a store's directory.
#[cfg(target_os = "linux")]
fn partition_file(dir: &Path) -> PathBuf {
    common::store_paths(dir)
        .into_iter()
        .find(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with("par-") && n.ends_with(".sup")
        })
        .expect("the partition's file")
}

/// Where three regions of a partition file lie in it, each as an offset and a
/// length: the records, their directory, and the hash table every raw read
/// touches.
#[cfg(target_os = "linux")]
struct Regions {
    rec: (usize, usize),
    dir: (usize, usize),
    hash: (usize, usize),
}

/// The regions of the partition file at `seg`, from the segment as the layout
/// reads it. Opened without verifying: a verifying open reads every page of
/// the key section, and a caller that measures what is cached wants the file
/// as it left it.
#[cfg(target_os = "linux")]
fn regions_of(seg: &Path) -> Regions {
    let src = unsafe { MmapBytes::open(seg) }.unwrap();
    let blob = Blob::open_with(
        unsafe { MmapBytes::open(seg) }.unwrap(),
        supdb::BlobOptions {
            verify_checksums: false,
            verify_index: false,
            ..Default::default()
        },
    )
    .unwrap();
    let off = blob.index_offset();
    let sec = src.slice_at(off, (src.len() - off) as usize).unwrap();
    let idx = FlatIndex::parse(sec).expect("a flat index");
    let (recs, dir) = idx.regions(sec).unwrap();
    let at = |s: &[u8]| {
        (
            off as usize + (s.as_ptr() as usize - sec.as_ptr() as usize),
            s.len(),
        )
    };
    let h = Header::parse(sec).expect("a flat index header");
    Regions {
        rec: at(recs),
        dir: at(dir),
        // Eight bytes a slot.
        hash: (off as usize + h.hash_off, h.hash_cap * 8),
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_forms_build_thread_takes_the_lowest_best_effort_io_and_records_it() {
    // The build and the warm take the device at the best-effort class's
    // lowest level, seven, and the build thread reads its class and level
    // back from the kernel and counts them: so they are held to what the
    // kernel says, not to what the thread asked.
    let dir = scratch("ioclass-true");
    let mut db = Db::create(&dir, forced(|_| {})).unwrap();
    let _model = ordered_load(&mut db, 8000, 0xD21);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(c.form_files, 1);
    assert!(c.build_starts >= 1, "a build ran");
    assert_eq!(
        (c.build_io_class, c.build_io_level),
        (2, 7),
        "the build thread's class and level, as the kernel reports them"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_forms_build_thread_keeps_the_stores_scheduling_class() {
    // The build thread never takes the idle scheduling class, whose
    // threads run only when nothing else wants their core, since it takes
    // locks the store's other threads wait on; it reads its class back
    // from the kernel and counts it. Told to keep the store's I/O class
    // too (`Options::zpages_build_low_io`, a test's seam), it asks the
    // block layer nothing, and reports this test's thread's class.
    for (low, name) in [(true, "cpuclass-low"), (false, "cpuclass-kept")] {
        let dir = scratch(name);
        let mut db = Db::create(&dir, forced_files(|o| o.zpages_build_low_io = low)).unwrap();
        let _model = ordered_load(&mut db, 8000, 0xD22);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.build_starts >= 1, "premise: a build ran, low {low}");
        assert_eq!(
            c.build_cpu_idle, 0,
            "the build thread's scheduling class, as the kernel reports it, low {low}"
        );
        let want = if low { (2, 7) } else { (0, 0) };
        assert_eq!(
            (c.build_io_class, c.build_io_level),
            want,
            "the build thread's I/O class and level, low {low}"
        );
    }
}

// The page cache is read through `cached_pages` and the regions of a
// partition file, Linux's alone, like the asks the build makes.
#[cfg(target_os = "linux")]
#[test]
fn the_build_asks_the_records_ahead_and_counts_what_it_asked() {
    // A build asks the kernel for its raw records a window of four
    // mebibytes ahead of its walk, and the bytes asked are counted: the
    // whole record section is asked for exactly once, in windows clamped
    // to its end.
    let dir = scratch("ahead-4194304");
    let mut db = Db::create(&dir, forced(|_| {})).unwrap();
    let _model = ordered_load(&mut db, 8000, 0xD22);
    let seg = partition_file(&dir);
    let r = regions_of(&seg);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(c.form_files, 1);
    assert!(c.build_starts >= 1, "a build ran");
    assert_eq!(
        c.build_ahead_bytes, r.rec.1 as u64,
        "the whole record section asked for once ({} bytes of records)",
        r.rec.1
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_build_drops_the_raw_records_it_passed_when_asked_to_and_not_otherwise() {
    // The build reads a partition's records once, through a mapping of its
    // own, to copy them into pages; a store that does not fit wants them out
    // of the cache behind it, since they are the pages the form file is there to
    // keep out. `Options::zpages_drop_behind` is that, and its off position is
    // the shape the drop is priced against: both are held to what they say,
    // by what the cache holds of the records after a settle.
    assert!(
        Options::default().zpages_drop_behind && forced(|_| {}).zpages_drop_behind,
        "a build drops unless it is told not to"
    );
    for drop_behind in [true, false] {
        let dir = scratch(&format!("dropbehind-{drop_behind}"));
        // The raw drop off: it takes every raw page once the form serves,
        // the records' among them, and this is the build's own drop alone.
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.zpages_drop_behind = drop_behind;
                o.zpages_drop_raw = false;
                // Held until the premise is read: a build the flush handed
                // on walks the records, and drops them, beside the read.
                o.zpages_hold_build = true;
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, 8000, 0xD20);
        let seg = partition_file(&dir);
        let r = regions_of(&seg);
        let pages = r.rec.1.div_ceil(4096);
        assert!(pages > 150, "{pages} pages of records");
        // Fresh from its load the segment is in the cache, whole and clean:
        // the probe has something to see dropped.
        let loaded = cached_pages(&seg, r.rec.0, r.rec.1);
        assert!(
            loaded * 4 > pages * 3,
            "the records are not in the cache to begin with ({loaded} of {pages} pages): \
             the probe cannot tell"
        );
        db.hold_zpage_build(false);
        db.zpages_settle().unwrap();
        assert_eq!(db.zpage_counts().form_files, 1);
        let kept = cached_pages(&seg, r.rec.0, r.rec.1);
        if drop_behind {
            assert!(
                kept * 4 < pages,
                "the build left {kept} of {pages} pages of the records in the cache"
            );
        } else {
            assert!(
                kept * 4 > pages * 3,
                "a build asked not to drop dropped: {kept} of {pages} pages are left"
            );
        }
        // Either way the form file answers as the model does.
        let keys: Vec<Vec<u8>> = model.keys().step_by(13).cloned().collect();
        check(&db, &model, &keys, "after the build");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_settle_asks_nothing_back_of_a_partition_its_build_has_in_flight() {
    // A build drops its partition's records behind it, and a settle's ask
    // for the raw form's files passes over the
    // partitions a form file serves; a partition whose build is in flight is
    // the build's, and the ask leaves its records where the drop left them.
    // Built: the build held before its rename, past its drop, with the room
    // the ask is made in given by the seam so that it is made on any host,
    // and a settle beside it, where the race had a settle come by chance.
    let dir = scratch("settle-beside-build");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 30);
    inject.set_slack(1 << 30);
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.zpages_drop_behind = true;
            o.zpages_drop_raw = false;
            o.zpages_inject = Some(inject.clone());
        }),
    )
    .unwrap();
    db.hold_zpage_rename(true);
    let model = ordered_load(&mut db, 8000, 0xD21);
    let seg = partition_file(&dir);
    let r = regions_of(&seg);
    let pages = r.rec.1.div_ceil(4096);
    assert!(pages > 150, "{pages} pages of records");
    common::wait_for("a build reaching its rename", || db.zpage_build_waiting());
    let dropped = cached_pages(&seg, r.rec.0, r.rec.1);
    assert!(
        dropped * 4 < pages,
        "the build held at its rename left {dropped} of {pages} pages: the case was not reached"
    );
    db.settle().unwrap();
    let kept = cached_pages(&seg, r.rec.0, r.rec.1);
    assert!(
        kept * 4 < pages,
        "a settle beside the build asked back {kept} of {pages} pages of its partition's records"
    );
    db.hold_zpage_rename(false);
    db.zpages_settle().unwrap();
    assert_eq!(db.zpage_counts().form_files, 1);
    let keys: Vec<Vec<u8>> = model.keys().step_by(13).cloned().collect();
    check(&db, &model, &keys, "after the build");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn a_point_read_from_the_form_file_touches_no_page_of_the_raw_records() {
    // What the form is for: a covered partition's read is answered from the
    // form file's page, so the raw records and their directory, which are the
    // pages a store that does not fit misses on, are not read. Measured
    // against the page cache: the partition's file is dropped from it, and
    // the pages of the record region and the directory that it holds are
    // counted before the reads and after them. The control is the same
    // store without the form, read the same way, which has to be found
    // reading them, or the probe is not seeing what it is claimed to see (a
    // file system that keeps every page, or a cache that was not dropped,
    // are the usual reasons; point `TMPDIR` at a disk).
    //
    // Both stores are loaded and left open in this process and not
    // reopened: an open walks the records of a segment it did not write
    // (the Bloom, the tombstone flag, the index's checksum row), and a file
    // that was just read is not cold.
    struct Store {
        db: Db,
        seg: PathBuf,
        keys: Vec<Vec<u8>>,
        model: Model,
        rec: (usize, usize),
        dir: (usize, usize),
        hash: (usize, usize),
    }
    let build = |name: &str, opts: Options| {
        let dir = scratch(name);
        let mut db = Db::create(&dir, opts).unwrap();
        let model = ordered_load(&mut db, 8000, 0xC01D);
        db.zpages_settle().unwrap();
        let seg = partition_file(&dir);
        let Regions { rec, dir, hash } = regions_of(&seg);
        let keys = model.keys().cloned().collect();
        Store {
            db,
            seg,
            keys,
            model,
            rec,
            dir,
            hash,
        }
    };
    let cached = |s: &Store| {
        (
            cached_pages(&s.seg, s.rec.0, s.rec.1),
            cached_pages(&s.seg, s.dir.0, s.dir.1),
            cached_pages(&s.seg, s.hash.0, s.hash.1),
        )
    };
    // The reads: present keys, read and counted, and some that are not there.
    let reads = |s: &Store| {
        for k in s.keys.iter().step_by(13) {
            assert_eq!(read_vec(&s.db, k), s.model[k]);
            assert_eq!(s.db.count(k).unwrap(), 1);
        }
        for i in 0..100 {
            let absent = format!("key-{:08}", i * 3 + 1).into_bytes();
            assert!(read_vec(&s.db, &absent).is_empty());
        }
    };
    let zfile = build("cold-z", forced(|_| {}));
    let raw = build("cold-raw", off());
    let region_pages = zfile.rec.1.div_ceil(4096);
    let hash_pages = zfile.hash.1.div_ceil(4096);
    assert!(region_pages > 150, "{region_pages} pages of records");
    assert!(hash_pages >= 16, "{hash_pages} pages of hash");
    for s in [&zfile, &raw] {
        unmap_pages(&s.seg);
        evict(&s.seg);
        let cold = cached(s);
        assert!(
            cold.0 * 4 < region_pages && cold.2 * 4 < hash_pages,
            "the records or the hash were not dropped from the cache ({} of {region_pages} \
             pages of records, {} of {hash_pages} of hash cached): the probe cannot tell",
            cold.0,
            cold.2
        );
    }

    // The form file's reads. Not equal to what was there before but no more
    // than it: a clean mapped page is the cache's to reclaim at any time, and
    // a reclaim between the two samples is not a read.
    let cold = cached(&zfile);
    reads(&zfile);
    let c = zfile.db.zpage_counts();
    assert_eq!((c.rawserves, c.fallbacks), (0, 0), "{c:?}");
    assert!(c.reads + c.counts >= 2 * 8000 / 13, "{c:?}");
    let warm = cached(&zfile);
    assert!(
        warm.0 <= cold.0 && warm.1 <= cold.1 && warm.2 <= cold.2,
        "pages of the raw records, directory or hash were read to answer from the zfile: \
         (records, directory, hash) cached {cold:?} before, {warm:?} after"
    );

    // The control: the raw form, the same reads, which touch the hash slot
    // of every key and the record of every key that is there.
    let cold = cached(&raw);
    reads(&raw);
    let after = cached(&raw);
    assert_eq!(raw.db.zpage_counts().reads, 0);
    assert!(
        after.0 > cold.0 + region_pages / 2,
        "the raw reads cached {} of {region_pages} record pages: the probe does not see them",
        after.0 - cold.0
    );
    assert!(
        after.2 > cold.2 + hash_pages / 2,
        "the raw reads cached {} of {hash_pages} hash pages: the probe does not see them",
        after.2 - cold.2
    );
    for d in [&zfile, &raw] {
        let _ = std::fs::remove_dir_all(d.seg.parent().unwrap());
    }
}

#[test]
fn handles_on_threads_read_through_the_form_files_and_their_counts_sum() {
    let dir = scratch("threads");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let model = std::sync::Arc::new(ordered_load(&mut db, 6000, 0x7D5));
    db.zpages_settle().unwrap();
    let keys: std::sync::Arc<Vec<Vec<u8>>> = std::sync::Arc::new(model.keys().cloned().collect());
    let per = 2000usize;
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let r = db.reader().unwrap();
        let (model, keys) = (model.clone(), keys.clone());
        threads.push(std::thread::spawn(move || {
            let mut rng = Rng(0x1357 ^ ((t + 1) * 0x9E37));
            for i in 0..per {
                let k = &keys[rng.below(keys.len())];
                if i % 2 == 0 {
                    assert_eq!(&read_vec(&r, k), &model[k]);
                } else {
                    assert_eq!(r.count(k).unwrap(), 1);
                }
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    // The handles are gone; what they did is in the sum, on their slots'
    // lines, which nothing shared was written for.
    let c = db.zpage_counts();
    assert_eq!(c.reads, 3 * per as u64 / 2, "{c:?}");
    assert_eq!(c.counts, 3 * per as u64 / 2, "{c:?}");
    assert_eq!(c.rawserves + c.fallbacks, 0);
    assert!(c.verified_pages > 0 && c.verified_pages <= c.pages);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_callback_that_reads_again_leaves_the_value_it_was_lent_alone() {
    let dir = scratch("reentry");
    let mut db = Db::create(&dir, forced(|_| {})).unwrap();
    let model = ordered_load(&mut db, 5000, 0x4E4);
    db.zpages_settle().unwrap();
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let (a, b) = (&keys[100], &keys[4000]);
    let mut calls = 0;
    db.read_all(
        a,
        vf(&mut |outer| {
            assert_eq!(outer, &model[a][0][..]);
            // Another page, another read, inside the callback.
            assert_eq!(read_vec(&db, b), model[b]);
            assert_eq!(db.count(b).unwrap(), 1);
            // The value read again byte by byte, volatile: a slice lent for a
            // call is one the compiler may take to be unchanged under any call
            // made inside it, and what is asked is whether the call changed it.
            let again: Vec<u8> = (0..outer.len())
                // SAFETY: inside the slice the callback was lent.
                .map(|i| unsafe { std::ptr::read_volatile(outer.as_ptr().add(i)) })
                .collect();
            assert_eq!(again, model[a][0], "the outer value was overwritten");
            calls += 1;
        }),
    )
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(db.zpage_counts().reads, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn covered_and_uncovered_partitions_agree_across_their_boundaries() {
    // The first partition built fails, the rest are given form files: reads
    // and scans cross from a partition read raw into one read from its
    // form file and answer as the model does. The builds are left to the
    // settle: under the eager build the load's landings start them on the
    // segment work's thread, and on a loaded box every one of them had
    // finished before the hook was set, so the hook failed nothing and
    // every partition was covered, one run in twelve.
    let dir = scratch("mixed");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.zpages_eager = false;
        }),
    )
    .unwrap();
    let model = ordered_load(&mut db, 6000, 0x30C);
    db.fail_next_zpage_build();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 3, "{c:?}");
    assert_eq!(
        (c.build_failed, c.form_files),
        (1, c.partitions - 1),
        "{c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut around_edges: Vec<Vec<u8>> = Vec::new();
    for f in form_files(&dir) {
        for fk in fence_keys(&f).into_iter().take(1) {
            around_edges.extend(around(&fk));
        }
    }
    around_edges.extend(keys.iter().step_by(11).cloned());
    check(&db, &model, &around_edges, "mixed");
    check_scan(&db, &model, "mixed");
    let c = db.zpage_counts();
    assert!(c.reads > 0 && c.rawserves > 0 && c.fallbacks == 0, "{c:?}");
    // Each probe was read and counted, and each of the two was served by
    // a form file or read raw.
    assert_eq!(
        c.reads + c.counts + c.rawserves,
        2 * around_edges.len() as u64,
        "{c:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a scan of `limit` keys from `start` answers, as the model has it,
/// and how many keys it visited. A scan visits a key and counts it toward
/// its limit only where the key holds a value, so the model's deleted keys,
/// kept as keys with no values until a flush drops them, are passed over.
fn window(model: &Model, start: &[u8], limit: usize) -> Window {
    let mut out = Vec::new();
    let mut visited = 0;
    for (k, vs) in model
        .range(start.to_vec()..)
        .filter(|(_, vs)| !vs.is_empty())
        .take(limit)
    {
        visited += 1;
        out.extend(vs.iter().map(|v| (k.clone(), v.clone())));
    }
    (out, visited)
}

/// What `r` answers for the same scan, and the count it returns.
fn scanned(r: &Reader, start: &[u8], limit: usize) -> Window {
    let mut got = Vec::new();
    let n = r
        .scan(
            start,
            limit,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
    (got, n)
}

/// The entries of a scan and the count of keys it returned.
type Window = (Vec<(Vec<u8>, Vec<u8>)>, usize);

/// Two answers to a scan are the same, or the panic says where they part: a
/// list of byte arrays in an assertion's message is a failure nobody reads.
fn same_window(got: &Window, want: &Window, what: &str) {
    if got == want {
        return;
    }
    let at = got
        .0
        .iter()
        .zip(&want.0)
        .position(|(a, b)| a != b)
        .unwrap_or(got.0.len().min(want.0.len()));
    let show = |w: &Window| match w.0.get(at) {
        Some((k, v)) => format!("{:?} ({} bytes)", String::from_utf8_lossy(k), v.len()),
        None => "the end".to_string(),
    };
    panic!(
        "{what}: {} entries over {} keys, wanted {} over {}; they part at entry {at}, \
         got {}, wanted {}",
        got.0.len(),
        got.1,
        want.0.len(),
        want.1,
        show(got),
        show(want)
    );
}

#[test]
fn scans_agree_with_the_model_over_every_window_of_a_covered_store() {
    // On the nocache policy, the arm's: the scans merge their sources.
    windows_in(
        "windows",
        Windows {
            cache: false,
            inline: true,
        },
    );
}

#[test]
fn scans_with_the_block_cache_agree_with_the_model_over_every_window_of_a_covered_store() {
    // On the default policy, the block cache on: a scan of a covered
    // partition with the cache's forms around it is the case this is for.
    // It holds the seal, so nothing lands under the forms' upkeep.
    windows_in("windows-cache", Windows::default());
}

#[test]
fn scans_over_a_piece_agree_with_the_model_over_every_window_of_a_covered_store() {
    // With a level-0 piece over the partitions a scan takes the merge path
    // (`scan_merged`): the partition is walked a key at a time beside the
    // piece's cursor and the unsealed keys, through the partition's
    // form file (`ZCursor`) where it has one, the piece's keys raw since a
    // piece has no form file. Updates, inserts between records and deletes
    // go into the piece and, after it, into the live table, so the walk
    // meets a key of every source at every kind of position: a partition
    // key alone, one the piece rewrites or deletes, one the live table
    // rewrites over the piece, and keys between records in either.
    let dir = scratch("windows-piece");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let mut model = ordered_load(&mut db, 5000, 0x71E);
    db.zpages_settle().unwrap();
    assert!(db.zpage_counts().form_files >= 3);
    let mut rng = Rng(0x71E1);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut mutate = |db: &mut Db, model: &mut Model, n: usize| {
        for _ in 0..n {
            let k = keys[rng.below(keys.len())].clone();
            match rng.below(7) {
                0 => {
                    db.delete(&k);
                    model.insert(k, Vec::new());
                }
                1 => {
                    let new = [k.as_slice(), b"+"].concat();
                    let v = suite_value(&mut rng);
                    db.append(&new, &v);
                    model.entry(new).or_default().push(v);
                }
                2 => {
                    // Appended to: the partition's value stays, under the
                    // new one, and the emit reads both.
                    let v = suite_value(&mut rng);
                    db.append(&k, &v);
                    model.entry(k).or_default().push(v);
                }
                _ => {
                    let v = suite_value(&mut rng);
                    db.put(&k, &v);
                    model.insert(k, vec![v]);
                }
            }
        }
        db.commit().unwrap();
    };
    mutate(&mut db, &mut model, 200);
    db.seal().unwrap();
    db.zpages_settle().unwrap();
    assert!(
        db.levels().1 >= 1,
        "a piece landed and stays one: {:?}",
        db.levels()
    );
    mutate(&mut db, &mut model, 120);
    let mut starts: Vec<Vec<u8>> =
        vec![b"".to_vec(), b"a".to_vec(), b"zzz".to_vec(), vec![0xff; 8]];
    for f in form_files(&dir) {
        for fk in fence_keys(&f).into_iter().step_by(7) {
            starts.extend(around(&fk));
        }
    }
    let limits = [1usize, 2, 3, 5, 17, 56, 57, 58, 114, usize::MAX];
    let latest = db.reader().unwrap();
    let before = db.zpage_counts();
    let last = model.keys().next_back().unwrap().clone();
    let mut walked = 0u64;
    for start in &starts {
        for &limit in &limits {
            let cap = limit.min(1500);
            let want = window(&model, start, cap);
            let what = format!("from {:?} for {cap}", String::from_utf8_lossy(start));
            same_window(&scanned(&db, start, cap), &want, &format!("writer, {what}"));
            same_window(
                &scanned(&latest, start, cap),
                &want,
                &format!("handle, {what}"),
            );
            // A scan from inside the keys walks a partition through its
            // cursor; one from past every key walks none.
            if start.as_slice() <= last.as_slice() {
                walked += 2;
            }
        }
    }
    check(&db, &model, &keys, "after the windows");
    let after = db.zpage_counts();
    assert!(
        after.scans - before.scans >= walked,
        "a served walk per scan at least: {after:?}"
    );
    assert_eq!(after.raw_scans, before.raw_scans, "{after:?}");
    assert_eq!(after.fallbacks + after.rejected_damage, 0, "{after:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a read of a covered partition touches of the raw form, counted at
/// the one door (`Seg::raw`, under debug assertions): nothing, for every
/// kind of read and every shape of store the compact form serves -- point
/// reads and counts of present and absent keys, scans over a drained
/// store, scans with unsealed keys inside the window (an insert between
/// records, an append to a record, a delete), scans over a level-0 piece
/// (the merge path), reads after a merge's landing, and keys beside a
/// record no page holds, with keys of every length -- on the writer and a
/// `Latest` handle. The record no page holds is the positive control: a
/// read of it is the raw form's by design, and the counter moves.
#[test]
fn the_compact_form_touches_no_raw_page() {
    no_raw_touches("rawtouches", false);
}

/// The same reads with the block cache on: the forms the walks build over
/// the unsealed keys, the walks between a form's keys and over the clean
/// blocks, the cuts, the block boundaries and the owners of the written
/// keys go through the form file, on the
/// writer, a handle and the upkeep thread's understudy, and the raw form
/// is touched by none of them.
#[test]
fn the_block_cache_under_the_compact_form_touches_no_raw_page() {
    no_raw_touches("rawtouches-cache", true);
}

/// The body of the two tests above: the store, its phases and the reads
/// under each, counted on the writer and a handle, the count held to zero.
fn no_raw_touches(name: &str, cache: bool) {
    let counts = cfg!(debug_assertions);
    let dir = scratch(name);
    // Every run inline: a run the appends grow past the inline bound goes
    // to a block, and a partition with one is declined, which is the raw
    // form's by design and another test's.
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.inline_bytes = 1 << 16;
            o.scan_block_cache = cache;
        }),
    )
    .unwrap();
    let mut model = ordered_load(&mut db, 5000, 0x7A1);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.form_files >= 3 && c.form_files == c.partitions, "{c:?}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut probes: Vec<Vec<u8>> = vec![b"".to_vec(), b"a".to_vec(), vec![0xff; 8]];
    for f in form_files(&dir) {
        for fk in fence_keys(&f).into_iter().step_by(5) {
            probes.extend(around(&fk));
        }
    }
    let limits = [1usize, 3, 57, 114, 1500];
    // Every kind of read, on the writer and a handle, with the touches
    // before and after.
    let held = |db: &Db, model: &Model, what: &str| {
        let r = db.reader().unwrap();
        let w: &Reader = db;
        for who in [w, &r] {
            let before = who.raw_touches();
            check(who, model, &keys, what);
            check(who, model, &probes, what);
            for start in &probes {
                for &limit in &limits {
                    let want = window(model, start, limit);
                    let where_ = format!(
                        "{what}, from {:?} for {limit}",
                        String::from_utf8_lossy(start)
                    );
                    same_window(&scanned(who, start, limit), &want, &where_);
                }
            }
            check_scan(who, model, what);
            let after = who.raw_touches();
            assert!(
                !counts || after == before,
                "{what}: {} touches of the raw form",
                after - before
            );
        }
    };
    // Every landing in flight joined before a count begins: the landing's
    // own passes -- a piece's ranks and bounds against its partition -- are
    // the segment work's and read the raw form on purpose.
    db.settle().unwrap();
    held(&db, &model, "drained");
    // Unsealed keys inside the windows: an insert between records, an
    // append to a record, a delete.
    let mut rng = Rng(0x7A11);
    for i in 0..300 {
        let k = keys[rng.below(keys.len())].clone();
        match i % 3 {
            0 => {
                let new = [k.as_slice(), b"+"].concat();
                let v = suite_value(&mut rng);
                db.append(&new, &v);
                model.entry(new).or_default().push(v);
            }
            1 => {
                let v = suite_value(&mut rng);
                db.append(&k, &v);
                model.entry(k).or_default().push(v);
            }
            _ => {
                db.delete(&k);
                model.insert(k, Vec::new());
            }
        }
    }
    db.commit().unwrap();
    held(&db, &model, "with unsealed keys");
    // The gate's say over the cache's reads: at the raw form, as the
    // controller's trial reads with the cells kept, the cache reads the
    // partition through the door; back at the form it does not. A handle
    // of its own, so the forms it builds under the raw gate are its own
    // to walk again under the form's.
    if cache && counts {
        let r = db.reader().unwrap();
        db.zgate_set(0);
        let before = r.raw_touches();
        same_window(
            &scanned(&r, b"", 300),
            &window(&model, b"", 300),
            "under the raw gate",
        );
        assert!(
            r.raw_touches() > before,
            "under the raw gate the cache read the form"
        );
        db.zgate_set(2);
        let before = r.raw_touches();
        same_window(
            &scanned(&r, b"", 300),
            &window(&model, b"", 300),
            "under the form's gate",
        );
        check(&r, &model, &keys[..200], "under the form's gate");
        assert_eq!(
            r.raw_touches(),
            before,
            "under the form's gate the cache read the raw form"
        );
    }
    // The same keys sealed into a piece: the merge path.
    db.seal().unwrap();
    db.zpages_settle().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 >= 1, "a piece landed: {:?}", db.levels());
    for i in 0..100 {
        let k = keys[rng.below(keys.len())].clone();
        let v = suite_value(&mut rng);
        if i % 2 == 0 {
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        } else {
            db.put(&k, &v);
            model.insert(k, vec![v]);
        }
    }
    db.commit().unwrap();
    held(&db, &model, "over a piece");
    // The piece merged into its partitions: the landing's own passes are
    // the segment work's, and the reads after it are the new form files'.
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    db.settle().unwrap();
    // A deleted key is a key until the merge drops its tombstone with
    // nothing older left to mask: a scan's limit counted it before and
    // does not after, and the model follows.
    model.retain(|_, v| !v.is_empty());
    let c = db.zpage_counts();
    assert_eq!(db.levels().1, 0, "merged: {:?}", db.levels());
    assert_eq!(c.form_files, c.partitions, "{c:?}");
    held(&db, &model, "after the merge");
    let _ = std::fs::remove_dir_all(&dir);

    // A record no page holds among keys of every length: the keys beside
    // it are answered from the fence, and the record itself is the raw
    // form's, which is what the counter is for.
    let dir = scratch(&format!("{name}-nopage"));
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.inline_bytes = 1 << 17;
            o.scan_block_cache = cache;
        }),
    )
    .unwrap();
    let mut model = Model::new();
    let mut put = |db: &mut Db, k: Vec<u8>, v: Vec<u8>| {
        db.append(&k, &v);
        model.entry(k).or_default().push(v);
    };
    for i in 0..3000 {
        put(&mut db, spaced_key(i), suite_value(&mut rng));
    }
    let big = b"n-seventy-thousand".to_vec();
    put(&mut db, vec![b'k'; 200], b"two hundred".to_vec());
    put(&mut db, vec![b'l'; 1000], b"a thousand".to_vec());
    put(&mut db, vec![b'm'; 5000], b"five thousand".to_vec());
    put(&mut db, big.clone(), vec![b'n'; 70_000]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.partitions, c.form_files, c.build_nopage),
        (1, 1, 1),
        "{c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().filter(|k| **k != big).cloned().collect();
    let mut beside = around(&big);
    beside.retain(|k| *k != big);
    let w: &Reader = &db;
    let r = db.reader().unwrap();
    for who in [w, &r] {
        let before = who.raw_touches();
        check(who, &model, &keys, "every key but the record no page holds");
        check(who, &model, &beside, "keys beside the record no page holds");
        let want = window(&model, b"", 3000);
        same_window(
            &scanned(who, b"", 3000),
            &want,
            "a scan short of the record",
        );
        let after = who.raw_touches();
        assert!(
            !counts || after == before,
            "{} touches of the raw form",
            after - before
        );
        // The positive control.
        check(
            who,
            &model,
            std::slice::from_ref(&big),
            "the record no page holds",
        );
        let touched = who.raw_touches() - after;
        assert!(
            !counts || touched >= 2,
            "the raw form read and counted the record: {touched}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The memo of decoded groups (`Options::zpages_memo`): over one
/// partition read Zipfian-wise, the first read of each page decodes it and
/// the memo takes the group, the rest hit, so the decodes are a page each
/// and the hits the rest, on the writer and a handle alike since the memo
/// is the thread's. With it off every read of a compressed page decodes
/// and the memo counts nothing. The memo serves groups decoded whole, the
/// block coding's point read.
#[test]
fn the_memo_serves_repeated_reads_of_a_partition_and_off_every_read_decodes() {
    for memo in [true, false] {
        let dir = scratch(&format!("memo-{}", if memo { "on" } else { "off" }));
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.zpages_memo = memo;
                // The memo as it serves every open: a point read's partial
                // decode of a first touch and its key table have a test of
                // their own below.
                o.zpages_point_part = false;
                o.zpages_point_keys = false;
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, 4000, 0x3E0);
        db.zpages_settle().unwrap();
        let c0 = db.zpage_counts();
        assert_eq!(
            (c0.partitions, c0.form_files, c0.build_stored),
            (1, 1, 0),
            "{c0:?}"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let n = keys.len();
        let mut rng = Rng(0x3E01);
        let r = db.reader().unwrap();
        let w: &Reader = &db;
        for i in 0..6000 {
            // The low keys hot: the index the square root of a uniform draw.
            let k = &keys[(rng.below(n * n) as f64).sqrt() as usize % n];
            let who = if i % 2 == 0 { w } else { &r };
            assert_eq!(
                read_vec(who, k),
                model[k],
                "the value of {:?}",
                String::from_utf8_lossy(k)
            );
        }
        let c = db.zpage_counts();
        let (reads, decodes) = (c.reads - c0.reads, c.decodes - c0.decodes);
        assert_eq!(reads, 6000, "{c:?}");
        if memo {
            assert_eq!(
                c.memo_hits + c.memo_misses,
                reads,
                "every read opened a page through the memo: {c:?}"
            );
            // The writer and the handle each keep a memo of their own, so
            // each decodes a group once; a page holds up to sixteen.
            assert!(
                c.memo_misses >= 1 && c.memo_misses <= 2 * 16 * c0.pages,
                "a miss a group a handle at most: {c:?}"
            );
            assert_eq!(decodes, c.memo_misses, "a decode a miss: {c:?}");
            assert!(c.memo_hits >= reads * 9 / 10, "the rest hits: {c:?}");
        } else {
            assert_eq!((c.memo_hits, c.memo_misses), (0, 0), "{c:?}");
            assert_eq!(decodes, reads, "every read decodes: {c:?}");
        }
        drop(r);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A point read through a form file (`Options::zpages_point_part`,
/// `Options::zpages_point_keys`), each option on and off: every key and
/// every key between two answers as the model has it, through the writer
/// and a handle, twice over. With the partial decode, a read that decodes
/// is a group decoded as far as its key or a whole decode the memo takes
/// at an admission, and the bytes decoded in part are short of their
/// groups; without it no group is decoded in part and every decode is the
/// memo's. With the key table, the second pass's reads go straight to
/// their records, all but each group's first key and the few whose slot
/// another key took; without it none does.
#[test]
fn a_point_read_decodes_a_first_touch_in_part_and_goes_straight_to_a_key_read_before() {
    for (part, keyed) in [(true, true), (true, false), (false, true), (false, false)] {
        let what = format!("part {part}, keys {keyed}");
        let dir = scratch(&format!("point-{part}-{keyed}"));
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.zpages_point_part = part;
                o.zpages_point_keys = keyed;
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, 4000, 0x9A7);
        db.zpages_settle().unwrap();
        let c0 = db.zpage_counts();
        assert_eq!(
            (c0.partitions, c0.form_files, c0.build_stored),
            (1, 1, 0),
            "{what}: {c0:?}"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let between: Vec<Vec<u8>> = (0..4000)
            .step_by(7)
            .map(|i| format!("key-{:08}", i * 3 + 1).into_bytes())
            .collect();
        let n = keys.len() as u64;
        let r = db.reader().unwrap();
        let w: &Reader = &db;
        // The first pass: each page's first read is its whole first
        // decode, and from there each group's first touch a partial one.
        for who in [w, &r] {
            check(who, &model, &keys, &what);
            check(who, &model, &between, &what);
        }
        let c1 = db.zpage_counts();
        let decodes = c1.decodes - c0.decodes;
        let (parts, misses) = (c1.point_parts, c1.memo_misses);
        assert!(decodes > 0, "{what}: {c1:?}");
        if part {
            assert!(parts > 0 && c1.point_admits > 0, "{what}: {c1:?}");
            assert!(
                c1.point_part_bytes < c1.point_part_of,
                "{what}: the partial decodes stop short of their groups: {c1:?}"
            );
            assert_eq!(
                decodes,
                parts + misses,
                "{what}: a read that decodes is a partial decode or one the memo takes: {c1:?}"
            );
        } else {
            assert_eq!(
                (parts, c1.point_part_bytes, c1.point_admits),
                (0, 0, 0),
                "{what}: {c1:?}"
            );
            assert_eq!(
                decodes, misses,
                "{what}: every decode is the memo's: {c1:?}"
            );
        }
        // The second pass: the groups are the memo's, and with the key
        // table a key read through the memo before goes to its record.
        for who in [w, &r] {
            check(who, &model, &keys, &what);
            check(who, &model, &between, &what);
        }
        let c2 = db.zpage_counts();
        let hits = c2.point_key_hits - c1.point_key_hits;
        if keyed {
            // A read and a count of every key through two handles.
            assert!(
                hits >= 4 * n * 8 / 10 && hits <= 4 * n,
                "{what}: {hits} of {} reads sent to their records: {c2:?}",
                4 * n
            );
        } else {
            assert_eq!(c2.point_key_hits, 0, "{what}: {c2:?}");
        }
        assert_eq!(
            (c2.rawserves, c2.fallbacks),
            (0, 0),
            "{what}: every read served by the form: {c2:?}"
        );
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A scan over a run of unsealed keys dense in the partition's keys, the
/// E mix's hot head: through the cursor that keeps its group across the
/// unsealed keys it meets (`zfile::ZCursor::walk_until`) a scan of fifty
/// opens a group once a group it crosses, where cut by rank it opened one
/// for the seek, one for the fresh walk and one for the read at every
/// unsealed key; it answers the model, on the writer and a handle.
#[test]
fn the_overlay_walk_through_the_cursor_opens_a_group_a_group_it_crosses() {
    let mut opens = Vec::new();
    {
        let name = "overlay-cursor";
        let dir = scratch(name);
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.inline_bytes = 1 << 16;
                // The groups a walk opens are the block body's: the keys
                // here are one run of one width that the stride form
                // would hold, and it opens none.
                o.zpages_stride = ZStride::Off;
            }),
        )
        .unwrap();
        let mut model = Model::new();
        let mut rng = Rng(0xE0E);
        let key = |i: usize| format!("key-{i:08}").into_bytes();
        for i in 0..20_000 {
            let v = suite_value(&mut rng);
            db.append(&key(i), &v);
            model.entry(key(i)).or_default().push(v);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.partitions >= 1 && c.form_files == c.partitions, "{c:?}");
        // The head: every other key of the first two thousand appended to,
        // committed and not sealed, so a window there is half unsealed keys.
        for i in (0..2000).step_by(2) {
            db.append(&key(i), b"u");
            model.entry(key(i)).or_default().push(b"u".to_vec());
        }
        db.commit().unwrap();
        assert_eq!(db.levels().1, 0, "{name}: nothing sealed");
        let r = db.reader().unwrap();
        let w: &Reader = &db;
        let before = db.zpage_counts();
        let mut scans = 0u64;
        for who in [w, &r] {
            for i in (0..2000).step_by(20) {
                let start = key(i);
                same_window(
                    &scanned(who, &start, 50),
                    &window(&model, &start, 50),
                    &format!("{name}: from {i}"),
                );
                scans += 1;
            }
        }
        let after = db.zpage_counts();
        let opened =
            (after.memo_hits + after.memo_misses) - (before.memo_hits + before.memo_misses);
        assert_eq!(after.rawserves + after.fallbacks, 0, "{name}: {after:?}");
        assert!(after.scans > before.scans, "{name}: walks served");
        opens.push((name, opened as f64 / scans as f64));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    // A window of fifty at the head is about twenty-five partition keys
    // and twenty-five unsealed, over two to four groups of the page's
    // sixteen records: the cursor opens those.
    let cursor = opens[0].1;
    assert!(
        cursor <= 6.0,
        "{cursor:.1} opens a scan through the cursor: {opens:?}"
    );
}

/// Out of core a block's build asks the kernel for every piece's records
/// over the block before it reads any (`Reader::pieces_willneed`). With
/// no form published (`commit_forms` off) a handle builds every block its
/// scans touch from the partition and the piece standing over it: under
/// the forced form the gate is away from raw and the builds over the
/// piece ask; with the gate set to raw by hand, as a store in core has
/// it, they ask nothing. The scans answer the
/// same either way.
#[test]
fn a_build_asks_for_its_pieces_pages_together_only_out_of_core() {
    let dir = scratch("willneed");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            // One seal's pieces stand until the test is done with them.
            o.seal_bytes = 1 << 30;
            o.l0_trigger = 1 << 20;
            // The block path, which `forced` leaves off: the builds
            // over the piece are its.
            o.scan_block_cache = true;
            o.commit_forms = false;
        }),
    )
    .unwrap();
    let mut model = ordered_load(&mut db, 4000, 0x11EED);
    db.zpages_settle().unwrap();
    // A scan first, so the seal after it lands near reads; then a piece
    // of updates over every partition.
    let _ = scanned(&db, b"", 5);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut rng = Rng(0x11EED1);
    for k in keys.iter().step_by(7) {
        let v = suite_value(&mut rng);
        db.append(k, &v);
        model.entry(k.clone()).or_default().push(v);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 > 0, "a piece stands");
    let c = db.zpage_counts();
    assert_eq!(c.gate, 2, "the forced form's gate: {c:?}");
    let check = |r: &supdb::Reader, what: &str| {
        for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
            for limit in [1usize, 57, 300] {
                same_window(
                    &scanned(r, &start, limit),
                    &window(&model, &start, limit),
                    &format!(
                        "{what}, from {:?} for {limit}",
                        String::from_utf8_lossy(&start)
                    ),
                );
            }
        }
    };
    // A handle builds its own blocks, from the partition and the piece,
    // with the gate at the form.
    let r = db.reader().unwrap();
    check(&r, "a handle, the gate at the form");
    drop(r);
    let asked = db.zpage_counts().piece_willneeds;
    assert!(asked > 0, "the builds asked for the piece's pages: {asked}");
    // The pieces' directory words, asked before their records; and the
    // piece's heads, asked whole before a bounds walk read them -- at
    // the seal's landing near reads, or at the handle's table.
    let dirs = db.zpage_counts().dir_willneeds;
    assert!(dirs > 0, "the directory words asked for: {dirs}");
    let heads = db.zpage_counts().bounds_head_asks;
    assert!(heads > 0, "the bounds walks' heads asked for: {heads}");
    assert_eq!(
        db.zpage_counts().block_willneeds,
        0,
        "a partition a form file serves is never asked for raw"
    );
    // The gate at the raw form, as a store in core has it: another
    // handle builds the same blocks afresh, and asks nothing.
    db.zgate_set(0);
    let r = db.reader().unwrap();
    check(&r, "a handle, the gate at raw");
    drop(r);
    assert_eq!(
        db.zpage_counts().piece_willneeds,
        asked,
        "with the gate at raw the builds ask nothing"
    );
    assert_eq!(
        db.zpage_counts().dir_willneeds,
        dirs,
        "nor for the directory words"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Out of core a scan asks the kernel for the raw partition records it is
/// about to walk (`Reader::blocks_willneed`): a clean block's records from
/// the seek, and a block's records ahead of its build. A store with no
/// form file (`ZPages::Off`) and the gate set away from raw by hand, as
/// the census leaves it, asks on every walk; with the gate at raw, as a
/// store in core has it, it asks nothing. The
/// scans answer the same either way, over a drained store and over one
/// with unsealed keys.
#[test]
fn a_scan_asks_for_the_raw_records_it_is_about_to_walk_only_out_of_core() {
    let dir = scratch("block-willneed");
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Off,
            partition_bytes: Some(160 << 10),
            scan_block_cache: true,
            commit_forms: false,
            ..Options::default()
        },
    )
    .unwrap();
    let mut model = ordered_load(&mut db, 4000, 0x3B10C);
    let check = |r: &supdb::Reader, model: &Model, what: &str| {
        for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
            for limit in [1usize, 57, 300] {
                same_window(
                    &scanned(r, &start, limit),
                    &window(model, &start, limit),
                    &format!(
                        "{what}, from {:?} for {limit}",
                        String::from_utf8_lossy(&start)
                    ),
                );
            }
        }
    };
    // The gate as the census leaves it: the drained store's walks ask.
    db.zgate_set(1);
    let r = db.reader().unwrap();
    check(&r, &model, "drained, the gate at the census");
    drop(r);
    let drained = db.zpage_counts().block_willneeds;
    assert!(
        drained > 0,
        "the drained walks asked for their records: {drained}"
    );
    // Unsealed keys over every block: the builds ask too.
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut rng = Rng(0x3B10C1);
    for k in keys.iter().step_by(5) {
        let v = suite_value(&mut rng);
        db.append(k, &v);
        model.entry(k.clone()).or_default().push(v);
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    check(&r, &model, "unsealed keys, the gate at the census");
    drop(r);
    let built = db.zpage_counts().block_willneeds;
    assert!(
        built > drained,
        "the builds asked for their records: {built}"
    );
    // The gate at raw: the same walks and builds afresh, nothing asked.
    db.zgate_set(0);
    let r = db.reader().unwrap();
    check(&r, &model, "the gate at raw");
    drop(r);
    assert_eq!(
        db.zpage_counts().block_willneeds,
        built,
        "with the gate at raw nothing is asked"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A settle's resolve seeks one stride of a partition's heads, a page cold
/// under a bound: out of core the heads are asked for ahead of the
/// resolves (`OrdIndex::willneed_heads`), runs of them where the batch is
/// dense in the partition and the strides of the keys a window ahead
/// where it is sparse, and the scans agree with the model either way. A
/// block's build asks nothing, since its one page of heads faults beside
/// the records' ask already; the gate at raw asks nothing.
#[test]
fn a_settle_asks_for_the_heads_its_resolves_will_seek_only_out_of_core() {
    let dir = scratch("head-willneed");
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Off,
            partition_bytes: Some(160 << 10),
            scan_block_cache: true,
            upkeep: supdb::Upkeep::Inline,
            publish_in_background: false,
            ..Options::default()
        },
    )
    .unwrap();
    let mut model = ordered_load(&mut db, 4000, 0x3B10D);
    let check = |db: &Db, model: &Model, what: &str| {
        for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
            for limit in [1usize, 57, 300] {
                same_window(
                    &scanned(db, &start, limit),
                    &window(model, &start, limit),
                    &format!(
                        "{what}, from {:?} for {limit}",
                        String::from_utf8_lossy(&start)
                    ),
                );
            }
        }
    };
    db.zgate_set(1);
    // A scan first: the commit after it files its batch into the forms,
    // which a commit far from a scan does not, and that settle is what
    // asks. The
    // drained store's scans build their blocks and ask for no heads.
    check(&db, &model, "drained, the gate at the census");
    assert_eq!(
        db.zpage_counts().head_asks,
        0,
        "a drained store's builds ask for no heads"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut rng = Rng(0x3B10D1);
    // Dense: every fifth key, the pages of heads shared, runs asked.
    for k in keys.iter().step_by(5) {
        let v = suite_value(&mut rng);
        db.append(k, &v);
        model.entry(k.clone()).or_default().push(v);
    }
    db.commit().unwrap();
    let dense = db.zpage_counts().head_asks;
    assert!(dense > 0, "a dense batch's settle asked for heads: {dense}");
    check(&db, &model, "a dense batch settled, the gate at the census");
    // Sparse: three keys pages apart, a stride each ahead of its turn.
    for i in [100usize, 2000, 3900] {
        let v = suite_value(&mut rng);
        db.append(&keys[i], &v);
        model.entry(keys[i].clone()).or_default().push(v);
    }
    db.commit().unwrap();
    let sparse = db.zpage_counts().head_asks;
    assert!(
        sparse > dense,
        "a sparse batch's settle asked for heads: {dense} then {sparse}"
    );
    check(
        &db,
        &model,
        "a sparse batch settled, the gate at the census",
    );
    // The gate at raw: the same settle asks nothing.
    db.zgate_set(0);
    for k in keys.iter().skip(2).step_by(7) {
        let v = suite_value(&mut rng);
        db.append(k, &v);
        model.entry(k.clone()).or_default().push(v);
    }
    db.commit().unwrap();
    assert_eq!(
        db.zpage_counts().head_asks,
        sparse,
        "with the gate at raw no heads are asked for"
    );
    check(&db, &model, "the gate at raw");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Away from the raw gate a mapping's pages leave the page cache between
/// two seeks of them, and the ordered index is what every seek of a raw
/// partition reads. So the segment work copies a raw-served partition's
/// heads into the process's own memory (`Options::heads_owned`) and the
/// index reads the copy: nothing is copied in core; out of core every
/// partition's heads are, eight bytes a key; and with the index files put
/// out of the cache the scans and a settled batch read none of them back,
/// where without the option they do.
#[cfg(target_os = "linux")]
#[test]
fn a_raw_partitions_heads_are_held_in_memory_out_of_core() {
    for owned in [true, false] {
        let dir = scratch(&format!("heads-owned-{owned}"));
        let mut db = Db::create(
            &dir,
            Options {
                zpages: ZPages::Off,
                partition_bytes: Some(160 << 10),
                scan_block_cache: true,
                heads_owned: owned,
                ..Options::default()
            },
        )
        .unwrap();
        let mut model = ordered_load(&mut db, 4000, 0x3B10F);
        db.settle().unwrap();
        let check = |db: &Db, model: &Model, what: &str| {
            for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
                for limit in [1usize, 57, 300] {
                    same_window(
                        &scanned(db, &start, limit),
                        &window(model, &start, limit),
                        &format!(
                            "{what}, from {:?} for {limit}",
                            String::from_utf8_lossy(&start)
                        ),
                    );
                }
            }
        };
        let ord_files = || -> Vec<PathBuf> {
            common::store_paths(&dir)
                .into_iter()
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("ord-"))
                })
                .collect()
        };
        let parts = common::store_names(&dir)
            .iter()
            .filter(|n| n.starts_with("par-"))
            .count() as u64;
        assert!(parts >= 2, "several partitions: {parts}");
        // Out of core with no scan in the store's life nothing is copied,
        // however long the segment work looks: a load nothing scans seeks
        // no heads.
        db.zgate_set(1);
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(
            db.heads_owned_counts(),
            (0, 0, 0),
            "nothing copied before a scan"
        );
        // Nor in core, scanned.
        db.zgate_set(0);
        check(&db, &model, "in core");
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(db.heads_owned_counts(), (0, 0, 0), "nothing copied in core");
        // Out of core and scanned: every partition's heads, a few a look.
        db.zgate_set(1);
        if owned {
            common::wait_for("every partition's heads copied", || {
                db.heads_owned_counts().0 >= parts
            });
        } else {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let (made, given, bytes) = db.heads_owned_counts();
        if owned {
            assert_eq!(
                (made, given),
                (parts, 0),
                "every partition's heads copied, none given back"
            );
            assert_eq!(bytes, 8 * model.len() as u64, "eight bytes a key");
        } else {
            assert_eq!((made, given, bytes), (0, 0, 0), "the mapping throughout");
        }
        // The index files out of the page cache, then scans and a settled
        // batch: the copies are what they read.
        for f in ord_files() {
            unmap_pages(&f);
            evict(&f);
        }
        let (size, before) = resident_under(&dir, "ord-");
        assert!(
            before < size / 2,
            "{before} of {size} resident after the eviction"
        );
        check(&db, &model, "out of core, the index files evicted");
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let mut rng = Rng(0x3B10F1);
        for k in keys.iter().step_by(5) {
            let v = suite_value(&mut rng);
            db.append(k, &v);
            model.entry(k.clone()).or_default().push(v);
        }
        db.commit().unwrap();
        check(&db, &model, "a batch settled");
        let (_, after) = resident_under(&dir, "ord-");
        if owned {
            assert!(
                after <= before,
                "no seek read the mapping: {before} resident before, {after} after"
            );
        } else {
            assert!(
                after > before,
                "the seeks read the mapping back: {before} resident before, {after} after"
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A partition a form file serves is sought through the form's fence, and
/// no seek reads its heads: none is copied while the files serve, the
/// copies made once the gate leaves the form (the test's seam: the census,
/// with no controller to cover anything) are given back when the files
/// serve again, through the epoch a reader that loaded a copy's address is
/// pinned under, and the reads are right throughout.
#[cfg(target_os = "linux")]
#[test]
fn a_partitions_heads_are_given_back_where_a_form_file_serves_it() {
    let dir = scratch("heads-given-back");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.scan_block_cache = true;
        }),
    )
    .unwrap();
    let model = ordered_load(&mut db, 4000, 0x3B110);
    db.zpages_settle().unwrap();
    let check = |db: &Db, what: &str| {
        for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
            for limit in [1usize, 57, 300] {
                same_window(
                    &scanned(db, &start, limit),
                    &window(&model, &start, limit),
                    &format!(
                        "{what}, from {:?} for {limit}",
                        String::from_utf8_lossy(&start)
                    ),
                );
            }
        }
    };
    let c = db.zpage_counts();
    assert!(
        c.partitions >= 2 && c.form_files == c.partitions,
        "every partition covered: {c:?}"
    );
    // Scanned, the files serving: nothing copied.
    check(&db, "covered");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(
        db.heads_owned_counts(),
        (0, 0, 0),
        "no copy under the form files"
    );
    // The gate at the census: the raw form serves every partition.
    db.zgate_set(1);
    common::wait_for("every partition's heads copied", || {
        db.heads_owned_counts().0 >= c.partitions
    });
    let (made, _, bytes) = db.heads_owned_counts();
    assert_eq!(made, c.partitions, "every partition's heads copied");
    assert_eq!(bytes, 8 * model.len() as u64, "eight bytes a key");
    check(&db, "raw-served, the heads copied");
    // A handle holding a snapshot from before the copies are given back:
    // it may have loaded a copy's address, so none is freed while it
    // holds, and all are once it lets go.
    let held = db.reader().unwrap();
    held.snapshot();
    db.zgate_set(2);
    common::wait_for("the copies given back", || db.heads_owned_counts().2 == 0);
    let (made, given, bytes) = db.heads_owned_counts();
    assert_eq!(bytes, 0, "no copy held under the form files");
    assert_eq!(given, made, "every copy made was given back");
    check(&db, "the form files serving, the copies given back");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(
        db.heads_retired_waiting() as u64,
        given,
        "every copy given back waits for the handle pinned before it"
    );
    held.release();
    drop(held);
    // Nothing reads or writes the store from here to the assertion: the
    // look that gave the copies up is what frees them, on a later turn.
    common::wait_for(
        "the copies freed once no reader is pinned before them",
        || db.heads_retired_waiting() == 0,
    );
    check(&db, "the copies freed");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A copy of a partition's heads the kernel will not map is no copy: the
/// partition goes on read through its mapping, as it is before any copy,
/// the reads right, and the next look asks again and copies once the
/// kernel gives the block (`own_heads`; the store's refusal stands in for
/// the kernel's, `Db::refuse_blocks`).
#[cfg(target_os = "linux")]
#[test]
fn a_heads_copy_refused_leaves_the_partition_on_its_mapping() {
    let dir = scratch("heads-refused");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.scan_block_cache = true;
        }),
    )
    .unwrap();
    let model = ordered_load(&mut db, 4000, 0x3B111);
    db.zpages_settle().unwrap();
    let check = |db: &Db, what: &str| {
        for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
            for limit in [1usize, 57, 300] {
                same_window(
                    &scanned(db, &start, limit),
                    &window(&model, &start, limit),
                    &format!(
                        "{what}, from {:?} for {limit}",
                        String::from_utf8_lossy(&start)
                    ),
                );
            }
        }
    };
    let c = db.zpage_counts();
    assert!(c.partitions >= 2, "the premise, partitions to copy: {c:?}");
    // Scans near, so a look copies (`scans_near`), and nothing copied
    // under the form files.
    check(&db, "covered");
    assert_eq!(db.heads_owned_counts(), (0, 0, 0), "nothing copied yet");
    // Every copy refused while the gate leaves the form: each look asks
    // for every partition's and is refused.
    db.refuse_blocks(supdb::db::BlockSite::Heads, 0, u64::MAX);
    db.zgate_set(1);
    common::wait_for_with(
        || {
            check(&db, "while refused");
            db.blocks_refused() >= 2 * c.partitions as usize
        },
        || {
            format!(
                "two looks refused at every partition: {} refused",
                db.blocks_refused()
            )
        },
    );
    assert_eq!(db.heads_owned_counts(), (0, 0, 0), "no copy made");
    check(&db, "the copies refused");
    // The refusal lifted: the next look copies every partition's.
    db.refuse_blocks(supdb::db::BlockSite::Heads, 0, 0);
    common::wait_for("every partition's heads copied once given", || {
        check(&db, "the refusal lifted");
        db.heads_owned_counts().0 >= c.partitions
    });
    let (made, _, bytes) = db.heads_owned_counts();
    assert_eq!(
        made, c.partitions,
        "every partition's heads copied once given"
    );
    assert_eq!(bytes, 8 * model.len() as u64, "eight bytes a key");
    check(&db, "the copies made");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under the form's gate a copy is for a partition the form has declined,
/// not for one the raw form is serving until its file is attached: every
/// partition a merge lands is the second kind for a moment, and copied then
/// it gave the copy back at once -- ninety-two copies and ninety-two given
/// back over a lag sweep at ten million keys. A partition whose build is
/// held is not copied however long it waits; one under the size floor,
/// which no file will serve, is.
#[cfg(target_os = "linux")]
#[test]
fn under_the_forms_gate_a_declined_partitions_heads_are_copied_and_a_waiting_ones_are_not() {
    let scans = |db: &Db, model: &Model, what: &str| {
        for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
            same_window(
                &scanned(db, &start, 57),
                &window(model, &start, 57),
                &format!("{what}, from {:?}", String::from_utf8_lossy(&start)),
            );
        }
    };
    // Waiting: the builds held, the raw form serving, scans near.
    let dir = scratch("heads-waiting");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.scan_block_cache = true;
        }),
    )
    .unwrap();
    db.hold_zpage_build(true);
    let model = ordered_load(&mut db, 4000, 0x3B111);
    scans(&db, &model, "waiting for the builds");
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(db.zpage_counts().form_files, 0, "no file attached yet");
    assert_eq!(
        db.heads_owned_counts(),
        (0, 0, 0),
        "a partition waiting for its file is not copied"
    );
    db.hold_zpage_build(false);
    db.zpages_settle().unwrap();
    scans(&db, &model, "the files serving");
    assert_eq!(db.heads_owned_counts(), (0, 0, 0), "nor one a file serves");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // Declined: the engine's own floor over partitions of a hundred and
    // sixty kilobytes.
    let dir = scratch("heads-declined");
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Always,
            partition_bytes: Some(160 << 10),
            scan_block_cache: true,
            ..Options::default()
        },
    )
    .unwrap();
    let model = ordered_load(&mut db, 4000, 0x3B112);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.partitions >= 2 && c.declined_small == c.partitions,
        "every partition declined for its size: {c:?}"
    );
    scans(&db, &model, "declined");
    common::wait_for("every declined partition's heads copied", || {
        db.heads_owned_counts().0 >= c.partitions
    });
    let (made, given, bytes) = db.heads_owned_counts();
    assert_eq!((made, given), (c.partitions, 0), "copied and kept");
    assert_eq!(bytes, 8 * model.len() as u64, "eight bytes a key");
    scans(&db, &model, "declined, the heads copied");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A block cache granted the raw records' place
/// (`Options::scan_cache_copies_fit`) makes the controller's model say the
/// raw form does not fit, of a store nothing will be bought for: the page
/// cache's budget falls by the copies, the records they stand in for are
/// still counted against it, and the grant stands only far from the point
/// reads whose faults buy a form. At the census a misfit withholds the
/// copies of the heads, so every partition landed after the grant read
/// them through a mapping the bound could take. A grant standing reads as
/// the store left raw, and every partition's heads are copied; and a grant
/// a point read took back leaves the model's word alone. The page cache's budget is the
/// test's seam and falls by what the cache holds, as the platform's does.
#[cfg(target_os = "linux")]
#[test]
fn a_cache_in_the_records_place_has_the_heads_copied_at_the_census() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        /// A grant standing.
        Beside,
        /// The grant taken back by a point read.
        TakenBack,
        /// No grant: the cache's own budget never binds,
        /// and the misfit is its bytes all the same.
        NoGrant,
        /// No grant, the misfit the cache's, and a point read near.
        NoGrantNear,
        /// No grant, far from point reads, and a misfit the cache's
        /// bytes given back would not mend.
        NotTheCaches,
    }
    let no_grant = |c: Case| matches!(c, Case::NoGrant | Case::NoGrantNear | Case::NotTheCaches);
    let copies = |c: Case| matches!(c, Case::Beside | Case::NoGrant);
    // What the bound leaves beside the raw form, to begin with.
    const SLACK: u64 = 64 << 10;
    let run = |name: &str, case: Case| {
        let (dir, mut db, mut model, inject) = auto_store_loaded(
            name,
            1 << 30,
            0.0,
            FAULT_40US,
            |o| {
                o.seal_bytes = 4 << 20;
                o.partition_bytes = Some(64 << 10);
                o.l0_trigger = 64;
                o.scan_block_cache = true;
                o.scan_cache_ahead = false;
                o.commit_forms = true;
                o.forms_settle_backlog_pct = 0;
                o.scan_cache_auto_bytes = if no_grant(case) { 1 << 30 } else { 1 << 10 };
                o.scan_cache_auto_room = true;
                o.scan_cache_copies_fit = !no_grant(case);
                o.heads_owned = true;
                o.upkeep = supdb::Upkeep::Inline;
            },
            |_| {},
            |db| ordered_load(db, 3000, 0x4EAD5),
        );
        let scan = |db: &Db, model: &Model, what: &str| {
            for start in [b"".to_vec(), spaced_key(1000), spaced_key(2500)] {
                same_window(
                    &scanned(db, &start, 57),
                    &window(model, &start, 57),
                    &format!("{name}: {what}, from {:?}", String::from_utf8_lossy(&start)),
                );
            }
        };
        let c = db.zpage_counts();
        let parts = c.partitions;
        assert!(parts >= 2, "{name}: {c:?}");
        assert_eq!((c.phase, c.gate), (0, 0), "{name}: FITS to begin with");
        scan(&db, &model, "loaded");
        assert!(db.points_far(), "{name}: a store only scanned");
        // The raw form's bytes, from the room under a budget past them.
        let (_, _, room, _) = db.cache_place(1 << 30);
        let raw = (1u64 << 30) - room as u64;
        let budget = |db: &Db| (raw + SLACK).saturating_sub(db.block_cache_bytes() as u64);
        // Twenty blocks, a key of each a round, until every one is dense
        // and a copy: the first crossing of the cache's budget grows into
        // the slack, and the second is granted the records' place.
        // A cache of two rounds is a sliver of the raw form, for the case
        // whose misfit its bytes are not to cover.
        let rounds = if case == Case::NotTheCaches { 2 } else { 24 };
        let mut rng = Rng(0xBE51DE);
        for round in 1..=rounds {
            for b in 0..20usize {
                let k = spaced_key(b * 64 + 1 + round % 24);
                let v = suite_value(&mut rng);
                db.append(&k, &v);
                model.get_mut(&k).unwrap().push(v);
            }
            inject.set_budget(budget(&db));
            db.commit().unwrap();
            scan(&db, &model, &format!("round {round}"));
        }
        assert_eq!(
            (
                db.stats().reader.cache_copies_grants,
                db.stats().reader.cache_copies_revokes
            ),
            (u64::from(!no_grant(case)), 0),
            "{name}: the records' place granted or not, {} B held",
            db.block_cache_bytes()
        );
        assert!(db.block_cache_bytes() > 0, "{name}: copies held");
        assert_eq!(
            db.heads_owned_counts(),
            (0, 0, 0),
            "{name}: nothing copied at the raw gate"
        );
        if case == Case::TakenBack {
            let last = spaced_key(2999);
            assert_eq!(db.count(&last).unwrap(), 1);
            assert!(!db.points_far(), "{name}: a point read is near");
            let k = spaced_key(2);
            let v = suite_value(&mut rng);
            db.append(&k, &v);
            model.get_mut(&k).unwrap().push(v);
            inject.set_budget(budget(&db));
            db.commit().unwrap();
            assert_eq!(
                (
                    db.stats().reader.cache_copies_grants,
                    db.stats().reader.cache_copies_revokes
                ),
                (1, 1),
                "{name}: taken back"
            );
        }
        if case == Case::NoGrantNear {
            let last = spaced_key(2999);
            assert_eq!(db.count(&last).unwrap(), 1);
            assert!(!db.points_far(), "{name}: a point read is near");
            let k = spaced_key(2);
            let v = suite_value(&mut rng);
            db.append(&k, &v);
            model.get_mut(&k).unwrap().push(v);
            db.commit().unwrap();
        }
        // The model's misfit, held at the census by the group's pressure.
        // The misfit a grant made goes with the copies a taking back
        // sheds, so there the seam says one for the model to read.
        let seam = if matches!(case, Case::TakenBack | Case::NotTheCaches) {
            SLACK
        } else {
            budget(&db)
        };
        assert!(
            case != Case::NotTheCaches || SLACK + (db.block_cache_bytes() as u64) < raw,
            "{name}: a misfit the cache's bytes do not cover"
        );
        inject.set_budget(seam);
        inject.set_refault_rate(1_000_000.0);
        wait_secs(&db, 3, 1);
        let c = db.zpage_counts();
        assert_eq!((c.phase, c.gate), (1, 1), "{name}: SUSPECT: {c:?}");
        assert!(
            c.model_hash_bytes + c.model_record_bytes > seam,
            "{name}: the model's populations past a budget of {seam}: {c:?}"
        );
        scan(&db, &model, "the census");
        let t = std::time::Instant::now();
        while copies(case) && db.heads_owned_counts().0 < parts && t.elapsed().as_secs() < 20 {
            wait_secs(&db, 1, 1);
        }
        if !copies(case) {
            wait_secs(&db, 3, 1);
        }
        let c = db.zpage_counts();
        assert_eq!((c.phase, c.gate), (1, 1), "{name}: still SUSPECT: {c:?}");
        let (made, given, bytes) = db.heads_owned_counts();
        if copies(case) {
            assert_eq!((made, given), (parts, 0), "{name}: every partition's heads");
            assert_eq!(bytes, 8 * model.len() as u64, "{name}: eight bytes a key");
            assert_eq!(
                db.stats().heads_beside_copies,
                parts,
                "{name}: each for the cache in the records' place, the model saying misfit"
            );
        } else {
            assert_eq!(
                (made, given, bytes),
                (0, 0, 0),
                "{name}: the model's word alone, and it says misfit"
            );
            assert_eq!(db.stats().heads_beside_copies, 0, "{name}");
        }
        scan(&db, &model, "after the look");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    };
    run("heads-beside-copies", Case::Beside);
    run("heads-beside-taken-back", Case::TakenBack);
    run("heads-beside-no-grant", Case::NoGrant);
    run("heads-beside-no-grant-near", Case::NoGrantNear);
    run("heads-beside-not-the-caches", Case::NotTheCaches);
}

/// Under the raw gate the controller is asking nothing, its model saying
/// the pages a read touches fit, and the heads are the page cache's to
/// hold -- which it does not once the store's files whole, every segment's
/// regions and its ordered index, have outgrown the share of the budget
/// that leaves the cache's other tenants theirs: the group then comes to
/// its limit whatever the model says, and the kernel takes the pages
/// written once and never read first, the ordered indexes of partitions
/// just landed. So past that line the heads of a scanned store are copied
/// under the raw gate too, and of every partition landed after, the line
/// crossed back or not; at the line none is.
#[cfg(target_os = "linux")]
#[test]
fn under_the_raw_gate_heads_are_copied_once_the_stores_files_outgrow_the_fill() {
    // The fill share, written out: 0.85 of the budget.
    let fill = |budget: u64| (budget as f64 * 0.85) as u64;
    let scan = |db: &Db, model: &Model, what: &str| {
        let first = model.keys().next().unwrap().clone();
        same_window(&scanned(db, &first, 50), &window(model, &first, 50), what);
    };
    let raw_gate = |db: &Db, what: &str| {
        let c = db.zpage_counts();
        assert_eq!(
            (c.phase, c.gate),
            (0, 0),
            "{what}: FITS, the raw gate: {c:?}"
        );
    };
    let (dir, mut db, mut model, inject) =
        auto_store_with("heads-past-fill", 1 << 40, 0.0, FAULT_40US, |_| {}, |_| {});
    let parts = db.zpage_counts().partitions;
    // Scanned, the budget far over the store: nothing.
    scan(&db, &model, "the raw gate, scanned");
    wait_secs(&db, 3, 1);
    raw_gate(&db, "a budget far over the store");
    assert_eq!(db.heads_owned_counts(), (0, 0, 0), "far under the line");
    // The store whole is more than the pages a read touches: the
    // ordered indexes are in it.
    let c = db.zpage_counts();
    let whole = c.model_whole_bytes;
    let touched = c.model_hash_bytes + c.model_record_bytes;
    assert!(
        whole >= touched + 8 * model.len() as u64,
        "the store whole holds its indexes: {whole} over {touched}"
    );
    // The budget whose fill share is the store whole, to the byte: at
    // the line and not past it, and the model's populations well
    // inside it. Nothing.
    let mut at = whole * 100 / 85;
    while fill(at) < whole {
        at += 1;
    }
    assert_eq!(fill(at), whole);
    assert!(fill(at - 1) < whole && touched < at - 1);
    inject.set_budget(at);
    scan(&db, &model, "at the line");
    wait_secs(&db, 3, 1);
    raw_gate(&db, "at the line");
    assert_eq!(db.heads_owned_counts(), (0, 0, 0), "at the line, not past");
    // One byte less of budget: past the line, and every partition's
    // heads are copied.
    inject.set_budget(at - 1);
    scan(&db, &model, "past the line");
    let t = std::time::Instant::now();
    while db.heads_owned_counts().0 < parts && t.elapsed().as_secs() < 20 {
        wait_secs(&db, 1, 1);
    }
    raw_gate(&db, "past the line");
    let (made, given, bytes) = db.heads_owned_counts();
    assert_eq!((made, given), (parts, 0), "every partition's heads copied");
    assert_eq!(bytes, 8 * model.len() as u64);
    assert_eq!(db.stats().heads_past_fill, parts, "each for the line");
    assert_eq!(db.stats().heads_beside_copies, 0);
    scan(&db, &model, "after the look");
    // Past once, the store is one whose cache the kernel shrinks: with
    // the budget far over it again, the partitions a rewrite lands
    // have their heads copied all the same, and none is given back.
    inject.set_budget(1 << 40);
    wait_secs(&db, 3, 1);
    rewrite_every_key(&mut db, &mut model, "after");
    scan(&db, &model, "rewritten");
    let landed = db.zpage_counts().partitions;
    let t = std::time::Instant::now();
    while db.heads_owned_counts().2 < 8 * model.len() as u64 && t.elapsed().as_secs() < 20 {
        wait_secs(&db, 1, 1);
    }
    raw_gate(&db, "rewritten");
    let (made2, given2, bytes2) = db.heads_owned_counts();
    assert_eq!(
        bytes2,
        8 * model.len() as u64,
        "the landed partitions' heads"
    );
    assert_eq!((made2, given2), (made + landed, 0));
    assert_eq!(db.stats().heads_past_fill, made2);
    scan(&db, &model, "the copies of the landed partitions");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The store whole is the level-0 pieces' files with the partitions': a
/// burst seals pieces into the cache beside partitions the model goes on
/// reading as fitting, the pieces being in neither population a read
/// touches, and it is they that carry the store past the line.
#[cfg(target_os = "linux")]
#[test]
fn a_bursts_pieces_carry_a_store_past_the_fill_line() {
    let fill = |budget: u64| (budget as f64 * 0.85) as u64;
    let scan = |db: &Db, model: &Model, what: &str| {
        let first = model.keys().next().unwrap().clone();
        same_window(&scanned(db, &first, 50), &window(model, &first, 50), what);
    };
    let (dir, mut db, mut model, inject) = auto_store_with(
        "heads-past-fill-pieces",
        1 << 40,
        0.0,
        FAULT_40US,
        |o| {
            // The burst's piece stands until the test is done with it.
            o.l0_trigger = 1 << 20;
        },
        |_| {},
    );
    let parts = db.zpage_counts().partitions;
    scan(&db, &model, "the store as loaded");
    wait_secs(&db, 3, 1);
    let c = db.zpage_counts();
    let whole = c.model_whole_bytes;
    let touched = c.model_hash_bytes + c.model_record_bytes;
    // A budget whose fill share leaves the store whole a quarter of a
    // mebibyte to grow by: under the line, and nothing copied.
    let room = 256u64 << 10;
    let mut budget = (whole + room) * 100 / 85;
    while fill(budget) < whole + room {
        budget += 1;
    }
    inject.set_budget(budget);
    scan(&db, &model, "under the line");
    wait_secs(&db, 3, 1);
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (0, 0), "FITS, the raw gate: {c:?}");
    assert_eq!(db.heads_owned_counts(), (0, 0, 0), "under the line");
    // A burst of more than that, sealed to a piece no merge folds: a
    // quarter of the keys written again.
    let keys: Vec<Vec<u8>> = model.keys().step_by(4).cloned().collect();
    for chunk in keys.chunks(250) {
        for k in chunk {
            let v = vec![b'p'; 100];
            db.put(k, &v);
            model.insert(k.clone(), vec![v]);
        }
        db.commit().unwrap();
    }
    db.seal().unwrap();
    db.settle().unwrap();
    scan(&db, &model, "the piece standing");
    let t = std::time::Instant::now();
    while db.heads_owned_counts().0 < parts && t.elapsed().as_secs() < 20 {
        wait_secs(&db, 1, 1);
    }
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (0, 0), "FITS, the raw gate: {c:?}");
    assert_eq!(c.partitions, parts, "no merge has folded the piece: {c:?}");
    assert_eq!(
        c.model_hash_bytes + c.model_record_bytes,
        touched,
        "the piece is in neither population a read touches"
    );
    assert!(
        c.model_whole_bytes > whole + room,
        "and in the store whole: {} over {whole}",
        c.model_whole_bytes
    );
    assert_eq!(
        (db.heads_owned_counts().0, db.stats().heads_past_fill),
        (parts, parts),
        "every partition's heads copied for the line the piece crossed"
    );
    scan(&db, &model, "the copies");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// At the census under the controller a copy is for a store the model says
/// fits, whose census is the group's pressure: such a store sits there for
/// as long as its writes make the group refault, every seek of it reads
/// its heads, and they are copied. A store the model says does not fit is
/// one the controller is weighing a purchase for, and neither while it
/// weighs nor while it builds is a copy made -- the copies made between a
/// crossing and its install read every index file from the device beside
/// the first scans after a load, to be given back at the install.
#[cfg(target_os = "linux")]
#[test]
fn at_the_census_the_controller_copies_heads_only_where_the_model_says_the_store_fits() {
    let scan = |db: &Db, model: &Model, what: &str| {
        let first = model.keys().next().unwrap().clone();
        same_window(&scanned(db, &first, 50), &window(model, &first, 50), what);
    };
    // Pressure with room: the budget far over the store, the group
    // refaulting. SUSPECT stands, the store is scanned, the heads copied.
    let (dir, db, model, _inject) =
        auto_store("heads-census-fits", 1 << 40, 1_000_000.0, FAULT_40US);
    let parts = db.zpage_counts().partitions;
    wait_secs(&db, 3, 1);
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT on the pressure: {c:?}");
    assert_eq!(db.heads_owned_counts().0, 0, "nothing copied before a scan");
    scan(&db, &model, "the census, scanned");
    let t = std::time::Instant::now();
    while db.heads_owned_counts().0 < parts && t.elapsed().as_secs() < 20 {
        wait_secs(&db, 1, 1);
    }
    let (made, given, bytes) = db.heads_owned_counts();
    assert_eq!((made, given), (parts, 0), "every partition's heads copied");
    assert_eq!(bytes, 8 * model.len() as u64);
    assert_eq!(
        db.stats().heads_beside_copies,
        0,
        "by the model's word, none for a grant of the records' place"
    );
    assert_eq!(
        db.stats().heads_past_fill,
        0,
        "and none for the fill line, which is the raw gate's"
    );
    scan(&db, &model, "the heads copied");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    // A misfit with no evidence yet: SUSPECT stands while the controller
    // waits for the reads' faults, and nothing is copied meanwhile.
    let (dir, db, model, _inject) = suspect_store("heads-census-weighs");
    scan(&db, &model, "weighing, scanned");
    wait_secs(&db, 3, 1);
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "still SUSPECT: {c:?}");
    assert_eq!(
        db.heads_owned_counts(),
        (0, 0, 0),
        "no copy while the controller weighs a purchase"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    // A purchase in progress: driven to the build by point reads, which
    // seek no heads, the build held, and the store scanned while it
    // builds. No copy is made for a store the controller is covering,
    // while it builds or once the files serve.
    let (dir, db, model, inject) = blocked_store("heads-census-buys");
    let first = model.keys().next().unwrap().clone();
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    db.hold_zpage_build(true);
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 2, 400),
        "building: {:?}",
        db.zpage_counts()
    );
    common::wait_for("the build at its hold", || db.zpage_build_waiting());
    same_window(
        &scanned(&db, &first, 50),
        &window(&model, &first, 50),
        "building, scanned",
    );
    wait_steps(&db, 3);
    let c = db.zpage_counts();
    assert_eq!((c.gate, c.phase), (1, 2), "{c:?}");
    assert_eq!(
        db.heads_owned_counts(),
        (0, 0, 0),
        "no copy while the controller buys"
    );
    db.hold_zpage_build(false);
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 200),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    same_window(
        &scanned(&db, &first, 50),
        &window(&model, &first, 50),
        "the files serving",
    );
    assert_eq!(
        db.heads_owned_counts(),
        (0, 0, 0),
        "nor once the files serve"
    );
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sample on its thread is a job of the controller's the injected clock
/// waits for (`running`). The sampler's thread is of the idle class, and a
/// sample asked at a store's first step came back two ticks later on a
/// quiet host and not in six on a slow one: the clock had moved under it,
/// the controller asked for it again at every step, said nothing of
/// leaving the store raw while it asked, and the test above read a copy
/// made beside (five runs in six of this binary built with coverage
/// instrumentation). Here the sample is held on its thread from the
/// store's first step (`Reader::hold_zpage_thread`), which takes no time
/// on the clock as a held build takes none, and the hold is then lifted:
/// by the counts read under the hold the sample is on its thread and has
/// not ended, with no hold set, which is the race made as wide as it goes,
/// and the wait says a job is running. The first move of the clock after
/// it waits for the sample's end, its tick takes the sample in, and no
/// copy is then made beside.
#[cfg(target_os = "linux")]
#[test]
fn the_injected_clock_waits_for_a_sample_on_its_thread() {
    let (dir, db, model, _inject) = auto_store_with(
        "sample-in-flight",
        1 << 40,
        1_000_000.0,
        FAULT_40US,
        |_| {},
        |db| db.hold_zpage_thread(supdb::db::ZThread::Sample, true, std::time::Duration::ZERO),
    );
    let parts = db.zpage_counts().partitions;
    common::wait_for("the sample at its hold", || {
        db.zpage_thread_held(supdb::db::ZThread::Sample)
    });
    let held = db.zpage_counts();
    assert_eq!(
        (held.samples, held.sample_ends, held.samples_collected),
        (1, 0, 0),
        "the sample is on its thread: {held:?}"
    );
    assert!(!running(&db, &held), "held, it takes no time on the clock");
    db.hold_zpage_thread(supdb::db::ZThread::Sample, false, std::time::Duration::ZERO);
    assert!(
        running(&db, &held),
        "a sample on its thread, not held, is a job the clock waits for: {held:?}"
    );
    advance_tick(&db, std::time::Duration::from_secs(1));
    let c = db.zpage_counts();
    assert!(
        c.sample_ends >= 1 && c.samples_collected == 1,
        "the move waited for the sample's end, and its tick took it in: {c:?}"
    );
    // That sample was of the store before its load, and the controller
    // asks again: each move waits for the one in flight, so the store is
    // scanned with every sample asked for taken in.
    wait_secs(&db, 3, 1);
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT on the pressure: {c:?}");
    assert_eq!(c.samples, c.samples_collected, "no sample in flight: {c:?}");
    assert!(c.sampled >= parts, "and the partitions sampled: {c:?}");
    let first = model.keys().next().unwrap().clone();
    same_window(
        &scanned(&db, &first, 50),
        &window(&model, &first, 50),
        "the census, scanned",
    );
    let t = std::time::Instant::now();
    while db.heads_owned_counts().0 < parts && t.elapsed().as_secs() < 20 {
        wait_secs(&db, 1, 1);
    }
    assert_eq!(
        db.heads_owned_counts().0,
        parts,
        "every partition's heads copied"
    );
    assert_eq!(
        db.stats().heads_beside_copies,
        0,
        "by the model's word, none for a grant of the records' place"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `Db::crash` returns only once nothing of the store runs, and the count
/// it waits on (`Life`) is what says so. A sample held on its thread when
/// the store is crashed ends there and counts its end as one that ran does
/// (`ZCounts::sample_ends`), and it is slow to leave: the hold keeps it
/// fifty milliseconds past the store's death before it ends. A handle
/// claimed before the crash reads the thread's end at the crash's return,
/// which it can only where the crash waited for the thread: held without
/// the delay the thread was gone a tenth of a millisecond after the
/// store's death, the crash took longer than that whatever it waited for,
/// and a thread taken out of the count failed no test.
#[cfg(target_os = "linux")]
#[test]
fn a_sample_held_at_a_crash_ends_and_says_so() {
    let (dir, db, _model, _inject) = auto_store_with(
        "sample-held-crash",
        1 << 40,
        1_000_000.0,
        FAULT_40US,
        |_| {},
        |db| {
            db.hold_zpage_thread(
                supdb::db::ZThread::Sample,
                true,
                std::time::Duration::from_millis(50),
            )
        },
    );
    common::wait_for("the sample at its hold", || {
        db.zpage_thread_held(supdb::db::ZThread::Sample)
    });
    let r = db.reader().unwrap();
    let c = r.zpage_counts();
    assert_eq!((c.samples, c.sample_ends), (1, 0), "held: {c:?}");
    db.crash();
    let c = r.zpage_counts();
    assert_eq!(
        (c.samples, c.sample_ends, c.sampled),
        (1, 1, 0),
        "the crash returned past the thread's end, nothing sampled: {c:?}"
    );
    drop(r);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rewarm on its thread is a job the injected clock waits for, as a
/// sample is (`running`): a rewarm that comes due while the last one's
/// thread has not ended is put off to a later look, so how many rewarms a
/// stretch of ticks makes was the thread's to say. The store of
/// `scans_after_a_quiet_stretch_have_the_cold_form_files_asked_for`, its
/// form files out of the cache, a quiet stretch and a scan of one entry,
/// with the rewarm's thread held before it asks for anything
/// (`Reader::hold_zpage_thread`): held it takes no time on the clock, and
/// no file has been asked for; the hold lifted, by the counts read under
/// it the rewarm is on its thread and has not ended, and the wait says a
/// job is running; and the first move of the clock after it waits for the
/// thread's end, past its asks.
#[cfg(target_os = "linux")]
#[test]
fn the_injected_clock_waits_for_a_rewarm_on_its_thread() {
    let (dir, db, model, inject) = auto_store_with(
        "rewarm-in-flight",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_rewarm_trims = false;
            o.zpages_hot_raw = false;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    inject.set_slack(1 << 30);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    // Room for the form files together, which the store alone is past.
    inject.set_budget(FORMS_FIT);
    for p in form_files(&dir) {
        unmap_pages(&p);
        evict(&p);
    }
    let (size, cold) = resident_under(&dir, "zpg-");
    assert!(
        cold * 10 < size,
        "the form files out of the cache: {cold} of {size}"
    );
    db.hold_zpage_thread(supdb::db::ZThread::Rewarm, true, std::time::Duration::ZERO);
    for _ in 0..5 {
        advance_tick(&db, std::time::Duration::from_millis(300));
    }
    let mut one = 0usize;
    db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
    assert_eq!(one, 1, "the scan");
    advance_tick(&db, std::time::Duration::from_millis(200));
    advance_tick(&db, std::time::Duration::from_millis(200));
    common::wait_for("the rewarm at its hold", || {
        db.zpage_thread_held(supdb::db::ZThread::Rewarm)
    });
    let held = db.zpage_counts();
    assert_eq!(
        (held.rewarms, held.rewarm_ends),
        (1, 0),
        "the rewarm is on its thread: {held:?}"
    );
    assert!(!running(&db, &held), "held, it takes no time on the clock");
    let still = resident_under(&dir, "zpg-").1;
    assert!(
        still * 10 < size,
        "and has asked for nothing: {still} of {size}"
    );
    db.hold_zpage_thread(supdb::db::ZThread::Rewarm, false, std::time::Duration::ZERO);
    assert!(
        running(&db, &held),
        "a rewarm on its thread, not held, is a job the clock waits for: {held:?}"
    );
    advance_tick(&db, std::time::Duration::from_millis(200));
    let c = db.zpage_counts();
    assert_eq!(
        (c.rewarms, c.rewarm_ends),
        (1, 1),
        "the move waited for the rewarm's thread to end: {c:?}"
    );
    assert!(
        c.rewarm_files + 1 >= c.form_files,
        "past its asks for every cold file: {c:?}"
    );
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rewarm held on its thread when the store is crashed ends there with
/// nothing asked, and counts its end (`ZCounts::rewarm_ends`): its thread
/// is one the crash waits for, since it maps the store's form files, and a
/// handle claimed before the crash reads no rewarm still asking. The store
/// and the stretch of `the_injected_clock_waits_for_a_rewarm_on_its_thread`.
#[cfg(target_os = "linux")]
#[test]
fn a_rewarm_held_at_a_crash_ends_and_says_so() {
    let (dir, db, model, inject) = auto_store_with(
        "rewarm-held-crash",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_rewarm_trims = false;
            o.zpages_hot_raw = false;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    inject.set_slack(1 << 30);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    // Room for the form files together, which the store alone is past.
    inject.set_budget(FORMS_FIT);
    for p in form_files(&dir) {
        unmap_pages(&p);
        evict(&p);
    }
    let (size, cold) = resident_under(&dir, "zpg-");
    assert!(
        cold * 10 < size,
        "the form files out of the cache: {cold} of {size}"
    );
    db.hold_zpage_thread(supdb::db::ZThread::Rewarm, true, std::time::Duration::ZERO);
    for _ in 0..5 {
        advance_tick(&db, std::time::Duration::from_millis(300));
    }
    let mut one = 0usize;
    db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
    assert_eq!(one, 1, "the scan");
    advance_tick(&db, std::time::Duration::from_millis(200));
    advance_tick(&db, std::time::Duration::from_millis(200));
    common::wait_for("the rewarm at its hold", || {
        db.zpage_thread_held(supdb::db::ZThread::Rewarm)
    });
    let c = r.zpage_counts();
    assert_eq!((c.rewarms, c.rewarm_ends), (1, 0), "held: {c:?}");
    db.crash();
    let c = r.zpage_counts();
    assert_eq!(
        (c.rewarms, c.rewarm_ends),
        (1, 1),
        "ended at its hold by the crash's return: {c:?}"
    );
    let still = resident_under(&dir, "zpg-").1;
    assert!(
        still * 10 < size,
        "and asked for nothing: {still} of {size}"
    );
    drop(r);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The prefetch arm (`Options::zpages_scan_prefetch`): the scans agree
/// with the model as without it, every walk that wants more than its
/// first page asks once, and a walk of one key asks for nothing.
#[test]
fn the_prefetch_arm_scans_the_same_and_asks_once_a_walk() {
    let dir = scratch("prefetch");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.zpages_scan_prefetch = true;
        }),
    )
    .unwrap();
    let model = ordered_load(&mut db, 4000, 0x9FE7);
    db.zpages_settle().unwrap();
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let before = db.zpage_counts();
    let mut long = 0u64;
    for (i, start) in keys.iter().step_by(97).enumerate() {
        let limit = [1usize, 3, 57, 300][i % 4];
        long += u64::from(limit >= 57);
        same_window(
            &scanned(&db, start, limit),
            &window(&model, start, limit),
            &format!("from {:?} for {limit}", String::from_utf8_lossy(start)),
        );
    }
    let after = db.zpage_counts();
    let walks = after.scans - before.scans;
    // A walk that wants more keys than its first page holds asks once: the
    // long scans do, but for one that starts in a partition's last page
    // and asks from the next partition's walk instead; a scan of one or
    // three keys seldom passes its page.
    assert!(long >= 10 && walks > long, "{after:?}");
    assert!(
        after.prefetches >= long - 3 && after.prefetches <= walks,
        "a prefetch a walk that wants more than a page ({long} long scans): {after:?}"
    );
    assert_eq!(
        (after.raw_scans, after.fallbacks),
        (before.raw_scans, 0),
        "{after:?}"
    );
    db.close().unwrap();
    let off = Db::open(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    assert_eq!(off.zpage_counts().prefetches, 0);
    off.scan(b"", 500, kv(&mut |_, _| {})).unwrap();
    assert_eq!(off.zpage_counts().prefetches, 0, "off: no walk asks");
    drop(off);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The shape a test of every window runs in, each by name: the block
/// cache (`Options::scan_block_cache`) and the upkeep inline. The default
/// is the block cache's shape as shipped.
#[derive(Clone, Copy, Debug)]
struct Windows {
    cache: bool,
    inline: bool,
}

impl Default for Windows {
    fn default() -> Windows {
        Windows {
            cache: true,
            inline: false,
        }
    }
}

fn windows_in(name: &str, shape: Windows) {
    let Windows { cache, inline } = shape;
    // The scans of a covered partition answer as if the form were not there,
    // with the unsealed keys laid over it: updates, inserts between records
    // and deletes, in the live table and in a frozen one. Windows begin at
    // the fence keys, a byte either side of them, and at the edges, and end
    // after the counts a page and a block make interesting. Without the
    // block cache the walks are the form files'; with it they are the block
    // path's, whose forms are built from the form file and whose walks
    // between a form's keys go through it,
    // each run between two cuts a walk of its own, and the raw form is
    // touched by neither.
    let counts = cfg!(debug_assertions);
    let dir = scratch(name);
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.scan_block_cache = cache;
            if inline {
                o.upkeep = supdb::Upkeep::Inline;
            }
        }),
    )
    .unwrap();
    // Each field of the shape is the option it names, read as itself.
    let o = db.options();
    assert_eq!(o.scan_block_cache, cache, "{name}: the cache, {shape:?}");
    assert!(
        !inline || o.upkeep == supdb::Upkeep::Inline,
        "{name}: the upkeep, {shape:?}"
    );
    let mut model = ordered_load(&mut db, 5000, 0x71D);
    db.zpages_settle().unwrap();
    assert!(db.zpage_counts().form_files >= 3);
    // The seal is held short of its landing: a piece landed is merged back
    // into its partition by the segment work, which drops the tombstones
    // that the scans are held to counting, and the model would be racing
    // the merge.
    db.hold_seal_landing(true);
    let mut rng = Rng(0x71D1);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    // A short scan first, so the tables stand before the writes, most of
    // their blocks unbuilt, and the writes reach them through a settle, as
    // the E mix's do after the mixes before it: written before any scan
    // they go into the first scan's snapshot and no settle runs, and after
    // a scan of the whole store every block holds a form a patch needs the
    // cut for.
    same_window(
        &scanned(&db, b"", 10),
        &window(&model, b"", 10),
        "before the writes",
    );
    // Before the writes: their settle runs at the commits after a scan.
    let lazies = db.lazy_cuts();
    // Updates and deletes of records, and keys between records.
    for round in 0..3 {
        for _ in 0..120 {
            let k = keys[rng.below(keys.len())].clone();
            match rng.below(7) {
                0 => {
                    db.delete(&k);
                    model.insert(k, Vec::new());
                }
                1 => {
                    let new = [k.as_slice(), b"+"].concat();
                    let v = suite_value(&mut rng);
                    db.append(&new, &v);
                    model.entry(new).or_default().push(v);
                }
                2 => {
                    // Appended to: the partition's value stays, under the
                    // new one, and the emit reads both.
                    let v = suite_value(&mut rng);
                    db.append(&k, &v);
                    model.entry(k).or_default().push(v);
                }
                _ => {
                    let v = suite_value(&mut rng);
                    db.put(&k, &v);
                    model.insert(k, vec![v]);
                }
            }
        }
        if round == 2 {
            // A run of consecutive records updated across the block
            // boundary at rank 2048: both blocks hold more overlay keys
            // than a sparse form takes (`CACHE_DENSE`) and are built as
            // merged copies, which a scan starting in one walks from its
            // start key, and the group across the boundary names two
            // blocks.
            for k in &keys[2020..2076] {
                let v = suite_value(&mut rng);
                db.put(k, &v);
                model.insert(k.clone(), vec![v]);
            }
        }
        db.commit().unwrap();
        if round == 1 {
            // The first two rounds' writes are in a frozen table when the
            // third begins.
            db.seal().unwrap();
        }
    }
    assert_eq!(db.frozen_tables(), 1, "the seal is held, its table frozen");
    let mut starts: Vec<Vec<u8>> =
        vec![b"".to_vec(), b"a".to_vec(), b"zzz".to_vec(), vec![0xff; 8]];
    for k in &keys[2016..2080] {
        starts.extend(around(k));
    }
    for f in form_files(&dir) {
        for fk in fence_keys(&f).into_iter().step_by(7) {
            starts.extend(around(&fk));
        }
    }
    let limits = [1usize, 2, 3, 5, 17, 56, 57, 58, 114, usize::MAX];
    let latest = db.reader().unwrap();
    let before = db.zpage_counts();
    let touches = (db.raw_touches(), latest.raw_touches());
    let mut windows = 0u64;
    for start in &starts {
        for &limit in &limits {
            let cap = limit.min(1500);
            let want = window(&model, start, cap);
            let what = format!("from {:?} for {cap}", String::from_utf8_lossy(start));
            same_window(&scanned(&db, start, cap), &want, &format!("writer, {what}"));
            same_window(
                &scanned(&latest, start, cap),
                &want,
                &format!("handle, {what}"),
            );
            windows += 1;
        }
    }
    // The writes' cuts left to the builds where their blocks held no form,
    // and resolved by the builds that read them, with the cache on and
    // the option on, and never otherwise.
    let [filed_lazy, resolved_lazy] = db.lazy_cuts();
    let (filed_lazy, resolved_lazy) = (filed_lazy - lazies[0], resolved_lazy - lazies[1]);
    // A build over a covered partition resolves a filed cut where its
    // walk stops and counts none, so the resolved count says nothing of
    // it there.
    if cache {
        assert!(
            filed_lazy > 0,
            "lazy cuts {filed_lazy} filed, {resolved_lazy} resolved"
        );
    } else {
        assert_eq!(
            (filed_lazy, resolved_lazy),
            (0, 0),
            "lazy cuts without the block cache"
        );
    }
    assert!(
        !counts || (db.raw_touches(), latest.raw_touches()) == touches,
        "the windows touched the raw form: {} on the writer, {} on the handle",
        db.raw_touches() - touches.0,
        latest.raw_touches() - touches.1
    );
    // A snapshot keeps the answers it was taken at, whatever the writer does
    // after, with the block cache on as off. With it on this half was
    // skipped for a while, its cause unknown: a handle holding a snapshot
    // read a write made after it, in a scan, about one run in five hundred,
    // because the upkeep thread's publish of the next commit's forms landed
    // inside the scan after the scan had checked the forms' position; each
    // form carries the position it was published at now
    // (`tests/db.rs`, `a_scan_takes_no_form_published_after_the_commit_it_reads_at`).
    {
        let snap = db.reader().unwrap();
        snap.snapshot();
        let at_snapshot = model.clone();
        for k in keys.iter().step_by(5).take(200) {
            db.put(k, b"after the snapshot");
            model.insert(k.clone(), vec![b"after the snapshot".to_vec()]);
        }
        db.commit().unwrap();
        for start in starts.iter().step_by(3) {
            for &limit in &[3usize, 57, 114] {
                let what = format!("from {:?} for {limit}", String::from_utf8_lossy(start));
                same_window(
                    &scanned(&snap, start, limit),
                    &window(&at_snapshot, start, limit),
                    &format!("snapshot, {what}"),
                );
                same_window(
                    &scanned(&db, start, limit),
                    &window(&model, start, limit),
                    &format!("writer after, {what}"),
                );
            }
        }
    }
    check(&db, &model, &keys, "after the windows");
    let after = db.zpage_counts();
    // Through the block path a window is as many walks as it has runs
    // between cuts, so the count is at least the windows'; through the
    // merge path exactly one walk a partition a window starts in.
    assert!(after.scans - before.scans >= windows, "{after:?}");
    assert_eq!(after.raw_scans, before.raw_scans, "{after:?}");
    assert_eq!(after.fallbacks + after.rejected_damage, 0, "{after:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The form file a segment named `seg` has.
fn zpg_of(seg: &str) -> String {
    let rest = seg
        .strip_prefix("par-")
        .or_else(|| seg.strip_prefix("seg-"))
        .or_else(|| seg.strip_prefix("pcs-"))
        .unwrap();
    let mut f = rest.split('-');
    let id: u64 = f.next().unwrap().parse().unwrap();
    let end: u64 = f.next().unwrap().parse().unwrap();
    format!("zpg-{id:08}-{end:016}.zpg")
}

#[test]
fn a_merge_takes_the_form_file_of_the_segment_it_retires() {
    // Writes spread over every range merge the partitions again; the
    // form files of the segments a merge retires go with them, and a
    // promotion, which keeps a segment's id and end sequence, keeps its
    // file. After a settle, the form files on disk are the live partitions'.
    let dir = scratch("retire");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(32 << 10);
            o.seal_bytes = 16 << 10;
            o.l0_trigger = 2;
        }),
    )
    .unwrap();
    let mut model = ordered_load(&mut db, 4000, 0xAE7);
    db.zpages_settle().unwrap();
    let first = db.zpage_counts();
    assert!(
        first.form_files >= 3 && first.form_files == first.partitions,
        "{first:?}"
    );
    let built = form_files(&dir);
    let mut rng = Rng(0xAE71);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for round in 0..40 {
        for _ in 0..150 {
            let k = keys[rng.below(keys.len())].clone();
            let v = format!("round-{round}-{}", rng.next() % 1000).into_bytes();
            db.append(&k, &v);
            model.get_mut(&k).unwrap().push(v);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    // The merges have landed and the form has not been settled, which is
    // what sweeps: the files that are gone were taken by the landing that
    // retired their segments, and none is left whose segment is not. A
    // build the landings started for a partition they then retired is
    // cancelled by the merge and removes its temp name when it notices,
    // which is waited for, since nothing else collects it before a settle.
    db.settle().unwrap();
    builds_collected(&db);
    let standing = form_files(&dir);
    let gone = built.iter().filter(|f| !standing.contains(f)).count();
    assert!(
        gone > 0,
        "a merge retired a partition and its form file stayed: {built:?}"
    );
    let segments: Vec<String> = common::seg_names(&dir).iter().map(|n| zpg_of(n)).collect();
    // A retired form file is renamed to a dead name by the landing and
    // unlinked at the segment work's idle tick, so a dead name may stand
    // here; a live name must be a live segment's, and so must a temp
    // name, a build the segment work started for a live partition since
    // the builds above were collected -- under the gate's stress one
    // started in that window and was read as a file that outlived its
    // segment.
    for f in form_files(&dir) {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        let live = name.strip_suffix(".tmp").unwrap_or(&name);
        assert!(
            name.starts_with("zpg-dead-") || segments.contains(&live.to_string()),
            "{name} outlived its segment, before any settle of the form"
        );
    }
    db.zpages_settle().unwrap();
    assert!(
        form_files(&dir)
            .iter()
            .all(|f| !f.to_string_lossy().contains("zpg-dead-")),
        "no dead name survives a settle of the form: {:?}",
        form_files(&dir)
    );
    let c = db.zpage_counts();
    assert!(
        c.builds > first.builds,
        "the merges' outputs were given form files: {c:?}"
    );
    assert_eq!(
        c.form_files, c.partitions,
        "every partition the merges left: {c:?}"
    );
    assert_eq!(c.declined_block_backed + c.build_failed, 0, "{c:?}");
    let live: Vec<String> = db
        .zpage_form_files()
        .into_iter()
        .map(|(seg, ..)| zpg_of(&seg))
        .collect();
    let mut on_disk: Vec<String> = form_files(&dir)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let mut want = live.clone();
    want.sort();
    on_disk.sort();
    assert_eq!(on_disk, want, "no form file outlives its segment: {c:?}");
    assert_eq!(live.len() as u64, c.form_files);
    let before = db.zpage_counts();
    check(&db, &model, &keys, "after the merges");
    // The reads were answered by the new partitions' form files; a store whose
    // merges left every read raw would keep the files and fail only this.
    let after = db.zpage_counts();
    let n = keys.len() as u64;
    assert_eq!(
        (after.reads - before.reads, after.counts - before.counts),
        (n, n),
        "{after:?}"
    );
    assert_eq!(after.rawserves + after.fallbacks, 0, "{after:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- advice, sweeping, and the counters the pairing is read by ---------------------

/// The live mappings under `dir` whose names end in `suffix`, each as the
/// kernel has it advised.
#[cfg(target_os = "linux")]
fn advised(dir: &Path, suffix: &str) -> Vec<bool> {
    common::mappings_advised_random(&dir.to_string_lossy())
        .into_iter()
        .filter(|(p, _)| p.ends_with(suffix))
        .map(|(_, rr)| rr)
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn a_form_file_is_advised_random_whatever_mode_the_store_was_in_when_it_was_attached() {
    // Under the default advice the store's mappings are random after a point
    // read and normal after a scan. A form file is read by point reads and
    // counts alone -- the scans of a covered partition are walked raw -- so
    // it is advised random at attach and left there, as the ordered
    // companion is; advised as the store found it, a form file made after a
    // scan sat on the kernel's default readahead for as long as it lived,
    // and a read of it took a window of pages for the one it asks, which is
    // what the form is for not doing.
    let dir = scratch("advice");
    let mut db = Db::create(&dir, forced_files(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let mut model = ordered_load(&mut db, 6000, 0xAD71);
    db.zpages_settle().unwrap();
    let first = db.zpage_counts().form_files;
    assert!(first >= 3);
    // Attached in the mode the store starts in.
    assert!(db.advice_random());
    assert_eq!(advised(&dir, ".zpg"), vec![true; first as usize]);
    assert_eq!(db.zpages_advised(), (first as usize, first as usize));
    // A scan leaves the store normal, and its segments with it; the form files
    // are not scanned.
    check_scan(&db, &model, "before");
    assert!(
        !db.advice_random(),
        "a scan leaves the store in normal mode"
    );
    assert!(advised(&dir, ".sup").iter().all(|r| !r));
    assert_eq!(advised(&dir, ".zpg"), vec![true; first as usize]);
    // Keys above everything stored make partitions of their own, whose
    // form files are attached while the store is normal.
    let mut rng = Rng(0xAD72);
    for chunk in (6000..9000usize).collect::<Vec<_>>().chunks(300) {
        for &i in chunk {
            let (k, v) = (spaced_key(i), suite_value(&mut rng));
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.form_files > first && c.form_files == c.partitions,
        "{c:?}"
    );
    assert!(!db.advice_random(), "nothing read since the scan");
    assert!(advised(&dir, ".sup").iter().all(|r| !r), "the segments");
    let z = advised(&dir, ".zpg");
    assert_eq!(z.len() as u64, c.form_files, "every form file is mapped");
    assert!(
        z.iter().all(|&r| r),
        "the form files attached in normal mode: {z:?}"
    );
    assert_eq!(
        db.zpages_advised(),
        (c.form_files as usize, c.form_files as usize)
    );
    // The first point read puts the store back to random, every segment with
    // it, and the form files are as they were.
    let keys: Vec<Vec<u8>> = model.keys().step_by(11).cloned().collect();
    check(&db, &model, &keys, "after");
    assert!(db.advice_random());
    assert!(advised(&dir, ".sup").iter().all(|&r| r), "the segments");
    assert_eq!(advised(&dir, ".zpg"), vec![true; c.form_files as usize]);
    // And a scan again.
    check_scan(&db, &model, "after");
    assert!(!db.advice_random());
    assert!(advised(&dir, ".sup").iter().all(|r| !r), "the segments");
    assert_eq!(advised(&dir, ".zpg"), vec![true; c.form_files as usize]);
    // A reopened store attaches them advised too, in whichever mode.
    db.close().unwrap();
    let db = Db::open(&dir, forced_files(|o| o.zpages_eager = false)).unwrap();
    let c = db.zpage_counts();
    assert_eq!(c.attached, c.partitions, "{c:?}");
    assert_eq!(
        db.zpages_advised(),
        (c.form_files as usize, c.form_files as usize)
    );
    assert_eq!(advised(&dir, ".zpg"), vec![true; c.form_files as usize]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn a_store_that_does_not_advise_its_mappings_does_not_advise_its_form_files() {
    // `ReadAdvice::Normal` is the kernel's own readahead for every access,
    // and a store that asked for it gets it for the form files as for the
    // segments; `Random` advises both and never moves.
    for (advice, want) in [
        (supdb::ReadAdvice::Normal, false),
        (supdb::ReadAdvice::Random, true),
        (supdb::ReadAdvice::Prefetch, true),
    ] {
        let dir = scratch(&format!("advice-{advice:?}"));
        let mut db = Db::create(
            &dir,
            forced_files(|o| {
                o.partition_bytes = Some(160 << 10);
                o.read_advice = advice;
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, 4000, 0xAD73);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.form_files >= 2 && c.form_files == c.partitions, "{c:?}");
        let n = c.form_files as usize;
        let keys: Vec<Vec<u8>> = model.keys().step_by(31).cloned().collect();
        check(&db, &model, &keys, "reads");
        assert_eq!(
            db.zpages_advised(),
            (if want { n } else { 0 }, n),
            "{advice:?}"
        );
        assert_eq!(advised(&dir, ".zpg"), vec![want; n], "{advice:?}");
        // And the form files of a reopened store, once the warms the open
        // started have finished: a warm maps the file it reads on its own,
        // and that mapping, sequential by nature, is not a form file's.
        db.close().unwrap();
        let mut db = Db::open(&dir, forced_files(|o| o.read_advice = advice)).unwrap();
        db.zpages_settle().unwrap();
        check(&db, &model, &keys, "reopened");
        assert_eq!(advised(&dir, ".zpg"), vec![want; n], "{advice:?}, reopened");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_stale_temp_name_and_a_form_file_no_segment_claims_are_swept_at_open() {
    // A build a crash cut off leaves its temp name, and a merge that retired
    // a segment between its manifest and its unlink leaves the form file of a
    // segment that is not there: derived files nothing else removes, which
    // `bytes_on_disk` counts for as long as they stay. The form file of a live
    // segment stays, under either setting of the option.
    let (dir, model, keys) = one_partition("sweep-src", 3000, 0x5EE9);
    let live = form_files(&dir).remove(0);
    let name = live.file_name().unwrap().to_string_lossy().into_owned();
    let good = common::store_file(&live);
    for (setting, opts) in [("Always", forced(|_| {})), ("Off", off())] {
        let copy = scratch(&format!("sweep-{setting}"));
        copy_dir(&dir, &copy);
        let stamp = std::fs::metadata(copy.join(&name))
            .unwrap()
            .modified()
            .unwrap();
        // Half a build, under the live name and under another.
        std::fs::write(copy.join(format!("{name}.tmp")), &good[..good.len() / 2]).unwrap();
        std::fs::write(copy.join("zpg-00000998-0000000000000998.zpg.tmp"), b"half").unwrap();
        // A whole form file, of no segment that is live.
        std::fs::write(copy.join("zpg-00000999-0000000000000999.zpg"), &good).unwrap();
        // Any other name in the form's prefix that no live segment claims.
        std::fs::write(copy.join("zpg-dead-3"), b"retired").unwrap();
        // Not ours.
        std::fs::write(copy.join("notes.txt"), b"a stranger's file").unwrap();
        assert_eq!(
            form_files(&copy).len(),
            5,
            "the fixture: the live form file and four strays"
        );
        let db = Db::open(&copy, opts).unwrap();
        assert_eq!(
            form_files(&copy),
            vec![copy.join(&name)],
            "{setting}: only the live segment's form file is left"
        );
        assert!(
            copy.join("notes.txt").exists(),
            "{setting}: a stranger's file"
        );
        assert_eq!(
            std::fs::metadata(copy.join(&name))
                .unwrap()
                .modified()
                .unwrap(),
            stamp,
            "{setting}: the live form file is not touched"
        );
        let c = db.zpage_counts();
        assert_eq!(c.swept, 4, "{setting}: the four strays are counted: {c:?}");
        check(&db, &model, &keys[..300], setting);
        if setting == "Always" {
            // The stray whole form file was never read: nothing is refused.
            assert_eq!(
                (
                    c.attached,
                    c.form_files,
                    c.rejected_damage,
                    c.rejected_identity
                ),
                (1, 1, 0, 0),
                "{c:?}"
            );
            assert_eq!(db.zpage_counts().reads, 300);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&copy);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refused_file_is_counted_once_however_often_it_is_met() {
    // The open meets a damaged form file and counts it; a settle that replaces
    // it looks at the same file again and must not count it a second time.
    let (dir, model, keys) = one_partition("once-src", 3000, 0x0CE);
    let copy = scratch("once");
    copy_dir(&dir, &copy);
    let file = form_files(&copy).remove(0);
    let mut bytes = common::store_file(&file);
    let at = bytes.len() - 100;
    bytes[at] ^= 0xff;
    std::fs::write(&file, bytes).unwrap();
    let mut db = Db::open(&copy, forced(|o| o.zpages_eager = false)).unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.rejected_damage, c.form_files), (1, 0), "{c:?}");
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.rejected_damage,
            c.rejected_identity,
            c.builds,
            c.form_files
        ),
        (1, 0, 1, 1),
        "the file was refused once and replaced: {c:?}"
    );
    check(&db, &model, &keys[..200], "replaced");
    db.zpages_settle().unwrap();
    assert_eq!(db.zpage_counts().rejected_damage, 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&copy);
}

#[test]
fn a_refused_file_of_a_partition_the_build_declines_does_not_stay_to_be_met_again() {
    // A file that does not check out, under the name of a partition the
    // build then declines for being under the floor, is nobody's: no build
    // replaces it, and nothing else removes a file named for a live segment,
    // so it would be met and refused at every open for as long as the store
    // lives.
    let (dir, model, keys) = one_partition("declined-src", 3000, 0x5A1);
    let copy = scratch("declined");
    copy_dir(&dir, &copy);
    let file = form_files(&copy).remove(0);
    let mut bytes = common::store_file(&file);
    let at = bytes.len() - 100;
    bytes[at] ^= 0xff;
    std::fs::write(&file, bytes).unwrap();
    // The engine's own floor: a partition of this size is left raw. The
    // builds are left to the settle, whose decline is what removes the
    // refused file; the eager build would remove it a moment after the
    // open.
    let floor = Options {
        zpages: ZPages::Always,
        zpages_eager: false,
        scan_block_cache: false,
        ..Options::default()
    };
    let mut db = Db::open(&copy, floor).unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.rejected_damage, c.form_files), (1, 0), "{c:?}");
    assert_eq!(form_files(&copy).len(), 1, "met, not yet removed");
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.declined_small, c.builds, c.form_files, c.small_partitions),
        (1, 0, 0, 1),
        "{c:?}"
    );
    assert!(
        form_files(&copy).is_empty(),
        "the file nobody can use is still there"
    );
    check(&db, &model, &keys[..200], "raw");
    assert_eq!(db.zpage_counts().rawserves, 400);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&copy);
}

#[test]
fn decodes_count_the_pages_decoded_to_answer_and_no_others() {
    // Values that compress, so that no page is stored and a covered page is
    // decoded for every read and every count of it, with the memo off (the
    // memo's own test counts what it saves the decode path). A key
    // that is not there but falls in the range of a page opens the page and
    // decodes it to say so, since this stage has no filter; a key below the
    // partition's first opens none.
    let dir = scratch("decodes");
    let mut db = Db::create(&dir, forced(|o| o.zpages_memo = false)).unwrap();
    let mut model = Model::new();
    for chunk in (0..4000usize).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let (k, v) = (
                spaced_key(i),
                format!("value-{i:08}-").repeat(7).into_bytes(),
            );
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c0 = db.zpage_counts();
    assert_eq!(
        (c0.form_files, c0.build_stored),
        (c0.partitions, 0),
        "{c0:?}"
    );
    let present: Vec<Vec<u8>> = model.keys().step_by(17).cloned().collect();
    check(&db, &model, &present, "present");
    let c1 = db.zpage_counts();
    let asked = 2 * present.len() as u64;
    assert_eq!(c1.reads + c1.counts - c0.reads - c0.counts, asked, "{c1:?}");
    assert_eq!(c1.decodes - c0.decodes, asked, "a decode for every answer");
    // Among the records, and above the last.
    let mut inside: Vec<Vec<u8>> = (0..4000)
        .step_by(17)
        .map(|i| format!("key-{:08}", i * 3 + 1).into_bytes())
        .collect();
    inside.push(b"zzz".to_vec());
    check(&db, &model, &inside, "absent inside");
    let c2 = db.zpage_counts();
    let asked = 2 * inside.len() as u64;
    assert_eq!(c2.reads + c2.counts - c1.reads - c1.counts, asked, "{c2:?}");
    // An absent key the filter rejects is answered from the heap; only the
    // filter's false positives, under two in a hundred, decode the page
    // the key would be in.
    assert!(
        c2.decodes - c1.decodes <= asked / 16,
        "absent keys inside the range decode only on the filter's false positives: {c2:?}"
    );
    // Below the first key.
    check(&db, &model, &[b"a".to_vec(), Vec::new()], "below");
    let c3 = db.zpage_counts();
    assert_eq!(c3.reads + c3.counts - c2.reads - c2.counts, 4, "{c3:?}");
    assert_eq!(
        c3.decodes, c2.decodes,
        "no page is opened below the first key"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_sizes_the_store_reports_are_the_files_it_holds() {
    // Read by the pairing as the form files' footprint (`zpage_file_bytes`,
    // `_group_bytes`, `_pages`, `_resident_bytes`): each is the sum of what
    // the files themselves say.
    let dir = scratch("sizes");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    ordered_load(&mut db, 6000, 0x517E);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.form_files >= 3 && c.form_files == c.partitions, "{c:?}");
    let (mut file, mut groups, mut pages, mut fence) = (0u64, 0u64, 0u64, 0u64);
    for f in form_files(&dir) {
        let bytes = common::store_file(&f);
        file += bytes.len() as u64;
        let t = Trailer::decode(&bytes[bytes.len() - ZTRAILER..]).unwrap();
        pages += t.n_pages;
        let bind = t.bind32();
        for p in 0..t.n_pages as usize {
            let h = parse_page(&bytes[p * ZPAGE..(p + 1) * ZPAGE], bind)
                .unwrap()
                .header;
            groups += u64::from(h.ulen);
        }
        let (mut fnc, filter) =
            ZFence::decode_resident(&bytes[t.res_off as usize..bytes.len() - ZTRAILER], &t)
                .unwrap();
        // The fence as the attach keeps it: its word tree indexed.
        fnc.index_words();
        fence += fnc.heap_bytes() as u64 + filter.len() as u64;
    }
    assert_eq!(c.file_bytes, file, "{c:?}");
    assert_eq!(c.group_bytes, groups, "{c:?}");
    assert_eq!(c.pages, pages, "{c:?}");
    assert_eq!(c.resident_bytes, fence, "the fence and the filter: {c:?}");
    assert_eq!(
        c.build_bytes, file,
        "what the builds wrote is what is there"
    );
    assert_eq!(c.build_group_bytes, groups);
    assert_eq!(c.build_pages, pages);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_scans_walks_are_served_by_the_form_files_it_crosses_and_raw_where_there_is_none() {
    // The first partition has none: a walk of it is the raw form's and
    // counted so; a walk of any partition after it is its form file's. A scan
    // of five keys from the last key of the first partition walks one key
    // raw and four through the next partition's form file. The builds are
    // left to the settle, whose first build is the first partition's and
    // the one made to fail.
    let dir = scratch("rawscans");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.zpages_eager = false;
        }),
    )
    .unwrap();
    let model = ordered_load(&mut db, 6000, 0xAB3);
    db.fail_next_zpage_build();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 3, "{c:?}");
    assert_eq!(
        (c.build_failed, c.form_files),
        (1, c.partitions - 1),
        "{c:?}"
    );
    let firsts: Vec<Vec<u8>> = form_files(&dir)
        .iter()
        .map(|f| fence_keys(f)[0].clone())
        .collect();
    let first = model.keys().next().unwrap().clone();
    assert!(
        !firsts.contains(&first),
        "the first partition is the one left without"
    );
    // (raw walks, served walks) of a scan of five keys from `start`.
    fn delta(db: &Db, start: &[u8]) -> (u64, u64) {
        let before = db.zpage_counts();
        db.scan(start, 5, kv(&mut |_, _| {})).unwrap();
        let c = db.zpage_counts();
        (c.raw_scans - before.raw_scans, c.scans - before.scans)
    }
    assert_eq!(
        delta(&db, &first),
        (1, 0),
        "from inside the partition without one"
    );
    assert_eq!(delta(&db, b""), (1, 0), "from before every key");
    let last_before = model
        .range(..firsts[0].clone())
        .next_back()
        .unwrap()
        .0
        .clone();
    assert_eq!(
        delta(&db, &last_before),
        (1, 1),
        "from the last key before the next: one key raw, four served"
    );
    for f in &firsts {
        assert_eq!(
            delta(&db, f),
            (0, 1),
            "from the first key of a partition with a form file"
        );
        assert_eq!(
            delta(&db, &[f.as_slice(), &[0u8]].concat()),
            (0, 1),
            "and just past it"
        );
    }
    let c = db.zpage_counts();
    assert_eq!((c.fallbacks, c.nopage_scans), (0, 0), "{c:?}");
    assert!(
        c.scan_groups + c.memo_hits >= c.scans,
        "a group opened a served walk at least, decoded or the memo's: {c:?}"
    );
    // The same walks over a piece, where a scan takes the merge path and
    // walks each partition by a cursor: a cursor through the partition's
    // form file is a served walk, one through the raw form a raw walk, each
    // counted as the cursor leaves its partition.
    db.put(&first, b"in a piece");
    db.commit().unwrap();
    db.seal().unwrap();
    db.zpages_settle().unwrap();
    assert!(db.levels().1 >= 1, "a piece landed: {:?}", db.levels());
    assert_eq!(
        delta(&db, &first),
        (1, 0),
        "over a piece, from inside the partition without one"
    );
    assert_eq!(
        delta(&db, b""),
        (1, 0),
        "over a piece, from before every key"
    );
    assert_eq!(
        delta(&db, &last_before),
        (1, 1),
        "over a piece, from the last key before the next: one key raw, four served"
    );
    for f in &firsts {
        assert_eq!(
            delta(&db, f),
            (0, 1),
            "over a piece, from the first key of a partition with a form file"
        );
        assert_eq!(
            delta(&db, &[f.as_slice(), &[0u8]].concat()),
            (0, 1),
            "over a piece, and just past it"
        );
    }
    let c = db.zpage_counts();
    assert_eq!((c.fallbacks, c.nopage_scans), (0, 0), "{c:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_level_zero_piece_is_given_no_form_file_and_is_not_counted_a_partition() {
    let dir = scratch("piece");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let mut model = ordered_load(&mut db, 3000, 0x91E);
    db.zpages_settle().unwrap();
    let before = db.zpage_counts();
    // Writes inside the stored range, sealed to a piece over it. One piece
    // is under the trigger, so it stays a piece.
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for k in keys.iter().step_by(40) {
        db.put(k, b"in a piece");
        model.insert(k.clone(), vec![b"in a piece".to_vec()]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.zpages_settle().unwrap();
    let (partitions, pieces) = db.levels();
    assert!(
        pieces >= 1,
        "a piece landed and is still one: {:?}",
        db.levels()
    );
    let c = db.zpage_counts();
    assert_eq!(c.partitions, partitions as u64, "{c:?}");
    assert_eq!(c.partitions, before.partitions, "{c:?}");
    assert_eq!(
        (c.form_files, c.builds),
        (before.form_files, before.builds),
        "{c:?}"
    );
    assert_eq!(form_files(&dir).len() as u64, c.form_files);
    // The piece's values are read over the partition's, through the form file.
    check(&db, &model, &keys[..400], "over a piece");
    assert!(db.zpage_counts().reads > c.reads);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_empty_key_is_read_through_a_form_file_as_any_other() {
    // The empty key sorts below every other and is its partition's first
    // fence key; a search for it compares nothing, and the keys around it
    // are compared against it. It is written after other keys: as the first
    // write of a fresh memtable it asks the arena for a block of no bytes,
    // which the engine does not answer (the engine's own, and not this
    // form's).
    let dir = scratch("emptykey");
    let mut db = Db::create(&dir, forced(|_| {})).unwrap();
    let mut model = Model::new();
    let mut rng = Rng(0xE7);
    let mut order: Vec<usize> = (0..3000).collect();
    for i in (1..order.len()).rev() {
        order.swap(i, rng.below(i + 1));
    }
    for (n, &i) in order.iter().enumerate() {
        let (k, v) = (spaced_key(i), suite_value(&mut rng));
        db.append(&k, &v);
        model.insert(k, vec![v]);
        if n == 5 {
            for v in [&b"the empty key"[..], &b"and again"[..], &b""[..]] {
                db.append(b"", v);
                model.entry(Vec::new()).or_default().push(v.to_vec());
            }
        }
        if n % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 1 && c.form_files == c.partitions, "{c:?}");
    let firsts: Vec<Vec<u8>> = form_files(&dir)
        .iter()
        .map(|f| fence_keys(f)[0].clone())
        .collect();
    assert!(
        firsts.iter().any(|k| k.is_empty()),
        "the empty key is a partition's first key: {firsts:?}"
    );
    let probes: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0],
        vec![0, 0],
        b"k".to_vec(),
        spaced_key(0),
        spaced_key(1),
    ];
    let before = db.zpage_counts();
    check(&db, &model, &probes, "the empty key");
    let after = db.zpage_counts();
    assert_eq!(after.reads - before.reads, probes.len() as u64, "{after:?}");
    assert_eq!(
        after.counts - before.counts,
        probes.len() as u64,
        "{after:?}"
    );
    assert_eq!(after.rawserves + after.fallbacks, 0, "{after:?}");
    assert_eq!(read_vec(&db, b"").len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- what lands while a settle is under way ---------------------------------------

/// A store of partitions with no form file yet, small enough that a rewrite of
/// every key merges all of them.
/// A store whose builds start as its partitions land (`zpages_eager`),
/// the first of them held where `hold` says -- before its first write or
/// before its rename -- so that the test can land what it likes with that
/// build in flight.
/// Every build the landings started has been collected: finished and
/// attached, cancelled, failed or orphaned. A build in flight when a merge
/// lands is cancelled at its next look and collected at the segment work's
/// next turn, and a test that reads the directory before any settle waits
/// for that.
fn builds_collected(db: &Db) {
    common::wait_for_with(
        || !building(&db.zpage_counts()),
        || format!("a build in flight collected: {:?}", db.zpage_counts()),
    );
}

fn store_without_form_files(
    name: &str,
    n: usize,
    seed: u64,
    hold: fn(&mut Options),
) -> (PathBuf, Db, Model) {
    let dir = scratch(name);
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(32 << 10);
            o.seal_bytes = 16 << 10;
            o.l0_trigger = 2;
            o.zpages_eager = true;
            hold(o);
        }),
    )
    .unwrap();
    let model = ordered_load(&mut db, n, seed);
    // The first build started at a landing and waits at the hold.
    common::wait_for_with(
        || db.zpage_counts().build_starts > 0,
        || format!("a build started: {:?}", db.zpage_counts()),
    );
    // And at its hold: a build that has started is in its pages until it
    // reaches the rename, and a merge landed before then cancels it, which
    // one run in twelve beside a build did while this waited for the start
    // alone.
    common::wait_for_with(
        || db.zpage_build_waiting(),
        || format!("the build at its hold: {:?}", db.zpage_counts()),
    );
    let c = db.zpage_counts();
    assert!(c.partitions >= 3 && c.form_files == 0, "{c:?}");
    assert_eq!(c.build_starts, 1, "one build in flight, held: {c:?}");
    (dir, db, model)
}

/// Every key written again, twice over and each time sealed to a piece, so
/// that every range holds the pieces its merge waits for; flushed, and the
/// segment work settled: the partitions the store had are gone, replaced by
/// the merges' outputs.
fn rewrite_every_key(db: &mut Db, model: &mut Model, tag: &str) {
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for pass in 0..2 {
        for (b, chunk) in keys.chunks(250).enumerate() {
            for k in chunk {
                let v = format!("{tag}-{pass}-{b}").into_bytes();
                db.put(k, &v);
                model.insert(k.clone(), vec![v]);
            }
            db.commit().unwrap();
        }
        db.seal().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
}

/// The store has exactly the form files of its live partitions on disk.
fn assert_only_live_form_files(dir: &Path, db: &Db) {
    let live: Vec<String> = db
        .zpage_form_files()
        .into_iter()
        .map(|(seg, ..)| zpg_of(&seg))
        .collect();
    let mut on_disk: Vec<String> = form_files(dir)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let mut want = live;
    want.sort();
    on_disk.sort();
    assert_eq!(
        on_disk, want,
        "the form files on disk are the live partitions'"
    );
}

#[test]
fn a_build_in_flight_when_a_merge_retires_its_target_is_cancelled_and_counted() {
    // A build held before its first write while a merge takes its target
    // as an input: the merge's landing sets the build's cancel flag, the
    // build sees it at its first page and leaves no file, and the merge's
    // outputs get theirs. Not a build that failed: the store is as sound
    // as it was.
    let (dir, mut db, mut model) =
        store_without_form_files("cancel", 4000, 0x0A7, |o| o.zpages_hold_build = true);
    rewrite_every_key(&mut db, &mut model, "cancel");
    db.hold_zpage_build(false);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(c.build_cancelled, 1, "{c:?}");
    assert_eq!((c.build_failed, c.build_orphaned), (0, 0), "{c:?}");
    assert!(c.partitions >= 3 && c.form_files == c.partitions, "{c:?}");
    assert_eq!(
        c.builds, c.partitions,
        "one build for each partition left: {c:?}"
    );
    assert_only_live_form_files(&dir, &db);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, "after the cancel");
    let after = db.zpage_counts();
    assert_eq!(after.rawserves + after.fallbacks, 0, "{after:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The second form's settle waits for the builder's job, and the job's
/// end wakes it (`Db::wake_counts`): with the build held before its first
/// write, the settle parks on it, and the lift ends the build, whose end
/// unparks the settle. The settle is the segment work's own thread's
/// (`MaintAsk::ZSettle`); inline the writer builds each file itself.
#[test]
fn the_second_forms_settle_is_woken_by_the_builders_job() {
    // No warms, whose ends wake the settle too: the build's end is the
    // wake under test.
    let (dir, db, model) = store_without_form_files("settle-wake", 4000, 0x0A9, |o| {
        o.zpages_hold_build = true;
        o.zpages_warm = false;
    });
    settle_woken(&dir, db, &model);
}

/// The settle waits for a warm of an attached form file as for a build,
/// and the warm's end wakes it (`Db::wake_counts`): a store whose files
/// were built, reopened, so that each attached file is cold to the process
/// and warmed in the settle, with the warm held before it reads; the lift
/// once the settle has parked on it ends the warm, whose end is counted and
/// unparks the settle. No test read a warm's end before this, so a warm
/// whose end woke nothing was left to the segment work's own unpark.
#[test]
fn the_second_forms_settle_is_woken_by_a_warms_end() {
    let (dir, mut db, model) = store_without_form_files("settle-warm", 4000, 0x0AA, |o| {
        o.zpages_hold_build = true;
    });
    db.hold_zpage_build(false);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.form_files > 0 && c.form_files == c.partitions, "{c:?}");
    db.close().unwrap();
    let mut db = Db::open(
        &dir,
        forced(|o| {
            o.partition_bytes = Some(32 << 10);
            o.seal_bytes = 16 << 10;
            o.l0_trigger = 2;
            o.zpages_eager = true;
            o.zpages_warm = true;
        }),
    )
    .unwrap();
    let h = db.reader().unwrap();
    h.hold_zpage_warm(true);
    db.set_wait_floor(std::time::Duration::from_secs(30));
    let before = db.wake_counts().z_job;
    let ends = db.zpage_counts().job_ends;
    let lift = std::thread::spawn(move || {
        // The hold is lifted whatever the wait finds, so that the settle
        // parked on it has an end; a wait that ran out fails at the join.
        let parked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            common::wait_past("the settle parked on the held warm", before.0, || {
                h.wake_counts().z_job.0
            })
        }));
        h.hold_zpage_warm(false);
        if let Err(e) = parked {
            std::panic::resume_unwind(e);
        }
    });
    db.zpages_settle().unwrap();
    let after = db.wake_counts().z_job;
    lift.join().unwrap();
    let c = db.zpage_counts();
    let (parks, woken) = (after.0 - before.0, after.1 - before.1);
    assert!(
        c.warm_starts > 0 && c.builds == 0,
        "warms and no build: {c:?}"
    );
    assert!(c.job_ends > ends, "the warms' ends counted: {c:?}");
    // A thread's I/O class is Linux's: elsewhere the counts read zeros.
    #[cfg(target_os = "linux")]
    assert_eq!(
        (c.warm_io_class, c.warm_io_level),
        (2, 7),
        "the warm thread's I/O class and level, as the kernel reports them"
    );
    assert!(parks > 0, "the settle waited for the held warm");
    assert!(
        woken >= 1,
        "the warm's end woke the settle: {parks} parks, {woken} wakes"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, "after the warms");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn settle_woken(dir: &Path, mut db: Db, model: &Model) {
    // The settle's one way out of a park its wake (`Reader::set_wait_floor`).
    db.set_wait_floor(std::time::Duration::from_secs(30));
    let before = db.wake_counts().z_job;
    let h = db.reader().unwrap();
    let lift = std::thread::spawn(move || {
        // The hold is lifted whatever the wait finds, so that the settle
        // parked on it has an end; a wait that ran out fails at the join.
        let parked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            common::wait_past("the settle parked on the held build", before.0, || {
                h.wake_counts().z_job.0
            })
        }));
        h.hold_zpage_build(false);
        if let Err(e) = parked {
            std::panic::resume_unwind(e);
        }
    });
    db.zpages_settle().unwrap();
    let after = db.wake_counts().z_job;
    lift.join().unwrap();
    let (parks, woken) = (after.0 - before.0, after.1 - before.1);
    assert!(parks > 0, "the settle waited for the held build");
    assert!(
        woken >= 1,
        "the build's end woke the settle: {parks} parks, {woken} wakes"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, model, &keys, "after the woken settle");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_finished_build_whose_target_died_leaves_no_file() {
    // The other side of the same race: the build is past its last look at
    // its cancel flag, held before its rename, and the merge lands and
    // retires its target. The file gets its name, the collect finds the
    // target gone, and the file is renamed to a dead name and unlinked at
    // the idle tick: neither it nor its name outlives the settle.
    let (dir, mut db, mut model) =
        store_without_form_files("outlived", 4000, 0x0A8, |o| o.zpages_hold_rename = true);
    rewrite_every_key(&mut db, &mut model, "outlived");
    db.hold_zpage_rename(false);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(c.build_orphaned, 1, "{c:?}");
    assert_eq!((c.build_failed, c.build_cancelled), (0, 0), "{c:?}");
    assert!(c.form_files == c.partitions && c.partitions >= 3, "{c:?}");
    assert_eq!(c.builds, c.partitions, "{c:?}");
    assert_only_live_form_files(&dir, &db);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, "after the merge");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_settle_removes_the_form_files_and_temp_names_that_nothing_claims() {
    // What a build that finished after the landing that retired its segment
    // leaves, and what a crash in the middle of one: planted after the open,
    // where only the settle is left to find them.
    let (dir, model, keys) = one_partition("settle-sweep", 3000, 0x5EE8);
    let live = form_files(&dir).remove(0);
    let name = live.file_name().unwrap().to_string_lossy().into_owned();
    let good = common::store_file(&live);
    let mut db = Db::open(&dir, forced(|_| {})).unwrap();
    assert_eq!(db.zpage_counts().swept, 0);
    std::fs::write(dir.join(format!("{name}.tmp")), &good[..good.len() / 3]).unwrap();
    std::fs::write(dir.join("zpg-00000998-0000000000000998.zpg.tmp"), b"half").unwrap();
    std::fs::write(dir.join("zpg-00000999-0000000000000999.zpg"), &good).unwrap();
    std::fs::write(dir.join("notes.txt"), b"a stranger's file").unwrap();
    assert_eq!(form_files(&dir).len(), 4);
    db.zpages_settle().unwrap();
    assert_eq!(form_files(&dir), vec![dir.join(&name)]);
    assert!(dir.join("notes.txt").exists());
    let c = db.zpage_counts();
    assert_eq!((c.swept, c.form_files, c.builds), (3, 1, 0), "{c:?}");
    // The one the live segment has is the one it had.
    assert_eq!(common::store_file(&live), good);
    check(&db, &model, &keys[..300], "after the sweep");
    assert_eq!(db.zpage_counts().reads, 300);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_empty_key_as_the_first_write_of_a_store() {
    // The same case the empty-key test above steers around by writing other
    // keys first: an empty key appended to a fresh memtable asks the arena
    // for a block of no bytes, which the arena's first reservation makes
    // (`tests/db.rs`, an_empty_key_may_be_the_first_write_into_a_memtable).
    let dir = scratch("emptyfirst");
    let mut db = Db::create(&dir, forced(|_| {})).unwrap();
    db.append(b"", b"the empty key");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, b""), vec![b"the empty key".to_vec()]);
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    assert_eq!(read_vec(&db, b""), vec![b"the empty key".to_vec()]);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- the lifecycle: damage, retirement and rebuild ----------------------------------

/// A page of the form file at `path`, from its middle on, that no attach
/// samples and that `taken` does not name: a page whose first decode in
/// this process is still to come, so that a flip in it is met by a read's
/// own checks and not by an attach's sample.
fn an_untouched_page(path: &Path, taken: &[usize]) -> usize {
    let bytes = common::store_file(path);
    let t = Trailer::decode(&bytes[bytes.len() - ZTRAILER..]).unwrap();
    let pages = t.n_pages as usize;
    assert!(pages > 40, "{pages} pages");
    let sampled = supdb::db::zpage_samples(pages);
    (pages / 2..pages)
        .find(|p| !sampled.contains(p) && !taken.contains(p))
        .expect("a page nobody sampled or read")
}

/// The keys of a one-partition store that page `p` of the form file holds and
/// no other: a read of them decodes that page alone.
fn keys_in_page(zfile: &Path, p: usize, all: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let fence = fence_keys(zfile);
    let (lo, hi) = (&fence[p], fence.get(p + 1));
    let v: Vec<Vec<u8>> = all
        .iter()
        .filter(|k| *k >= lo && hi.is_none_or(|h| *k < h))
        .cloned()
        .collect();
    assert!(!v.is_empty());
    v
}

/// One byte of page `p` of the form file at `path` flipped in place, and the
/// keys that page holds and no other.
fn flip_page(path: &Path, p: usize, all: &[Vec<u8>]) -> Vec<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let at = (p * ZPAGE + 100) as u64;
    let mut b = [0u8; 1];
    f.read_exact_at(&mut b, at).unwrap();
    f.write_at(&[b[0] ^ 0x40], at).unwrap();
    keys_in_page(path, p, all)
}

/// A page that fails its first decode takes the form file out of service, and
/// the next settle retires it, renames the file to a dead name, and builds
/// the partition's form file again; the reads after are served from the new
/// one. Three times a segment and no more: the fourth damage leaves the
/// partition raw for the segment's life, counted, since a defect the build
/// cannot see or a medium that keeps failing is a decline and not a loop of
/// a build a cycle.
#[test]
fn a_damaged_form_file_is_retired_and_rebuilt_at_most_three_times() {
    let (dir, model, keys) = one_partition("rebuild-src", 4500, 0x2EB1);
    let work = scratch("rebuild-work");
    copy_dir(&dir, &work);
    let mut db = Db::open(&work, forced(|_| {})).unwrap();
    let mut taken: Vec<usize> = Vec::new();
    for round in 1..=4u64 {
        let file = form_files(&work)
            .into_iter()
            .find(|p| !p.to_string_lossy().contains("dead"))
            .expect("a live form file");
        let p = an_untouched_page(&file, &taken);
        taken.push(p);
        let probe = flip_page(&file, p, &keys);
        let before = db.zpage_counts();
        check(&db, &model, &probe, &format!("round {round}, damaged"));
        let c = db.zpage_counts();
        assert_eq!(
            (c.fallbacks - before.fallbacks, c.damaged, c.form_files),
            (1, 1, 1),
            "round {round}: {c:?}"
        );
        // The settle retires the damaged form file and rebuilds, or, past
        // the third rebuild, declines the partition.
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        let live: Vec<PathBuf> = form_files(&work)
            .into_iter()
            .filter(|p| !p.to_string_lossy().contains("dead"))
            .collect();
        if round <= 3 {
            assert_eq!(
                (c.rebuilds, c.damaged, c.form_files, c.declined_damage),
                (round, 0, 1, 0),
                "round {round}: {c:?}"
            );
            assert_eq!(live.len(), 1, "one live form file: {live:?}");
            let before = db.zpage_counts();
            check(&db, &model, &probe, &format!("round {round}, rebuilt"));
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.fallbacks - before.fallbacks,
                    c.rawserves - before.rawserves
                ),
                (0, 0),
                "round {round}: served from the new form file: {c:?}"
            );
            assert!(c.reads > before.reads, "{c:?}");
            // The grouping is a function of the segment's bytes, so the
            // rebuilt form file's page `p` holds the same keys, and that
            // page was decoded just now: the next round takes another.
        } else {
            assert_eq!(
                (c.rebuilds, c.damaged, c.form_files, c.declined_damage),
                (3, 0, 0, 1),
                "round {round}: {c:?}"
            );
            assert!(live.is_empty(), "no live form file: {live:?}");
            let before = db.zpage_counts();
            check(&db, &model, &probe, "declined");
            let c = db.zpage_counts();
            assert_eq!(c.reads, before.reads, "{c:?}");
            assert_eq!(
                c.rawserves - before.rawserves,
                2 * probe.len() as u64,
                "{c:?}"
            );
        }
        // No dead name survives a settle: the sweep at its end takes them.
        assert!(
            form_files(&work)
                .iter()
                .all(|p| !p.to_string_lossy().contains("dead")),
            "{:?}",
            form_files(&work)
        );
    }
    // The decline is the segment's: a reopen gives the partition a form file
    // again, and a merge's output would too.
    db.close().unwrap();
    let mut db = Db::open(&work, forced(|_| {})).unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.form_files, c.builds, c.declined_damage),
        (1, 1, 0),
        "{c:?}"
    );
    check(&db, &model, &keys[..200], "reopened");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

/// A form file retired while a handle is pinned at a snapshot stays mapped
/// until that handle releases, and goes then: a reader that loaded the
/// pointer before the retirement may be walking it, and the pin is what
/// says so. A handle claimed after the retirement reads the new form file.
#[cfg(target_os = "linux")]
#[test]
fn a_retired_form_file_outlives_its_last_reader_and_no_longer() {
    let (dir, model, keys) = one_partition("retire-pin-src", 4500, 0x9E71);
    let work = scratch("retire-pin-work");
    copy_dir(&dir, &work);
    let mut db = Db::open(&work, forced(|o| o.zpages_eager = false)).unwrap();
    check(&db, &model, &keys[..50], "before");
    let old = zpg_mappings(&work);
    assert_eq!(old.len(), 1, "one form file mapped: {old:?}");
    // A handle pinned at a snapshot, before the damage.
    let pinned = db.reader().unwrap();
    pinned.snapshot();
    check(&pinned, &model, &keys[..50], "pinned, before");
    let file = form_files(&work).remove(0);
    let p = an_untouched_page(&file, &[]);
    let probe = flip_page(&file, p, &keys);
    check(&db, &model, &probe, "damaged");
    assert_eq!(db.zpage_counts().damaged, 1);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.rebuilds, c.form_files, c.damaged), (1, 1, 0), "{c:?}");
    // Two mappings: the retired form file the pin keeps, under its dead name
    // or deleted, and the new one.
    let during = zpg_mappings(&work);
    assert_eq!(
        during.len(),
        2,
        "the retired mapping waits for the pin: {during:?}"
    );
    // The pinned handle still answers, and a fresh one reads the new file.
    check(&pinned, &model, &keys[..50], "pinned, after");
    let fresh = db.reader().unwrap();
    let before = db.zpage_counts();
    check(&fresh, &model, &probe, "fresh handle");
    drop(fresh);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.fallbacks - before.fallbacks,
            c.rawserves - before.rawserves
        ),
        (0, 0),
        "{c:?}"
    );
    // A retirement that does not involve the pinned handle frees nothing
    // of what it holds: another read through the writer sweeps, and the
    // retired mapping stays.
    check(&db, &model, &keys[..50], "writer, after");
    assert_eq!(zpg_mappings(&work).len(), 2, "still held by the pin");
    // Released: the mapping goes with the pin, not with the next
    // retirement.
    pinned.release();
    drop(pinned);
    check(&db, &model, &keys[..50], "writer, after the release");
    let after = zpg_mappings(&work);
    assert_eq!(
        after.len(),
        1,
        "the retired mapping went with the pin: {after:?}"
    );
    assert_eq!(
        after, old,
        "the mapping left is the rebuilt form file's, under the live name"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

/// A build that fails is tried again after a backoff and not written off
/// for the segment's life: a disk that was full, a transient error. The
/// backoff is an option so that a test can make it zero; its default is a
/// minute, doubling to an hour. The builds are left to the settle here,
/// so that the failure is the settle's first build and the retry its next
/// round's.
#[test]
fn a_failed_build_is_tried_again_after_its_backoff() {
    let dir = scratch("retry");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.zpages_retry_ms = 0;
            o.zpages_eager = false;
        }),
    )
    .unwrap();
    let model = ordered_load(&mut db, 3000, 0x2E72);
    db.fail_next_zpage_build();
    // With no backoff the settle's next round tries again and builds it.
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.build_failed, c.builds, c.form_files, c.build_retries),
        (1, 1, 1, 1),
        "{c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys[..300], "retried");
    assert_eq!(db.zpage_counts().reads, 300);
    db.close().unwrap();
    // With the default backoff a failed build waits: the next settle does
    // not try it, and a reopen does, since the backoff is the segment's
    // in this process.
    let dir2 = scratch("retry-waits");
    let mut db = Db::create(&dir2, forced(|o| o.zpages_eager = false)).unwrap();
    let model = ordered_load(&mut db, 3000, 0x2E73);
    db.fail_next_zpage_build();
    db.zpages_settle().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.build_failed, c.builds, c.form_files, c.build_retries),
        (1, 0, 0, 0),
        "{c:?}"
    );
    assert_eq!(Options::default().zpages_retry_ms, 60_000);
    db.close().unwrap();
    let mut db = Db::open(&dir2, forced(|o| o.zpages_eager = false)).unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.builds, c.form_files), (1, 1), "{c:?}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys[..100], "after the reopen");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

// ---- the crash windows ---------------------------------------------------------------

/// The segment's name fields a form file is named by: `(id, end_seq)`.
fn fields_of(seg: &str) -> (u64, u64) {
    let rest = seg
        .strip_prefix("par-")
        .or_else(|| seg.strip_prefix("seg-"))
        .or_else(|| seg.strip_prefix("pcs-"))
        .unwrap();
    let mut f = rest.split('-');
    let id: u64 = f.next().unwrap().parse().unwrap();
    let end: u64 = f.next().unwrap().parse().unwrap();
    (id, end)
}

/// The one partition's segment file name in `dir`.
fn partition_name(dir: &Path) -> String {
    let mut v: Vec<String> = common::store_names(dir)
        .into_iter()
        .filter(|n| n.starts_with("par-") && n.ends_with(".sup"))
        .collect();
    assert_eq!(v.len(), 1, "one partition: {v:?}");
    v.remove(0)
}

/// Every window of the form file's life a crash can fall in, built on disk
/// from a store that has its form file and then opened: what the open
/// leaves in the directory, what the reads answer, and that the counters
/// name what it found. A form file is derived and unsynced, so every row is
/// a normal outcome and none is an error for the store.
#[test]
fn every_crash_window_of_a_form_file_is_survived_at_open() {
    let (dir, model, keys) = one_partition("crash-src", 4500, 0xC2A5);
    let seg = partition_name(&dir);
    let (id, end) = fields_of(&seg);
    let live = format!("zpg-{id:08}-{end:016}.zpg");
    let good = std::fs::read(dir.join(&live)).unwrap();
    let pages = Trailer::decode(&good[good.len() - ZTRAILER..])
        .unwrap()
        .n_pages as usize;
    let probe: Vec<Vec<u8>> = keys.iter().step_by(37).cloned().collect();
    // Each case: a copy of the store, the window's state written into it,
    // the open under `Always`, the reads, the counters, then a settle that
    // leaves the store whole again.
    struct Case {
        name: &'static str,
        make: Box<dyn Fn(&Path)>,
        // (swept, attached, rejected_damage) at the open.
        at_open: (u64, u64, u64),
        // Files under `zpg-` left after the open, by name.
        left: Vec<String>,
    }
    let tmp = format!("{live}.tmp");
    let orphan = format!("zpg-{:08}-{end:016}.zpg", id + 1000);
    let dead = "zpg-dead-00000007.zpg".to_string();
    let stray_seg = seg.replacen(&format!("par-{id:08}"), &format!("par-{:08}", id + 1000), 1);
    assert_ne!(stray_seg, seg);
    let cases: Vec<Case> = vec![
        Case {
            name: "mid-build: a temp name and no final file",
            make: Box::new({
                let (live, tmp) = (live.clone(), tmp.clone());
                move |d| {
                    std::fs::rename(d.join(&live), d.join(&tmp)).unwrap();
                }
            }),
            at_open: (1, 0, 0),
            left: vec![],
        },
        Case {
            name: "torn: the file cut short of a whole page",
            make: Box::new({
                let live = live.clone();
                move |d| {
                    let f = std::fs::OpenOptions::new()
                        .write(true)
                        .open(d.join(&live))
                        .unwrap();
                    f.set_len((pages / 2 * ZPAGE + 100) as u64).unwrap();
                }
            }),
            at_open: (0, 0, 1),
            left: vec![live.clone()],
        },
        Case {
            name: "torn: a zero trailer",
            make: Box::new({
                let live = live.clone();
                move |d| {
                    use std::os::unix::fs::FileExt;
                    let f = std::fs::OpenOptions::new()
                        .write(true)
                        .open(d.join(&live))
                        .unwrap();
                    let len = f.metadata().unwrap().len();
                    f.write_all_at(&[0u8; ZTRAILER], len - ZTRAILER as u64)
                        .unwrap();
                }
            }),
            at_open: (0, 0, 1),
            left: vec![live.clone()],
        },
        Case {
            name: "torn: every page zero under a good trailer",
            make: Box::new({
                let live = live.clone();
                move |d| {
                    use std::os::unix::fs::FileExt;
                    let f = std::fs::OpenOptions::new()
                        .write(true)
                        .open(d.join(&live))
                        .unwrap();
                    f.write_all_at(&vec![0u8; pages * ZPAGE], 0).unwrap();
                }
            }),
            at_open: (0, 0, 1),
            left: vec![live.clone()],
        },
        Case {
            name: "a finished build whose target was retired first",
            make: Box::new({
                let (live, orphan) = (live.clone(), orphan.clone());
                move |d| {
                    std::fs::copy(d.join(&live), d.join(&orphan)).unwrap();
                }
            }),
            at_open: (1, 1, 0),
            left: vec![live.clone()],
        },
        Case {
            name: "a dead name queued, the crash before its unlink",
            make: Box::new({
                let (live, dead) = (live.clone(), dead.clone());
                move |d| {
                    std::fs::copy(d.join(&live), d.join(&dead)).unwrap();
                }
            }),
            at_open: (1, 1, 0),
            left: vec![live.clone()],
        },
        Case {
            name: "a segment retired by a merge, the crash between the manifest and the unlink",
            make: Box::new({
                let (live, orphan, seg, stray_seg) =
                    (live.clone(), orphan.clone(), seg.clone(), stray_seg.clone());
                move |d| {
                    std::fs::copy(d.join(&seg), d.join(&stray_seg)).unwrap();
                    std::fs::copy(d.join(&live), d.join(&orphan)).unwrap();
                }
            }),
            at_open: (1, 1, 0),
            left: vec![live.clone()],
        },
    ];
    for (i, case) in cases.iter().enumerate() {
        let work = scratch(&format!("crash-{i}"));
        copy_dir(&dir, &work);
        (case.make)(&work);
        // The builds left to the settle, so that what the directory holds
        // after the open is what the open left and not a build's temp name
        // started a moment after it.
        let mut db = Db::open(&work, forced(|o| o.zpages_eager = false)).unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (c.swept, c.attached, c.rejected_damage),
            case.at_open,
            "{}: at the open: {c:?}",
            case.name
        );
        assert_eq!(c.rejected_identity, 0, "{}: {c:?}", case.name);
        let mut left: Vec<String> = form_files(&work)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, case.left, "{}: what the open left", case.name);
        assert!(
            !work.join(&stray_seg).exists(),
            "{}: an unnamed segment is swept",
            case.name
        );
        // The reads are right whatever the open found, and served raw
        // where it found nothing it could use.
        check(&db, &model, &probe, case.name);
        let c = db.zpage_counts();
        if case.at_open.1 == 1 {
            assert_eq!(c.rawserves + c.fallbacks, 0, "{}: {c:?}", case.name);
            assert_eq!(c.reads, probe.len() as u64, "{}: {c:?}", case.name);
        } else {
            assert_eq!(c.rawserves, 2 * probe.len() as u64, "{}: {c:?}", case.name);
            assert_eq!(c.reads + c.counts, 0, "{}: {c:?}", case.name);
        }
        // A settle leaves the store whole: one form file, under the live
        // name, and nothing else of the form's in the directory.
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (c.form_files, c.partitions, c.damaged),
            (1, 1, 0),
            "{}: after the settle: {c:?}",
            case.name
        );
        let files: Vec<String> = form_files(&work)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec![live.clone()], "{}: after the settle", case.name);
        let before = db.zpage_counts();
        check(&db, &model, &probe, &format!("{}, settled", case.name));
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.rawserves - before.rawserves,
                c.fallbacks - before.fallbacks
            ),
            (0, 0),
            "{}: served from the form file after the settle: {c:?}",
            case.name
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&work);
    }
    // One torn page in the middle under a good trailer and good samples:
    // attached, met at the page's first decode, and the settle rebuilds.
    let work = scratch("crash-page");
    copy_dir(&dir, &work);
    let p = an_untouched_page(&work.join(&live), &[]);
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(work.join(&live))
            .unwrap();
        f.write_all_at(&[0u8; ZPAGE], (p * ZPAGE) as u64).unwrap();
    }
    let mut db = Db::open(&work, forced(|_| {})).unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.attached, c.rejected_damage), (1, 0), "{c:?}");
    let on_page = keys_in_page(&work.join(&live), p, &keys);
    check(&db, &model, &on_page, "a zeroed page");
    let c = db.zpage_counts();
    assert_eq!((c.fallbacks, c.bad_pages, c.damaged), (1, 1, 1), "{c:?}");
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.rebuilds, c.form_files, c.damaged), (1, 1, 0), "{c:?}");
    let before = db.zpage_counts();
    check(&db, &model, &on_page, "rebuilt");
    let c = db.zpage_counts();
    assert_eq!(
        c.fallbacks + c.rawserves,
        before.fallbacks + before.rawserves,
        "{c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- records no page holds -------------------------------------------------------------

/// Records no page holds among compressible neighbours -- a value of
/// random bytes over a page and one over the largest image a group decodes
/// into -- each get an entry of the fence with no page, the build goes on
/// past them, the reads of them are the raw form's and counted as such, and
/// everything beside them is served from the form file: the keys of two
/// hundred, a thousand and five thousand bytes among them, whose records
/// are over a page uncompressed and fit one compressed.
#[test]
fn records_larger_than_a_page_are_read_from_the_raw_segment() {
    let dir = scratch("nopage");
    let mut db = Db::create(&dir, forced(|o| o.inline_bytes = 1 << 17)).unwrap();
    let mut model = Model::new();
    let mut rng = Rng(0x0A9E);
    let mut put = |db: &mut Db, k: Vec<u8>, v: Vec<u8>| {
        db.append(&k, &v);
        model.entry(k).or_default().push(v);
    };
    for i in 0..3000 {
        put(&mut db, spaced_key(i), suite_value(&mut rng));
    }
    // Keys of 200, 1,000 and 5,000 bytes, a 9,000-byte value of random
    // bytes, and a 70,000-byte value: over `ZMAX_ULEN`, which is 64 KiB.
    let big: Vec<(Vec<u8>, Vec<u8>)> = vec![
        (vec![b'k'; 200], b"two hundred".to_vec()),
        (vec![b'l'; 1000], b"a thousand".to_vec()),
        (vec![b'm'; 5000], b"five thousand".to_vec()),
        (
            b"n-nine-thousand".to_vec(),
            (0..9000).map(|_| rng.next() as u8).collect::<Vec<u8>>(),
        ),
        (b"o-seventy-thousand".to_vec(), vec![b'o'; 70_000]),
    ];
    for (k, v) in &big {
        put(&mut db, k.clone(), v.clone());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.partitions, c.form_files), (1, 1), "{c:?}");
    assert_eq!(c.build_nopage, 2, "{c:?}");
    assert_eq!(
        c.declined_oversize + c.declined_incompressible + c.declined_unplaceable + c.build_failed,
        0,
        "{c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, "with records no page holds");
    check_scan(&db, &model, "the scan");
    let c = db.zpage_counts();
    assert_eq!(c.nopage_reads, 4, "a read and a count of each: {c:?}");
    assert_eq!((c.fallbacks, c.rawserves), (0, 0), "{c:?}");
    // The one scan, served by the form file, handed the raw form the two
    // records no page holds, one run each.
    assert_eq!((c.scans, c.raw_scans, c.nopage_scans), (1, 0, 2), "{c:?}");
    assert_eq!(
        c.reads + c.counts + c.nopage_reads,
        2 * keys.len() as u64,
        "every read served or read raw for its entry: {c:?}"
    );
    // A key in a no-page entry's range that is not its record is absent,
    // answered from the fence: served, nothing decoded, no raw read.
    let (d0, r0) = (c.decodes, c.nopage_reads);
    let mut probes: Vec<Vec<u8>> = Vec::new();
    for k in [&b"n-nine-thousand"[..], b"o-seventy-thousand"] {
        probes.push([k, &[0u8]].concat());
        probes.push([k, &[0xffu8]].concat());
    }
    check(
        &db,
        &model,
        &probes,
        "keys beside the records no page holds",
    );
    let c = db.zpage_counts();
    assert_eq!((c.decodes, c.nopage_reads), (d0, r0), "{c:?}");
    let r = db.reader().unwrap();
    check(&r, &model, &keys, "a handle");
    assert_eq!(db.zpage_counts().nopage_reads, 8, "{c:?}");
    drop(r);
    // With a piece over the partition the scan takes the merge path, and the
    // partition's cursor hands the raw form the two records no page holds
    // as it crosses them, one run each; the walk is one served walk.
    let c0 = db.zpage_counts();
    db.put(&spaced_key(10), b"in a piece");
    model.insert(spaced_key(10), vec![b"in a piece".to_vec()]);
    db.commit().unwrap();
    db.seal().unwrap();
    db.zpages_settle().unwrap();
    assert!(db.levels().1 >= 1, "a piece landed: {:?}", db.levels());
    check_scan(&db, &model, "the scan over a piece");
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.scans - c0.scans,
            c.raw_scans - c0.raw_scans,
            c.nopage_scans - c0.nopage_scans
        ),
        (1, 0, 2),
        "{c:?}"
    );
    assert_eq!((c.fallbacks, c.rawserves), (0, 0), "{c:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- the filter -------------------------------------------------------------------------

/// The filter a form file stores is a function of engine code the segment's
/// checksum row cannot see: an engine whose filter layout changed would
/// attach an old form file with every other check passing and answer present
/// keys absent. The trailer's signature refuses one (the trailer test above
/// flips it), and so does every key of the fence tested in the filter,
/// which a filter of the right size and signature over the wrong bits --
/// here the blocks in reverse order under a good resident checksum -- fails
/// with certainty. Through a good one, a key the filter rejects is answered
/// absent with no page decoded.
#[test]
fn a_filter_of_another_layout_cannot_attach_and_never_answers_absent() {
    let (dir, model, keys) = one_partition("filter-src", 4500, 0xF117);
    let probe: Vec<Vec<u8>> = keys.iter().step_by(23).cloned().collect();
    let reverse = |p: &Path| {
        let mut bytes = common::store_file(p);
        let at = bytes.len() - ZTRAILER;
        let mut t = Trailer::decode(&bytes[at..]).unwrap();
        assert!(
            t.filter && t.filter_blocks >= 2,
            "a filter of blocks: {t:?}"
        );
        let (fence, filter) = ZFence::decode_resident(&bytes[t.res_off as usize..at], &t).unwrap();
        let mut words = Vec::with_capacity(filter.len());
        for block in filter.as_chunks::<64>().0.iter().rev() {
            words.extend_from_slice(block);
        }
        let (res, rf) = fence.encode_resident(&words).unwrap();
        t.res_len = rf.res_len;
        t.res_crc = rf.res_crc;
        t.filter_off = rf.filter_off;
        t.filter_blocks = rf.filter_blocks;
        bytes.truncate(t.res_off as usize);
        bytes.extend_from_slice(&res);
        bytes.extend_from_slice(&t.encode());
        std::fs::write(p, bytes).unwrap();
    };
    let mut db = open_changed(&dir, "filter-reversed", reverse);
    let c = db.zpage_counts();
    assert_eq!(
        (c.rejected_identity, c.rejected_damage, c.form_files),
        (1, 0, 0),
        "{c:?}"
    );
    assert!(
        db.zpage_last_reject().contains("not in the filter"),
        "{}",
        db.zpage_last_reject()
    );
    check(&db, &model, &probe, "reversed filter");
    assert_eq!(db.zpage_counts().rawserves, 2 * probe.len() as u64);
    // A settle replaces it, and the keys are answered from the new one.
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.form_files, c.builds), (1, 1), "{c:?}");
    check(&db, &model, &probe, "rebuilt");
    assert_eq!(db.zpage_counts().reads, probe.len() as u64);
    drop(db);
    // Keys the partition does not hold are answered from the filter, with no
    // page touched: a read and a count each, served, and only the filter's
    // false positives decode a page. Four probes of ten bits a key is under
    // two in a hundred, so a few of four hundred; four hundred would mean no
    // filter was consulted.
    let db = Db::open(&dir, forced(|_| {})).unwrap();
    let absent: Vec<Vec<u8>> = (0..200)
        .map(|i| format!("not-a-key-{i:04}").into_bytes())
        .collect();
    let before = db.zpage_counts();
    check(&db, &model, &absent, "absent keys");
    let c = db.zpage_counts();
    assert_eq!(c.reads - before.reads, absent.len() as u64, "{c:?}");
    assert_eq!(c.counts - before.counts, absent.len() as u64, "{c:?}");
    assert_eq!(
        (c.rawserves, c.fallbacks, c.nopage_reads),
        (0, 0, 0),
        "{c:?}"
    );
    assert!(c.decodes - before.decodes < 40, "{c:?}");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- the warm ---------------------------------------------------------------------------

/// A form file on disk at a restart is cold, and a divided read pass over a
/// cold file faults as the raw form does: the settle warms each attached
/// form file once per process (`Options::zpages_warm`), reading every
/// page the attach's own reads left cold and no other, the one just built
/// skipped as resident, and a store opened with the warm off leaves the
/// file as the attach left it. Residency is read from the kernel, not from
/// the store's record of what it asked. The partition is made large so
/// that the attach's own reads -- the trailer, the resident part, the
/// sampled pages -- are a small share of it, and the attach is held to
/// that share: with the mapping advised random only after the sample,
/// each of those reads pulled a readahead window in around it, half of
/// this file and most of a small one. Every check here that the cache kept
/// a page is read beside the witness (`Witness`): with the page cache
/// dropped from outside after a `sync`, every three seconds through the
/// `test` group, the first of them failed as if the warm had read a file
/// just built.
#[cfg(target_os = "linux")]
#[test]
fn an_attached_form_file_is_warmed_once_per_process_unless_the_warm_is_off() {
    use std::os::unix::io::AsRawFd;
    let witness = Witness::new("warm");
    let evict = |p: &Path| {
        let f = std::fs::File::open(p).unwrap();
        f.sync_all().unwrap();
        // SAFETY: a hint on an open descriptor.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        assert_eq!(rc, 0, "fadvise");
    };
    let page = supdb::bytes::os_page_size();
    let resident = |p: &Path| -> (usize, usize) {
        let m = unsafe { MmapBytes::open(p) }.unwrap();
        let len = m.len() as usize;
        let all = len.div_ceil(page);
        let share = m.resident_share(0, len).expect("the kernel says");
        ((share * all as f64).round() as usize, all)
    };
    let wide = |o: &mut Options| o.partition_bytes = Some(64 << 20);
    let dir = scratch("warm-src");
    let mut db = Db::create(&dir, forced_files(wide)).unwrap();
    let model = ordered_load(&mut db, 60_000, 0x3A4D);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.partitions, c.form_files, c.builds, c.warms),
        (1, 1, 1, 1),
        "{c:?}"
    );
    // Just built: resident, and the warm after its attach skipped it.
    witness.holds("the warm of the file just built");
    assert!(
        c.warm_skipped >= c.file_bytes * 3 / 4,
        "found resident: {c:?}"
    );
    db.close().unwrap();
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let file = form_files(&dir).remove(0);
    // Cold at the open: what the attach left cold, the settle reads, every
    // page of it and no other, and the reads after find it resident. With
    // the segment work on a thread of its own, the warm is a job of the
    // builder's thread; inline, the settle warms on the calling thread.
    // The builds, and so the warms, are left to the settle: under the
    // eager build the open's first turn starts the warm, and the residency
    // read between the attach and the warm, which the identity below is
    // of, raced it (one run of a binary's fifty tests).
    for background in [true, false] {
        evict(&file);
        let (res, all) = resident(&file);
        assert!(res < all / 4, "{res} of {all} resident after the eviction");
        let mut db = Db::open(
            &dir,
            forced_files(|o| {
                wide(o);
                o.publish_in_background = background;
                o.zpages_eager = false;
            }),
        )
        .unwrap();
        assert_eq!(db.zpage_counts().attached, 1);
        let (res, all) = resident(&file);
        assert!(
            res * 4 < all,
            "the attach's own reads pulled {res} of {all} pages in: a readahead window around each"
        );
        assert!(
            res < all,
            "the attach left {} of {all} pages cold",
            all - res
        );
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (c.warms, c.builds),
            (1, 0),
            "background {background}: {c:?}"
        );
        // The pages the attach read, still there when the warm looked.
        witness.holds("the warm of the pages the attach left cold");
        assert_eq!(
            c.warm_bytes,
            ((all - res) * page) as u64,
            "every page the attach left cold, and no other: {c:?}"
        );
        let (res, all) = resident(&file);
        witness.holds("the file after its warm");
        assert_eq!(res, all, "resident after the warm");
        check(&db, &model, &keys[..300], "after the warm");
        assert_eq!(db.zpage_counts().reads, 300);
        db.zpages_settle().unwrap();
        assert_eq!(db.zpage_counts().warms, 1, "once per process");
        db.close().unwrap();
    }
    // Files the page cache cannot hold are not read: at a budget a byte
    // under the file the warm runs and reads nothing, counted.
    evict(&file);
    {
        let len = std::fs::metadata(&file).unwrap().len();
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(len - 1);
        let mut db = Db::open(
            &dir,
            forced_files(|o| {
                wide(o);
                o.zpages_eager = false;
                o.zpages_inject = Some(inject);
            }),
        )
        .unwrap();
        let before = resident(&file);
        assert!(before.0 < before.1, "the attach left pages cold");
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (c.warms, c.warms_unfit, c.warm_bytes, c.warm_skipped),
            (1, 1, 0, len),
            "{c:?}"
        );
        let after = resident(&file);
        witness.holds("the file the warm left");
        assert_eq!(after, before, "nothing read of a file past the budget");
        check(&db, &model, &keys[..300], "unwarmed");
        db.close().unwrap();
    }
    evict(&file);
    // The warm off: the settle reads nothing ahead, and the file stays as
    // the attach left it.
    {
        let mut db = Db::open(
            &dir,
            forced_files(|o| {
                wide(o);
                o.zpages_warm = false;
            }),
        )
        .unwrap();
        let before = resident(&file);
        assert!(before.0 < before.1, "the attach left pages cold");
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!((c.form_files, c.warms, c.warm_bytes), (1, 0, 0), "{c:?}");
        let after = resident(&file);
        witness.holds("the file with the warm off");
        assert_eq!(after, before, "nothing read ahead with the warm off");
        check(&db, &model, &keys[..300], "cold");
        assert_eq!(db.zpage_counts().reads, 300);
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under a cipher a warm measures the form file by its length and asks the
/// kernel for what of its envelope is not in memory, and decrypts nothing:
/// what is warmed is the ciphertext a first read would wait on the device
/// for, and the plaintext stays the store's cache's to take when asked. A
/// warm that measured the file by the bytes its mapping lends unasked saw
/// a file of none, and warmed and skipped nothing.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_warm_under_a_cipher_asks_for_the_envelope_and_decrypts_nothing() {
    use std::os::unix::io::AsRawFd;
    let cipher = || {
        supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5b; 32]),
            common::Gcm::new,
        ))
    };
    let opts = |eager: bool| {
        forced(|o| {
            o.partition_bytes = Some(64 << 20);
            o.encryption = cipher();
            o.zpages_eager = eager;
        })
    };
    let dir = scratch("warm-cipher");
    let mut db = Db::create(&dir, opts(true)).unwrap();
    let model = ordered_load(&mut db, 60_000, 0x3A4E);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.partitions, c.form_files, c.warms), (1, 1, 1), "{c:?}");
    let seen = c.warm_bytes + c.warm_skipped;
    assert!(
        seen > 0 && seen <= c.file_bytes,
        "the warm measured the file: {c:?}"
    );
    let (closing, closing_cipher, closing_segs) = (c, db.cipher_counts(), db.segments());
    db.close().unwrap();
    // The envelopes cold, and the store opened again: the warm asks for the
    // pages the attach did not read, which are most of the file.
    let mut closed = Vec::new();
    for p in common::store_paths(&dir) {
        let f = std::fs::File::open(&p).unwrap();
        f.sync_all().unwrap();
        // SAFETY: a hint on an open descriptor.
        unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        closed.push((
            p.file_name().unwrap().to_string_lossy().into_owned(),
            f.metadata().unwrap().len(),
        ));
    }
    let mut db = Db::open(&dir, opts(false)).unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        c.attached,
        1,
        "the form file attached at the open: {c:?}, {:?}, {} segments; the store as \
         closed: {closed:?}, {closing_segs} segments, {closing:?}, {closing_cipher:?}",
        db.cipher_counts(),
        db.segments()
    );
    let fills = db
        .cipher_counts()
        .expect("a store under a cipher")
        .cache
        .fills;
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.warms, c.builds), (1, 0), "{c:?}");
    assert!(
        c.warm_bytes >= c.file_bytes / 2,
        "the envelope's cold pages measured: {c:?}"
    );
    // The ask itself, read off the kernel: the form file's envelope, which
    // the attach left at most half in the cache (the measure above), is in
    // it whole once the reads the warm asked for have landed. The ask does
    // not wait for them, so the cache is polled to a bound.
    let envelopes: Vec<PathBuf> = common::store_paths(&dir)
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("x-") && n.ends_with(".z"))
        })
        .collect();
    assert_eq!(
        envelopes.len(),
        1,
        "one form file's envelope: {envelopes:?}"
    );
    // Where its bytes lie: a file of its own, or a range of the store's
    // data file.
    let env_len = common::store_len(&envelopes[0]) as usize;
    let share =
        || common::cached_pages(&envelopes[0], 0, env_len) as f64 / env_len.div_ceil(4096) as f64;
    common::wait_for_with(
        || share() >= 0.9,
        || {
            format!(
                "the warm asked for the envelope: {} of it in the cache, {c:?}",
                share()
            )
        },
    );
    assert_eq!(
        db.cipher_counts().unwrap().cache.fills,
        fills,
        "the warm decrypted nothing"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys[..300], "after the warm");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under the eager build a form file the open refuses is built again at
/// once, by the segment work's first turn after the open and no settle:
/// the refusal is counted, the new file replaces the refused one, and the
/// reads are served from it once it is attached. The tests of what an
/// open leaves open their stores with the builds left to the settle for
/// that reason.
#[test]
fn a_refused_form_file_is_built_again_at_the_open_without_a_settle() {
    let (dir, model, keys) = one_partition("refused-eager-src", 3000, 0x3A6E);
    let copy = scratch("refused-eager");
    copy_dir(&dir, &copy);
    let file = form_files(&copy).remove(0);
    let mut bytes = common::store_file(&file);
    let at = bytes.len() - 100;
    bytes[at] ^= 0xff;
    std::fs::write(&file, bytes).unwrap();
    let db = Db::open(&copy, forced(|_| {})).unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.rejected_damage, c.form_files),
        (1, 0),
        "at the open: {c:?}"
    );
    common::wait_for_with(
        || {
            let c = db.zpage_counts();
            assert_eq!(c.build_failed, 0, "no build after the open: {c:?}");
            c.form_files == 1
        },
        || format!("a build after the open: {:?}", db.zpage_counts()),
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.rejected_damage, c.builds, c.form_files, c.attached),
        (1, 1, 1, 1),
        "{c:?}"
    );
    check(&db, &model, &keys[..200], "served from the new form file");
    assert_eq!(db.zpage_counts().reads, 200);
    assert_eq!(form_files(&copy).len(), 1, "the refused file is replaced");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&copy);
}

// ---- the scan ---------------------------------------------------------------------------

/// Every window of the scan through a store of several covered partitions,
/// on the writer, a `Latest` handle and a `Snapshot` handle: the stream and
/// the count against the model, for a start at each partition's first key,
/// the keys either side of it, a key just past it, the empty key, and keys
/// below, between and above every key, at every limit of the grid; then
/// the same with a batch of unsealed writes laid over the partitions, which
/// cut the walks where they fall. Every walk of a partition is served by
/// its form file and none goes raw.
#[test]
fn the_z_reader_agrees_with_the_blob_on_every_scan_window() {
    let dir = scratch("scan-windows");
    let mut db = Db::create(&dir, forced(|o| o.partition_bytes = Some(160 << 10))).unwrap();
    let mut model = ordered_load(&mut db, 6000, 0x5CA7);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 3 && c.form_files == c.partitions, "{c:?}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut starts: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"a".to_vec(),
        b"zzz".to_vec(),
        vec![0xff; 8],
        keys[keys.len() / 2].clone(),
        [keys[keys.len() / 2].as_slice(), b"+"].concat(),
    ];
    for f in form_files(&dir) {
        let first = fence_keys(&f)[0].clone();
        let i = keys.binary_search(&first).expect("a fence key is a key");
        if i > 0 {
            starts.push(keys[i - 1].clone());
        }
        starts.push(first.clone());
        starts.push([first.as_slice(), b"+"].concat());
        if i + 1 < keys.len() {
            starts.push(keys[i + 1].clone());
        }
    }
    let limits = [1usize, 2, 3, 5, 17, 56, 57, 58, 114, usize::MAX];
    let check_all = |db: &Db, model: &Model, what: &str| {
        let latest = db.reader().unwrap();
        let snap = db.reader().unwrap();
        snap.snapshot();
        for start in &starts {
            for &limit in &limits {
                let want = window(model, start, limit);
                for (r, who) in [(&**db, "writer"), (&latest, "latest"), (&snap, "snapshot")] {
                    same_window(
                        &scanned(r, start, limit),
                        &want,
                        &format!(
                            "{what}, {who}: from {:?} limit {limit}",
                            String::from_utf8_lossy(start)
                        ),
                    );
                }
            }
        }
        snap.release();
    };
    check_all(&db, &model, "drained");
    let c = db.zpage_counts();
    assert!(c.scans > 0, "{c:?}");
    assert_eq!((c.raw_scans, c.fallbacks), (0, 0), "{c:?}");
    // Unsealed writes over the partitions: new keys between the stored
    // ones and new values on stored keys, committed and not sealed.
    let mut rng = Rng(0x5CA8);
    for i in 0..200 {
        let k = if i % 2 == 0 {
            let base = &keys[rng.below(keys.len())];
            [base.as_slice(), b"-new"].concat()
        } else {
            keys[rng.below(keys.len())].clone()
        };
        let v = format!("unsealed-{i}").into_bytes();
        db.append(&k, &v);
        model.entry(k).or_default().push(v);
    }
    db.commit().unwrap();
    let before = db.zpage_counts();
    check_all(&db, &model, "with unsealed keys");
    let c = db.zpage_counts();
    assert!(c.scans > before.scans, "{c:?}");
    assert_eq!((c.raw_scans, c.fallbacks), (0, 0), "{c:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- the controller (stage 4) ---------------------------------------------

/// A store that fits in memory under `ZPages::Auto`: the model says the raw
/// form fits, so the rung stays FITS, the gate stays at the raw form, no
/// form file is built or attached, no thread beyond the segment work's is
/// spawned for it, and the directory is a store under `Off`'s, file for
/// file; and every read and scan answers the model.
#[cfg(target_os = "linux")]
#[test]
fn an_eager_auto_store_buys_the_form_before_any_read() {
    // The controller as shipped buys the form once the readers have wasted
    // its price in faults (the ski rental); with `Options::zpages_build_eager`
    // it buys at SUSPECT on the model's prediction, once the sampler has
    // priced the partitions and they have stood for the settle, and no read
    // need happen first. Both stores sit in SUSPECT under the seam's budget
    // with the group's pressure term on, as the build tests have it, so the
    // predicted saving holds whatever the sampler makes of a store this
    // small; ticks of the injected clock and nothing else: the eager one
    // builds, the other does not, since the rent and the measured saving
    // both want reads.
    assert!(
        !Options::default().zpages_build_eager,
        "the rent is the entry as shipped"
    );
    for eager in [false, true] {
        let dir = scratch(&format!("eager-{eager}"));
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(1 << 20);
        inject.set_refault_rate(1_000_000.0);
        inject.set_fault_cost(FAULT_1MS);
        inject.advance(std::time::Duration::from_millis(1));
        let mut db = Db::create(
            &dir,
            Options {
                zpages: ZPages::Auto,
                zpages_min_bytes: 0,
                zpages_build_eager: eager,
                zpages_inject: Some(inject.clone()),
                // The eager entry's build, not an attach of builds ahead.
                zpages_land_pct: 0,
                ..Options::default()
            },
        )
        .unwrap();
        let _model = ordered_load(&mut db, 20_000, 0x4AA);
        db.settle().unwrap();
        for _ in 0..2 {
            advance_tick(&db, std::time::Duration::from_secs(1));
        }
        let c = db.zpage_counts();
        // SUSPECT, or, eager, already past it: the settle may have run out
        // inside the two ticks.
        assert!(
            c.gate >= 1 && (c.phase == 1 || (eager && c.phase >= 2)),
            "SUSPECT or past it: {c:?}"
        );
        let bought = tick_until(&db, 80, |c| c.sel_builds >= 1);
        let c = db.zpage_counts();
        if eager {
            assert!(bought, "the eager store buys without a read: {c:?}");
            assert!(
                tick_until(&db, 80, |c| c.sel_installs >= 1),
                "and installs: {:?}",
                db.zpage_counts()
            );
        } else {
            assert!(!bought, "the rent buys nothing without a read: {c:?}");
            assert_eq!(c.sel_builds, 0);
        }
    }
}

/// Under `ZPages::Auto` the selector chooses
/// the coding the form files are built in: the sampler sizes the raw-tail
/// record coding beside the block coding, and the raw tails are built where
/// the model predicts that form faults nothing against `zselect::FORM_FILL`
/// of the budget -- a store of twenty thousand keys, whose raw-tail form is
/// about 2.2 MB, under 64 MiB -- and the block coding where it does not:
/// the same store under a budget of 1.5 MiB, which the block form's 1.4 MB
/// sits under and the raw-tail form's does not, and under a budget five
/// percent over the raw-tail form's own bytes, which that form fits whole
/// and fills past the share -- the shape a line at the budget itself
/// picked the raw tails for, at ten million keys under 1.25 GiB
/// (`docs/measurements.md`, "The coding is the selector's"). The
/// first case's store with no reader before its pick builds the block
/// coding, the raw tails waiting for a reader (`ZCounts::coding_unread`),
/// since a pick made before any read is made partway through the store's
/// first writing. Every
/// store is eager and under the group's pressure, as the eager test has
/// them, so each buys and installs; the counts say which coding was chosen
/// and built, the raw-tail form reads larger than the block form wherever
/// both are sized, and the reads answer the model every way.
#[cfg(target_os = "linux")]
#[test]
fn the_selector_builds_the_raw_tails_where_that_form_fits_the_fill_share_and_the_block_coding_otherwise(
) {
    // A case's budget: bytes, or a percentage of the first case's raw-tail
    // form, which every case's store sizes alike (the same keys and values,
    // the sampler's ranks evenly spaced).
    enum At {
        Bytes(u64),
        OfRaw(u64),
    }
    // The last case is the first's store with no reader before the pick:
    // the raw tails wait for one, and the block coding is chosen.
    let cases = [
        (At::Bytes(64 << 20), true, true),
        (At::Bytes(1536 << 10), false, true),
        (At::OfRaw(105), false, true),
        (At::Bytes(64 << 20), false, false),
    ];
    let mut raw_w_z = 0u64;
    for (i, (at, raw, read)) in cases.into_iter().enumerate() {
        let edge = matches!(at, At::OfRaw(_));
        let budget = match at {
            At::Bytes(b) => b,
            At::OfRaw(pct) => {
                assert!(raw_w_z > 0, "the first case sized the raw-tail form");
                raw_w_z * pct / 100
            }
        };
        let fill = supdb::db::zselect::form_fill(budget);
        let what = format!(
            "case {i}: budget {budget} (fill {fill}), raw tails expected {raw}, a reader {read}"
        );
        let dir = scratch(&format!("coding-auto-{i}"));
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(budget);
        inject.set_refault_rate(1_000_000.0);
        inject.set_fault_cost(FAULT_1MS);
        inject.advance(std::time::Duration::from_millis(1));
        let mut db = Db::create(
            &dir,
            Options {
                zpages: ZPages::Auto,
                zpages_min_bytes: 0,
                zpages_build_eager: true,
                zpages_inject: Some(inject.clone()),
                ..Options::default()
            },
        )
        .unwrap();
        let model = ordered_load(&mut db, 20_000, 0x4AA);
        db.settle().unwrap();
        // A reader before the pick: a raw-tail pick waits for one
        // (`Maint::z_pick_raw_ok`).
        if read {
            let mut seen = 0usize;
            db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
            assert_eq!(seen, 10);
        }
        for _ in 0..2 {
            advance_tick(&db, std::time::Duration::from_secs(1));
        }
        assert!(
            tick_until(&db, 160, |c| c.sel_installs >= 1),
            "{what}: bought and installed: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(c.builds >= 1, "{what}: {c:?}");
        if i == 0 {
            raw_w_z = c.sample_w_z_raw_bytes;
        }
        assert!(
            c.sample_w_z_raw_bytes > 0 && c.sample_w_z_bytes > 0,
            "{what}: both codings sized: {c:?}"
        );
        if raw {
            assert!(
                c.coding_picks_raw >= 1 && c.coding_picks_block == 0,
                "{what}: the raw tails chosen: {c:?}"
            );
            assert_eq!(
                c.builds_raw_tails, c.builds,
                "{what}: every build raw-tailed"
            );
            assert_eq!(
                c.sample_w_z_bytes, c.sample_w_z_raw_bytes,
                "{what}: the reading fed to the selector is the chosen form's"
            );
            assert!(
                c.sample_w_z_raw_bytes <= fill,
                "{what}: the raw-tail form within the fill share: {c:?}"
            );
        } else if !read {
            assert!(
                c.coding_picks_block >= 1 && c.coding_picks_raw == 0 && c.coding_unread >= 1,
                "{what}: the block coding chosen for want of a reader: {c:?}"
            );
            assert_eq!(c.builds_raw_tails, 0, "{what}: no build raw-tailed");
            assert!(
                c.sample_w_z_raw_bytes <= fill,
                "{what}: where the raw tails fit the fill share: {c:?}"
            );
        } else {
            assert!(
                c.coding_picks_block >= 1 && c.coding_picks_raw == 0 && c.coding_unread == 0,
                "{what}: the block coding chosen: {c:?}"
            );
            assert_eq!(c.builds_raw_tails, 0, "{what}: no build raw-tailed");
            assert!(
                c.sample_w_z_bytes < c.sample_w_z_raw_bytes,
                "{what}: the block form the smaller: {c:?}"
            );
            assert!(
                c.sample_w_z_raw_bytes > fill,
                "{what}: the raw-tail form over the fill share: {c:?}"
            );
            if edge {
                assert!(
                    c.sample_w_z_raw_bytes < budget,
                    "{what}: and within the budget whole, where the line at the budget picked it: {c:?}"
                );
            } else {
                assert!(
                    c.sample_w_z_raw_bytes > budget,
                    "{what}: the raw-tail form over the budget: {c:?}"
                );
            }
        }
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, &what);
        check_scan(&db, &model, &what);
        assert!(
            db.zpage_counts().reads > c.reads,
            "{what}: the reads went through the form"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_eager_auto_store_waits_for_the_segment_work_in_flight() {
    // The eager store of the test above buys within a few ticks of the
    // settle; with a seal held in flight it buys nothing, however many
    // ticks pass, since the landing would supersede the build, and it buys
    // once the seal has landed and the settle has passed from there.
    let dir = scratch("eager-inflight");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    inject.advance(std::time::Duration::from_millis(1));
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_build_eager: true,
            zpages_inject: Some(inject.clone()),
            ..Options::default()
        },
    )
    .unwrap();
    let _model = ordered_load(&mut db, 20_000, 0x4AB);
    db.settle().unwrap();
    db.hold_seal_landing(true);
    db.append(&spaced_key(7), b"in-flight");
    db.commit().unwrap();
    db.seal().unwrap();
    for _ in 0..2 {
        advance_tick(&db, std::time::Duration::from_secs(1));
    }
    let bought = tick_until(&db, 80, |c| c.sel_builds >= 1);
    let c = db.zpage_counts();
    assert!(!bought, "nothing is bought with a seal in flight: {c:?}");
    assert!(c.gate >= 1, "SUSPECT all the same: {c:?}");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert!(
        tick_until(&db, 80, |c| c.sel_builds >= 1),
        "bought once the seal has landed: {:?}",
        db.zpage_counts()
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn the_samplers_estimate_of_the_form_is_within_a_tenth_of_its_files() {
    // The compact-form rate the model predicts is drawn from the sampler's
    // estimate of the form's bytes; held to the files the build then
    // wrote. A sample whose fills were not chained estimated the records'
    // uncompressed count a page, 1.7x the files at five million keys, and
    // the model's compact rate read 0.22-0.28 a read for a form that fit
    // its budget whole.
    let (dir, db, _model, _inject, r, _keys, _) = compact_store("auto-estimate");
    let c = db.zpage_counts();
    assert!(c.sample_w_z_bytes > 0 && c.file_bytes > 0, "{c:?}");
    let ratio = c.sample_w_z_bytes as f64 / c.file_bytes as f64;
    assert!(
        (ratio - 1.0).abs() < 0.1,
        "{} bytes estimated for files of {}: {c:?}",
        c.sample_w_z_bytes,
        c.file_bytes
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The model's populations of a store: the hash regions and the record
/// regions of its partition files, each summed from the file's own header,
/// and the key sections whole.
#[cfg(target_os = "linux")]
fn populations_of(dir: &Path) -> (u64, u64, u64) {
    let (mut hash, mut records, mut sections) = (0u64, 0u64, 0u64);
    for p in common::store_paths(dir) {
        let n = p.file_name().unwrap().to_string_lossy().into_owned();
        if !(n.starts_with("par-") && n.ends_with(".sup")) {
            continue;
        }
        let r = regions_of(&p);
        hash += r.hash.1 as u64;
        records += r.rec.1 as u64;
        let blob = Blob::open(unsafe { MmapBytes::open(&p) }.unwrap()).unwrap();
        sections += blob.index_bytes() as u64;
    }
    (hash, records, sections)
}

#[test]
#[cfg(target_os = "linux")]
fn the_models_populations_are_the_hash_region_and_the_record_region() {
    // A raw point read probes one page of the hash region and lands on one
    // page of the record region, and the model takes each as a population
    // read uniformly (`zselect::model_raw`). The record region lies inside
    // the key section for a record whose value is inline -- every record of
    // the suite's shape -- so a hash population the size of the section
    // counts the records twice: a store of five million keys under 640 MiB
    // was predicted 1.25 faults a read where the census measured 0.27, and
    // the controller, buying on the prediction, cancelled the build on the
    // measurement within a second.
    let dir = scratch("model-populations");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 40);
    inject.set_refault_rate(0.0);
    inject.advance(std::time::Duration::from_millis(1));
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_inject: Some(inject.clone()),
            ..Options::default()
        },
    )
    .unwrap();
    let _model = ordered_load(&mut db, 20_000, 0x5AA);
    db.settle().unwrap();
    advance_tick(&db, std::time::Duration::from_secs(1));
    let c = db.zpage_counts();
    let (hash, records, sections) = populations_of(&dir);
    assert!(c.partitions >= 1 && hash > 0 && records > 0, "{c:?}");
    assert_eq!(
        (c.model_hash_bytes, c.model_record_bytes),
        (hash, records),
        "the hash regions and the record regions: {c:?}"
    );
    // The section holds the records and more, and the hash region is a
    // fraction of it: eight bytes a slot against a hundred and more a record.
    assert!(
        sections > hash + records && hash < records / 4,
        "hash {hash} records {records} sections {sections}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The land look reads the platform's budget once a model's period at
/// most where its partitions have not moved, and at once at the tick after
/// a landing that moved them (`Options::zpages_land_pct`,
/// `ZCounts::land_budget_reads`). A store at rest ticks ten times a
/// second, and each look read the group's files for a population that had
/// not moved. The budget is the platform's, which the look reads; the
/// clock the injected one, which the tick reads.
#[test]
#[cfg(target_os = "linux")]
fn the_land_look_reads_the_budget_once_a_period_at_rest_and_at_once_after_a_landing() {
    let dir = scratch("land-look-reads");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_refault_rate(0.0);
    inject.advance(std::time::Duration::from_millis(1));
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_inject: Some(inject.clone()),
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        db.options().zpages_land_pct > 0,
        "premise: the land look is on"
    );
    let _model = ordered_load(&mut db, 20_000, 0x5AC);
    db.settle().unwrap();
    let step = supdb::db::zselect::CENSUS_INTERVAL;
    let period = supdb::db::zselect::S1_PERIOD;
    let per = u32::try_from(period.as_nanos() / step.as_nanos()).unwrap();
    assert_eq!(
        period,
        step * per,
        "premise: a period is a whole count of steps"
    );
    // The step after the load reads: its partitions are not those of the
    // reading the store's first step made, before the load.
    let was = db.zpage_counts().land_budget_reads;
    advance_tick(&db, step);
    let first = db.zpage_counts();
    assert!(
        first.partitions >= 1,
        "premise: partitions to look at: {first:?}"
    );
    assert_eq!(
        first.land_budget_reads,
        was + 1,
        "premise: the look ran and read the platform: {first:?}"
    );
    // At rest: no reading until a period after the last, then one.
    for reads in (first.land_budget_reads..).take(2) {
        for _ in 1..per {
            advance_tick(&db, step);
            assert_eq!(
                db.zpage_counts().land_budget_reads,
                reads,
                "a step at rest within the period read the budget again"
            );
        }
        advance_tick(&db, step);
        assert_eq!(
            db.zpage_counts().land_budget_reads,
            reads + 1,
            "the step a period after the last reading read it once"
        );
    }
    // A landing moves the partitions: the next step reads at once.
    let partitions = |d: &Path| -> Vec<String> {
        common::store_names(d)
            .into_iter()
            .filter(|n| n.starts_with("par-"))
            .collect()
    };
    let names_before = partitions(&dir);
    for i in 20_000..40_000usize {
        db.append(&spaced_key(i), b"later");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_ne!(
        partitions(&dir),
        names_before,
        "premise: the landing moved the partitions"
    );
    let read = db.zpage_counts().land_budget_reads;
    advance_tick(&db, step);
    assert_eq!(
        db.zpage_counts().land_budget_reads,
        read + 1,
        "the step after a landing read the budget at once"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(target_os = "linux")]
fn a_store_whose_hash_and_records_fit_the_budget_is_fits() {
    // The two populations fit a budget an eighth over their sum, so the
    // model's rate is zero and the store stays FITS through the ticks; a
    // budget of half their sum is SUSPECT within the ticks the rule asks.
    // With the section as the hash population the store would be over the
    // first budget by the records' size again and read SUSPECT where it
    // fits.
    let dir = scratch("model-fits");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 40);
    inject.set_refault_rate(0.0);
    inject.advance(std::time::Duration::from_millis(1));
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_inject: Some(inject.clone()),
            ..Options::default()
        },
    )
    .unwrap();
    let _model = ordered_load(&mut db, 20_000, 0x5AB);
    db.settle().unwrap();
    let (hash, records, _) = populations_of(&dir);
    inject.set_budget((hash + records) * 9 / 8);
    for _ in 0..6 {
        advance_tick(&db, std::time::Duration::from_secs(1));
        let c = db.zpage_counts();
        assert_eq!(c.phase, 0, "a store whose populations fit is FITS: {c:?}");
    }
    inject.set_budget((hash + records) / 2);
    assert!(
        tick_until(&db, 40, |c| c.phase >= 1),
        "a store whose populations do not fit is SUSPECT: {:?}",
        db.zpage_counts()
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn an_auto_store_that_fits_builds_nothing() {
    let files_of = |dir: &Path| -> Vec<String> {
        let mut v: Vec<String> = common::store_names(dir)
            .into_iter()
            .filter(|n| !n.starts_with("wal-"))
            .collect();
        v.sort();
        v
    };
    let mut dirs = Vec::new();
    let mut listings = Vec::new();
    for (name, mode) in [("auto-fits", ZPages::Auto), ("auto-fits-off", ZPages::Off)] {
        let dir = scratch(name);
        // The budget and the group's refaults through the seam: the
        // platform's own reading is the platform test's, and under the
        // gate's stress of twelve processes it said SUSPECT of this store
        // -- the group's refaults over the pressure threshold -- so the
        // test read the controller's answer to the machine's state and
        // not to the store's.
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(1 << 40);
        inject.set_refault_rate(0.0);
        let mut db = Db::create(
            &dir,
            Options {
                zpages: mode,
                zpages_min_bytes: 0,
                zpages_inject: Some(inject.clone()),
                ..Options::default()
            },
        )
        .unwrap();
        let model = ordered_load(&mut db, 20_000, 0x4A7);
        db.settle().unwrap();
        // The controller's tick runs every hundred milliseconds and reads
        // the model once a second: wait out a few of each.
        std::thread::sleep(std::time::Duration::from_millis(2300));
        let keys: Vec<Vec<u8>> = model.keys().step_by(7).cloned().collect();
        check(&db, &model, &keys, name);
        check_scan(&db, &model, name);
        let r = db.reader().unwrap();
        check(&r, &model, &keys, name);
        check_scan(&r, &model, name);
        let c = db.zpage_counts();
        assert_eq!(
            c.builds + c.attached + c.form_files + c.reads + c.scans,
            0,
            "{name}: {c:?}"
        );
        assert_eq!(
            census_sum(&c),
            0,
            "{name}: FITS runs no census window: {c:?}"
        );
        assert_eq!(
            (c.gate, c.phase),
            (0, 0),
            "{name}: FITS and the raw gate: {c:?}"
        );
        assert_eq!(c.auto_inert, 0, "{name}: the controller runs: {c:?}");
        if mode == ZPages::Auto {
            assert!(
                c.sel_steps >= 10 && c.sel_s1 >= 2,
                "{name}: the tick ran: {c:?}"
            );
        } else {
            assert_eq!(c.sel_steps, 0, "{name}: no tick under Off: {c:?}");
        }
        assert_eq!(c.build_starts, 0, "{name}: no build thread started: {c:?}");
        assert_eq!(c.prebuilt, 0, "{name}: nothing built ahead: {c:?}");
        assert!(form_files(&dir).is_empty(), "{name}: no form file");
        db.close().unwrap();
        listings.push(files_of(&dir));
        dirs.push(dir);
    }
    assert_eq!(
        listings[0], listings[1],
        "the directories are the same, file for file"
    );
    for d in dirs {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `Auto` where the controller cannot run opens and is inert, counted.
#[test]
fn auto_degrades_where_it_cannot_run() {
    {
        let name = "auto-inline";
        let dir = scratch(name);
        let o = Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            publish_in_background: false,
            ..Options::default()
        };
        let mut db = Db::create(&dir, o).unwrap();
        let model = ordered_load(&mut db, 3000, 0x1B);
        db.settle().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        let keys: Vec<Vec<u8>> = model.keys().step_by(5).cloned().collect();
        check(&db, &model, &keys, name);
        let c = db.zpage_counts();
        assert_eq!(c.auto_inert, 1, "{name}: {c:?}");
        assert_eq!(
            (c.gate, c.sel_steps, c.builds, c.reads),
            (0, 0, 0, 0),
            "{name}: {c:?}"
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The model moves the rung: a budget injected under the partitions'
/// footprint takes FITS to SUSPECT on the second model tick, with the gate
/// at the census, and a budget over it takes SUSPECT back to FITS on the
/// fifth; the ticks are the injected clock's, and the reads stay the raw
/// form's throughout, since nothing is built.
#[cfg(target_os = "linux")]
#[test]
fn the_model_moves_the_rung_between_fits_and_suspect_on_the_injected_budget() {
    let dir = scratch("auto-model");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 20);
    inject.set_refault_rate(0.0);
    inject.advance(std::time::Duration::from_millis(1));
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_inject: Some(inject.clone()),
            ..Options::default()
        },
    )
    .unwrap();
    let model = ordered_load(&mut db, 20_000, 0x4A8);
    db.settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions >= 1, "{c:?}");
    // One second of the injected clock a step, and the tick's own turn to
    // see it: the first model reading is the first hot tick, the second
    // moves the rung.
    let tick = |db: &Db, secs: u64| {
        for _ in 0..secs {
            jobs_ended(db);
            // The count read before the clock moves (`advance_tick`).
            let was = db.zpage_counts().sel_s1;
            inject.advance(std::time::Duration::from_secs(1));
            common::wait_past("the tick read the model", was, || db.zpage_counts().sel_s1);
        }
    };
    tick(&db, 2);
    let c = db.zpage_counts();
    assert_eq!(
        (c.phase, c.gate),
        (1, 1),
        "SUSPECT on the second hot tick: {c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().step_by(9).cloned().collect();
    check(&db, &model, &keys, "suspect");
    check_scan(&db, &model, "suspect");
    // The selector built nothing and no form served. A build ahead at
    // landing may have run, since the raw form is past the share of this
    // budget the builds ahead start at (`Options::zpages_land_pct`), and
    // whether its build is counted by now is the build thread's timing:
    // it leaves a dormant file and serves nothing, which is what is read.
    let c = db.zpage_counts();
    assert_eq!(
        (c.reads, c.scans, c.sel_builds, c.form_files),
        (0, 0, 0, 0),
        "raw throughout: {c:?}"
    );
    assert_eq!(c.builds, c.prebuilt, "every build a build ahead: {c:?}");
    // The budget lifted: five calm ticks relax the rung.
    inject.set_budget(1 << 40);
    tick(&db, 5);
    let c = db.zpage_counts();
    assert_eq!(
        (c.phase, c.gate),
        (0, 0),
        "FITS after five calm ticks: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Everything the census counted: windows, drops, operations.
fn census_sum(c: &supdb::db::ZCounts) -> u64 {
    c.census_windows
        + c.census_commit_windows
        + c.census_mixed
        + c.census_moved
        + c.census_reads
        + c.census_scans
}

/// The census window's length pinned at a handle's first, sixty-four
/// operations: every operation is stamped, and a window counts its
/// operations and their faults to the one. A window is resized toward a
/// hundred milliseconds of the host's wall while the ticks here are the
/// injected clock's: at a microsecond a read, the second window of a test
/// was sized for eighty thousand operations and stamped one in sixteen
/// past its first sixty-four, and which ones followed how long the host
/// had taken over the window before. The tests of a long window set their
/// own length, and the test of the resize none (`ZInject::window_ops`).
#[cfg(target_os = "linux")]
fn whole_windows(inject: &supdb::ZInject) {
    inject
        .window_ops
        .store(64, std::sync::atomic::Ordering::Release);
}

/// A store under `Auto` through the seam, loaded with twenty thousand keys
/// and ticked twice with the budget and the group's refault rate given,
/// with the price of a fault set so a window's faults cost something.
#[cfg(target_os = "linux")]
fn auto_store(
    name: &str,
    budget: u64,
    refaults_per_s: f64,
    fault_cost: std::time::Duration,
) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>) {
    auto_store_with(name, budget, refaults_per_s, fault_cost, |_| {}, |_| {})
}

/// `auto_store` with the options moved by `extra` before the store opens
/// and `prep` run on the store before its load.
#[cfg(target_os = "linux")]
fn auto_store_with(
    name: &str,
    budget: u64,
    refaults_per_s: f64,
    fault_cost: std::time::Duration,
    extra: impl FnOnce(&mut Options),
    prep: impl FnOnce(&Db),
) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>) {
    auto_store_loaded(
        name,
        budget,
        refaults_per_s,
        fault_cost,
        extra,
        prep,
        |db| ordered_load(db, 20_000, 0x4A9),
    )
}

/// `auto_store_with` loaded by `load` in place of the twenty thousand
/// spaced keys.
#[cfg(target_os = "linux")]
fn auto_store_loaded(
    name: &str,
    budget: u64,
    refaults_per_s: f64,
    fault_cost: std::time::Duration,
    extra: impl FnOnce(&mut Options),
    prep: impl FnOnce(&Db),
    load: impl FnOnce(&mut Db) -> Model,
) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>) {
    let dir = scratch(name);
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(budget);
    inject.set_refault_rate(refaults_per_s);
    inject.set_fault_cost(fault_cost);
    // The decode a page the sampler prices the form by: the optimized
    // build's, whatever profile the test runs under. The selector's
    // thresholds are a function of it, and the dev profile's timed decode
    // is a hundred microseconds with a third of noise between runs: the
    // cold-start test's model rate, 0.69 faults a read at a mebibyte, sat
    // on the relax line that decode drew, 0.57 in one run and 0.78 in the
    // next, so the rung relaxed to FITS for two seconds in one run of
    // eight, the census stopped with it, and the faults it was to count
    // went uncounted. Under `checked` the line is at 0.05.
    inject.set_decode_cost(DECODE_5US);
    whole_windows(&inject);
    inject.advance(std::time::Duration::from_millis(1));
    // The purchase as the rent makes it: the builds ahead at landing
    // (`Options::zpages_land_pct`, on as shipped) buy by attach, and they
    // are their own tests' (`land_store`).
    // The hot-raw policy off unless a test asks for it: it releases a hot
    // partition to the raw form where the budget has room, and the tests
    // here count the form files a store holds and read the codings by
    // partition, which a release moves under them. Its own test turns it
    // on (`the_controller_serves_the_hottest_partition_raw_within_the_budget`).
    let mut opts = Options {
        zpages: ZPages::Auto,
        zpages_min_bytes: 0,
        zpages_inject: Some(inject.clone()),
        zpages_land_pct: 0,
        zpages_hot_raw: false,
        // The block form, and its ordered indexes dropped once, unless a
        // test asks: the tests here count the form files a store holds,
        // their codings and what the cache holds of each kind of file, and
        // were written against the block form. The tests of the stride
        // form set it and whichever of its options they are about -- the
        // room a build asks for it in, the conversion between the two, the
        // hot-raw policy beside it -- each from off, as it was written; the
        // tests of the second drop set theirs.
        zpages_stride: ZStride::Off,
        zpages_stride_room: false,
        zpages_stride_convert: false,
        zpages_hot_raw_beside_stride: false,
        zpages_drop_again: false,
        // In the store's one data file where the tests' stores are
        // (`common::one_file_switch`): the controller's looks, builds,
        // attaches and drops over files that are extents of it.
        one_file: common::one_file_switch(),
        ..Options::default()
    };
    extra(&mut opts);
    let mut db = Db::create(&dir, opts).unwrap();
    prep(&db);
    let model = load(&mut db);
    db.settle().unwrap();
    for _ in 0..2 {
        advance_tick(&db, std::time::Duration::from_secs(1));
    }
    (dir, db, model, inject)
}

/// A store under `Auto` in SUSPECT: the budget under the footprint, no
/// refaults, two hot ticks, the gate at the census.
#[cfg(target_os = "linux")]
fn suspect_store(name: &str) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>) {
    let out = auto_store(name, 1 << 20, 0.0, FAULT_40US);
    let c = out.1.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT: {c:?}");
    out
}

/// The seam's prices of a fault: forty microseconds, this host's, and a
/// millisecond, a spinning disk's. The build tests price a fault at the
/// millisecond: the form's saving is the faults it spares against the
/// decode it costs, and an unoptimized build decodes a page in sixty
/// microseconds where an optimized one takes five, so at this host's price
/// the form would not pay in the dev profile and the selector would be
/// right to build nothing.
#[cfg(target_os = "linux")]
const FAULT_40US: std::time::Duration = std::time::Duration::from_micros(40);
#[cfg(target_os = "linux")]
const FAULT_1MS: std::time::Duration = std::time::Duration::from_millis(1);
/// The decode of a page the sampler is told, the optimized build's
/// (`zdecode`, cycling the pages of the suite's shape: 3.4 µs, and the
/// sampler's chain of fills reads about five on this host).
#[cfg(target_os = "linux")]
const DECODE_5US: std::time::Duration = std::time::Duration::from_micros(5);

/// A store under `Auto` whose measure says blocked: the budget under the
/// footprint and the group refaulting at a rate that makes every interval
/// evidence -- and the pressure term true, as a store's own refaults make
/// it out of core -- in SUSPECT after two hot ticks.
#[cfg(target_os = "linux")]
fn blocked_store(name: &str) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>) {
    blocked_store_at(name, 1 << 20)
}

/// `blocked_store` under a budget of the caller's choosing, bytes.
#[cfg(target_os = "linux")]
fn blocked_store_at(
    name: &str,
    budget: u64,
) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>) {
    let out = auto_store(name, budget, 1_000_000.0, FAULT_1MS);
    let c = out.1.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT: {c:?}");
    out
}

/// The injected clock moved on by `d` and the controller's tick after it
/// waited for, to its end. The count is read before the clock moves: the
/// tick runs on the segment work's thread at its own turn, and one that
/// ran between a move and a count read after it was in the count already,
/// so the wait sat out its minute for a step nothing would make -- the
/// thread is woken at every build's end, and a store building ahead woke
/// it into that window in one run of the file in three. And the count is
/// of ticks ended (`ZCounts::tick_ends`), not of the selector's steps: a
/// tick steps the selector first and its policies look after, so a wait
/// on the step count returned with the tick's looks still to run -- to
/// read their counts before they were made, or to change the budget and
/// the heat under them.
///
/// And the clock moves only once any job of the controller's running has
/// ended (`jobs_ended`), so that no wait in this file moves it under a
/// job.
#[cfg(target_os = "linux")]
fn advance_tick(db: &Db, d: std::time::Duration) {
    let inject = db.options().zpages_inject.clone().unwrap();
    jobs_ended(db);
    let was = db.zpage_counts().tick_ends;
    inject.advance(d);
    wait_tick_past(db, was);
}

/// The builds taken in (`ZCounts::build_collected`), read for a wait past
/// `base`, and a census tick of the injected clock where the count is not
/// past it yet: only a turn takes a returned build in.
#[cfg(target_os = "linux")]
fn collected_or_step(db: &Db, base: u64) -> u64 {
    let n = db.zpage_counts().build_collected;
    if n <= base {
        wait_steps(db, 1);
    }
    n
}

/// A tick of the controller ended past the count of them `was`.
#[cfg(target_os = "linux")]
fn wait_tick_past(db: &Db, was: u64) {
    // The wait's minute (`common::wait_for`): the tick is the segment
    // work's turn, ten milliseconds apart, and under the gate's stress of
    // twelve processes a turn came more than twenty seconds late once.
    common::wait_past("the tick ended", was, || db.zpage_counts().tick_ends);
}

/// Whether a job of the controller's is pending by the counts and not
/// parked at a test's hold that is still set (`Db::zpage_build_held`, not
/// the waiting bit alone, which stands after a hold is lifted until the
/// thread wakes): a build or a warm
/// on the builder's thread that has not returned (`ZCounts::job_ends`), or
/// a build at a merge's output finish on its thread
/// (`ZCounts::finish_live`); or one that has returned and is not yet taken
/// in where the turn its thread wakes takes it in
/// (`Options::zpages_drive_at_job_end`, once a tick has ended and left a
/// decision for that turn to drive by). Elsewhere a returned job waits for
/// a tick, and a wait for it ticks. And a sample on its thread
/// (`ZCounts::sample_ends`) and not parked at a test's hold that is still
/// set (`Db::zpage_thread_held`): one ended is taken in by a tick alone.
/// And a rewarm's thread still asking (`ZCounts::rewarm_ends`) and not
/// parked so, which the next look joins and no second rewarm starts
/// beside.
#[cfg(target_os = "linux")]
fn running(db: &Db, c: &supdb::db::ZCounts) -> bool {
    if db.zpage_build_held() {
        return false;
    }
    let taken = db.options().zpages_drive_at_job_end && c.tick_ends > 0;
    c.build_starts + c.warm_starts > c.job_ends
        || c.finish_live > 0
        || (c.samples > c.sample_ends && !db.zpage_thread_held(supdb::db::ZThread::Sample))
        || (c.rewarms > c.rewarm_ends && !db.zpage_thread_held(supdb::db::ZThread::Rewarm))
        || (taken && c.job_ends > c.build_collected + c.warm_collected)
}

/// The wall waited out, the injected clock held, for as long as a job of
/// the controller's is pending (`running`), and a job still running at the
/// wait's minute (`common::wait_for`) a failure: what every move of the
/// injected clock past a store's open waits for first. A job of the
/// builder's runs at the idle CPU class, which runs only when no other
/// thread wants the core: on a host whose every core was busy -- four
/// copies of this binary at once -- a build of milliseconds took thirteen
/// seconds, and one waited for by the wall still ran past thirty. A wait that
/// moved the clock on while a job ran made the job as long on that clock
/// as the host was slow, and the controller reads its last build's wall
/// off that clock -- the dwell before a trial is ten times it -- so a test
/// that waited a minute for the dwell to run out waited for a dwell of six
/// minutes once a build had been starved for thirteen seconds; and a wait
/// that counted its ticks ran out of them with the build still running.
/// Held, a job takes no time on the clock, as on a host fast enough to
/// finish it between two ticks.
#[cfg(target_os = "linux")]
fn jobs_ended(db: &Db) {
    common::wait_for_with(
        || !running(db, &db.zpage_counts()),
        || format!("the controller's jobs ended: {:?}", db.zpage_counts()),
    );
}

/// Whether `cond` holds of the counts, read every few milliseconds of the
/// wall while a job of the controller's is pending (`running`), the
/// injected clock held: true as soon as it holds, false once the jobs have
/// settled with it not holding. A wait reads its condition here before it
/// moves the clock, so that a state that stands only while a job runs --
/// two builds ahead of three done -- is read as the old waits read it by
/// ticking through the job, and the clock still moves under no job.
#[cfg(target_os = "linux")]
fn settled_or(db: &Db, cond: &impl Fn(&supdb::db::ZCounts) -> bool) -> bool {
    let mut held = false;
    common::wait_for_with(
        || {
            let c = db.zpage_counts();
            held = cond(&c);
            held || !running(db, &c)
        },
        || format!("the controller's jobs settled: {:?}", db.zpage_counts()),
    );
    held
}

/// Ticks of the injected clock until `cond` holds of the counts, at most
/// `max` of them: whether it held. A tick waits for any job running first
/// (`advance_tick`), so a job's wall spends none of them.
#[cfg(target_os = "linux")]
fn tick_until(db: &Db, max: u32, cond: impl Fn(&supdb::db::ZCounts) -> bool) -> bool {
    for _ in 0..max {
        if settled_or(db, &cond) {
            return true;
        }
        wait_steps(db, 1);
    }
    settled_or(db, &cond)
}

/// Ticks of the injected clock until `cond` holds of the counts, for as
/// long as a minute of the wall allows rather than for a count of ticks: for
/// what the device's time bounds and no count of ticks does, such as a
/// stride build's read-back beside other processes' tests.
#[cfg(target_os = "linux")]
fn tick_until_built(db: &Db, cond: impl Fn(&supdb::db::ZCounts) -> bool) -> bool {
    let t = std::time::Instant::now();
    loop {
        if settled_or(db, &cond) {
            return true;
        }
        if t.elapsed().as_secs() >= 60 {
            return false;
        }
        wait_steps(db, 1);
    }
}

/// Whether a build is in flight by the counts: one started on the builder's
/// thread and not yet taken in (`ZCounts::build_collected`, counted once
/// whatever came of the build), or one at a merge's output finish still on
/// its thread (`ZCounts::finish_live`).
fn building(c: &supdb::db::ZCounts) -> bool {
    c.build_starts > c.build_collected || c.finish_live > 0
}

/// `n` census ticks of the injected clock, each waited for.
#[cfg(target_os = "linux")]
fn wait_steps(db: &Db, n: u32) {
    for _ in 0..n {
        advance_tick(db, std::time::Duration::from_millis(100));
    }
}

/// The injected clock moved `step` seconds a tick for `secs` seconds, each
/// tick waited for: an S1 tick each, since the model is read once a second.
#[cfg(target_os = "linux")]
fn wait_secs(db: &Db, secs: u64, step: u64) {
    let mut t = 0;
    while t < secs {
        advance_tick(db, std::time::Duration::from_secs(step));
        t += step;
    }
}

/// `n` point reads through `r` from `at` on, each with `faults` faults on
/// the seam, added before the read that takes them
/// (`ZInject::add_faults`), over the keys.
#[cfg(target_os = "linux")]
fn reads(
    r: &Reader,
    keys: &[Vec<u8>],
    inject: &supdb::ZInject,
    n: usize,
    at: &mut usize,
    faults: u64,
) {
    for _ in 0..n {
        if faults > 0 {
            inject.add_faults(faults);
        }
        r.count(&keys[(*at * 7) % keys.len()]).unwrap();
        *at += 1;
    }
}

/// Stretches of `per` reads, each stretch's window closed through the
/// ticks, until the controller's phase reads `phase` or `max` stretches
/// have gone: whether it was reached.
#[allow(clippy::too_many_arguments)]
#[cfg(target_os = "linux")]
fn drive_to(
    db: &Db,
    r: &Reader,
    keys: &[Vec<u8>],
    inject: &supdb::ZInject,
    at: &mut usize,
    per: usize,
    faults: u64,
    phase: u8,
    max: usize,
) -> bool {
    let reached = |c: &supdb::db::ZCounts| c.phase == phase;
    for _ in 0..max {
        if settled_or(db, &reached) {
            return true;
        }
        reads(r, keys, inject, per, at, faults);
        close_window(db, r, &keys[0]);
    }
    settled_or(db, &reached)
}

/// A partition merge in flight at some moment since `landed` of them had
/// landed (`Db::seal_waits`), waited for: one in flight now, or one landed
/// since. A wait for one in flight alone is a bet on the poll: the merge a
/// seal's landing plans over one partition of these stores is in flight for
/// five milliseconds and a poll comes every five, so a poll a few
/// milliseconds late found it landed and nothing left to merge, and sat out
/// its ten seconds -- one run in 240 beside seven other processes, and the
/// first run on a hosted runner.
#[cfg(target_os = "linux")]
fn wait_for_merge(db: &Db, landed: u64) {
    common::wait_for("a merge of the pieces", || {
        db.stats().merges_in_flight >= 1 || db.seal_waits().merges > landed
    });
}

/// A blocked store driven to COMPACT by faulting reads through a handle:
/// the price paid, the form built and installed, the gate at the form.
#[allow(clippy::type_complexity)]
#[cfg(target_os = "linux")]
fn compact_store(
    name: &str,
) -> (
    PathBuf,
    Db,
    Model,
    std::sync::Arc<supdb::ZInject>,
    Reader,
    Vec<Vec<u8>>,
    usize,
) {
    compact_store_at(name, 1 << 20)
}

/// `compact_store` under a budget of the caller's choosing, bytes.
#[allow(clippy::type_complexity)]
#[cfg(target_os = "linux")]
fn compact_store_at(
    name: &str,
    budget: u64,
) -> (
    PathBuf,
    Db,
    Model,
    std::sync::Arc<supdb::ZInject>,
    Reader,
    Vec<Vec<u8>>,
    usize,
) {
    compact_store_with(name, budget, |_| {})
}

/// `compact_store_at` with the options moved by `extra`.
#[allow(clippy::type_complexity)]
#[cfg(target_os = "linux")]
fn compact_store_with(
    name: &str,
    budget: u64,
    extra: impl FnOnce(&mut Options),
) -> (
    PathBuf,
    Db,
    Model,
    std::sync::Arc<supdb::ZInject>,
    Reader,
    Vec<Vec<u8>>,
    usize,
) {
    let (dir, db, model, inject) =
        auto_store_with(name, budget, 1_000_000.0, FAULT_1MS, extra, |_| {});
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT: {c:?}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!((c.gate, c.phase), (2, 3), "{c:?}");
    assert!(c.samples >= 1 && c.sampled >= c.partitions, "{c:?}");
    assert!(c.sel_builds >= 1 && c.builds >= 1, "{c:?}");
    assert_eq!((c.sel_installs, c.sel_switches), (1, 1), "{c:?}");
    assert_eq!(c.form_files, c.partitions, "{c:?}");
    (dir, db, model, inject, r, keys, at)
}

/// In a store kept in one file, whose form files ride the data file's sync,
/// a build syncs the data file once its file is named wherever the
/// partition's raw pages are dropped behind the form
/// (`Options::zpages_drop_raw`): a page still dirty at a drop stays in the
/// cache through the drop and through the one a second on, unless a sync
/// came between. The sync comes before the drop it stands under: a
/// partition is dropped only after its build, so at every reading of the
/// counts every partition dropped is one whose build synced.
#[cfg(target_os = "linux")]
#[test]
fn a_build_in_one_file_syncs_the_data_file_before_its_raw_pages_are_dropped() {
    let (dir, db, _model, _inject, r, _keys, _) =
        compact_store_with("one-file-drop-sync", 1 << 20, |o| {
            o.one_file = true;
            o.zpages_drop_raw = true;
            o.zpages_drop_again = true;
        });
    let c = db.zpage_counts();
    assert!(c.raw_dropped >= 1, "premise: raw pages dropped: {c:?}");
    assert!(
        c.build_synced >= c.raw_dropped,
        "a partition's raw pages dropped with no sync of its build behind them: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The builds a settle gives in a store kept in one file, on the writer's
/// thread where the segment work has none of its own (`Db::zpages_settle`),
/// sync the data file once their files are named where the raw pages are
/// dropped behind the form, and otherwise ride its next sync and issue none
/// (`Options::z_build_syncs`): a settle's build keeps its output.
#[cfg(target_os = "linux")]
#[test]
fn a_settles_builds_in_one_file_sync_where_the_raw_pages_are_dropped() {
    for drop_raw in [true, false] {
        let what = format!("raw dropped {drop_raw}");
        let dir = scratch(&format!("settle-one-sync-{drop_raw}"));
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.one_file = true;
                o.partition_bytes = Some(160 << 10);
                o.zpages_drop_raw = drop_raw;
                // The settle's own builds: nothing built at a landing.
                o.upkeep = supdb::Upkeep::Inline;
                o.publish_in_background = false;
                o.zpages_eager = false;
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, 6000, 0x5E77);
        db.settle().unwrap();
        assert_eq!(
            db.zpage_counts().builds,
            0,
            "{what}: premise: nothing built before the settle"
        );
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(
            c.builds >= 3 && c.form_files == c.partitions,
            "{what}: premise: a file beside every partition: {c:?}"
        );
        assert_eq!(
            c.build_synced,
            if drop_raw { c.builds } else { 0 },
            "{what}: {c:?}"
        );
        let keys: Vec<Vec<u8>> = model.keys().step_by(53).cloned().collect();
        check(&db, &model, &keys, &what);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The store's ordered indexes at `dir` written back through descriptors of
/// the test's own (`common::written_back`), which waits out the writeback
/// a drop started: the pages of them dirty or under writeback after, by
/// the kernel's count (`common::cache_held`), which a drop then leaves.
/// Where the kernel keeps no such count, none: the premise is then the
/// writeback's wait alone, and the line says so.
#[cfg(target_os = "linux")]
fn ords_written_back(dir: &Path) -> u64 {
    let ords: Vec<PathBuf> = common::store_paths(dir)
        .into_iter()
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with("ord-") && n.ends_with(".oidx")
        })
        .collect();
    assert!(!ords.is_empty(), "an ordered index to write back");
    for p in &ords {
        common::written_back(p);
    }
    ords.iter()
        .map(|p| match common::cache_held(p) {
            Some([_, dirty, writeback]) => dirty + writeback,
            None => {
                eprintln!("no cachestat: {} written back, uncounted", p.display());
                0
            }
        })
        .sum()
}

/// A served partition's ordered index is dropped from the page cache a
/// second time, a second after its drop (`Options::zpages_drop_again`): the
/// index is written unsynced, so a page of it still dirty at the first drop
/// is left there by the advice, held by the cache and mapped by nobody. The
/// test makes such pages by reading the index files back through a
/// descriptor of its own, which maps nothing, and owes every served
/// partition its second drop from a moment it chose
/// (`Db::zpages_redrop_owe`), with the indexes' writeback waited for first
/// (`ords_written_back`): nothing goes short of the second, everything
/// the cache held goes at it, and without the option nothing goes at all.
#[cfg(target_os = "linux")]
#[test]
fn a_served_partitions_ordered_index_is_dropped_again_a_second_on() {
    let ords = |dir: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = common::store_paths(dir)
            .into_iter()
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy().into_owned();
                n.starts_with("ord-") && n.ends_with(".oidx")
            })
            .collect();
        v.sort();
        v
    };
    let cached = |dir: &Path| -> usize {
        ords(dir)
            .iter()
            .map(|p| {
                let len = common::store_len(p) as usize;
                common::cached_pages(p, 0, len)
            })
            .sum()
    };
    for again in [true, false] {
        let (dir, db, _model, _inject, r, _keys, _) =
            compact_store_with(&format!("drop-again-{again}"), 1 << 20, |o| {
                o.zpages_drop_raw = true;
                o.zpages_drop_again = again;
            });
        // Past the second drops the install's own drops were owed: each
        // partition dropped as its form came to serve it has had its second,
        // noted by the drop itself and by no request of the test's.
        wait_secs(&db, 3, 1);
        let c0 = db.zpage_counts();
        assert!(
            ords(&dir).len() as u64 >= c0.form_files && c0.form_files >= 1,
            "{c0:?}"
        );
        assert!(c0.raw_dropped >= 1, "{c0:?}");
        // A second drop for each first, and past them only the drops owed
        // again where the kernel still wrote the index back; the test's
        // request below owes every served partition afresh.
        if again {
            assert!(
                c0.raw_redrops >= c0.raw_dropped
                    && c0.raw_redrops <= c0.raw_dropped + c0.raw_redrops_owed
                    && c0.raw_redrops_short == 0,
                "a second drop for each first: {c0:?}"
            );
        } else {
            assert_eq!((c0.raw_redrops, c0.raw_redrops_owed), (0, 0), "{c0:?}");
        }
        for p in ords(&dir) {
            common::store_file(&p);
        }
        let held = cached(&dir);
        assert!(
            held >= ords(&dir).len(),
            "the indexes are in the cache: {held}"
        );
        // The premise: every page the drop is to take is clean and under no
        // writeback, by the kernel's count, the first drop's writeback
        // waited for through a descriptor of the test's own. Under another
        // process's writes the device's queue held it past the second the
        // clock moves in no time, and the drop took nothing.
        let busy = ords_written_back(&dir);
        assert_eq!(busy, 0, "the indexes are clean before the drop is owed");
        db.zpages_redrop_owe();
        // The look that notes the drops, and half a second on: not yet.
        advance_tick(&db, std::time::Duration::from_millis(100));
        advance_tick(&db, std::time::Duration::from_millis(500));
        let c1 = db.zpage_counts();
        assert_eq!(
            c1.raw_redrops, c0.raw_redrops,
            "short of the second: {c1:?}"
        );
        assert_eq!(cached(&dir), held, "and nothing has gone");
        // Past the second.
        advance_tick(&db, std::time::Duration::from_millis(600));
        let c2 = db.zpage_counts();
        if again {
            assert_eq!(
                c2.raw_redrops - c0.raw_redrops,
                c0.form_files,
                "each served partition once: {c2:?}"
            );
            let (was, is) = (
                c2.raw_redrop_before - c0.raw_redrop_before,
                c2.raw_redrop_after - c0.raw_redrop_after,
            );
            assert!(
                was > 0 && is * 10 <= was,
                "what the cache held went: {was} -> {is}"
            );
            // Where the kernel counts why pages stay (`cachestat`): none
            // for their writeback, so none owed again. Without the count
            // the engine takes every page left as such, bounded.
            let counted = ords(&dir).iter().all(|p| common::cache_held(p).is_some());
            if counted {
                assert_eq!(
                    (
                        c2.raw_redrop_busy - c0.raw_redrop_busy,
                        c2.raw_redrops_owed - c0.raw_redrops_owed
                    ),
                    (0, 0),
                    "nothing left for its writeback, nothing owed again: {c2:?}"
                );
            }
            assert!(
                cached(&dir) * 10 <= held,
                "by the kernel's count too: {}",
                cached(&dir)
            );
            // Owed once: a second on, nothing more.
            advance_tick(&db, std::time::Duration::from_millis(1100));
            assert_eq!(db.zpage_counts().raw_redrops, c2.raw_redrops);
        } else {
            assert_eq!(c2.raw_redrops, 0, "{c2:?}");
            assert_eq!(cached(&dir), held, "nothing dropped without the option");
        }
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A second drop (`Options::zpages_drop_again`) after which the kernel
/// still holds pages of the index dirty or under writeback, which the
/// advice skips, is owed again after twice its wait, six asks in all
/// (`REDROP_ASKS`), and a drop that finds the index clean owes nothing
/// more. Under another process's writes the device's queue held the first
/// advice's writeback past the second, and the drop took nothing (40 pages
/// under writeback before it and after, in a ci run). The test hands the
/// redrop's count a liar (`ZInject::redrop_busy`) that reads the pages
/// under writeback, and holds each repeat to its time on the injected
/// clock, the bound to its ask, and a repeat the liar no longer answers to
/// the kernel's own count.
#[cfg(target_os = "linux")]
#[test]
fn a_second_drop_that_finds_the_index_under_writeback_is_owed_again() {
    let (dir, db, _model, inject, r, _keys, _) =
        compact_store_with("drop-again-busy", 1 << 20, |o| {
            o.zpages_drop_raw = true;
            o.zpages_drop_again = true;
        });
    wait_secs(&db, 3, 1);
    assert_eq!(ords_written_back(&dir), 0, "premise: the indexes are clean");
    let base = db.zpage_counts();
    let n = base.form_files;
    assert!(n >= 1 && base.raw_dropped >= 1, "premise: {base:?}");
    let step = |ms: u64| advance_tick(&db, std::time::Duration::from_millis(ms));
    let since = |c: &supdb::db::ZCounts| {
        (
            c.raw_redrops - base.raw_redrops,
            c.raw_redrops_owed - base.raw_redrops_owed,
            c.raw_redrops_short - base.raw_redrops_short,
        )
    };
    // Every drop read under writeback: the first and five again, a wait of
    // 1, 2, 4, 8, 16 and 32 seconds before each, and none due after the
    // sixth.
    inject.redrop_busy(6 * n);
    db.zpages_redrop_owe();
    step(100);
    for round in 1..=6u64 {
        let wait = 1000u64 << (round - 1);
        step(wait - 100);
        let c = db.zpage_counts();
        assert_eq!(
            since(&c).0,
            (round - 1) * n,
            "round {round}: a tenth of a second short of its wait: {c:?}"
        );
        step(200);
        let c = db.zpage_counts();
        assert_eq!(
            since(&c),
            (round * n, round.min(5) * n, if round == 6 { n } else { 0 }),
            "round {round}: past its wait, owed again until the sixth: {c:?}"
        );
        assert!(
            c.raw_redrop_busy - base.raw_redrop_busy >= round * n,
            "round {round}: {c:?}"
        );
    }
    step(64_000);
    let c = db.zpage_counts();
    assert_eq!(since(&c), (6 * n, 5 * n, n), "the bound met: {c:?}");
    // The liar for the first drop alone: the repeat finds the index clean
    // by the kernel's count, takes it, and owes nothing more. The indexes
    // read back in before it, through the test's own descriptor, so that
    // the repeat has pages to take.
    let ords: Vec<PathBuf> = common::store_paths(&dir)
        .into_iter()
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with("ord-") && n.ends_with(".oidx")
        })
        .collect();
    let cached = || -> usize {
        ords.iter()
            .map(|p| common::cached_pages(p, 0, common::store_len(p) as usize))
            .sum()
    };
    let base2 = db.zpage_counts();
    inject.redrop_busy(n);
    db.zpages_redrop_owe();
    step(100);
    step(1000);
    for p in &ords {
        common::store_file(p);
    }
    assert_eq!(ords_written_back(&dir), 0, "premise: clean");
    assert!(cached() >= ords.len(), "premise: in the cache");
    step(2000);
    step(4100);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.raw_redrops - base2.raw_redrops,
            c.raw_redrops_owed - base2.raw_redrops_owed,
            c.raw_redrops_short - base2.raw_redrops_short,
            c.raw_redrop_busy - base2.raw_redrop_busy,
        ),
        (2 * n, n, 0, n),
        "a repeat that finds the index clean is the last: {c:?}"
    );
    assert_eq!(cached(), 0, "and it took the index, by the kernel's count");
    assert_eq!(
        c.raw_dropped, base.raw_dropped,
        "no first drop in the test: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The second drop (`Options::zpages_drop_again`) is of a partition a form
/// file serves, and of none the hot-raw policy has asked for or released:
/// the ask brings the index's heads in for the reads the release sends raw,
/// and a raw partition's every seek reads them. The test owes every served
/// partition its second drop and has the policy ask for one at the step
/// before the drops come due, so the look that makes them finds that
/// partition asked for, and the looks after find it released: every other
/// partition's index goes, and that one's stays as the cache held it.
#[cfg(target_os = "linux")]
#[test]
fn a_partition_asked_for_or_released_raw_is_not_dropped_again() {
    let what = "the second drop beside the hot-raw policy";
    let (dir, db, model, inject) = auto_store_with(
        "auto-drop-again-hot",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_hot_raw = true;
            o.zpages_drop_raw = true;
            o.zpages_drop_again = true;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "{what}: every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    let c = db.zpage_counts();
    assert!(
        c.form_files >= 5 && c.form_files == c.partitions,
        "{what}: {c:?}"
    );
    let (partitions, total) = (c.partitions, c.file_bytes);
    let hot = keys_of_partition(&db, &model, 2);
    // No room for a release, and past the second drops the load's own drops
    // were owed.
    inject.set_budget(total * 100 / 75 + 1);
    wait_secs(&db, 3, 1);
    let ords = || -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy().into_owned();
                n.starts_with("ord-") && n.ends_with(".oidx")
            })
            .collect();
        v.sort();
        v
    };
    let cached = |p: &Path| -> (usize, usize) {
        let len = common::store_len(p) as usize;
        (common::cached_pages(p, 0, len), len.div_ceil(4096))
    };
    for p in ords() {
        common::store_file(&p);
    }
    assert!(
        ords().iter().all(|p| cached(p).0 == cached(p).1),
        "{what}: read in"
    );
    // Clean, so that the drops take every page and owe none again.
    assert_eq!(ords_written_back(&dir), 0, "{what}: written back");
    let c0 = db.zpage_counts();
    assert_eq!(
        (c0.hot_asks, c0.hot_raw),
        (0, 0),
        "{what}: no room yet: {c0:?}"
    );
    // Owed now: noted at the next step, due a second after it.
    db.zpages_redrop_owe();
    let step = std::time::Duration::from_millis(100);
    advance_tick(&db, step);
    for _ in 0..8 {
        advance_tick(&db, step);
    }
    let c = db.zpage_counts();
    assert_eq!(
        (c.raw_redrops, c.hot_asks),
        (c0.raw_redrops, 0),
        "{what}: nine tenths of the second, nothing dropped or asked: {c:?}"
    );
    // Room for one partition's raw form, and the heat: the step before the
    // drops come due asks for the hot partition.
    let file_one = total / partitions;
    let raw_one = (c.model_record_bytes + c.model_hash_bytes) / partitions;
    let line = total + (raw_one - file_one) * 3 / 2;
    inject.set_budget(line * 100 / 75);
    heat_up(&db, &hot, 100_000);
    advance_tick(&db, step);
    let c = db.zpage_counts();
    assert_eq!(
        (c.hot_asks, c.hot_raw, c.raw_redrops),
        (1, 0, c0.raw_redrops),
        "{what}: asked for, a step short of the second: {c:?}"
    );
    // The second is up: every served partition's index goes but the one
    // asked for, which the looks after find released.
    for _ in 0..25 {
        if db.zpage_counts().hot_raw >= 1 {
            break;
        }
        advance_tick(&db, step);
    }
    for _ in 0..12 {
        advance_tick(&db, step);
    }
    let c = db.zpage_counts();
    assert_eq!(
        (c.hot_raw, c.hot_raw_now),
        (1, 1),
        "{what}: released: {c:?}"
    );
    assert_eq!(
        c.raw_redrops - c0.raw_redrops,
        partitions - 1,
        "{what}: every partition still served, once, and not the one released: {c:?}"
    );
    let kept: Vec<(usize, usize)> = ords()
        .iter()
        .map(|p| cached(p))
        .filter(|(have, _)| *have > 0)
        .collect();
    assert_eq!(
        kept.len(),
        1,
        "{what}: one index left in the cache: {kept:?}"
    );
    assert_eq!(kept[0].0, kept[0].1, "{what}: and that one whole: {kept:?}");
    check(&r, &model, &keys, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under `Auto` with the raw drop, a partition whose form file attaches
/// while the gate still sends reads to the raw form keeps its raw pages for
/// those reads, and the install drops every attached partition's at once
/// (`z_drop_now`); each partition is dropped once, those attached after
/// the install at their attach.
#[cfg(target_os = "linux")]
#[test]
fn auto_drops_the_raw_pages_at_the_install_and_not_at_each_attach() {
    let (dir, db, model, _inject, r, keys, _) =
        compact_store_with("auto-drop-install", 1 << 20, |o| {
            o.zpages_drop_raw = true;
        });
    let c = db.zpage_counts();
    assert_eq!(c.raw_dropped, c.form_files, "each partition once: {c:?}");
    assert!(
        c.raw_dropped_at_install >= 1,
        "the install dropped the partitions attached before it: {c:?}"
    );
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    check(&r, &model, &some, "after the drop");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The model says blocked and the census agrees, on faulting reads: the
/// sampler reads the partitions, the rent reaches the price, one build at
/// a time covers the store, the cells are installed and then the gate, and
/// the reads after it go through the form, every answer the model's.
#[cfg(target_os = "linux")]
#[test]
fn auto_builds_when_the_measure_says_blocked_and_the_limit_is_below_the_footprint() {
    let (dir, db, model, _inject, r, keys, _) = compact_store("auto-build");
    let before = db.zpage_counts();
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    check(&r, &model, &some, "compact");
    check_scan(&r, &model, "compact");
    let after = db.zpage_counts();
    // The reads through the form; the scans walk the block path raw with
    // the cache on, as every cache-on arm's do.
    assert!(after.reads > before.reads, "through the form: {after:?}");
    assert_eq!(
        (
            after.sel_exit_e1,
            after.sel_exit_e2,
            after.sel_exit_e3,
            after.sel_cancelled
        ),
        (0, 0, 0, 0),
        "{after:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the form is building, every read is served raw and nothing is
/// counted through the form; the gate moves only once the cells are in.
#[cfg(target_os = "linux")]
#[test]
fn auto_serves_raw_until_the_form_file_is_whole() {
    let (dir, db, model, inject) = blocked_store("auto-raw-until");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    db.hold_zpage_build(true);
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 2, 400),
        "building: {:?}",
        db.zpage_counts()
    );
    common::wait_for("the build at its hold", || db.zpage_build_waiting());
    reads(&r, &keys, &inject, 640, &mut at, 1);
    let c = db.zpage_counts();
    assert_eq!((c.gate, c.phase), (1, 2), "{c:?}");
    assert_eq!(
        c.reads + c.counts + c.scans + c.rawserves + c.form_files,
        0,
        "nothing through the form while building: {c:?}"
    );
    db.hold_zpage_build(false);
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 200),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!((c.gate, c.form_files), (2, c.partitions), "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The limit lifted: the model's smoothed word says the raw form fits for
/// a dwell, E1 leaves the form, the rung relaxes to FITS with the form
/// files kept for the retention, and the retention's end retires them and
/// gives the disk back.
#[cfg(target_os = "linux")]
#[test]
fn auto_returns_to_raw_when_the_limit_is_lifted_and_gives_the_disk_back() {
    // E1 trusts the model's word that the store fits only where the model
    // did not under-predict the raw form at the install: the positive part
    // of its error is added to the smoothed rate (`note_raw`), and the
    // seam's thresholds are a thousandth of a fault. The seam injects one
    // fault a read whatever the budget, so the budget is set where the
    // model predicts more than one for the two populations: 512 KiB, with
    // the hash region (256 KiB) and the records (2.4 MB) both mostly cold.
    // At a mebibyte the model predicts 0.69 and would be held to its error
    // for the form's life; it predicted 1.2 while the hash population was
    // the whole key section, records included, which is what this test
    // passed under.
    let (dir, db, _model, inject, r, _keys, _) = compact_store_at("auto-lifted", 1 << 19);
    inject.set_budget(1 << 40);
    inject.set_refault_rate(0.0);
    wait_secs(&db, 100, 1);
    let c = db.zpage_counts();
    assert_eq!((c.sel_exit_e1, c.phase, c.gate), (1, 0, 0), "{c:?}");
    assert_eq!(c.form_files, c.partitions, "kept for the retention: {c:?}");
    assert!(!form_files(&dir).is_empty());
    wait_secs(&db, 700, 10);
    let c = db.zpage_counts();
    assert_eq!(
        (c.sel_retired, c.retired, c.form_files),
        (1, c.partitions, 0),
        "{c:?}"
    );
    common::wait_for("the dead names unlinked", || form_files(&dir).is_empty());
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A workload that fits the cache in the raw form faults nothing however
/// large the store is: the model says blocked, the census says no, and the
/// rung stays SUSPECT with nothing built.
#[cfg(target_os = "linux")]
#[test]
fn a_skewed_workload_that_fits_never_builds() {
    let (dir, db, model, inject) = blocked_store("auto-skewed");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(!drive_to(&db, &r, &keys, &inject, &mut at, 640, 0, 3, 20));
    let c = db.zpage_counts();
    assert_eq!(
        (c.phase, c.sel_builds, c.builds, c.form_files),
        (1, 0, 0, 0),
        "{c:?}"
    );
    assert!(c.samples >= 1, "the sampler was asked all the same: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// First touches with no refaults are a cold start, not capacity misses:
/// the faults count for nothing and nothing is built.
#[cfg(target_os = "linux")]
#[test]
fn a_cold_start_is_not_a_capacity_miss() {
    let (dir, db, model, inject) = suspect_store("auto-cold");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(!drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 2, 20));
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.sel_builds, c.builds), (1, 0, 0), "{c:?}");
    assert!(
        c.census_read_faults >= 640 * 20,
        "the faults were counted: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The build waits for the rent to reach the price: at every stretch of
/// evidence, no build has started while the rent is under the price, and
/// the build that starts finds the rent at or over it.
#[cfg(target_os = "linux")]
#[test]
fn the_ski_rental_price_is_paid_before_a_build() {
    let (dir, db, model, inject) = blocked_store("auto-price");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(tick_until(&db, 100, |c| c.sampled >= 1), "the sample taken");
    wait_steps(&db, 2);
    let c = db.zpage_counts();
    assert!(c.sel_c_build_ns > 0 && c.sel_samples >= 1, "priced: {c:?}");
    assert_eq!(
        (c.sel_builds, c.sel_excess_ns),
        (0, 0),
        "no rent yet: {c:?}"
    );
    // Held, so that the build that starts is not landed when the counts are
    // read: a landing sets the rent back to none.
    db.hold_zpage_build(true);
    let mut started = false;
    for _ in 0..400 {
        reads(&r, &keys, &inject, 64, &mut at, 1);
        close_window(&db, &r, &keys[0]);
        let c = db.zpage_counts();
        if c.sel_builds == 0 {
            assert!(
                c.sel_excess_ns < c.sel_c_build_ns,
                "no build while the rent is under the price: {c:?}"
            );
        } else {
            assert!(
                c.sel_excess_ns >= c.sel_c_build_ns,
                "the build started with the rent at the price: {c:?}"
            );
            started = true;
            break;
        }
    }
    assert!(started, "the price is reached: {:?}", db.zpage_counts());
    db.hold_zpage_build(false);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A build whose evidence vanishes is cancelled, and a cancel is a switch:
/// the rung is back at SUSPECT, the builder's thread stops at its next
/// look, and no form file is left.
#[cfg(target_os = "linux")]
#[test]
fn a_cancelled_build_counts_as_a_switch() {
    let (dir, db, model, inject) = blocked_store("auto-cancel");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    db.hold_zpage_build(true);
    assert!(drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 2, 400));
    common::wait_for("the build at its hold", || db.zpage_build_waiting());
    // The reads stop faulting: three evidence intervals under half the
    // entry threshold, and the build is given up.
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 0, 1, 12),
        "cancelled: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.sel_cancelled, c.sel_switches, c.sel_installs),
        (1, 1, 0),
        "{c:?}"
    );
    db.hold_zpage_build(false);
    assert!(
        tick_until(&db, 100, |c| c.build_cancelled >= 1),
        "the builder's thread stopped: {:?}",
        db.zpage_counts()
    );
    wait_steps(&db, 2);
    let c = db.zpage_counts();
    assert_eq!((c.form_files, c.phase), (0, 1), "{c:?}");
    assert!(form_files(&dir).is_empty(), "no form file left");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The gate decides the form under `Auto` as under `Always`: a store
/// driven to COMPACT, its gate set to the census and to the raw form by
/// hand, serves every read raw and counts nothing through the form, and
/// set back serves the form again; every answer the model's. The gate's
/// first test ran under `Always` alone, and the dispatch asked for that
/// option before the gate.
#[cfg(target_os = "linux")]
#[test]
fn the_gate_decides_the_form_under_auto_as_under_always() {
    let (dir, db, model, _inject, r, keys, _) = compact_store("auto-gate");
    let some: Vec<Vec<u8>> = keys.iter().step_by(101).cloned().collect();
    for (gate, served) in [(1u8, false), (0, false), (2, true)] {
        db.zgate_set(gate);
        let before = db.zpage_counts();
        check(&r, &model, &some, &format!("auto gate {gate}"));
        let after = db.zpage_counts();
        let through = (after.reads + after.counts + after.rawserves)
            - (before.reads + before.counts + before.rawserves);
        if served {
            assert!(after.reads > before.reads, "{after:?}");
        } else {
            assert_eq!(
                through, 0,
                "gate {gate}: nothing through the form: {after:?}"
            );
        }
    }
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The controller under a cipher (`Encryption::Cipher`): the same store
/// driven to COMPACT through the seam, its partitions sampled, built and
/// installed from files read by the piece through the store's cache, and
/// the gate deciding the form as it does for a plain store -- every answer
/// the model's, raw and through the form, before and after a reopen that
/// finds the form files beside their segments.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn the_controller_buys_builds_and_installs_the_form_under_a_cipher() {
    let cipher = || {
        supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5a; 32]),
            common::Gcm::new,
        ))
    };
    let (dir, db, model, _inject, r, keys, _) = compact_store_with("auto-cipher", 1 << 20, |o| {
        o.encryption = cipher();
        o.zpages_under_cipher = true;
    });
    assert!(db.cipher_counts().is_some(), "the store is under a cipher");
    let c = db.zpage_counts();
    assert!(
        c.model_hash_bytes > 0 && c.model_record_bytes > 0,
        "a footprint of nothing: {c:?}"
    );
    let some: Vec<Vec<u8>> = keys.iter().step_by(101).cloned().collect();
    for (gate, served) in [(1u8, false), (0, false), (2, true)] {
        db.zgate_set(gate);
        let before = db.zpage_counts();
        check(&r, &model, &some, &format!("auto cipher gate {gate}"));
        let after = db.zpage_counts();
        let through = (after.reads + after.counts + after.rawserves)
            - (before.reads + before.counts + before.rawserves);
        if served {
            assert!(after.reads > before.reads, "{after:?}");
            assert_eq!(after.fallbacks, before.fallbacks, "{after:?}");
        } else {
            assert_eq!(through, 0, "gate {gate}: nothing through the form");
        }
    }
    check_scan(&r, &model, "auto cipher scan");
    let forms = db.zpage_counts().form_files;
    assert!(forms > 0);
    // No form file is its writer's memory still: each has its envelope.
    assert_eq!(db.cipher_counts().unwrap().files, 0);
    drop(r);
    // Among the store's files, wherever it keeps them, read while it is
    // open: a store kept in one file has its envelopes' names to give
    // then, and in its sealed manifest alone once it is closed.
    let on_disk = common::store_names(&dir)
        .iter()
        .filter(|n| n.ends_with(".z"))
        .count() as u64;
    db.close().unwrap();
    assert_eq!(on_disk, forms, "an envelope a form file");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reads through the form over `hot` keys, in stretches whose windows
/// close through the ticks, for `secs` seconds of the injected clock, each
/// read with `faults` faults on the seam: what a COMPACT store's handle
/// does for the footprint and the exits.
#[cfg(target_os = "linux")]
fn hot_reads(
    db: &Db,
    r: &Reader,
    hot: &[Vec<u8>],
    inject: &supdb::ZInject,
    secs: u64,
    faults: u64,
) {
    let mut t = 0.0f64;
    let mut i = 0usize;
    while t < secs as f64 {
        for _ in 0..64 {
            if faults > 0 {
                inject.add_faults(faults);
            }
            r.count(&hot[i % hot.len()]).unwrap();
            i += 1;
        }
        close_window(db, r, &hot[0]);
        t += 0.4;
    }
}

/// Stretches of sixty-four reads over `hot` with `faults` a read, each
/// window closed through the ticks, until `cond` holds of the counts or
/// `max` stretches have gone: whether it held.
#[cfg(target_os = "linux")]
fn stretch_until(
    db: &Db,
    r: &Reader,
    hot: &[Vec<u8>],
    inject: &supdb::ZInject,
    faults: u64,
    max: usize,
    cond: impl Fn(&supdb::db::ZCounts) -> bool,
) -> bool {
    let mut at = 0usize;
    for _ in 0..max {
        if settled_or(db, &cond) {
            return true;
        }
        reads(r, hot, inject, 64, &mut at, faults);
        close_window(db, r, &hot[0]);
    }
    settled_or(db, &cond)
}

/// E2's footprint: a handle's distinct compact pages are counted while the
/// form serves and the raw bound is drawn from them, a hot set of a few
/// keys reading as a few pages and the whole store as all of them; the
/// count goes when the form stops serving, and with the handle.
#[cfg(target_os = "linux")]
#[test]
fn the_footprint_counts_the_compact_pages_a_handle_touched() {
    let (dir, db, _model, inject, r, keys, _) = compact_store("auto-footprint");
    let hot: Vec<Vec<u8>> = keys.iter().step_by(2000).cloned().collect();
    assert_eq!(hot.len(), 10);
    hot_reads(&db, &r, &hot, &inject, 2, 0);
    let c = db.zpage_counts();
    assert!(
        (1..=10).contains(&c.footprint_pages),
        "ten keys touch at most ten pages: {c:?}"
    );
    // The bound is loose by design: a page's keys hash to as many hash
    // pages, capped at the index, which this store's inline values make the
    // larger part of.
    let small = c.footprint_bytes;
    assert!(
        small > 10 * 3 * 4096 && small <= 10 * 62 * 4096 + 10 * 3 * 4096,
        "the record pages and the hash's share: {c:?}"
    );
    let spread: Vec<Vec<u8>> = keys.iter().step_by(61).cloned().collect();
    hot_reads(&db, &r, &spread, &inject, 4, 0);
    let c = db.zpage_counts();
    assert!(c.footprint_pages >= c.pages / 2, "the whole store: {c:?}");
    assert!(c.footprint_bytes > small, "{c:?}");
    // The gate off the form: the next operation drops the handle's count.
    db.zgate_set(1);
    r.count(&keys[0]).unwrap();
    wait_steps(&db, 1);
    db.zgate_set(2);
    hot_reads(&db, &r, &hot, &inject, 1, 0);
    let c = db.zpage_counts();
    assert!((1..=10).contains(&c.footprint_pages), "begun again: {c:?}");
    // A handle that is gone touches no page: beside one that read the
    // whole store and dropped, the count is the other's.
    let last = db.reader().unwrap();
    hot_reads(&db, &r, &spread, &inject, 4, 0);
    let c = db.zpage_counts();
    assert!(c.footprint_pages >= c.pages / 2, "the premise: {c:?}");
    drop(r);
    hot_reads(&db, &last, &hot, &inject, 1, 0);
    let c = db.zpage_counts();
    assert!((1..=10).contains(&c.footprint_pages), "one dropped: {c:?}");
    drop(last);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The footprint is of the form files the store has: a handle that read
/// every partition counts no page of the files its rewrites retired, so the
/// raw bound is never of more pages than there are.
#[cfg(target_os = "linux")]
#[test]
fn the_footprint_drops_the_pages_of_files_a_merge_retired() {
    let (dir, mut db, mut model, inject, r, keys, _) =
        compact_store_with("auto-footprint-churn", 1 << 20, |o| {
            o.l0_trigger = 1;
            o.zpages_build_at_finish = true;
        });
    // A key in twenty is one on every page.
    let spread: Vec<Vec<u8>> = keys.iter().step_by(20).cloned().collect();
    hot_reads(&db, &r, &spread, &inject, 8, 0);
    let first = db.zpage_counts();
    assert!(
        first.footprint_pages > first.pages / 2 && first.footprint_pages <= first.pages,
        "the store read whole: {first:?}"
    );
    for round in 0..2u8 {
        let merges = db.seal_waits().merges;
        for batch in keys.chunks(250) {
            for k in batch {
                let mut v = model[k][0].clone();
                v[0] ^= round + 1;
                db.put(k, &v);
                model.insert(k.clone(), vec![v]);
            }
            db.commit().unwrap();
        }
        db.seal().unwrap();
        db.settle().unwrap();
        assert!(
            tick_until_built(&db, |c| c.form_files == c.partitions && !building(c)),
            "{:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(db.seal_waits().merges > merges, "rewritten: {c:?}");
        assert_eq!((c.phase, c.gate), (3, 2), "the form serves: {c:?}");
        hot_reads(&db, &r, &spread, &inject, 8, 0);
        let c = db.zpage_counts();
        assert!(
            c.footprint_pages > c.pages / 4 && c.footprint_pages <= c.pages,
            "round {round}: {c:?}"
        );
    }
    check(&db, &model, &keys[..300], "rewritten");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The footprint is of the handles there are and of the stretch of the form
/// that serves: a handle dropped takes its count with it, and one that read
/// nothing while the raw form served in between leaves the count of the
/// stretch before out of the next one's, before it reads again and after.
#[cfg(target_os = "linux")]
#[test]
fn the_footprint_leaves_out_a_dropped_handle_and_an_earlier_stretch() {
    let (dir, db, _model, inject, r, keys, _) = compact_store("auto-footprint-left");
    // A key in twenty is one on every page.
    let spread: Vec<Vec<u8>> = keys.iter().step_by(20).cloned().collect();
    // The count begun again for the store's one handle, on one key.
    db.zgate_set(1);
    r.count(&keys[0]).unwrap();
    wait_steps(&db, 1);
    db.zgate_set(2);
    hot_reads(&db, &r, &keys[..1], &inject, 2, 0);
    let one = db.zpage_counts();
    assert_eq!(one.footprint_pages, 1, "one key, one page: {one:?}");
    let wide = db.reader().unwrap();
    hot_reads(&db, &wide, &spread, &inject, 8, 0);
    let c = db.zpage_counts();
    assert!(c.footprint_pages > c.pages / 2, "both handles': {c:?}");
    drop(wide);
    hot_reads(&db, &r, &keys[..1], &inject, 2, 0);
    let c = db.zpage_counts();
    assert_eq!(c.footprint_pages, 1, "the dropped handle's gone: {c:?}");
    // Now a handle idle through a stretch of the raw form.
    let idle = db.reader().unwrap();
    hot_reads(&db, &idle, &spread, &inject, 8, 0);
    let c = db.zpage_counts();
    assert!(c.footprint_pages > c.pages / 2, "both handles': {c:?}");
    db.zgate_set(1);
    wait_steps(&db, 1);
    db.zgate_set(2);
    hot_reads(&db, &r, &keys[..1], &inject, 2, 0);
    let c = db.zpage_counts();
    assert_eq!(c.footprint_pages, 1, "the idle handle's left out: {c:?}");
    hot_reads(&db, &idle, &keys[..1], &inject, 2, 0);
    let c = db.zpage_counts();
    assert_eq!(c.footprint_pages, 2, "and begun again, a page each: {c:?}");
    // Two handles over the same pages: their sum bounds the hash part and
    // the record part each by what the partitions have.
    hot_reads(&db, &r, &spread, &inject, 8, 0);
    hot_reads(&db, &idle, &spread, &inject, 8, 0);
    let c = db.zpage_counts();
    assert!(c.footprint_pages > c.pages, "a sum of both: {c:?}");
    assert!(
        c.footprint_bytes <= c.model_hash_bytes + c.model_record_bytes + 4096 * c.partitions,
        "{c:?}"
    );
    drop((r, idle));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The trial judges the refilled state: a hot set whose raw form fits
/// with room passes E2's measures, the trial runs raw through the gate
/// with the cells kept, and once the refill's wall has passed the reads
/// fault nothing and the trial leaves the form, kept for the retention;
/// a hot set the raw form cannot hold never reaches a trial.
#[cfg(target_os = "linux")]
#[test]
fn the_trial_judges_the_refilled_state() {
    let (dir, db, _model, inject, r, keys, _) = compact_store("auto-trial");
    // One key, one compact page: the bound charges a page's keys with as
    // many hash pages, and a budget of a mebibyte holds one page's worth.
    let hot: Vec<Vec<u8>> = keys[..1].to_vec();
    // A dwell since the install before a trial may start; then three E2
    // measures of ten seconds, the hot set faulting nothing through the
    // form.
    wait_secs(&db, 61, 1);
    assert!(
        stretch_until(&db, &r, &hot, &inject, 0, 120, |c| c.sel_trials >= 1),
        "the trial: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.phase, c.gate, c.sel_trials),
        (4, 1, 1),
        "the trial: {c:?}"
    );
    assert_eq!(
        c.form_files, c.partitions,
        "the cells stay through it: {c:?}"
    );
    // The raw form's hot page is in the cache already: the trial waits
    // out the refill's wall -- three times the bound's pages at the price
    // of a fault, a fifth of a second here, which the selector's own tests
    // cover by the fill as well -- and the reads after it fault nothing.
    assert!(
        stretch_until(&db, &r, &hot, &inject, 0, 40, |c| c.phase != 4),
        "judged: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!((c.sel_exit_e2, c.phase, c.gate), (1, 1, 1), "left: {c:?}");
    assert_eq!(c.sel_trials_back, 0, "{c:?}");
    assert_eq!(c.form_files, c.partitions, "kept for the retention: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // The other store: the whole key set, which the raw form cannot hold
    // in the budget, never fits E2's bound and never trials.
    let (dir, db, _model, inject, r, keys, _) = compact_store("auto-trial-wide");
    wait_secs(&db, 61, 1);
    hot_reads(&db, &r, &keys, &inject, 32, 0);
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.sel_trials), (3, 0), "no trial: {c:?}");
    assert!(c.footprint_bytes > 1 << 19, "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A trial whose raw reads still fault goes back to the form, and a
/// wrong trial doubles the back-off.
#[cfg(target_os = "linux")]
#[test]
fn a_trial_that_finds_the_raw_form_faulting_goes_back() {
    let (dir, db, _model, inject, r, keys, _) = compact_store("auto-trial-back");
    let hot: Vec<Vec<u8>> = keys[..1].to_vec();
    wait_secs(&db, 61, 1);
    assert!(
        stretch_until(&db, &r, &hot, &inject, 0, 120, |c| c.sel_trials >= 1),
        "the trial: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.sel_trials), (4, 1), "the trial: {c:?}");
    // The raw form keeps faulting past the refill: a fault a read.
    assert!(
        stretch_until(&db, &r, &hot, &inject, 1, 60, |c| c.phase != 4),
        "judged: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.sel_trials_back, c.phase, c.gate),
        (1, 3, 2),
        "back: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form that stops paying is left: reads through it faulting as much as
/// the raw form would, for a dwell, and E3 leaves it.
#[cfg(target_os = "linux")]
#[test]
fn a_form_that_stops_paying_is_left() {
    let (dir, db, _model, inject, r, keys, _) = compact_store("auto-e3");
    wait_secs(&db, 61, 1);
    hot_reads(&db, &r, &keys, &inject, 70, 2);
    let c = db.zpage_counts();
    assert_eq!((c.sel_exit_e3, c.phase, c.gate), (1, 1, 1), "left: {c:?}");
    assert_eq!(c.form_files, c.partitions, "kept for the retention: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A square wave between a uniform workload that faults and one that
/// does not switches at most once a dwell: the price, the dwell and the
/// retention bound the switches whatever the period.
#[cfg(target_os = "linux")]
#[test]
fn a_square_wave_switches_at_most_once_per_dwell() {
    let (dir, db, model, inject) = blocked_store("auto-wave");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    let period = 30u64;
    let periods = 10u64;
    for p in 0..periods {
        let faults = u64::from(p.is_multiple_of(2));
        let mut t = 0.0;
        while t < period as f64 {
            reads(&r, &keys, &inject, 64, &mut at, faults);
            close_window(&db, &r, &keys[0]);
            t += 0.4;
        }
    }
    let c = db.zpage_counts();
    let dwells = period * periods / 60;
    assert!(c.sel_switches <= dwells + 1, "{c:?}");
    assert!(
        c.sel_builds <= c.sel_installs + c.sel_cancelled + 1,
        "{c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two stores in one process keep measures of their own: one driven to
/// COMPACT, the other, which fits, stays FITS with nothing sampled.
#[cfg(target_os = "linux")]
#[test]
fn two_stores_in_one_process_do_not_share_a_measure() {
    let (dir_b, db_b, model_b, _inject_b) = auto_store("auto-two-b", 1 << 40, 0.0, FAULT_40US);
    let (dir_a, db_a, _model_a, _inject_a, r_a, _keys_a, _) = compact_store("auto-two-a");
    let keys_b: Vec<Vec<u8>> = model_b.keys().step_by(5).cloned().collect();
    let r_b = db_b.reader().unwrap();
    check(&r_b, &model_b, &keys_b, "b");
    wait_steps(&db_b, 5);
    let b = db_b.zpage_counts();
    assert_eq!(
        (
            b.phase,
            b.gate,
            b.samples,
            b.sel_builds,
            b.builds,
            b.form_files
        ),
        (0, 0, 0, 0, 0, 0),
        "{b:?}"
    );
    let a = db_a.zpage_counts();
    assert_eq!((a.phase, a.gate), (3, 2), "{a:?}");
    drop(r_a);
    drop(r_b);
    db_a.close().unwrap();
    db_b.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

/// A neighbour's pressure opens the build clause: the model says the
/// store fits, the group refaults, the rung suspects on the pressure, and
/// faulting reads buy the form.
#[cfg(target_os = "linux")]
#[test]
fn a_neighbours_pressure_opens_the_build_clause() {
    let (dir, db, model, inject) = auto_store("auto-pressure", 1 << 40, 1_000_000.0, FAULT_1MS);
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT on the pressure: {c:?}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store fifty times the cache still builds: the compact form's
/// predicted faults are a page a read and the raw form's the two the
/// model's two populations predict, so the saving stands at a fault a
/// read, measured and predicted alike.
#[cfg(target_os = "linux")]
#[test]
fn a_store_far_past_the_cache_still_builds() {
    let (dir, db, model, inject) = auto_store("auto-far", 4096, 1_000_000.0, FAULT_1MS);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    // A raw read far past the cache faults on the hash page and on the
    // record page; the form's page is one.
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 2, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Form files on disk are dormant under `Auto` until the form is wanted,
/// and then attached in place of a build, at the attach's price.
#[cfg(target_os = "linux")]
#[test]
fn form_files_on_disk_are_dormant_under_auto_and_attached_when_the_form_is_wanted() {
    let dir = scratch("auto-dormant");
    let model = {
        let mut db = Db::create(&dir, forced_files(|_| {})).unwrap();
        let model = ordered_load(&mut db, 20_000, 0x4A9);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.form_files >= 1 && c.form_files == c.partitions, "{c:?}");
        db.close().unwrap();
        model
    };
    let on_disk = form_files(&dir);
    assert!(!on_disk.is_empty());
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    inject.advance(std::time::Duration::from_millis(1));
    let db = Db::open(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_inject: Some(inject.clone()),
            ..Options::default()
        },
    )
    .unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.form_files, c.attached), (0, 0), "dormant: {c:?}");
    assert_eq!(form_files(&dir), on_disk, "and kept");
    for _ in 0..2 {
        advance_tick(&db, std::time::Duration::from_secs(1));
    }
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.builds, c.build_starts),
        (0, 0),
        "attached, not built: {c:?}"
    );
    assert_eq!(
        (c.attached, c.form_files),
        (c.partitions, c.partitions),
        "{c:?}"
    );
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    check(&r, &model, &some, "dormant attached");
    assert!(db.zpage_counts().reads > 0);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// With `Options::zpages_under_cipher` off the controller leaves a store
/// under a cipher in the raw form: the same store that is driven to the
/// compact form with the option on, as shipped, steps no selector, builds
/// nothing and reads raw with it off, under the same seam and the same
/// reads.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn the_controller_leaves_a_store_under_a_cipher_raw_where_it_is_told_to() {
    let dir = scratch("auto-cipher-off");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    inject.set_decode_cost(DECODE_5US);
    whole_windows(&inject);
    inject.advance(std::time::Duration::from_millis(1));
    let mut db = Db::create(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_inject: Some(inject.clone()),
            zpages_under_cipher: false,
            encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
                common::Gcm::new(&[0x5a; 32]),
                common::Gcm::new,
            )),
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(db.options().zpages, ZPages::Off, "the store's own reading");
    let model = ordered_load(&mut db, 20_000, 0x4A9);
    db.settle().unwrap();
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    for _ in 0..20 {
        reads(&r, &keys, &inject, 640, &mut at, 1);
        inject.advance(std::time::Duration::from_secs(1));
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    let c = db.zpage_counts();
    assert_eq!(
        (c.sel_steps, c.build_starts, c.form_files, c.reads),
        (0, 0, 0, 0),
        "{c:?}"
    );
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    check(&r, &model, &some, "raw under a cipher");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under a cipher a form file is a memory file until it has its envelope,
/// memory the kernel cannot take back and no count of the store's cache
/// has, which the cache's room learns of a page at a time as it is
/// written: so a build says what its file is to hold where it makes it
/// (`vault::expect`), as a merge says what its outputs are to. A store
/// of numbered keys, loaded and settled with the form off and opened again
/// with it forced, so that its builds are the only files written, has every
/// byte its
/// builds wrote announced: the stride form's to the byte, its length known
/// before its first page, and the block form's as the partition's records,
/// which its groups compress where the values do, and outgrow by a few in a
/// hundred where they do not.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_form_build_under_a_cipher_says_what_its_file_is_to_hold() {
    let cipher = || {
        supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5d; 32]),
            common::Gcm::new,
        ))
    };
    for stride in [ZStride::Forced, ZStride::Off] {
        let what = format!("{stride:?}");
        let dir = scratch(&format!("zexpect-cipher-{stride:?}"));
        let model = {
            let mut db = Db::create(
                &dir,
                Options {
                    encryption: cipher(),
                    partition_bytes: Some(400 << 10),
                    ..Options::default()
                },
            )
            .unwrap();
            let model = numbered_load(&mut db, 40_000, 100, 0x4AB);
            db.settle().unwrap();
            db.close().unwrap();
            model
        };
        let mut db = Db::open(
            &dir,
            forced(|o| {
                o.encryption = cipher();
                o.zpages_stride = stride;
                o.partition_bytes = Some(400 << 10);
            }),
        )
        .unwrap();
        // Counted from the open, which says nothing of its own of a store
        // settled and closed, since the builds start the moment the store
        // is open: a baseline read after the open missed a build that had
        // said its length before it, once on a hosted ARM runner.
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        let said = db.cipher_counts().unwrap().expected;
        assert!(
            c.builds >= 2 && c.form_files == c.partitions,
            "{what}: every partition built: {c:?}"
        );
        assert_eq!(
            c.stride_builds > 0,
            stride == ZStride::Forced,
            "{what}: the form asked for: {c:?}"
        );
        if stride == ZStride::Forced {
            assert_eq!(
                said, c.build_bytes,
                "{what}: a stride file's length said to the byte: {c:?}"
            );
        } else {
            // The values are random bytes, so the groups do not compress
            // and the file outgrows its records by its pages' headers and
            // directories and its filter, a few in a hundred: the rest a
            // reading's to see.
            assert!(
                said * 10 >= c.build_bytes * 9 && said < 2 * c.build_bytes,
                "{what}: the block form's records said, {said} bytes, for {} written: {c:?}",
                c.build_bytes
            );
        }
        let keys: Vec<Vec<u8>> = model.keys().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &keys, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Under a cipher a partition's raw pages dropped once its form file serves
/// it (`Options::zpages_drop_raw`) are the plaintext the store's cache holds
/// of them as well as the kernel's cache of their envelope: the drop gives
/// the cache's units back, as a plain store's drop gives back its pages,
/// where it had dropped the envelope's pages alone and left the plaintext of
/// every partition the form serves to stand in the cache beside the form
/// files the reads want. The shape before (`StoreCipher::
/// drops_keep_plaintext`) gives nothing back, and is run first, so that its
/// evictor has had the whole of the other store's wait to turn in.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_drop_of_a_partitions_raw_pages_under_a_cipher_gives_its_plaintext_back() {
    let mut kept = None;
    for keep in [true, false] {
        let what = format!("drops keep the plaintext: {keep}");
        let cipher = supdb::StoreCipher::new(common::Gcm::new(&[0x5e; 32]), common::Gcm::new)
            .cache_bytes(1 << 30)
            .drops_keep_plaintext(keep);
        let dir = scratch(&format!("zdrop-cipher-{keep}"));
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.encryption = supdb::Encryption::Cipher(cipher);
                o.partition_bytes = Some(400 << 10);
            }),
        )
        .unwrap();
        let model = numbered_load(&mut db, 40_000, 100, 0x4AC);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(
            c.partitions >= 2 && c.form_files == c.partitions,
            "{what}: every partition served: {c:?}"
        );
        assert!(
            c.raw_dropped >= c.partitions,
            "{what}: every partition's raw pages dropped: {c:?}"
        );
        // The segments' envelopes, by their names: an envelope of a
        // segment carries no kind's suffix.
        let raw: u64 = common::store_paths(&dir)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("x-") && !n.contains('.'))
            })
            .map(common::store_len)
            .sum();
        assert!(
            raw > 2 << 20,
            "{what}: the segments' envelopes: {raw} bytes"
        );
        let dropped = || db.cipher_counts().unwrap().cache.dropped_bytes;
        if keep {
            kept = Some((dir, db, model));
            continue;
        }
        common::wait_for_with(
            || dropped() >= raw / 2,
            || {
                format!(
                    "{what}: {} bytes given back of {raw}: {:?}",
                    dropped(),
                    db.cipher_counts().unwrap().cache
                )
            },
        );
        let keys: Vec<Vec<u8>> = model.keys().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &keys, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    let (dir, db, model) = kept.unwrap();
    let c = db.cipher_counts().unwrap().cache;
    assert_eq!(
        c.dropped_bytes, 0,
        "the shape before gives nothing back: {c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().step_by(97).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &keys, "the shape before");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same under a cipher (`Encryption::Cipher`), where a form file an
/// earlier open left is an envelope beside its segment's that this open's
/// table of names does not hold until something asks for it: the
/// controller's probes find it there, so it is neither built again ahead
/// nor attached before the form is wanted, and the buy is its attach.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn form_files_an_earlier_open_left_under_a_cipher_are_dormant_and_then_attached() {
    let cipher = || {
        supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5a; 32]),
            common::Gcm::new,
        ))
    };
    let dir = scratch("auto-dormant-cipher");
    // The form files' envelopes among the store's files, wherever it
    // keeps them, counted while the store is open: a store kept in one
    // file has their names in its sealed manifest alone once it is
    // closed.
    let envelopes = || {
        common::store_names(&dir)
            .iter()
            .filter(|n| n.ends_with(".z"))
            .count() as u64
    };
    let (model, on_disk) = {
        let mut db = Db::create(&dir, forced(|o| o.encryption = cipher())).unwrap();
        let model = ordered_load(&mut db, 20_000, 0x4A9);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.form_files >= 1 && c.form_files == c.partitions, "{c:?}");
        let on_disk = envelopes();
        db.close().unwrap();
        (model, on_disk)
    };
    assert!(on_disk > 0);
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget(1 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    inject.set_decode_cost(DECODE_5US);
    whole_windows(&inject);
    inject.advance(std::time::Duration::from_millis(1));
    let db = Db::open(
        &dir,
        Options {
            zpages: ZPages::Auto,
            zpages_min_bytes: 0,
            zpages_inject: Some(inject.clone()),
            encryption: cipher(),
            zpages_under_cipher: true,
            ..Options::default()
        },
    )
    .unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.form_files, c.attached), (0, 0), "dormant: {c:?}");
    assert_eq!(envelopes(), on_disk, "and kept");
    // Past the selector's line from its first tick: the look that first
    // finds it there swaps the records of every partition with a form
    // file on disk for the file (`Maint::z_cross`), which is every
    // partition here, each found by a probe of the store's table of
    // names that learns of the envelope as it asks.
    assert!(
        tick_until(&db, 50, |c| c.ahead_swapped >= c.partitions),
        "the form files on disk were not found: {:?}",
        db.zpage_counts()
    );
    assert_eq!(db.zpage_counts().build_starts, 0, "{:?}", db.zpage_counts());
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.builds, c.build_starts),
        (0, 0),
        "attached, not built: {c:?}"
    );
    assert_eq!(
        (c.attached, c.form_files),
        (c.partitions, c.partitions),
        "{c:?}"
    );
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    check(&r, &model, &some, "dormant attached under a cipher");
    assert!(db.zpage_counts().reads > 0);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A build parked at its hold reads as held while the hold stands and as
/// not held the moment the hold is lifted (`Db::zpage_build_held`), where
/// its waiting bit stands until the thread wakes (`Db::zpage_build_waiting`),
/// which at the idle class can be long enough for a wait to move the
/// injected clock under a build about to run; and once the controller is at
/// rest every job of the builder's it started has returned and been taken
/// in, the warms after the install as well as the builds
/// (`ZCounts::warm_starts`, `warm_collected`, `job_ends`): the sums the
/// waits here read a job in flight by, so a job counted started and never
/// ended would hold every wait in this file to its end.
#[cfg(target_os = "linux")]
#[test]
fn a_lifted_hold_holds_nothing_and_the_builders_jobs_balance_at_rest() {
    let (dir, db, model, inject) = auto_store_with(
        "auto-held",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            // Builds ahead to hold: the ones at landing, from half the
            // budget.
            o.zpages_land_pct = 50;
            o.zpages_cover_resident = false;
            o.zpages_suspect_at_crossing = false;
        },
        |db| db.hold_zpage_build(true),
    );
    for _ in 0..400 {
        if db.zpage_build_waiting() {
            break;
        }
        wait_steps(&db, 1);
    }
    let c = db.zpage_counts();
    assert!(
        db.zpage_build_waiting() && db.zpage_build_held(),
        "a build at its hold, held: {c:?}"
    );
    assert!(
        c.build_starts > c.job_ends,
        "the held build has not returned: {c:?}"
    );
    db.hold_zpage_build(false);
    assert!(!db.zpage_build_held(), "a lifted hold holds nothing");
    assert!(
        tick_until(&db, 400, |c| c.prebuilt >= c.partitions && c.partitions > 0),
        "built ahead: {:?}",
        db.zpage_counts()
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until(&db, 400, |c| all_served(c) && c.warms >= c.partitions),
        "every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert!(
        c.warm_starts >= c.partitions,
        "the warms counted started: {c:?}"
    );
    assert_eq!(
        (c.build_starts + c.warm_starts, c.job_ends),
        (c.job_ends, c.build_collected + c.warm_collected),
        "every job started returned and was taken in: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The builds ahead are for the first shift up: a store that reached
/// COMPACT, left it on the trial (E2: the touched pages fit, the
/// populations still past the budget) and retired its form files at the
/// retention's end builds none of them again ahead, however long it
/// stays past its budget.
#[cfg(target_os = "linux")]
#[test]
fn a_store_that_left_compact_builds_nothing_ahead_again() {
    let (dir, db, _model, inject, r, keys, _) =
        compact_store_with("auto-prebuild-exit", 1 << 20, |o| o.zpages_land_pct = 50);
    let built = db.zpage_counts().prebuilt;
    assert!(
        built > 0,
        "built ahead before the first shift up: {:?}",
        db.zpage_counts()
    );
    let hot: Vec<Vec<u8>> = keys[..1].to_vec();
    wait_secs(&db, 61, 1);
    assert!(
        stretch_until(&db, &r, &hot, &inject, 0, 120, |c| c.sel_trials >= 1),
        "the trial: {:?}",
        db.zpage_counts()
    );
    assert!(
        stretch_until(&db, &r, &hot, &inject, 0, 40, |c| c.phase != 4),
        "judged: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!((c.sel_exit_e2, c.phase), (1, 1), "left: {c:?}");
    // Past the retention: the cells retired, the files given back.
    wait_secs(&db, 700, 10);
    let c = db.zpage_counts();
    assert_eq!(c.form_files, 0, "retired: {c:?}");
    assert!(c.retired > 0, "{c:?}");
    let (starts, looks) = (c.build_starts, c.cover_looks);
    wait_secs(&db, 30, 1);
    let c = db.zpage_counts();
    assert_eq!(c.prebuilt, built, "nothing built ahead again: {c:?}");
    assert_eq!(c.build_starts, starts, "no build at all: {c:?}");
    assert_eq!(c.phase, 1, "still past the budget, SUSPECT: {c:?}");
    // Nor is any partition's residency looked at: no form file is
    // attached for a resident partition to stand in beside, and no step
    // reads the coverage. Looked at all the same, every partition's
    // records were walked at every step for as long as the store stayed
    // out of core with its form files gone.
    assert_eq!(
        c.cover_looks, looks,
        "no look at what stands in for nothing: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Nor does a store whose purchase was given up before any install: the
/// form files it had attached are retired at the retention's end, and none
/// of them is built ahead again.
#[cfg(target_os = "linux")]
#[test]
fn a_store_that_gave_a_purchase_up_builds_nothing_ahead_again() {
    let (dir, db, model, inject, raw) = land_store_with("auto-prebuild-cancel", 50, |o| {
        o.partition_bytes = Some(400 << 10);
        o.zpages_ahead_builders = 1;
        o.zpages_cover_resident = false;
        o.zpages_suspect_at_crossing = false;
        o.zpages_attach_eager = false;
        o.zpages_land_cold_past = false;
        o.zpages_cross_asks_raw = false;
    });
    let held_at = |at: &str| {
        common::wait_for(&format!("a build held at its {at}"), || {
            db.zpage_build_held() || {
                wait_steps(&db, 1);
                false
            }
        });
    };
    // One partition built ahead and the next one's build held.
    db.hold_zpage_build(true);
    db.hold_zpage_rename(true);
    inject.set_budget(raw * 3 / 2);
    held_at("start");
    db.hold_zpage_build(false);
    held_at("rename");
    db.hold_zpage_build(true);
    db.hold_zpage_rename(false);
    assert!(tick_until_built(&db, |c| c.prebuilt >= 1));
    held_at("start");
    // Past the line the rest are left to the purchase: their records are out
    // of the cache.
    for p in common::store_paths(&dir) {
        if p.extension().is_some_and(|e| e == "sup") {
            unmap_pages(&p);
            evict(&p);
        }
    }
    inject.set_budget(1 << 20);
    wait_steps(&db, 2);
    db.hold_zpage_build(false);
    assert!(tick_until_built(&db, |c| {
        c.build_starts == c.build_collected && c.sampled >= c.partitions - c.prebuilt
    }));
    db.hold_zpage_build(true);
    // Bought on faulting reads, and given up once they stop faulting.
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 2, 400)
            && tick_until(&db, 100, |c| c.attached >= 1),
        "bought: {:?}",
        db.zpage_counts()
    );
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 0, 1, 12),
        "given up: {:?}",
        db.zpage_counts()
    );
    db.hold_zpage_build(false);
    inject.set_records_resident(1.0);
    assert!(tick_until_built(&db, |c| c.build_starts == c.build_collected));
    wait_steps(&db, 5);
    let c = db.zpage_counts();
    assert_eq!(
        (c.sel_cancelled, c.sel_installs, c.retired),
        (1, 0, 0),
        "{c:?}"
    );
    assert!(c.form_files >= 1, "attached: {c:?}");
    let built = c.prebuilt;
    wait_secs(&db, 700, 10);
    wait_secs(&db, 30, 1);
    let c = db.zpage_counts();
    assert!(c.retired >= 1 && c.sel_installs == 0, "retired: {c:?}");
    assert_eq!(c.prebuilt, built, "nothing built ahead again: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store under `Auto` with the builds ahead at landing from `pct`
/// percent of its budget (`Options::zpages_land_pct`), loaded under a
/// budget nothing approaches, in FITS with nothing built; and the raw
/// populations the model read of it, bytes, which the caller sets the
/// budget against.
#[cfg(target_os = "linux")]
fn land_store(name: &str, pct: u32) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>, u64) {
    land_store_with(name, pct, |_| {})
}

/// `land_store` with the caller's options beside.
#[cfg(target_os = "linux")]
fn land_store_with(
    name: &str,
    pct: u32,
    extra: impl FnOnce(&mut Options),
) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>, u64) {
    land_store_loaded(name, pct, extra, |db| ordered_load(db, 20_000, 0x4A9))
}

/// One build ahead at a time where the store is kept in one file
/// (`Options::zpages_ahead_builders`), for a test that holds every build
/// ahead to a read-back that read the device -- its word kept for a trusted
/// attach, or its file cold. A build's reads through a mapping of its own
/// file or its partition's are read around and ahead by the kernel in the
/// file the mapping is of, and in the data file that runs past the file's
/// end into the next: a second build beside the first read the pages the
/// first had just dropped back into the cache from the device, all of its
/// file of thirty-one pages through its three looks, and the first gave up
/// its word, as it has to where it cannot tell those pages from the copy it
/// wrote (`zfile::reads_device`). Under `SUPDB_TEST_ONEFILE=1`, four of
/// these tests at once failed 61 runs of 600 that way, a page probe at the
/// third look finding every page clean, unmapped and in folios inside the
/// file with the free page before it read as well; one build at a time
/// failed none of 800. In a store of files a file's end stops the kernel's
/// reads, and two builds stay.
#[cfg(target_os = "linux")]
fn one_build_ahead_in_one_file(o: &mut Options) {
    if o.one_file {
        o.zpages_ahead_builders = 1;
    }
}

/// `land_store_with` loaded by `load`.
#[cfg(target_os = "linux")]
fn land_store_loaded(
    name: &str,
    pct: u32,
    extra: impl FnOnce(&mut Options),
    load: impl FnOnce(&mut Db) -> Model,
) -> (PathBuf, Db, Model, std::sync::Arc<supdb::ZInject>, u64) {
    let (dir, db, model, inject) = auto_store_loaded(
        name,
        1 << 40,
        0.0,
        FAULT_40US,
        |o| {
            o.zpages_land_pct = pct;
            extra(o);
        },
        |_| {},
        load,
    );
    let c = db.zpage_counts();
    let raw = c.model_hash_bytes + c.model_record_bytes;
    assert!(raw > 0 && c.partitions > 0, "{c:?}");
    assert_eq!(
        (c.phase, c.gate, c.build_starts),
        (0, 0, 0),
        "FITS, nothing built: {c:?}"
    );
    (dir, db, model, inject, raw)
}

/// The crossing asks for the raw pages of the partitions it has no form
/// file for (`Options::zpages_cross_asks_raw`): a store whose every
/// partition's records the cache has let go, taken past the selector's
/// line with the builds held at their start. With the option each such
/// partition's raw pages are asked for at the crossing and are in the
/// cache soon after, where the reads the raw form serves until a form file
/// is built will find them; without it nothing is asked for, and they stay
/// out until a read or a build faults them in a page at a time. A
/// partition whose records the cache holds is asked nothing, and one whose
/// form file is on disk is the swap's, its records dropped and its form
/// asked for, and no raw page of it asked.
#[cfg(target_os = "linux")]
#[test]
fn the_crossing_asks_for_the_raw_pages_of_a_cold_partition_with_no_form_file() {
    for (on, cold, ahead) in [
        (true, true, false),
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        let what = format!(
            "the crossing's ask for raw pages {on}, records out {cold}, files built ahead {ahead}"
        );
        let what = what.as_str();
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-cross-raw-{on}-{cold}-{ahead}"), 50, |o| {
                o.zpages_cross_asks_raw = on;
                o.partition_bytes = Some(400 << 10);
                o.zpages_ahead_builders = 1;
                // Nothing is bought, and no build ahead takes a partition
                // found cold, so the records stay as the crossing left them.
                o.zpages_cover_resident = false;
                o.zpages_suspect_at_crossing = false;
                o.zpages_land_cold_past = false;
            });
        if ahead {
            // Two partitions built ahead under the line, their files on
            // disk, and the third's build held at its start. The builds
            // are let through one at a time, each from its start to its
            // rename with the next one's start held behind it: the hold
            // set once two had been counted built was set behind builds
            // that follow one another in milliseconds, and where the
            // test's thread was a few of them late every partition had
            // its file and no build was left to hold -- once on a hosted
            // ARM runner, and every run with the thread kept 300 ms
            // before the hold, seven built of seven.
            db.hold_zpage_build(true);
            db.hold_zpage_rename(true);
            inject.set_budget(raw * 3 / 2);
            let held_at = |what: &str, at: &str| {
                common::wait_for(&format!("{what}: a build held at its {at}"), || {
                    db.zpage_build_held() || {
                        wait_steps(&db, 1);
                        false
                    }
                });
            };
            for built in 1..=2u64 {
                held_at(what, "start");
                db.hold_zpage_build(false);
                held_at(what, "rename");
                db.hold_zpage_build(true);
                db.hold_zpage_rename(false);
                assert!(
                    tick_until_built(&db, |c| c.prebuilt >= built),
                    "{what}: built ahead: {:?}",
                    db.zpage_counts()
                );
                db.hold_zpage_rename(true);
            }
            db.hold_zpage_rename(false);
            held_at(what, "start");
            let c = db.zpage_counts();
            assert_eq!(
                (c.prebuilt, c.build_starts),
                (2, 3),
                "{what}: two built ahead and the third held: {c:?}"
            );
        } else {
            db.hold_zpage_build(true);
        }
        let on_disk = named_form_files(&dir).len() as u64;
        let pars: Vec<PathBuf> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("par-") && n.ends_with(".sup"))
            })
            .collect();
        assert!(pars.len() >= 4, "{what}: partitions: {pars:?}");
        assert!(
            if ahead { on_disk >= 2 } else { on_disk == 0 },
            "{what}: {on_disk} form files on disk"
        );
        let share = |f: &Path| {
            let len = common::store_len(f) as usize;
            cached_pages(f, 0, len) as f64 / len.div_ceil(4096) as f64
        };
        if cold {
            for f in &pars {
                unmap_pages(f);
                evict(f);
                assert!(share(f) < 0.1, "{what}: {} out of the cache", f.display());
            }
        }
        inject.set_budget(raw * 2 / 3);
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        // As many as the budget holds
        // (`the_crossing_asks_for_what_the_budget_holds`), over half of them.
        let bare = c.partitions - on_disk;
        let asks = c.cross_raw_asks as usize;
        assert!(
            if on && cold {
                asks as u64 * 2 > bare && asks as u64 <= bare
            } else {
                asks == 0
            },
            "{what}: the partitions with no form file asked for at the \
             crossing, with the option and their records out: {c:?}"
        );
        assert_eq!((c.ahead_swapped, c.attached), (on_disk, 0), "{what}: {c:?}");
        assert!(c.cross_ask_bytes <= raw * 2 / 3, "{what}: {c:?}");
        if !ahead {
            if on && cold {
                common::wait_for(&format!("{what}: the raw pages in the cache"), || {
                    pars.iter().filter(|f| share(f) >= 0.8).count() >= asks
                });
            } else if cold {
                std::thread::sleep(std::time::Duration::from_millis(300));
                for f in &pars {
                    assert!(
                        share(f) < 0.1,
                        "{what}: {} left out of the cache: {}",
                        f.display(),
                        share(f)
                    );
                }
            }
        }
        db.hold_zpage_build(false);
        let keys: Vec<Vec<u8>> = model.keys().step_by(53).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &keys, what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A memory limit that comes down while the store runs is followed by what
/// the store sizes by it: the block cache's own budget, with what a handle
/// had grown past it, the frozen tables' bound and a table's top. The
/// controller's look reads it, and in a store with no controller a landing.
#[test]
#[cfg(target_os = "linux")]
fn a_memory_limit_that_comes_down_is_followed() {
    const MB: u64 = 1 << 20;
    for controller in [true, false] {
        let what = format!("controller {controller}");
        let set = |o: &mut Options| {
            o.scan_block_cache = true;
            o.scan_cache_ahead = false;
        };
        let (dir, mut db, mut model, inject) = if controller {
            let (dir, db, model, inject, _) = land_store_with("limit-moved", 50, set);
            (dir, db, model, inject)
        } else {
            let dir = scratch("limit-moved-off");
            let inject = std::sync::Arc::new(supdb::ZInject::new());
            let mut o = Options {
                zpages: ZPages::Off,
                zpages_inject: Some(inject.clone()),
                ..off()
            };
            set(&mut o);
            let mut db = Db::create(&dir, o).unwrap();
            let model = ordered_load(&mut db, 5_000, 0x4A9);
            (dir, db, model, inject)
        };
        let mut n = 0u32;
        // A landing, and the store's looks until one has read `limit`: the
        // clock's ticks, or the landings, which leave a second between two
        // readings.
        let mut land = |db: &mut Db, model: &mut Model| {
            let (k, v) = (format!("limit-{n:04}").into_bytes(), vec![b'l'; 64]);
            n += 1;
            db.append(&k, &v);
            model.insert(k, vec![v]);
            db.flush().unwrap();
            db.settle().unwrap();
        };
        let mut step = |db: &mut Db, model: &mut Model, limit: u64| {
            if controller {
                wait_secs(db, 2, 1);
            }
            common::wait_for("a look has read the limit", || {
                land(db, model);
                db.auto_cache_bytes() as u64 == limit / 8
            });
            land(db, model);
        };
        let sized = |db: &Db| {
            let top = db
                .memory_census()
                .iter()
                .find(|(k, _)| *k == "room_top")
                .map_or(u64::MAX, |(_, v)| *v);
            (db.auto_cache_bytes() as u64, db.frozen_bytes_held().1, top)
        };
        let (cache, frozen, _) = sized(&db);
        assert!(cache > 128 * MB && frozen > 128 * MB, "{what}: the open's");
        inject.set_room(1024 * MB, 0, 0);
        step(&mut db, &mut model, 1024 * MB);
        let (cache, frozen, top) = sized(&db);
        assert_eq!((cache, frozen), (128 * MB, 128 * MB), "{what}");
        assert!(top <= 1024 * MB / 3, "{what}: a table's top is {top}");

        // A handle whose cache passes the budget grows into the room there
        // is, and is back at the budget once that has come down.
        inject.set_budget(1 << 40);
        inject.set_room(8 << 10, 0, 0);
        step(&mut db, &mut model, 8 << 10);
        assert_eq!(sized(&db).0, 1 << 10, "{what}");
        let keys: Vec<Vec<u8>> = model.keys().step_by(97).cloned().collect();
        for k in &keys {
            db.append(k, b"over");
            model.get_mut(k).unwrap().push(b"over".to_vec());
        }
        db.commit().unwrap();
        check_scan(&db, &model, &what);
        assert!(
            db.cache_place(1 << 40).3 > 1 << 10,
            "{what}: the handle grew: {:?}",
            db.cache_place(1 << 40)
        );
        inject.set_room(4 << 10, 0, 0);
        step(&mut db, &mut model, 4 << 10);
        assert_eq!(db.cache_place(1 << 40).3, 512, "{what}: the handle's");
        check(&db, &model, &keys, &what);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The crossing asks the kernel for no more than the budget holds
/// (`Maint::z_cross`): of partitions whose records are out of the cache, the
/// raw pages of as many as fit it, one where it is under any; and of
/// partitions built ahead, every one's records dropped and the form files of
/// as many as fit asked for. The settle after waits for those files and
/// brings in no other. The same of a store reopened on its form files, which
/// crosses at its first step before a read has come.
#[cfg(target_os = "linux")]
#[test]
fn the_crossing_asks_for_what_the_budget_holds() {
    let set = |o: &mut Options| {
        o.partition_bytes = Some(400 << 10);
        o.zpages_ahead_builders = 1;
        o.zpages_cover_resident = false;
        o.zpages_suspect_at_crossing = false;
        o.zpages_attach_eager = false;
        o.zpages_land_cold_past = false;
    };
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    for share in [3, 1000] {
        let what = format!("raw pages, the budget a {share}th");
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-cross-room-raw-{share}"), 50, set);
        db.hold_zpage_build(true);
        let pars: Vec<PathBuf> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| name(p).starts_with("par-") && name(p).ends_with(".sup"))
            .collect();
        assert!(pars.len() >= 5, "{what}: partitions: {pars:?}");
        for f in &pars {
            unmap_pages(f);
            evict(f);
        }
        let (size, cold) = resident_under(&dir, "par-");
        assert!(cold * 10 < size, "{what}: out: {cold} of {size}");
        let budget = raw / share;
        inject.set_budget(budget);
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert_eq!((c.attached, c.ahead_swapped), (0, 0), "{what}: {c:?}");
        if share == 3 {
            assert!(
                c.cross_raw_asks >= 1
                    && c.cross_raw_asks < c.partitions
                    && c.cross_ask_bytes <= budget
                    && c.cross_ask_bytes >= budget - raw / c.partitions * 3 / 2,
                "{what}: what fits {budget}: {c:?}"
            );
        } else {
            assert_eq!(c.cross_raw_asks, 1, "{what}: one: {c:?}");
        }
        db.hold_zpage_build(false);
        let keys: Vec<Vec<u8>> = model.keys().step_by(53).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &keys, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    let (dir, mut db, model, inject, raw) = land_store_with("auto-cross-room-forms", 50, set);
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until_built(&db, |c| c.prebuilt >= c.partitions),
        "built ahead: {:?}",
        db.zpage_counts()
    );
    let files = form_files(&dir);
    assert!(files.len() >= 5, "form files: {files:?}");
    let forms: u64 = files.iter().map(common::store_len).sum();
    let cold = || {
        for f in &files {
            evict(f);
        }
        let (size, cold) = resident_under(&dir, "zpg-");
        assert!(cold * 10 < size, "the files out: {cold} of {size}");
    };
    let budget = forms / 2;
    let fits = |db: &Db, what: &str| {
        let c = db.zpage_counts();
        assert!(
            c.cross_raw_asks == 0 && c.cross_ask_bytes > budget / 2 && c.cross_ask_bytes <= budget,
            "{what}: the files that fit {budget}: {c:?}"
        );
        c.cross_ask_bytes
    };
    cold();
    inject.set_budget(budget);
    assert!(
        tick_until(&db, 200, |c| c.ahead_swapped >= c.partitions),
        "every partition's records dropped: {:?}",
        db.zpage_counts()
    );
    let asked = fits(&db, "crossed");
    db.settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.ask_joins, c.ask_join_reasks),
        (1, 0),
        "the files asked for waited out: {c:?}"
    );
    let (_, warm) = resident_under(&dir, "zpg-");
    assert!(
        warm >= asked * 9 / 10 && warm <= asked + (64 << 10),
        "the files asked for and no other in: {warm} of {asked}"
    );
    db.close().unwrap();

    cold();
    let again = std::sync::Arc::new(supdb::ZInject::new());
    again.set_budget(budget);
    again.set_refault_rate(0.0);
    again.set_fault_cost(FAULT_40US);
    again.set_decode_cost(DECODE_5US);
    again.advance(std::time::Duration::from_millis(1));
    let mut o = Options {
        zpages: ZPages::Auto,
        zpages_min_bytes: 0,
        zpages_land_pct: 50,
        zpages_inject: Some(again),
        zpages_hot_raw: false,
        zpages_stride: ZStride::Off,
        one_file: common::one_file_switch(),
        ..Options::default()
    };
    set(&mut o);
    let db = Db::open(&dir, o).unwrap();
    wait_steps(&db, 5);
    fits(&db, "reopened");
    let keys: Vec<Vec<u8>> = model.keys().step_by(53).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &keys, "reopened");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The builder's turn comes when a job of its ends
/// (`Options::zpages_drive_at_job_end`), and not only at the controller's
/// next step. A store whose every partition is due a build ahead, one
/// builder, and one step of the clock: with the option each build's end is
/// the next one's start, and every partition is built with the clock where
/// that step left it, a turn taken at each job's end and no more than
/// that; without it the build the step started is the only one until the
/// clock moves again, a build a step.
#[cfg(target_os = "linux")]
#[test]
fn the_builders_turn_comes_at_a_jobs_end_and_not_only_at_a_step() {
    for on in [true, false] {
        let what = format!("the builder's turn at a job's end {on}");
        let what = what.as_str();
        let (dir, db, _model, inject, raw) =
            land_store_with(&format!("auto-drive-end-{on}"), 50, |o| {
                o.zpages_drive_at_job_end = on;
                o.zpages_ahead_builders = 1;
                o.partition_bytes = Some(400 << 10);
            });
        inject.set_budget(raw * 3 / 2);
        wait_steps(&db, 1);
        let (parts, steps) = {
            let c = db.zpage_counts();
            (c.partitions, c.sel_steps)
        };
        assert!(
            parts >= 3,
            "{what}: partitions to build: {:?}",
            db.zpage_counts()
        );
        if on {
            common::wait_for(&format!("{what}: every partition built ahead"), || {
                db.zpage_counts().prebuilt >= parts
            });
            let c = db.zpage_counts();
            assert_eq!(
                (c.build_starts, c.build_collected, c.sel_steps),
                (parts, parts, steps),
                "{what}: each built once, with no step since the first: {c:?}"
            );
            assert!(
                c.job_end_drives >= parts - 1 && c.job_end_drives <= 2 * parts,
                "{what}: a turn at each job's end and no more: {c:?}"
            );
        } else {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let c = db.zpage_counts();
            assert!(
                c.build_starts == 1 && c.prebuilt == 0 && c.job_end_drives == 0,
                "{what}: the next build waits for a step: {c:?}"
            );
            assert!(
                tick_until_built(&db, |c| c.prebuilt >= c.partitions),
                "{what}: built ahead a step at a time: {:?}",
                db.zpage_counts()
            );
            assert_eq!(db.zpage_counts().job_end_drives, 0, "{what}");
        }
        assert_eq!(form_files(&dir).len() as u64, parts, "{what}: on disk");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Two builds ahead at once (`Options::zpages_ahead_builders`): the second
/// slot runs beside the first, and every partition is still built ahead
/// once, its form file on disk and nothing attached; with one builder the
/// second slot never runs.
#[cfg(target_os = "linux")]
#[test]
fn two_builds_ahead_run_beside_each_other_and_build_each_partition_once() {
    for builders in [2usize, 1] {
        let (dir, db, _model, inject, raw) =
            land_store_with(&format!("auto-ahead2-{builders}"), 50, |o| {
                o.zpages_ahead_builders = builders;
                o.partition_bytes = Some(400 << 10);
            });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until_built(&db, |c| c.prebuilt >= c.partitions),
            "built ahead: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(c.partitions >= 3, "{c:?}");
        assert_eq!(
            (c.phase, c.prebuilt, c.build_starts, c.attached),
            (0, c.partitions, c.partitions, 0),
            "builders {builders}: each partition built ahead once: {c:?}"
        );
        assert_eq!(form_files(&dir).len() as u64, c.partitions, "on disk");
        if builders == 2 {
            assert!(c.ahead_paired > 0, "no second build ahead ran: {c:?}");
        } else {
            assert_eq!(c.ahead_paired, 0, "{c:?}");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Builds ahead under a cipher (`Encryption::Cipher`): a store past the
/// percent of its budget builds every partition's form file ahead from
/// records its cache holds, seals each beside its segment, and attaches
/// none; and a form file nothing reads yet takes nothing of the store's
/// cache or of the kernel's -- its plaintext is not taken into the cache,
/// where it would stand in the raw form's place, and its envelope's pages
/// are written back and dropped, the drop held to the kernel's count
/// (`vault::File::drop_held`). The drop is advice and can take nothing, of
/// a range dirty, under writeback or locked: through the seam, a first drop
/// that is not asked (`ZInject::skip_drops`), each envelope is cold all the
/// same, the drop asked again where its count found pages, and none of the
/// held drops met its bound.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn builds_ahead_under_a_cipher_seal_their_form_files_and_keep_them_cold() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Seam {
        None,
        Skipped,
    }
    for seam in [Seam::None, Seam::Skipped] {
        let what = format!("{seam:?}");
        let (dir, db, _model, inject, raw) =
            land_store_with(&format!("auto-ahead-cipher-{what}"), 50, |o| {
                o.encryption = supdb::Encryption::Cipher(supdb::StoreCipher::new(
                    common::Gcm::new(&[0x5a; 32]),
                    common::Gcm::new,
                ));
                o.zpages_under_cipher = true;
                o.partition_bytes = Some(400 << 10);
                one_build_ahead_in_one_file(o);
            });
        let before = db.cipher_counts().expect("a store under a cipher");
        // The first held drop of the first build ahead, its envelope's.
        match seam {
            Seam::None => {}
            Seam::Skipped => inject.skip_drops(1),
        }
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 200, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(c.partitions >= 3, "{what}: {c:?}");
        assert_eq!(
            (c.phase, c.prebuilt, c.build_starts, c.attached),
            (0, c.partitions, c.partitions, 0),
            "{what}: each partition built ahead once: {c:?}"
        );
        let after = db.cipher_counts().unwrap();
        assert_eq!(
            after.files, 0,
            "{what}: a form file with no envelope: {after:?}"
        );
        assert_eq!(
            after.adopted, before.adopted,
            "{what}: the cache took a form file nothing reads: {after:?}"
        );
        assert_eq!(after.left - before.left, c.partitions, "{what}: {after:?}");
        let envelopes: Vec<PathBuf> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| p.to_string_lossy().ends_with(".z"))
            .collect();
        assert_eq!(
            envelopes.len() as u64,
            c.partitions,
            "{what}: an envelope each"
        );
        for z in &envelopes {
            let len = common::store_len(z) as usize;
            let cached = cached_pages(z, 0, len);
            assert!(
                cached * 4 <= len.div_ceil(4096),
                "{what}: {}: {cached} of its {} pages in the page cache: drops again {}, short {}",
                z.display(),
                len.div_ceil(4096),
                c.drops_again,
                c.drops_short
            );
        }
        assert_eq!(c.drops_short, 0, "{what}: a held drop met its bound: {c:?}");
        if seam == Seam::Skipped {
            // The seam's premise: the drop it held back came, was found
            // short and was asked again.
            use std::sync::atomic::Ordering::Acquire;
            assert_eq!(inject.drop_skips.load(Acquire), 0, "{what}: no drop came");
            assert!(
                c.drops_again >= 1,
                "{what}: the skipped drop not asked again: {c:?}"
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Under a cipher the builds ahead start past a percent of the store's
/// own cache of plaintext as well (`Options::zpages_land_cache_pct`): a
/// store whose populations are nowhere near the percent of the
/// controller's budget, and whose partitions' files come to more than the
/// percent of its cache's, builds their form files ahead. With the percent at zero
/// it builds none, the controller's budget being the only line; and with
/// a cache the store is a small part of it builds none either, the
/// option on. The records a build reads back are the kernel's to answer
/// for where the store's cache has given them up, so none is cold here.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn builds_ahead_under_a_cipher_start_past_the_percent_of_the_stores_own_cache() {
    for (pct, cache, builds) in [
        (25, 1u64 << 20, true),
        (0, 1 << 20, false),
        (25, 1 << 30, false),
    ] {
        let what = format!("past {pct} percent of a cache of {} MiB", cache >> 20);
        let (dir, db, _model, _inject) = auto_store_loaded(
            &format!("auto-ahead-cipher-by-cache-{pct}-{}", cache >> 20),
            1 << 40,
            0.0,
            FAULT_40US,
            |o| {
                o.encryption = supdb::Encryption::Cipher(
                    supdb::StoreCipher::new(common::Gcm::new(&[0x5b; 32]), common::Gcm::new)
                        .cache_bytes(cache),
                );
                o.zpages_under_cipher = true;
                o.zpages_land_pct = 50;
                o.zpages_land_cache_pct = pct;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
            |db| ordered_load(db, 20_000, 0x4AA),
        );
        let c = db.zpage_counts();
        assert!(c.partitions >= 3, "{what}: {c:?}");
        // The store is several times the small cache and a small part of
        // the large one, by the populations alone.
        let raw = c.model_hash_bytes + c.model_record_bytes;
        assert_eq!(raw > cache, cache == 1 << 20, "{what}: {raw} of raw form");
        assert_eq!(
            db.cipher_counts().expect("under a cipher").cache.budget,
            cache,
            "{what}"
        );
        if builds {
            assert!(
                tick_until_built(&db, |c| c.prebuilt >= c.partitions),
                "{what}: built ahead: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(
                (c.phase, c.attached),
                (0, 0),
                "{what}: nothing bought: {c:?}"
            );
        } else {
            wait_steps(&db, 30);
            let c = db.zpage_counts();
            assert_eq!(
                (c.build_starts, c.prebuilt),
                (0, 0),
                "{what}: nothing built ahead: {c:?}"
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A build started on the builder's thread is taken in once whatever comes
/// of it, and counted so (`ZCounts::build_collected`): builds ahead of
/// partitions under the floor each decline, which the counts of the
/// outcomes that leave a file never see, and the waits' one definition of a
/// build in flight (`building`) reads none in flight once every decline is
/// collected, where a sum of the outcomes' counts reads each of them in
/// flight for the store's life.
#[cfg(target_os = "linux")]
#[test]
fn a_build_ahead_that_declines_is_collected_and_no_build_is_in_flight_after_it() {
    let (dir, db, _model, inject, raw) = land_store_with("auto-ahead-declined", 50, |o| {
        o.partition_bytes = Some(400 << 10);
        o.zpages_min_bytes = 1 << 40;
    });
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until(&db, 200, |c| c.declined_small >= c.partitions
            && c.build_starts == c.build_collected),
        "declined ahead: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert!(c.partitions >= 3, "{c:?}");
    assert_eq!(
        (c.build_starts, c.build_collected, c.builds, c.prebuilt),
        (c.partitions, c.partitions, 0, 0),
        "each partition's build ahead started, declined and collected once: {c:?}"
    );
    assert!(!building(&c), "nothing in flight: {c:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The controller's reading waits for the last build ahead: past its budget
/// a store's controller wants a sample while its builds ahead go on, and at
/// the tick that takes one build ahead in the next one takes the builder
/// before the sample is asked for, so no reading starts between two builds
/// ahead -- neither the fill sample, which the files on disk do not yet
/// cover the keys for, nor one from the files. Once the last build ahead
/// is in the reading is taken, and from the form files on disk, which by
/// then cover the store (`Maint::z_reading_from_files`).
#[cfg(target_os = "linux")]
#[test]
fn the_sample_waits_for_the_last_build_ahead() {
    let (dir, db, _model, inject, raw) = land_store_with("auto-sample-after-ahead", 50, |o| {
        // One builder, so that the builds ahead run one after another and
        // every turn that takes one in starts the next.
        o.zpages_ahead_builders = 1;
        o.partition_bytes = Some(400 << 10);
        // The sample's wait for a build ahead, which a store whose
        // resident and in-flight partitions count as covered never makes,
        // and the build ahead started before the sample, which a
        // controller suspecting at the crossing does not give it time for.
        o.zpages_cover_resident = false;
        o.zpages_suspect_at_crossing = false;
    });
    let reading = |c: &supdb::db::ZCounts| c.samples + c.sample_from_files;
    // Past the whole budget the builds ahead run, and the model calls for
    // the controller's sample: the first build ahead is held at its rename
    // until the controller is past FITS, so the sample is wanted while
    // builds ahead are still due, and the hold is then lifted.
    db.hold_zpage_rename(true);
    inject.set_budget(raw / 2);
    assert!(
        tick_until(&db, 400, |c| c.phase >= 1 && c.build_starts >= 1),
        "past FITS with a build ahead in flight: {:?}",
        db.zpage_counts()
    );
    common::wait_for("the build reaching its hold", || db.zpage_build_waiting());
    wait_steps(&db, 3);
    assert_eq!(
        reading(&db.zpage_counts()),
        0,
        "a reading beside a build ahead in flight"
    );
    // The next build ahead held at its start and the first let go: the
    // turn that takes the first in chooses between the sample and the next
    // build, and the choice is read with the next one held, since read at
    // the next tick it is read after however many builds the chain ran
    // meanwhile.
    db.hold_zpage_build(true);
    db.hold_zpage_rename(false);
    assert!(
        tick_until(&db, 400, |c| c.build_collected >= 1 && c.build_starts >= 2),
        "the first build ahead in, the next started: {:?}",
        db.zpage_counts()
    );
    common::wait_for("the next build reaching its hold", || {
        db.zpage_build_waiting()
    });
    let f = db.zpage_counts();
    assert!(f.partitions >= 3, "{f:?}");
    let left = f.partitions - (f.prebuilt + f.ahead_cold).min(f.partitions);
    assert!(left > 0, "builds ahead still due: {f:?}");
    assert_eq!(
        (f.samples, f.sample_from_files),
        (0, 0),
        "a reading between builds ahead: {f:?}"
    );
    // The rest of the builds ahead let go: the reading waits for the last.
    db.hold_zpage_build(false);
    assert!(
        tick_until(&db, 400, |c| reading(c) > 0),
        "no reading: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert!(
        c.prebuilt + c.ahead_cold >= c.partitions,
        "the reading after the last build ahead: {c:?}"
    );
    assert!(
        c.samples == 0 && c.sample_from_files > 0,
        "the reading from the files the builds ahead left: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The builds ahead at landing wait while scans are near
/// (`Options::zpages_land_scans_far`): a store scanned, its raw
/// populations past the percent of its budget, builds nothing ahead, and
/// builds ahead as before with the option off; and once the writer's seals
/// have taken two stores' worth of writes since the scan, the store is far
/// from scans and the builds ahead start. The writes go inside the store's
/// range, so they seal through the writer's table and not a direct run,
/// which is where a seal reads the scans around it.
#[cfg(target_os = "linux")]
#[test]
fn builds_ahead_at_landing_wait_while_scans_are_around() {
    for far in [true, false] {
        let (dir, mut db, model, inject, raw) =
            land_store_with(&format!("auto-land-scans-{far}"), 50, |o| {
                o.zpages_land_scans_far = far;
                // The builds ahead at landing alone, so that a merge's
                // outputs have no file but theirs
                // (`Options::zpages_build_at_finish`).
                o.zpages_build_at_finish = false;
            });
        let mut seen = 0usize;
        db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, 10);
        inject.set_budget(raw * 3 / 2);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        if far {
            assert!(
                !tick_until(&db, 40, |c| c.build_starts > 0),
                "built ahead beside the scans: {:?}",
                db.zpage_counts()
            );
            assert!(form_files(&dir).is_empty(), "nothing ahead near scans");
            // Every key written again, newest first and twice over, sealed,
            // and then one more seal: that one finds two stores' worth of
            // writes since the scan. Below the store's greatest, so through
            // the writer's table and its seal.
            for round in 0..3u8 {
                for k in keys.iter().rev() {
                    db.append(k, &[b'a' + round]);
                }
                db.commit().unwrap();
                db.flush().unwrap();
            }
            db.append(&keys[0], b"last");
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            assert!(
                tick_until(&db, 200, |c| c.build_starts > 0),
                "nothing built ahead far from the scans: {:?}",
                db.zpage_counts()
            );
        } else {
            assert!(
                tick_until(&db, 200, |c| c.build_starts > 0),
                "nothing built ahead with the option off: {:?}",
                db.zpage_counts()
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Past the selector's line the builds ahead at landing still wait beside
/// scans: a store scanned and never point-read, its raw populations past
/// its budget, builds nothing ahead beside the scans, the first reading
/// stands, and nothing installs.
#[cfg(target_os = "linux")]
#[test]
fn builds_ahead_wait_beside_scans_past_the_line() {
    {
        let what = "ahead past scans false".to_string();
        let (dir, db, model, inject, raw) = land_store_with("auto-ahead-scans-false", 50, |o| {
            o.partition_bytes = Some(400 << 10);
        });
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let mut seen = 0usize;
        db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, 10);
        // Well past the line: the budget at half the raw populations, and
        // the decode priced through the seam, so the line to enter is not
        // the build profile's to draw.
        inject.set_decode_cost(std::time::Duration::from_micros(1));
        inject.set_budget(raw / 2);
        assert!(
            !tick_until(&db, 60, |c| c.build_starts > 0),
            "{what}: built ahead beside the scans: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert_eq!(
            (c.sel_installs, c.prebuilt),
            (0, 0),
            "{what}: the first reading stands: {c:?}"
        );
        let r = db.reader().unwrap();
        check(&r, &model, &keys, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A merge's outputs are given their form files as each is finished
/// (`Options::zpages_build_at_finish`): a store under the controller past
/// its budget, every key written again and the pieces merged, has a form
/// file beside every output once the builds the merge started have ended,
/// at most the builders' count of them at once -- with the builds held at
/// their start, a merge of more outputs than builders waits for a slot and
/// does not land -- and the tick after the last build has the selector's
/// reading refreshed against the files, so the attach follows without the
/// rent and with no landing after; without the option the merge lands with
/// no file and builds nothing at its outputs' finish.
#[cfg(target_os = "linux")]
#[test]
fn a_merges_outputs_have_their_form_files_when_it_lands() {
    // Eight builders: every output's build starts, the merges land with
    // them parked, and the install follows the builds' landing alone;
    // two: an output waits for a slot, which is the cap, and its merge
    // with it.
    for (on, builders) in [(true, 8usize), (true, 2), (false, 2)] {
        let what = format!("build at finish {on}, {builders} builders");
        let (dir, mut db, mut model, inject, raw) =
            land_store_with(&format!("auto-finish-{on}-{builders}"), 50, |o| {
                o.zpages_build_at_finish = on;
                o.zpages_ahead_builders = builders;
                // Three partitions, so that one merge's outputs cover the
                // keys the attach needs.
                o.partition_bytes = Some(1 << 20);
                // A merge at the first piece's landing, planned by the
                // segment work: a flush would join the merge, and the merge
                // waits for its builds, which the test holds.
                o.l0_trigger = 1;
            });
        // Past the line, the decode priced through the seam; scanned, so
        // that the builds ahead at landing would wait for the scans.
        let mut seen = 0usize;
        db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, 10);
        inject.set_decode_cost(std::time::Duration::from_micros(1));
        inject.set_budget(raw / 2);
        wait_steps(&db, 2);
        let partitions = db.zpage_counts().partitions;
        assert!(partitions == 3, "{what}: {:?}", db.zpage_counts());
        // The builds held at their start: the merge's outputs finish, their
        // builds park, and the merge waits for them before it lands. Every
        // key written again and sealed, the merge the landing plans.
        db.hold_zpage_build(true);
        let landed = db.seal_waits().merges;
        // Values of the suite's size, so the rewrite leaves the store's
        // footprint, and the line, where they were.
        let mut rng = Rng(0x5EED);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        for chunk in keys.chunks(250) {
            for k in chunk {
                let v = suite_value(&mut rng);
                db.put(k, &v);
                model.insert(k.clone(), vec![v]);
            }
            db.commit().unwrap();
        }
        let before = db.seal_waits().merges;
        db.seal().unwrap();
        wait_for_merge(&db, before);
        if on {
            common::wait_for("builds at the outputs' finish, at their hold", || {
                db.zpage_build_waiting() && db.zpage_counts().finish_live >= 1
            });
            // As far as the merges go with the builds parked, by their
            // counts and not by how long a merge takes: with a slot for
            // every output they land, their files to come, and a turn of
            // the segment work starts no other; with two slots an output
            // waits for one, and its merge with it. In a build that runs
            // slower a merge was still at work after the ticks below.
            // Between two merges that land one after the other none is in
            // flight either, so with a slot for every output each
            // partition's build is waited for at its hold too.
            let waits = builders == 2;
            let far = || {
                let c = db.zpage_counts();
                (
                    db.seal_waits().merges,
                    db.stats().merges_in_flight >= 1,
                    c.finish_live,
                )
            };
            common::wait_for("the merges as far as the builds' hold lets them", || {
                let at = far();
                at.0 > landed && at.1 == waits && (waits || at.2 >= partitions) && {
                    wait_steps(&db, 1);
                    far() == at
                }
            });
            // Twenty ticks more change nothing of it, and install nothing.
            wait_steps(&db, 20);
            let c = db.zpage_counts();
            assert_eq!(
                (
                    db.seal_waits().merges > landed,
                    db.stats().merges_in_flight >= 1,
                    c.finish_builds,
                    c.sel_installs
                ),
                (true, waits, 0, 0),
                "{what}: the merges against their builds' slots: {c:?}"
            );
            assert!(
                c.finish_live >= 1
                    && c.finish_live <= builders as u64
                    && c.finish_starts <= builders as u64,
                "{what}: at most the builders' count at once: {c:?}"
            );
            // The refresh's premise: no sample in flight once the builds
            // end. A sample the landing asked for, still on its thread of
            // the idle class when they end, is taken in after them and
            // finds every file on disk: a reading at the partitions'
            // generation, which no refresh replaces, and the selector
            // installs from it. Two mechanisms reach the install; this test
            // is of the refresh, so the sample is taken in first, ticked
            // for since only a tick takes it in.
            common::wait_for_with(
                || {
                    let c = db.zpage_counts();
                    c.samples_collected >= c.samples || {
                        wait_steps(&db, 1);
                        false
                    }
                },
                || {
                    format!(
                        "{what}: the sample in flight taken in: {:?}",
                        db.zpage_counts()
                    )
                },
            );
            let samples = db.zpage_counts().samples;
            db.hold_zpage_build(false);
            common::wait_for("the builds at the outputs' finish to end", || {
                db.zpage_counts().finish_live == 0 && db.stats().merges_in_flight == 0
            });
            db.settle().unwrap();
            // Every live partition has its file, built at its output's
            // finish and nowhere else: the builds ahead at landing are held
            // by the scans. A build whose output the next merge of the chain
            // retired first finds no file to build from, and counts failed.
            let c = db.zpage_counts();
            assert!(
                c.finish_builds >= c.partitions && c.finish_live == 0 && c.build_starts == 0,
                "{what}: every output built at its finish: {c:?}"
            );
            // Each synced by its build: before its name, or where the files
            // ride the data file's sync once named, the raw pages dropped
            // behind the form (`Options::z_build_syncs`).
            assert_eq!(
                c.build_synced, c.builds,
                "{what}: every build's file synced: {c:?}"
            );
            assert!(
                form_files(&dir).len() as u64 >= c.partitions,
                "{what}: a file beside every partition: {:?}",
                form_files(&dir)
            );
            // No landing since the builds ended: the tick after them asked
            // for the reading the attach follows.
            let landed_now = db.seal_waits().merges;
            assert!(
                tick_until(&db, 400, |c| c.sel_installs >= 1),
                "{what}: the attach did not follow the files: {:?}",
                db.zpage_counts()
            );
            assert_eq!(
                db.seal_waits().merges,
                landed_now,
                "{what}: the install followed the files, not a landing"
            );
            // The attach's reading came from a refresh against the files on
            // disk, which no landing asked for: a reading is of the
            // partitions at a generation, and the builds' end changes none.
            let c = db.zpage_counts();
            assert_eq!(
                c.samples, samples,
                "{what}: no sample since the builds were let go: {c:?}"
            );
            assert!(
                c.sample_refreshed >= 1,
                "{what}: the reading refreshed against the files: {c:?}"
            );
        } else {
            db.hold_zpage_build(false);
            db.settle().unwrap();
            let c = db.zpage_counts();
            assert_eq!(
                (c.finish_starts, c.finish_builds, c.finish_live),
                (0, 0, 0),
                "{what}: nothing built at the outputs' finish: {c:?}"
            );
            assert!(
                form_files(&dir).is_empty(),
                "{what}: no file at the landing: {:?}",
                form_files(&dir)
            );
        }
        let r = db.reader().unwrap();
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&r, &model, &keys, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A merge that waits for a slot to build its finished output's form file
/// in (`Options::zpages_build_at_finish`) holds nothing of the store's
/// cache while it waits (`MergeRest::unheld`), as it holds nothing while
/// it writes the output's envelope just before: the builds it waits for
/// read through the cache and breathe at their rests until the evictor
/// gives back, and the evictor waits for every hold. Under the merge's
/// hold the three waited on each other, the cache stopped giving back,
/// and at ten million keys under 1.25 GiB the full rewrite's merges were
/// killed under the bound in four sweeps of five once their asks covered
/// their directories and they finished their outputs faster.
///
/// One builder and its build held at its start, so that a merge of more
/// outputs than one finishes its first, starts that build in the one slot
/// and waits at the next for it; a handle then reads several times the
/// cache, which has to give back what the handle read past its budget
/// while the merge waits. Its hold left standing, it gives back nothing.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_merge_waiting_for_a_build_slot_holds_nothing_of_a_ciphers_cache() {
    let cache: u64 = 256 << 10;
    let (dir, mut db, mut model, inject, raw) =
        land_store_with("auto-finish-slot-cipher", 50, |o| {
            o.encryption = supdb::Encryption::Cipher(
                supdb::StoreCipher::new(common::Gcm::new(&[0x6b; 32]), common::Gcm::new)
                    .cache_bytes(cache),
            );
            o.zpages_under_cipher = true;
            o.zpages_build_at_finish = true;
            o.zpages_ahead_builders = 1;
            o.partition_bytes = Some(1 << 20);
            o.l0_trigger = 1;
            // The builds ahead at landing by the controller's budget alone:
            // a cache this small is past their line under a cipher from the
            // load on (`Options::zpages_land_cache_pct`).
            o.zpages_land_cache_pct = 0;
        });
    let mut seen = 0usize;
    db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
    assert_eq!(seen, 10);
    inject.set_decode_cost(std::time::Duration::from_micros(1));
    inject.set_budget(raw / 2);
    wait_steps(&db, 2);
    assert!(db.zpage_counts().partitions >= 3, "{:?}", db.zpage_counts());
    db.hold_zpage_build(true);
    let mut rng = Rng(0x51D7);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for chunk in keys.chunks(250) {
        for k in chunk {
            let v = suite_value(&mut rng);
            db.put(k, &v);
            model.insert(k.clone(), vec![v]);
        }
        db.commit().unwrap();
    }
    let before = db.seal_waits().merges;
    db.seal().unwrap();
    wait_for_merge(&db, before);
    common::wait_for(
        "a build at its hold and a merge waiting for the slot",
        || {
            let c = db.zpage_counts();
            db.zpage_build_waiting() && c.finish_live == 1 && c.finish_waits >= 1
        },
    );
    let pager = |db: &Db| db.cipher_counts().expect("a store under a cipher").cache;
    let first = pager(&db);
    // A handle reads the store through the cache, a few times over: by its
    // keys, which a point read takes to the segments' files, where a scan
    // may be answered by the block copies in the process's memory.
    let r = db.reader().unwrap();
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut passes = 0;
    while (pager(&db).fills - first.fills) * 4080 < 6 * cache && passes < 8 {
        for k in &keys {
            r.read_all(k, vf(&mut |_| {})).unwrap();
        }
        passes += 1;
    }
    // A few times the cache at the least: a cache that gives nothing back
    // fills each chunk once and no more, which stops the loop above short
    // of its six and is the failure the assertion after this one names.
    let read = (pager(&db).fills - first.fills) * 4080;
    assert!(
        read >= 3 * cache,
        "the handle read {read} bytes through the cache, which is no test of it"
    );
    // The merge waits still, and the cache has given back what the handle
    // read past the budget, or does so now.
    let gave = |db: &Db| pager(db).evicted_bytes - first.evicted_bytes;
    // Waited for by the count, and the build's hold lifted whatever the
    // wait finds, before anything is asserted.
    let given = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        common::wait_for_with(
            || gave(&db) >= read - 2 * cache,
            || {
                format!(
                    "the cache gave back {} bytes of the {read} a handle read while a merge \
                     waited for a build's slot: {:?}",
                    gave(&db),
                    pager(&db)
                )
            },
        )
    }));
    let (gave, c, z) = (gave(&db), pager(&db), db.zpage_counts());
    let waiting = z.finish_live == 1 && db.stats().merges_in_flight >= 1;
    db.hold_zpage_build(false);
    assert!(waiting, "the merge stopped waiting for its slot: {z:?}");
    if let Err(e) = given {
        std::panic::resume_unwind(e);
    }
    assert!(
        gave >= read - 2 * cache,
        "the cache gave back {gave} bytes of the {read} a handle read while a merge waited for \
         a build's slot: {c:?}"
    );
    common::wait_for("the builds at the outputs' finish to end", || {
        db.zpage_counts().finish_live == 0 && db.stats().merges_in_flight == 0
    });
    db.settle().unwrap();
    check(&r, &model, &keys, "after the merge waited for its slot");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// An output being built at its merge's finish is a build in flight
/// (`Options::zpages_build_at_finish`): the builds ahead at landing, run
/// beside scans so they would take the landing's outputs, start on none of
/// them while their builds are parked, and every output's file comes from
/// its finish alone.
#[cfg(target_os = "linux")]
#[test]
fn an_output_being_built_at_its_finish_is_not_built_ahead_again() {
    let what = "built at finish, ahead beside scans";
    let (dir, mut db, mut model, inject, raw) = land_store_with("auto-finish-ahead", 50, |o| {
        o.zpages_build_at_finish = true;
        o.zpages_ahead_builders = 8;
        o.zpages_land_scans_far = false;
        o.partition_bytes = Some(1 << 20);
        o.l0_trigger = 1;
    });
    let mut seen = 0usize;
    db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
    assert_eq!(seen, 10);
    inject.set_decode_cost(std::time::Duration::from_micros(1));
    inject.set_budget(raw / 2);
    // Past the line the builds ahead build the load's partitions, which
    // no merge finished; every one on disk before the rewrite. Collected,
    // whichever way: the controller buys by attach once the files on disk
    // and the build in flight cover the keys, and a build collected after
    // that is installed and not left dormant, so a wait for three dormant
    // files lost to the purchase whenever the third build was slow -- seven
    // runs of sixteen beside two other builds on four cores, at the commit
    // before this as at this one, and none alone.
    let partitions = db.zpage_counts().partitions;
    assert!(partitions == 3, "{what}: {:?}", db.zpage_counts());
    assert!(
        tick_until_built(&db, |c| c.build_collected >= partitions
            && c.build_starts >= partitions
            && c.builds >= partitions),
        "{what}: the load's partitions not built ahead: {:?}",
        db.zpage_counts()
    );
    assert!(
        form_files(&dir).len() as u64 >= partitions,
        "{what}: a file beside every partition before the rewrite: {:?}",
        form_files(&dir)
    );
    common::wait_for("the builds ahead to end", || !db.zpage_build_waiting());
    let starts = db.zpage_counts().build_starts;
    db.hold_zpage_build(true);
    let mut rng = Rng(0x5EED);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for chunk in keys.chunks(250) {
        for k in chunk {
            let v = suite_value(&mut rng);
            db.put(k, &v);
            model.insert(k.clone(), vec![v]);
        }
        db.commit().unwrap();
    }
    let before = db.seal_waits().merges;
    db.seal().unwrap();
    wait_for_merge(&db, before);
    common::wait_for("builds at the outputs' finish, at their hold", || {
        db.zpage_build_waiting() && db.zpage_counts().finish_live >= 1
    });
    // Twenty ticks with the outputs' builds parked and the merge landed:
    // the builds ahead, free to run beside the scans, take none of them.
    wait_steps(&db, 20);
    let c = db.zpage_counts();
    assert_eq!(
        (c.build_starts, c.finish_builds),
        (starts, 0),
        "{what}: a build ahead started on an output being built at its finish: {c:?}"
    );
    db.hold_zpage_build(false);
    common::wait_for("the builds at the outputs' finish to end", || {
        db.zpage_counts().finish_live == 0 && db.stats().merges_in_flight == 0
    });
    db.settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.finish_builds >= partitions && c.build_starts == starts,
        "{what}: every output built at its finish and nowhere else: {c:?}"
    );
    assert!(
        form_files(&dir).len() as u64 >= c.partitions,
        "{what}: a file beside every partition: {:?}",
        form_files(&dir)
    );
    let r = db.reader().unwrap();
    check(&r, &model, &keys, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The look at landing asks the kernel of the record region and of
/// nothing beside it (`Seg::records_resident`): with every partition's
/// records in the page cache and its record directory out of it, the
/// store is built ahead whole below the selector's line, where a look at
/// the directory would leave every partition cold. Quiet as the cold
/// case below, and the sample left to wait for the builds, so that
/// nothing reads a partition's directory back before its look.
#[cfg(target_os = "linux")]
#[test]
fn builds_ahead_at_landing_read_the_records_residency_and_not_the_directorys() {
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;
    let (dir, db, model, inject, raw) = land_store_with("auto-land-recs-warm", 50, |o| {
        o.zpages_suspect_at_crossing = false;
        o.zpages_attach_eager = false;
        o.zpages_cover_resident = false;
    });
    let pars: Vec<PathBuf> = common::store_paths(&dir)
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("par-") && n.ends_with(".sup"))
        })
        .collect();
    assert!(!pars.is_empty(), "partitions: {pars:?}");
    let page = 4096usize;
    let share = |f: &Path, (at, len): (usize, usize)| {
        let (a, b) = (at / page * page, (at + len).div_ceil(page) * page);
        cached_pages(f, a, b - a) as f64 / ((b - a) / page) as f64
    };
    for f in &pars {
        let r = regions_of(f);
        unmap_pages(f);
        evict(f);
        let file = std::fs::File::open(f).unwrap();
        // SAFETY: a hint about a file this test holds open: the reads
        // below bring in the pages they ask for and no readahead past them.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM) };
        let mut buf = vec![0u8; r.rec.1];
        file.read_exact_at(&mut buf, r.rec.0 as u64).unwrap();
        let (recs, dirs) = (share(f, r.rec), share(f, r.dir));
        assert!(
            recs >= 0.9 && dirs < 0.5,
            "{}: records {recs:.2} and directory {dirs:.2} in the cache",
            f.display()
        );
    }
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until(&db, 200, |c| c.prebuilt >= c.partitions),
        "built ahead from the resident records: {:?}",
        db.zpage_counts()
    );
    assert_eq!(db.zpage_counts().ahead_cold, 0, "none found cold");
    let keys: Vec<Vec<u8>> = model.keys().step_by(97).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &keys, "raw beside the files built ahead");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The hook that names the premise (`common::witness_here`), held to firing: a
/// failure on a thread whose witness's pages were put out of the cache is
/// named, and one on a thread whose witness is whole is not.
#[cfg(target_os = "linux")]
#[test]
fn a_failure_with_its_witness_gone_names_the_premise() {
    for gone in [true, false] {
        let dir = scratch(&format!("witness-hook-{gone}"));
        let named = common::with_witness_here(|w| {
            if gone {
                w.evict();
                assert_eq!(w.cached_quietly(), Some(0), "the witness put out");
            } else {
                w.holds("the witness of the arm that keeps it");
            }
            w.named.clone()
        });
        let failed = std::panic::catch_unwind(|| panic!("a failure this test makes"));
        assert!(failed.is_err());
        assert_eq!(
            named.load(std::sync::atomic::Ordering::Relaxed),
            gone,
            "gone {gone}: the premise named where the witness was gone, and only there"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The builds ahead at landing (`Options::zpages_land_pct`): a store whose
/// raw populations pass the percent of its budget and stay under the whole
/// of it builds every partition's form file ahead, dormant, while the
/// controller stays in FITS and every read is the raw form's -- what the
/// builds ahead after the load never did for it -- and leaves the page cache to the raw form, the
/// records the builds read cached and the files they wrote not; under a
/// percent above where the store stands it builds
/// nothing; with its records read out of the page cache it builds
/// nothing, counts each partition cold once, and looks at none of them
/// again when they read resident -- until the store passes the selector's
/// line, past which it builds them from the device; and past it the builds drop
/// the records behind them, and the look that finds the store past it
/// first swaps the records of the partitions built ahead under it for
/// their files.
#[cfg(target_os = "linux")]
#[test]
fn builds_ahead_at_landing_start_past_the_percent_and_only_from_resident_records() {
    let witness = Witness::new("auto-land");
    // Past half, under the whole: the populations are two thirds of it.
    let (dir, db, model, inject, raw) = land_store("auto-land", 50);
    inject.set_budget(raw * 3 / 2);
    let done = tick_until(&db, 200, |c| c.prebuilt >= c.partitions);
    witness.holds("built ahead from the resident records");
    assert!(done, "built ahead: {:?}", db.zpage_counts());
    let c = db.zpage_counts();
    assert_eq!(
        (c.phase, c.gate, c.prebuilt, c.build_starts, c.ahead_cold),
        (0, 0, c.partitions, c.partitions, 0),
        "FITS, one build each ahead: {c:?}"
    );
    assert_eq!(
        (c.form_files, c.attached, c.reads),
        (0, 0, 0),
        "dormant: {c:?}"
    );
    assert_eq!(form_files(&dir).len() as u64, c.partitions, "on disk");
    // The cache as the raw form that serves wants it, by the kernel's
    // reading: the files built ahead under the budget hold none of it, and
    // the partitions' records the builds read are still there.
    #[cfg(target_os = "linux")]
    {
        let page = 4096usize;
        let files: Vec<(PathBuf, usize)> = form_files(&dir)
            .into_iter()
            .map(|f| {
                let len = common::store_len(&f) as usize;
                let cached = cached_pages(&f, 0, len);
                (f, cached)
            })
            .collect();
        let parts: Vec<(PathBuf, usize, usize)> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("par-") && n.ends_with(".sup"))
            })
            .map(|f| {
                let len = common::store_len(&f) as usize;
                let cached = cached_pages(&f, 0, len);
                (f, cached, len.div_ceil(page))
            })
            .collect();
        witness.holds("the records kept and the files dropped");
        for (f, cached) in files {
            assert_eq!(cached, 0, "{} left cached", f.display());
        }
        assert!(!parts.is_empty());
        for (f, cached, pages) in parts {
            assert!(
                cached * 2 >= pages,
                "{}: {cached} of {pages} pages cached",
                f.display(),
            );
        }
    }
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &some, "raw beside the files built ahead");
    assert_eq!(db.zpage_counts().reads, 0, "nothing through the form");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // The same budget under a percent above where the store stands.
    let (dir, db, _model, inject, raw) = land_store("auto-land-under", 80);
    inject.set_budget(raw * 3 / 2);
    assert!(
        !tick_until(&db, 40, |c| c.build_starts > 0),
        "{:?}",
        db.zpage_counts()
    );
    assert!(form_files(&dir).is_empty(), "nothing ahead under the line");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // Past the line with the records out of the page cache: each partition
    // looked at once and left; resident again, none looked at again.
    // The selector's own buy at the crossing is off, as for the crossing
    // below: suspected there, it buys on the prediction a step later and
    // takes over the build ahead in flight as its own, and the build is
    // counted the selector's and not built ahead.
    let quiet = |o: &mut Options| {
        o.zpages_suspect_at_crossing = false;
        o.zpages_attach_eager = false;
    };
    let (dir, db, _model, inject, raw) = land_store_with("auto-land-cold", 50, quiet);
    inject.set_records_resident(0.0);
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until(&db, 40, |c| c.ahead_cold >= c.partitions),
        "{:?}",
        db.zpage_counts()
    );
    inject.set_records_resident(1.0);
    wait_steps(&db, 30);
    let c = db.zpage_counts();
    assert_eq!(
        (c.ahead_cold, c.prebuilt, c.build_starts),
        (c.partitions, 0, 0),
        "cold once, never built ahead: {c:?}"
    );
    assert!(form_files(&dir).is_empty(), "nothing ahead from the device");
    // Past the selector's line the bet is the controller's to win, and the
    // partitions found cold are built ahead from the device after all
    // (`Options::zpages_land_cold_past`); with the option off they stay
    // the controller's.
    inject.set_budget(raw * 2 / 3);
    assert!(
        tick_until(&db, 200, |c| c.prebuilt >= c.partitions),
        "cold past the line, built ahead: {:?}",
        db.zpage_counts()
    );
    assert_eq!(form_files(&dir).len() as u64, db.zpage_counts().partitions);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let (dir, db, _model, inject, raw) = land_store_with("auto-land-cold-skip", 50, |o| {
        quiet(o);
        o.zpages_land_cold_past = false
    });
    inject.set_records_resident(0.0);
    inject.set_budget(raw * 2 / 3);
    assert!(
        tick_until(&db, 40, |c| c.ahead_cold >= c.partitions),
        "{:?}",
        db.zpage_counts()
    );
    wait_steps(&db, 20);
    let c = db.zpage_counts();
    assert_eq!(
        (c.prebuilt, c.build_starts),
        (0, 0),
        "the bar past the line too: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // Past the whole budget the raw form cannot be held, and the builds
    // ahead drop the records behind them as a bought build does, so the
    // records of the partitions still to land keep the cache. Nothing is
    // bought without the group's refaults, so every read stays raw.
    #[cfg(target_os = "linux")]
    {
        let what = "drop past true".to_string();
        let (dir, db, model, inject, raw) = land_store_with("auto-land-past-true", 50, |o| {
            // The sample waits for the builds ahead, so that its fills
            // and their readahead take nothing of the records back
            // while the cache is read.
            o.zpages_cover_resident = false;
            o.zpages_suspect_at_crossing = false;
        });
        inject.set_budget(raw * 2 / 3);
        let done = tick_until_built(&db, |c| c.prebuilt >= c.partitions);
        witness.holds(&format!("{what}: built ahead"));
        assert!(done, "{what}: built ahead: {:?}", db.zpage_counts());
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.sel_installs,
                c.attached,
                c.reads,
                c.ahead_cold,
                c.build_synced
            ),
            (0, 0, 0, 0, c.builds),
            "{what}: dormant, none cold, and each file synced, before its name or, where it \
             rides the data file's sync, once named, the raw pages dropped behind the form: \
             {c:?}"
        );
        let page = 4096usize;
        let (mut cached, mut pages) = (0usize, 0usize);
        for f in common::store_paths(&dir) {
            let is_par = f
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("par-") && n.ends_with(".sup"));
            if is_par {
                let len = common::store_len(&f) as usize;
                cached += cached_pages(&f, 0, len);
                pages += len.div_ceil(page);
            }
        }
        assert!(pages > 0, "{what}");
        witness.holds(&what);
        assert!(
            cached * 4 < pages,
            "{what}: {cached} of {pages} record pages left cached"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &some, &format!("{what}: raw after the drop"));
        assert_eq!(
            db.zpage_counts().reads,
            0,
            "{what}: nothing through the form"
        );
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    // Built ahead under the budget -- the records kept, the files dropped
    // as written -- and then past the selector's line to enter: the look
    // that first finds the store past it swaps the two (`Maint::z_cross`),
    // the records dropped and the files asked back, once; nothing moves for
    // a store two percent past its budget, where the model reads two faults in a hundred reads,
    // under the line, and the raw form still holds nearly all of itself.
    #[cfg(target_os = "linux")]
    for near in [false, true] {
        let what = format!("crossing, near {near}");
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-land-cross-true-{near}"), 50, |o| {
                // The swap at the crossing before any buy: a controller
                // that suspects at the crossing buys the attach on the
                // prediction inside the steps this waits, and with the
                // reading from the files on disk it buys in the step after
                // it suspects, so no attach is bought on the prediction here.
                o.zpages_cover_resident = false;
                o.zpages_suspect_at_crossing = false;
                o.zpages_attach_eager = false;
            });
        inject.set_budget(raw * 3 / 2);
        let done = tick_until_built(&db, |c| c.prebuilt >= c.partitions);
        witness.holds(&format!("{what}: built ahead"));
        assert!(done, "{what}: built ahead: {:?}", db.zpage_counts());
        let pages_of = |pick: &dyn Fn(&str) -> bool| -> (usize, usize) {
            let (mut cached, mut pages) = (0usize, 0usize);
            for f in common::store_paths(&dir) {
                let name = f
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_owned();
                if pick(&name) {
                    let len = common::store_len(&f) as usize;
                    cached += cached_pages(&f, 0, len);
                    pages += len.div_ceil(4096);
                }
            }
            (cached, pages)
        };
        let records = |n: &str| n.starts_with("par-") && n.ends_with(".sup");
        let forms = |n: &str| n.starts_with("zpg-") && !n.ends_with(".tmp");
        let (rc, rp) = pages_of(&records);
        let (fc, fp) = pages_of(&forms);
        witness.holds(&format!("{what}: under"));
        assert!(
            rc * 2 >= rp && fc * 4 < fp,
            "{what}: under: records {rc}/{rp} forms {fc}/{fp}"
        );
        inject.set_budget(if near { raw * 98 / 100 } else { raw * 2 / 3 });
        if !near {
            let done = tick_until(&db, 200, |c| c.ahead_swapped >= c.partitions);
            witness.holds(&format!("{what}: swapped"));
            assert!(done, "{what}: swapped: {:?}", db.zpage_counts());
            // The files' pages come in behind the advice, asynchronously.
            common::wait_for_with(
                || pages_of(&forms).0 * 2 >= fp,
                || {
                    let (rc, _) = pages_of(&records);
                    let (fc, _) = pages_of(&forms);
                    format!("{what}: past: records {rc}/{rp} forms {fc}/{fp}")
                },
            );
            let (rc, _) = pages_of(&records);
            let (fc, _) = pages_of(&forms);
            witness.holds(&format!("{what}: past"));
            assert!(
                rc * 4 < rp && fc * 2 >= fp,
                "{what}: past: records {rc}/{rp} forms {fc}/{fp}"
            );
            wait_steps(&db, 10);
            assert_eq!(
                db.zpage_counts().ahead_swapped,
                db.zpage_counts().partitions,
                "{what}: once"
            );
        } else {
            wait_steps(&db, 20);
            assert_eq!(db.zpage_counts().ahead_swapped, 0, "{what}");
            let (rc, _) = pages_of(&records);
            let (fc, _) = pages_of(&forms);
            witness.holds(&format!("{what}: near"));
            assert!(
                rc * 2 >= rp && fc * 4 < fp,
                "{what}: past: records {rc}/{rp} forms {fc}/{fp}"
            );
        }
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(
            &r,
            &model,
            &some,
            &format!("{what}: raw after the crossing"),
        );
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A settle waits for the form files the store has asked the kernel for
/// and asks again for the ones the kernel left out: a store built ahead under its
/// budget and then taken past the selector's line, whose crossing drops the
/// records and asks the files back behind the call. An ask the kernel did
/// not answer is made by putting the files out of the page cache once the
/// crossing's ask has brought them: the settle finds them out, asks again
/// where its looks stall, and returns with them in, by the kernel's own
/// count. And the wait's bound, through the seam that holds its looks
/// (`ZInject::hold_asked`): with every look reading nothing resident it
/// asks again as often as it may and gives up at the looks a stall is after
/// the last, and files the budget cannot hold together it asks for no more
/// (`Case::Unfit`). A settle before any ask and a settle after the wait look at
/// nothing, and the store reads as it did throughout.
///
/// The test's own drop is advice too, and skips a page dirty, locked by a
/// read in flight or mapped: it is held to the kernel's count after it and
/// asked again where the count found the files not out, three times at the
/// most, and a first drop that is not made (`Case::Short`) is answered by
/// the drop again.
#[cfg(target_os = "linux")]
#[test]
fn a_settle_waits_for_the_form_files_the_store_asked_for() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Evicted,
        Short,
        Held,
        Unfit,
    }
    for case in [Case::Evicted, Case::Short, Case::Held, Case::Unfit] {
        let what = format!("settle joins asks, {case:?}");
        let (dir, mut db, model, inject, raw) =
            land_store_with(&format!("auto-join-asks-{case:?}"), 50, |o| {
                // The swap at the crossing before any buy, as the
                // crossing's own test has it.
                o.zpages_cover_resident = false;
                o.zpages_suspect_at_crossing = false;
                o.zpages_attach_eager = false;
            });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 200, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        // Nothing asked for yet: a settle looks at nothing.
        db.settle().unwrap();
        assert_eq!(
            db.zpage_counts().ask_joins,
            0,
            "{what}: a wait with nothing asked"
        );
        inject.set_budget(raw * 2 / 3);
        assert!(
            tick_until(&db, 200, |c| c.ahead_swapped >= c.partitions),
            "{what}: swapped: {:?}",
            db.zpage_counts()
        );
        // The crossing's own ask answered, and then the files put out: the
        // state an ask the kernel dropped leaves, made on purpose. The ask
        // waits for none of its reads: its pages stand in the cache locked
        // until each read lands, a drop of the cache passes a locked page
        // by, and the kernel's count takes a page only once it is read. Put
        // out once half the files were in, the reads still in flight landed
        // after the drop, a quarter of the files back by the check under the
        // gate's load and nearly half within a third of a second with the
        // device's reads throttled. So the ask is waited out whole first:
        // with no pressure on the cache the kernel reads every page it asked
        // for.
        common::wait_for_with(
            || {
                let (size, resident) = resident_under(&dir, "zpg-");
                resident >= size
            },
            || {
                let (size, resident) = resident_under(&dir, "zpg-");
                format!("{what}: the crossing's ask unanswered: {resident} of {size}")
            },
        );
        // Put out and held to the kernel's count, again where it fell
        // short; under `Case::Short` the first is not made, as a drop that
        // takes nothing.
        let mut drops = 0;
        let (size, out) = loop {
            drops += 1;
            if !(case == Case::Short && drops == 1) {
                for f in form_files(&dir) {
                    evict(&f);
                }
            }
            let (size, out) = resident_under(&dir, "zpg-");
            if out * 4 < size || drops == 3 {
                break (size, out);
            }
        };
        if case == Case::Short {
            assert!(drops >= 2, "{what}: the drop not made was not made again");
        }
        // Each file's pages beside the sum, so that a failure says whether
        // whole files stayed (mapped, or not among those put out) or every
        // file kept a part (reads still in flight at the drop).
        let by_file = || -> Vec<(String, usize, u64)> {
            common::store_paths(&dir)
                .into_iter()
                .filter_map(|p| {
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    let len = common::store_len(&p);
                    (name.starts_with("zpg-") && len > 0).then(|| {
                        (
                            name,
                            common::cached_pages(&p, 0, len as usize),
                            len.div_ceil(4096),
                        )
                    })
                })
                .collect()
        };
        assert!(
            size > 0 && out * 4 < size,
            "{what}: the files were not put out: {out} of {size} after {drops} drops, by file {:?}, put out {:?}",
            by_file(),
            form_files(&dir)
        );
        if matches!(case, Case::Held | Case::Unfit) {
            inject.hold_asked(100);
        }
        if case == Case::Unfit {
            inject.set_budget(size - 1);
        }
        db.settle().unwrap();
        let c = db.zpage_counts();
        let (size, resident) = resident_under(&dir, "zpg-");
        match case {
            Case::Evicted | Case::Short => {
                assert_eq!(c.ask_joins, 1, "{what}: one wait an ask: {c:?}");
                assert!(
                    c.ask_join_reasks >= 1,
                    "{what}: files left out and no ask made again: {c:?}"
                );
                assert!(
                    resident * 10 >= size * 9,
                    "{what}: the settle returned without the files: {resident} of {size}: {c:?}"
                );
            }
            Case::Held => {
                // No look found a page more: two looks and an ask again,
                // three times over, then the looks a stall is -- the first
                // look, six beside the asks, and nine before the tenth
                // stall ends the wait.
                assert_eq!(
                    (c.ask_joins, c.ask_join_reasks, c.ask_join_polls),
                    (1, 3, 16),
                    "{what}: the asks again and the stall's looks: {c:?}"
                );
            }
            Case::Unfit => {
                // More than the page cache can hold: nothing is asked for
                // again, and the wait is the looks a stall is.
                assert_eq!(
                    (c.ask_joins, c.ask_join_reasks, c.ask_join_polls),
                    (1, 0, 10),
                    "{what}: the stall's looks alone: {c:?}"
                );
            }
        }
        // Once an ask: the next settle finds nothing pending.
        db.settle().unwrap();
        assert_eq!(
            db.zpage_counts().ask_joins,
            1,
            "{what}: a second wait for one ask"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &some, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The settle after an ask waits for the form files of the partitions
/// standing then, and not for the ones the ask was for: a merge landed
/// between the two leaves none of those, and the files built for its
/// outputs, which a load has written back and dropped, are brought in with
/// the settle and not by the first scans after it, a page at a time.
#[cfg(target_os = "linux")]
#[test]
fn a_settle_brings_in_the_form_files_of_partitions_merged_since_the_ask() {
    let what = "merged since the ask";
    let (dir, mut db, mut model, inject, raw) = land_store_with("auto-join-merged", 50, |o| {
        o.zpages_cover_resident = false;
        o.zpages_suspect_at_crossing = false;
        o.zpages_attach_eager = false;
    });
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until(&db, 200, |c| c.prebuilt >= c.partitions),
        "{what}: built ahead: {:?}",
        db.zpage_counts()
    );
    inject.set_budget(raw * 2 / 3);
    assert!(
        tick_until(&db, 200, |c| c.ahead_swapped >= c.partitions),
        "{what}: swapped: {:?}",
        db.zpage_counts()
    );
    let asked = form_files(&dir);
    // A value more for every key: every partition rewritten.
    let mut rng = Rng(0x4AA);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for k in &keys {
        let v = suite_value(&mut rng);
        db.append(k, &v);
        model.get_mut(k).unwrap().push(v);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let covered = || {
        let c = db.zpage_counts();
        let files = form_files(&dir);
        files.len() as u64 == c.partitions
            && files
                .iter()
                .all(|f| f.extension().is_some_and(|e| e == "zpg") && !asked.contains(f))
    };
    assert!(
        tick_until(&db, 400, |_| covered()),
        "{what}: every partition a new one, its file built: {:?}",
        db.zpage_counts()
    );
    for f in form_files(&dir) {
        evict(&f);
    }
    let (size, out) = resident_under(&dir, "zpg-");
    assert!(size > 0 && out * 4 < size, "{what}: out: {out} of {size}");
    inject.set_budget(1 << 30);
    db.settle().unwrap();
    let c = db.zpage_counts();
    let (size, resident) = resident_under(&dir, "zpg-");
    assert!(
        c.ask_joins == 1 && resident * 10 >= size * 9,
        "{what}: the settle returned without the files: {resident} of {size}: {c:?}"
    );
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &some, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form file built ahead below the selector's line, written back as it
/// was built, is synced once it has its name, on its build's thread, so
/// that the device's flush of it is the build's and not the writer's next
/// commit's: every such build counts its sync. The files read as built.
#[cfg(target_os = "linux")]
#[test]
fn form_files_are_synced_by_their_build() {
    // As the store is kept, and in one file with the raw pages kept behind
    // the form: a build ahead drops its output, which syncs its file
    // whatever the raw pages' drop (`Options::z_build_syncs`).
    for (name, kept) in [("true", false), ("one-kept", true)] {
        let what = format!("build sync {name}");
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-land-sync-{name}"), 50, |o| {
                if kept {
                    o.one_file = true;
                    o.zpages_drop_raw = false;
                }
            });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 200, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(c.builds >= 1, "{what}: premise: built: {c:?}");
        assert_eq!(c.build_synced, c.builds, "{what}: {c:?}");
        assert_eq!(
            form_files(&dir).len() as u64,
            c.partitions,
            "{what}: on disk"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &some, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The controller's buy of a store whose form files were built ahead
/// attaches every one of them in the turn that buys, before the warms,
/// which go one a turn after. Nothing is built past the files made ahead,
/// and the reads after the install answer the model through the form.
#[cfg(target_os = "linux")]
#[test]
fn a_buy_attaches_every_form_file_built_ahead_before_any_warm() {
    {
        let what = "attach first".to_string();
        let (dir, db, model, inject, raw) = land_store_with("auto-land-attach-true", 50, |o| {
            // A store of files: the builds' order is read off the
            // files' times.
            o.one_file = false;
            o.partition_bytes = Some(160 << 10);
            // One builder ahead, whose order the files' times read:
            // two finish in whatever order their builds take.
            o.zpages_ahead_builders = 1;
            // The turn's order of attach and warm: where resident and
            // in-flight partitions count as covered, every attach goes
            // before any warm whether or not it is asked to.
            o.zpages_cover_resident = false;
            o.zpages_suspect_at_crossing = false;
            // And the builder's turn at the controller's step alone:
            // the order is read off the warms taken in by the install,
            // a job a step, and with the turn at a job's end as well
            // (`Options::zpages_drive_at_job_end`) the warms of files
            // this small are through between two steps in either
            // order, every one taken in before the install is seen.
            o.zpages_drive_at_job_end = false;
        });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 400, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let n = db.zpage_counts().partitions;
        assert!(n >= 8, "{what}: partitions enough to order: {n}");
        // Built oldest first: the files' times in the order of their ids,
        // which their names lead with.
        let mut files = form_files(&dir);
        files.sort();
        let times: Vec<std::time::SystemTime> = files
            .iter()
            .map(|f| std::fs::metadata(f).unwrap().modified().unwrap())
            .collect();
        assert!(
            times.windows(2).all(|w| w[0] <= w[1]),
            "{what}: built oldest first: {files:?} {times:?}"
        );
        // Past the whole budget and under the group's pressure: SUSPECT,
        // the sample, the attach's price, the buy.
        inject.set_budget(1 << 20);
        inject.set_refault_rate(1_000_000.0);
        inject.set_fault_cost(FAULT_1MS);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        // The install comes at nine tenths of the footprint covered
        // (`zselect::COVERED_ENOUGH`): attached one a turn, the last of
        // them may come after it.
        let c = db.zpage_counts();
        assert_eq!(
            (c.build_starts, c.prebuilt, c.ahead_recoded, c.attached),
            (n, n, 0, n),
            "{what}: attached, not built again: {c:?}"
        );
        assert!(
            c.warms + 2 < c.attached,
            "{what}: attached before the warms: {c:?}"
        );
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        check(&r, &model, &some, &what);
        assert!(db.zpage_counts().reads > 0, "{what}: through the form");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A partition whose form file is still to be built and whose raw records
/// are resident counts as covered (`Options::zpages_cover_resident`): the
/// buy attaches the files on disk and installs the form with that one
/// partition left to the raw form, where without the option the install
/// waits for its build. The largest partition's file is taken away after
/// the builds ahead, with the builds ahead held off by a scan near and the
/// controller's own build of it held at its start first, so it stays
/// without a file, a share of the footprint past the tenth the install
/// leaves out.
#[cfg(target_os = "linux")]
#[test]
fn a_partition_whose_raw_records_are_resident_counts_as_covered() {
    // The buy's price with the option and without: the builds ahead are
    // due, and build the resident partition whether the controller buys or
    // not, so with the option its build is not in the price.
    let mut prices = Vec::new();
    for cover in [true, false] {
        let what = format!("cover resident {cover}");
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-cover-res-{cover}"), 50, |o| {
                // A store of files: the test removes a form file by its
                // path.
                o.one_file = false;
                o.partition_bytes = Some(512 << 10);
                o.zpages_cover_resident = cover;
                o.zpages_ahead_builders = 1;
            });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 400, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        // The turn that took the last build ahead in, ended: `tick_until`
        // returns at the count, which that turn moves as it takes the build
        // in (`Options::zpages_drive_at_job_end`), and the turn goes on to
        // look for a partition to build ahead, reading the scans first and
        // the directory after. A look caught between the two by the scan
        // and the removal below had read no scan near and then found the
        // removed partition without a file: it built it ahead, to the hold,
        // and with no cover the sample waited behind that build through
        // all three hundred stretches and priced nothing -- once in a gate,
        // and every run with the look parked there. A tick ends only after
        // that turn has, and no look is in flight once it has ended: no job
        // is pending, and the clock is still.
        wait_steps(&db, 1);
        let n = db.zpage_counts().partitions;
        assert!(
            (3..=8).contains(&n),
            "{what}: a partition past a tenth: {n}"
        );
        // The largest file but the first partition's, so that a warm of
        // the first comes before its build in key order.
        let mut files = form_files(&dir);
        files.sort();
        let largest = files
            .into_iter()
            .skip(1)
            .max_by_key(|f| common::store_len(f))
            .unwrap();
        // The scan and the hold before the file goes: every look from here
        // on finds the partition without a file, the scan near holds the
        // builds ahead off it, and the hold is for the controller's own
        // build of it. A census step runs the same look, so the removal is
        // followed by one, and the file has to stay gone through it.
        db.scan(b"", 10, kv(&mut |_, _| {})).unwrap();
        db.hold_zpage_build(true);
        std::fs::remove_file(&largest).unwrap();
        wait_steps(&db, 1);
        inject.set_records_resident(1.0);
        inject.set_budget(1 << 20);
        inject.set_refault_rate(1_000_000.0);
        inject.set_fault_cost(FAULT_1MS);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        // The price as the sampler gave it, which the selector forgets
        // once it installs.
        let (mut compact, mut price) = (false, 0u64);
        for _ in 0..300 {
            compact = drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 1);
            price = price.max(db.zpage_counts().sel_c_build_ns);
            if compact {
                break;
            }
        }
        let c = db.zpage_counts();
        if cover {
            assert!(compact, "{what}: installed with one partition raw: {c:?}");
            assert_eq!(c.attached, n - 1, "{what}: the rest attached: {c:?}");
            // The raw partition was looked at while the build read the
            // coverage, beside form files attached for most of the store.
            let looks = c.cover_looks;
            assert!(looks > 0, "{what}: looked at while building: {c:?}");
            // The partition still to build goes before the warms of the
            // files attached: its build, held at its start, holds the
            // builder, and no warm has run.
            wait_steps(&db, 5);
            let c = db.zpage_counts();
            assert_eq!(c.warms, 0, "{what}: the build before the warms: {c:?}");
            // And not once the form is installed: the partition still has
            // no form file, and no step reads the coverage.
            assert_eq!(
                c.cover_looks, looks,
                "{what}: no look at a coverage nothing reads: {c:?}"
            );
        } else {
            assert!(!compact, "{what}: installed short of the coverage: {c:?}");
            assert_eq!(
                c.cover_looks, 0,
                "{what}: no look with the option off: {c:?}"
            );
        }
        assert!(price > 0, "{what}: priced: {c:?}");
        prices.push(price);
        db.hold_zpage_build(false);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(
        prices[0] < prices[1],
        "the resident partition's build out of the price: {prices:?}"
    );
}

/// The controller suspects at the tick the store crosses the line
/// (`Options::zpages_suspect_at_crossing`): the look the builds at landing
/// take at every tick reads the model there and one hot reading suspects,
/// where without the option the crossing a tenth of a second after a
/// reading waits for the next second's reading and the one after it.
#[cfg(target_os = "linux")]
#[test]
fn the_controller_suspects_at_the_tick_the_store_crosses_its_budget() {
    for at_crossing in [true, false] {
        let what = format!("at the crossing {at_crossing}");
        let (dir, db, _model, inject, _raw) =
            land_store_with(&format!("auto-crossing-{at_crossing}"), 50, |o| {
                o.zpages_suspect_at_crossing = at_crossing;
            });
        // A reading under the huge budget: FITS, the reading this tick's.
        advance_tick(&db, std::time::Duration::from_secs(1));
        assert_eq!(db.zpage_counts().phase, 0, "{what}: FITS");
        // The store crosses: the next census tick, a tenth of a second on.
        inject.set_budget(1 << 20);
        wait_steps(&db, 1);
        let c = db.zpage_counts();
        if at_crossing {
            assert_eq!(c.phase, 1, "{what}: SUSPECT at the crossing: {c:?}");
        } else {
            assert_eq!(c.phase, 0, "{what}: FITS a tick past it: {c:?}");
            // Two readings a second apart: the second suspects, at the
            // second second.
            assert!(
                tick_until(&db, 30, |c| c.phase == 1),
                "{what}: SUSPECT in the end: {:?}",
                db.zpage_counts()
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A build ahead in flight holds no sample where resident records count as
/// covering a partition (`Options::zpages_cover_resident`): its file is
/// coming and its build paid whether the controller buys or not, so the
/// reading counts it as covered, resident or not -- a build ahead past the
/// line drops the records behind it. Past its budget the controller wants a
/// sample while a build ahead of a partition whose file was taken away is
/// held at its rename, its records no longer resident, and with the option
/// the sample starts beside it, the attach of the other files is bought and
/// the form installed; without it the sample waits.
#[cfg(target_os = "linux")]
#[test]
fn a_build_ahead_over_resident_records_holds_no_sample() {
    for cover in [true, false] {
        let what = format!("cover resident {cover}");
        let (dir, db, _model, inject, raw) =
            land_store_with(&format!("auto-held-res-{cover}"), 50, |o| {
                // A store of files: the test removes a form file by its
                // path.
                o.one_file = false;
                o.zpages_cover_resident = cover;
                o.zpages_ahead_builders = 1;
                o.partition_bytes = Some(400 << 10);
            });
        inject.set_records_resident(1.0);
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 400, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let n = db.zpage_counts().partitions;
        // The largest file taken away and built ahead again past the
        // budget, held at its rename.
        db.hold_zpage_rename(true);
        let largest = form_files(&dir)
            .into_iter()
            .max_by_key(|f| common::store_len(f))
            .unwrap();
        std::fs::remove_file(&largest).unwrap();
        inject.set_budget(raw / 2);
        assert!(
            tick_until(&db, 400, |c| c.phase >= 1 && c.build_starts > n),
            "{what}: past FITS with a build ahead in flight: {:?}",
            db.zpage_counts()
        );
        common::wait_for(&format!("{what}: the build at its hold"), || {
            db.zpage_build_waiting()
        });
        inject.set_records_resident(0.0);
        wait_steps(&db, 3);
        let c = db.zpage_counts();
        if cover {
            // A reading taken beside it: from the files on disk, or a
            // sample where they do not cover.
            assert!(
                c.samples + c.sample_from_files >= 1,
                "{what}: a reading beside it: {c:?}"
            );
            // And the reading counts the partition in flight as covered:
            // the attach is bought on the prediction once the partitions
            // have stood, with the build still held and no read made.
            assert!(
                tick_until(&db, 60, |c| c.sel_builds >= 1),
                "{what}: bought beside it: {:?}",
                db.zpage_counts()
            );
            // And installed: the other files attached with the build ahead
            // in the builder's slot, the partition in flight counted as
            // covered.
            assert!(
                tick_until(&db, 30, |c| c.phase == 3),
                "{what}: installed beside it: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(c.attached, n - 1, "{what}: the rest attached: {c:?}");
            assert!(db.zpage_build_waiting(), "{what}: the build still held");
        } else {
            assert_eq!(c.samples, 0, "{what}: waited for it: {c:?}");
        }
        db.hold_zpage_rename(false);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Where the controller suspects at the crossing
/// (`Options::zpages_suspect_at_crossing`), no sample starts while a seal is
/// in flight: its reading would be of a store the landing changes. The seal
/// is held before its landing while the controller passes FITS, and the
/// sample starts once it lands; without the option it starts beside it.
#[cfg(target_os = "linux")]
#[test]
fn the_sample_waits_for_a_seal_in_flight_where_the_controller_suspects_at_the_crossing() {
    for crossing in [true, false] {
        let what = format!("at the crossing {crossing}");
        let (dir, mut db, model, inject, _raw) =
            land_store_with(&format!("auto-seal-sample-{crossing}"), 0, |o| {
                o.zpages_suspect_at_crossing = crossing;
            });
        let k = model.keys().next().unwrap().clone();
        db.append(&k, b"a write inside the store");
        db.commit().unwrap();
        db.hold_seal_landing(true);
        db.seal().unwrap();
        assert!(db.in_flight().0, "{what}: the seal is in flight, held");
        inject.set_budget(1 << 20);
        assert!(
            tick_until(&db, 60, |c| c.phase >= 1),
            "{what}: past FITS: {:?}",
            db.zpage_counts()
        );
        wait_steps(&db, 3);
        let c = db.zpage_counts();
        if crossing {
            assert_eq!(c.samples, 0, "{what}: waited for the seal: {c:?}");
        } else {
            assert!(c.samples >= 1, "{what}: sampled beside it: {c:?}");
        }
        db.hold_seal_landing(false);
        assert!(
            tick_until(&db, 100, |c| c.samples >= 1),
            "{what}: sampled once it landed: {:?}",
            db.zpage_counts()
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The selector's raw-tail pick is a function of the partitions' size at
/// its reading and holds for every build after it, so where the store grows
/// past the fill share of the budget the pick was made under it is taken
/// back (`ZCounts::coding_repicks`): the lag sweep's store at ten million
/// keys under 1.25 GiB took its reading four seconds into its load, doubled
/// after it, and built every partition raw-tailed, a form the size of the
/// raw records (`docs/measurements.md`, "The coding is the selector's"). A
/// store of twenty thousand keys picks the raw tails under a budget whose
/// fill share holds them half again, installs them, and then either
/// doubles, ordered keys above its greatest, or has every key written again
/// at the same size: grown, the partitions built after the growth are
/// block-coded and the ones served before it keep their raw tails;
/// rewritten, nothing is taken back and every build is raw-tailed. The
/// reads answer the model through both.
#[cfg(target_os = "linux")]
#[test]
fn a_raw_tail_pick_is_taken_back_once_the_store_grows_past_the_fill_share() {
    for grow in [true, false] {
        let what = format!("grow {grow}");
        let (dir, mut db, mut model, inject) = auto_store_with(
            &format!("coding-repick-{grow}"),
            1 << 40,
            0.0,
            FAULT_1MS,
            |o| o.zpages_build_eager = true,
            |_| {},
        );
        // A reader before the pick, which the raw tails wait for.
        let mut seen = 0usize;
        db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, 10, "{what}");
        // The raw tails within the fill share half again: the records'
        // bytes, which the raw-tail form is the size of, and a store twice
        // as large past it.
        let records = db.zpage_counts().model_record_bytes;
        assert!(records > 0, "{what}: {:?}", db.zpage_counts());
        let budget = records * 7 / 4;
        let fill = supdb::db::zselect::form_fill(budget);
        assert!(
            records < fill && 2 * records > fill,
            "{what}: {records} {fill}"
        );
        inject.set_budget(budget);
        inject.set_refault_rate(1_000_000.0);
        assert!(
            tick_until(&db, 400, |c| c.sel_installs >= 1 && all_served(c)),
            "{what}: bought and installed: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(
            c.coding_picks_raw >= 1 && c.coding_picks_block == 0 && c.coding_repicks == 0,
            "{what}: the raw tails picked: {c:?}"
        );
        assert_eq!(
            c.builds_raw_tails, c.builds,
            "{what}: every build raw-tailed"
        );
        let (n0, built0) = (c.partitions, c.builds);
        let mut rng = Rng(0x5EED_C0DE);
        if grow {
            for chunk in (20_000..40_000).collect::<Vec<usize>>().chunks(500) {
                for &i in chunk {
                    let (k, v) = (spaced_key(i), suite_value(&mut rng));
                    db.append(&k, &v);
                    model.insert(k, vec![v]);
                }
                db.commit().unwrap();
            }
        } else {
            let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
            for chunk in keys.chunks(500) {
                for k in chunk {
                    let v = suite_value(&mut rng);
                    db.put(k, &v);
                    model.insert(k.clone(), vec![v]);
                }
                db.commit().unwrap();
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(
            tick_until(&db, 400, |c| c.builds > built0 && all_served(c)),
            "{what}: the partitions after the writes attached: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        let coded = codings(&db);
        if grow {
            assert!(c.partitions > n0, "{what}: the store grew: {c:?}");
            assert!(
                c.coding_repicks >= 1 && c.coding_picks_block >= 1,
                "{what}: the raw tails taken back: {c:?}"
            );
            assert_eq!(
                c.builds_raw_tails, built0,
                "{what}: nothing raw-tailed after the growth: {c:?}"
            );
            assert!(
                coded.iter().any(|&raw| raw) && coded.iter().any(|&raw| !raw),
                "{what}: the partitions served before keep their raw tails, the ones after are block-coded: {coded:?}"
            );
        } else {
            assert_eq!(
                (c.coding_repicks, c.coding_picks_block),
                (0, 0),
                "{what}: nothing taken back: {c:?}"
            );
            assert_eq!(
                c.builds_raw_tails, c.builds,
                "{what}: every build raw-tailed: {c:?}"
            );
            assert!(coded.iter().all(|&raw| raw), "{what}: {coded:?}");
        }
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let some: Vec<Vec<u8>> = keys.iter().step_by(37).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &some, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The form files a merge builds at its outputs' finish carry the pick as
/// the merge started (`Options::zpages_build_at_finish`), and a pick taken
/// back while they are built leaves them on disk in the refused coding: the
/// lag sweep's store built every output raw-tailed before its growth was
/// read. Such a file is on record by its coding, given back at its attach
/// and built again (`ZCounts::ahead_recoded`). A store installed on the raw
/// tails has every key written again at the same size, so that its merge
/// builds its outputs raw-tailed, held at their start; the store then
/// doubles, the pick is taken back at the next build's plan, and once the
/// builds go on every partition is block-coded, the merge's outputs
/// included; the reads answer the model.
#[cfg(target_os = "linux")]
#[test]
fn a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again() {
    assert!(Options::default().zpages_build_at_finish);
    let (dir, mut db, mut model, inject) = auto_store_with(
        "coding-repick-finish",
        1 << 40,
        0.0,
        FAULT_1MS,
        |o| {
            o.zpages_build_eager = true;
            o.zpages_land_pct = 50;
            o.zpages_ahead_builders = 8;
            o.partition_bytes = Some(1 << 20);
            o.l0_trigger = 1;
        },
        |_| {},
    );
    let mut seen = 0usize;
    db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
    assert_eq!(seen, 10, "a reader before the pick");
    let records = db.zpage_counts().model_record_bytes;
    inject.set_budget(records * 7 / 4);
    inject.set_refault_rate(1_000_000.0);
    assert!(
        tick_until(&db, 400, |c| c.sel_installs >= 1 && all_served(c)),
        "bought and installed: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert!(
        c.coding_picks_raw >= 1 && c.coding_repicks == 0 && codings(&db).iter().all(|&raw| raw),
        "the raw tails picked and served: {c:?} {:?}",
        codings(&db)
    );
    // Every key written again at the same size: the merge's outputs are
    // built at their finish raw-tailed, and held there.
    db.hold_zpage_build(true);
    let mut rng = Rng(0x5EED_F1A1);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for chunk in keys.chunks(250) {
        for k in chunk {
            let v = suite_value(&mut rng);
            db.put(k, &v);
            model.insert(k.clone(), vec![v]);
        }
        db.commit().unwrap();
    }
    db.seal().unwrap();
    common::wait_for("builds at the outputs' finish, at their hold", || {
        db.zpage_build_waiting() && db.zpage_counts().finish_live >= 1
    });
    assert_eq!(db.zpage_counts().coding_repicks, 0, "nothing grew yet");
    // The store doubled while they wait: the next build's plan takes the
    // raw tails back.
    for chunk in (20_000..40_000).collect::<Vec<usize>>().chunks(500) {
        for &i in chunk {
            let (k, v) = (spaced_key(i), suite_value(&mut rng));
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    assert!(
        tick_until(&db, 400, |c| c.coding_repicks >= 1),
        "the raw tails taken back: {:?}",
        db.zpage_counts()
    );
    db.hold_zpage_build(false);
    common::wait_for("the builds at the outputs' finish to end", || {
        db.zpage_counts().finish_live == 0 && db.stats().merges_in_flight == 0
    });
    db.settle().unwrap();
    // Every live partition served, by the files installed now
    // (`ZCounts::form_files`) and not by the attaches ever made, which the
    // partitions the merges retired attached once each: seven attaches over
    // six partitions read every partition served with the two outputs of
    // the merge not yet attached, and with nothing given back yet. A settle
    // joins the finish builds and attaches nothing.
    assert!(
        tick_until(&db, 400, |c| all_served(c)
            && codings(&db).iter().all(|&raw| !raw)),
        "every partition block-coded: {:?} {:?}",
        db.zpage_counts(),
        codings(&db)
    );
    let c = db.zpage_counts();
    assert!(
        c.finish_builds >= 1 && c.ahead_recoded >= 1,
        "the outputs built at their finish raw-tailed given back: {c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let some: Vec<Vec<u8>> = keys.iter().step_by(37).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &some, "after the finish builds given back");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form file built ahead at landing comes before the sampler's coding
/// pick and takes the options' coding, the block coding; where the pick
/// is then the raw tails, the buy gives each such file back unattached
/// and builds the partition again raw-tailed (`ZCounts::ahead_recoded`),
/// and the reads after the install answer the model through the form.
#[cfg(target_os = "linux")]
#[test]
fn a_form_file_built_ahead_in_the_coding_the_pick_refuses_is_built_again() {
    let (dir, db, model, inject, raw) = land_store_with("auto-land-recode", 50, |o| {
        o.partition_bytes = Some(160 << 10);
        o.zpages_build_eager = true;
    });
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until(&db, 400, |c| c.prebuilt >= c.partitions),
        "built ahead: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    let n = c.partitions;
    assert_eq!(
        (c.builds_raw_tails, c.phase),
        (0, 0),
        "block-coded, FITS: {c:?}"
    );
    // A reader, which a raw-tail pick waits for (`Maint::z_pick_raw_ok`).
    let mut seen = 0usize;
    db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
    assert_eq!(seen, 10);
    // A budget the raw-tail form fits under, and the group's pressure: the
    // eager entry buys on the raw tails, as the coding test's store does.
    inject.set_budget(64 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    assert!(
        tick_until(&db, 400, |c| c.sel_installs >= 1),
        "bought and installed: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until(&db, 400, all_served),
        "every partition attached: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert!(
        c.coding_picks_raw >= 1 && c.coding_picks_block == 0,
        "{c:?}"
    );
    assert_eq!(
        (c.ahead_recoded, c.builds_raw_tails, c.build_starts),
        (n, n, 2 * n),
        "each file built ahead given back and built raw-tailed: {c:?}"
    );
    assert_eq!(form_files(&dir).len() as u64, n, "one form file each");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &some, "through the raw tails built again");
    assert!(db.zpage_counts().reads > 0, "{:?}", db.zpage_counts());
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// With the form files built ahead on disk the purchase is an attach,
/// bought on the model's prediction once the partitions have settled
/// (`Options::zpages_attach_eager`): a store pushed past its budget under the
/// group's pressure installs its form with no read made at all, with every
/// file on disk and with one missing, since the attach covers what the
/// install asks (`zselect::COVERED_ENOUGH`); with a third of them missing,
/// or with the option off, or two percent past the budget, where the
/// model's saving is under the selector's line to enter and only the
/// group's pressure says otherwise, the rent waits for the evidence reads
/// would give, and the store stays in SUSPECT with its files dormant --
/// with the files' pages out of the cache, whose faults the reading prices
/// at the seam's cost and not at a wait the machine's load chooses.
#[cfg(target_os = "linux")]
#[test]
fn an_attach_of_form_files_built_ahead_is_bought_on_the_prediction() {
    for (on, gone, near) in [
        (true, 0usize, false),
        (false, 0, false),
        (true, 1, false),
        (true, usize::MAX, false),
        (true, 0, true),
    ] {
        let what = format!("attach eager {on}, files removed {gone}, near {near}");
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-land-eager-{on}-{gone}-{near}"), 50, |o| {
                // A store of files: the test removes form files by their
                // paths.
                o.one_file = false;
                o.partition_bytes = Some(160 << 10);
                o.zpages_attach_eager = on;
                // The partitions read cold stay the controller's past the
                // line too, so that the sample finds their files missing;
                // the cold builds past it are the builds-ahead test's.
                o.zpages_land_cold_past = false;
            });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 400, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let n = db.zpage_counts().partitions;
        assert!(
            n >= 12,
            "{what}: partitions enough for one to be under a tenth: {n}"
        );
        // The files removed from the oldest, dormant and unattached: one,
        // under a tenth of the store by its records' bytes, or a third; their
        // records read cold, so that the builds ahead leave them to the
        // controller and the sample finds them missing.
        let gone = gone.min(n as usize / 3);
        inject.set_records_resident(0.0);
        let files = form_files(&dir);
        let total: u64 = files.iter().map(common::store_len).sum();
        let removed: u64 = files[..gone].iter().map(common::store_len).sum();
        for f in &files[..gone] {
            std::fs::remove_file(f).unwrap();
        }
        let covered = (total - removed) as f64 >= 0.92 * total as f64;
        assert_eq!(
            covered,
            gone <= 1,
            "{what}: {removed} of {total} bytes removed"
        );
        // Near, the files' pages put out of the cache, so that the reading's
        // timed decodes fault: the reading prices those faults at the seam's
        // cost and not at their wait, which under a gate's load was a
        // stalled fault's and dropped the line to enter under the model's
        // saving, so that the store was bought on the prediction.
        // The files are dormant, mapped by nothing, so a drop of their cache
        // takes every page.
        if near {
            for f in form_files(&dir) {
                evict(&f);
            }
        }
        // Past the budget under the group's pressure: far past it, or two
        // percent past it, where the model's saving is under the line to
        // enter and the pressure alone buys nothing on the prediction.
        inject.set_budget(if near { raw * 98 / 100 } else { 1 << 20 });
        inject.set_refault_rate(1_000_000.0);
        if !near {
            inject.set_fault_cost(FAULT_1MS);
        }
        // The buy waits for the sample job, which runs in wall time while
        // the ticks run the injected clock: under the file's load it lands
        // late, so the cases that buy get the four hundred ticks the other
        // buys in this file get.
        let buys = on && gone <= 1 && !near;
        let bought = tick_until(&db, if buys { 400 } else { 120 }, |c| c.sel_installs >= 1);
        let c = db.zpage_counts();
        if buys {
            assert!(bought, "{what}: installed with no read: {c:?}");
            assert_eq!(c.census_reads, 0, "{what}: nothing read: {c:?}");
            assert!(
                tick_until(&db, 400, all_served),
                "{what}: every partition attached: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(
                (c.build_starts, c.ahead_cold),
                (n + gone as u64, gone as u64),
                "{what}: built again only what was removed, after the buy: {c:?}"
            );
            let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
            let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
            let r = db.reader().unwrap();
            check(&r, &model, &some, &what);
            assert!(db.zpage_counts().reads > 0, "{what}: through the form");
            drop(r);
        } else {
            assert!(!bought, "{what}: nothing bought without evidence: {c:?}");
            assert_eq!(
                (c.phase, c.attached, c.prebuilt),
                (1, 0, n),
                "{what}: SUSPECT, the files dormant: {c:?}"
            );
        }
        if near {
            assert!(
                c.sample_from_files >= 1,
                "{what}: a reading from the files: {c:?}"
            );
            assert_eq!(
                c.sample_t_f_ns,
                FAULT_40US.as_nanos() as u64,
                "{what}: the reading's timed decodes faulted and were priced at the seam's cost: {c:?}"
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A store bought before the land look has found it past the selector's
/// line makes the crossing at the buy.
/// Built ahead under its budget, the records kept and the files dropped
/// as they were written; then two percent past it under the group's
/// pressure, where the model's saving is under the line to enter, the
/// look crosses nothing and nothing is bought on the prediction; then
/// bought on what its reads measure. The buy swaps every partition built
/// ahead, once and before it attaches any -- a crossing that came after the
/// attaches would find none to swap. A store the look took past the line first makes its crossing there, and
/// its buy makes none.
#[cfg(target_os = "linux")]
#[test]
fn a_buy_before_the_crossing_makes_the_crossing() {
    for far in [false, true] {
        let what = format!("buy crosses, far {far}");
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-buy-cross-{far}"), 50, |o| {
                o.partition_bytes = Some(160 << 10);
            });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 200, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let n = db.zpage_counts().partitions;
        assert!(n >= 4, "{what}: partitions: {n}");
        inject.set_budget(if far { raw * 2 / 3 } else { raw * 98 / 100 });
        inject.set_refault_rate(1_000_000.0);
        if far {
            assert!(
                tick_until(&db, 200, |c| c.ahead_swapped >= c.partitions),
                "{what}: crossed by the look: {:?}",
                db.zpage_counts()
            );
        } else {
            wait_steps(&db, 30);
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.phase,
                    c.ahead_swapped,
                    c.buy_crosses,
                    c.attached,
                    c.prebuilt
                ),
                (1, 0, 0, 0, n),
                "{what}: SUSPECT under the line, nothing crossed or bought: {c:?}"
            );
        }
        // The reads' faults are the evidence, and the buy.
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until(&db, 400, all_served),
            "{what}: every partition attached: {:?}",
            db.zpage_counts()
        );
        wait_steps(&db, 10);
        let c = db.zpage_counts();
        let want = if far { (0, n) } else { (1, n) };
        assert_eq!(
            (c.buy_crosses, c.ahead_swapped),
            want,
            "{what}: the crossing and what it swapped: {c:?}"
        );
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        check(&r, &model, &some, &what);
        assert!(db.zpage_counts().reads > 0, "{what}: through the form");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The reading at the crossing comes from the form files on disk where
/// they cover the keys the install needs: no fill sample runs, the reading
/// stands in the tick that wanted it, and the buy on the prediction follows
/// within a few steps -- the model recomputed at the step after the
/// reading, not at its period; and where a third of the files are gone the
/// files do not cover, so the fill sample runs.
#[cfg(target_os = "linux")]
#[test]
fn the_reading_at_the_crossing_comes_from_the_files_on_disk() {
    for gone in [0usize, usize::MAX] {
        let what = format!("files removed {gone}");
        let (dir, db, model, inject, raw) =
            land_store_with(&format!("auto-reading-files-{gone}"), 50, |o| {
                // A store of files: the test removes form files by their
                // paths.
                o.one_file = false;
                o.partition_bytes = Some(160 << 10);
                o.zpages_land_cold_past = false;
            });
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until(&db, 400, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        // The partitions stood still for the settle the attach on the
        // model's word waits for (`zselect::EAGER_SETTLE`), which the steps
        // counted below are not about: the builds ahead take no time on the
        // injected clock (`advance_tick`), so the load's last landing is as
        // recent on it as the builds' end.
        wait_secs(&db, supdb::db::zselect::EAGER_SETTLE.as_secs() + 1, 1);
        let n = db.zpage_counts().partitions;
        assert!(n >= 12, "{what}: partitions enough: {n}");
        let gone = gone.min(n as usize / 3);
        inject.set_records_resident(0.0);
        let files = form_files(&dir);
        for f in &files[..gone] {
            std::fs::remove_file(f).unwrap();
        }
        let before = db.zpage_counts();
        assert_eq!(
            (before.samples, before.sample_from_files),
            (0, 0),
            "{what}: nothing read yet: {before:?}"
        );
        // Past the budget, far: the crossing.
        inject.set_budget(1 << 20);
        inject.set_refault_rate(1_000_000.0);
        inject.set_fault_cost(FAULT_1MS);
        let covers = gone == 0;
        // Where the files do not cover the keys the install needs, the
        // attach on the prediction buys nothing (the attach-eager test has
        // the case): the fill sample runs, and no reading comes from the
        // files.
        if !covers {
            assert!(
                !tick_until(&db, 120, |c| c.sel_installs >= 1),
                "{what}: nothing bought without cover: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(
                c.sample_from_files, 0,
                "{what}: no reading from files: {c:?}"
            );
            assert!(c.samples >= 1, "{what}: the fill sample ran: {c:?}");
            assert_eq!(
                (c.phase, c.attached),
                (1, 0),
                "{what}: SUSPECT, dormant: {c:?}"
            );
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        assert!(
            tick_until(&db, 400, |c| c.sel_installs >= 1),
            "{what}: installed: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert_eq!(
            (c.sample_from_files, c.samples),
            (1, 0),
            "{what}: the reading from the files, no fill sample: {c:?}"
        );
        // The reading stands in the tick that wanted it and the model is
        // recomputed at the next step: the buy within a few steps of the
        // crossing, where a model recomputed at its period alone bought up
        // to ten steps after the reading.
        assert!(
            c.sel_steps - before.sel_steps <= 6,
            "{what}: bought within a few steps of the crossing: {} steps: {c:?}",
            c.sel_steps - before.sel_steps
        );
        assert!(
            tick_until(&db, 400, all_served),
            "{what}: every partition attached: {:?}",
            db.zpage_counts()
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &some, &what);
        assert!(db.zpage_counts().reads > 0, "{what}: through the form");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The writer's own reads are counted by the census as a handle's are
/// (`Options::zpages_writer_census`), through the writer's engine slot: a
/// store in SUSPECT read only through its writer closes windows and counts
/// its reads and their faults; with the option off it counts none. The
/// writer's other operations end in the same hook as its reads, and a
/// window's busy wall takes the reads' time alone: with a sleep and a read
/// of the counters, an operation of the writer's that is not a read, after
/// every read, and the price of a fault left to the wall (the seam's price
/// cleared), the census prices a fault at the reads' own wait and not at
/// the sleeps between them. (A write would make the window one with a
/// commit in it, counted for the rate alone.)
#[cfg(target_os = "linux")]
#[test]
fn the_writers_reads_are_counted_by_the_census_and_only_its_reads() {
    for on in [true, false] {
        let what = format!("writer census {on}");
        let (dir, db, model, inject) = auto_store_with(
            &format!("census-writer-{on}"),
            1 << 20,
            0.0,
            FAULT_40US,
            |o| o.zpages_writer_census = on,
            |_| {},
        );
        let c = db.zpage_counts();
        assert_eq!((c.phase, c.gate), (1, 1), "{what}: SUSPECT: {c:?}");
        inject
            .fault_cost_ns
            .store(0, std::sync::atomic::Ordering::Release);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        // A window's worth of reads, each with a fault, a sleep and a read
        // of the counters after it; the next read closes the window and a
        // tick sums it.
        for i in 0..64usize {
            inject.add_faults(1);
            db.count(&keys[(i * 7) % keys.len()]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
            let _ = db.zpage_counts();
        }
        db.count(&keys[0]).unwrap();
        wait_steps(&db, 2);
        let c = db.zpage_counts();
        if on {
            assert!(
                c.census_windows >= 1 && c.census_reads >= 64 && c.census_read_faults >= 64,
                "{what}: the writer's reads counted: {c:?}"
            );
            assert!(
                c.census_t_f_ns < 2_000_000,
                "{what}: a fault priced at the reads' wait, not the sleeps': {c:?}"
            );
        } else {
            assert_eq!(
                (c.census_windows, c.census_reads),
                (0, 0),
                "{what}: nothing counted: {c:?}"
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    // In COMPACT the writer's reads are the form's and not the census's:
    // the exits read the handles' windows, and a handle's reads still count.
    let (dir, db, _model, inject, r, keys, _) =
        compact_store_with("census-writer-compact", 1 << 20, |o| {
            o.zpages_writer_census = true;
        });
    let before = db.zpage_counts().census_reads;
    let mut at = 0usize;
    reads(&db, &keys, &inject, 200, &mut at, 0);
    close_window(&db, &db, &keys[0]);
    let c = db.zpage_counts();
    assert_eq!(c.gate, 2, "{c:?}");
    assert_eq!(
        c.census_reads, before,
        "the writer's reads uncounted: {c:?}"
    );
    reads(&r, &keys, &inject, 200, &mut at, 0);
    close_window(&db, &r, &keys[0]);
    assert!(
        db.zpage_counts().census_reads > before,
        "a handle's counted: {:?}",
        db.zpage_counts()
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Closes the handle's window in progress: three ticks, then one read,
/// which closes it and opens the next, then the tick that sums it. A
/// window here is sixty-four operations (`whole_windows`), and a
/// stretch's last, short of them, is closed this way; so is a long
/// window, which is more operations than a test makes. The closing read
/// takes no fault: it is the first read of
/// the next window, and a fault on it made every window of a hot set
/// that faults nothing read a fault in sixty-five, over the suspect
/// threshold of an optimized build and under the dev profile's, so E2
/// never measured the raw form fitting under `checked` and did under
/// `dev`.
#[cfg(target_os = "linux")]
fn close_window(db: &Db, r: &Reader, key: &[u8]) {
    wait_steps(db, 3);
    r.count(key).unwrap();
    wait_steps(db, 1);
}

/// `close_window` with the closing read's fault, for a test whose every
/// read has one and counts them.
#[cfg(target_os = "linux")]
fn close_window_faulting(db: &Db, r: &Reader, key: &[u8]) {
    wait_steps(db, 3);
    db.options().zpages_inject.as_ref().unwrap().add_faults(1);
    r.count(key).unwrap();
    wait_steps(db, 1);
}

/// A window with a commit inside counts for the faults an operation and
/// not for the price of a fault: a stretch of reads with a commit in
/// every window measures the rate and no price; a stretch with none
/// measures the price the seam set, to the nanosecond; the least CPU a
/// read took is measured under the raw gate and nothing is measured of
/// the form.
#[cfg(target_os = "linux")]
#[test]
fn windows_with_commits_count_for_the_rate_and_not_for_the_price_of_a_fault() {
    let (dir, mut db, model, inject) = suspect_store("census-commits");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut i = 0usize;
    for _ in 0..640 {
        let k = &keys[(i * 7) % keys.len()];
        inject.add_faults(1);
        r.count(k).unwrap();
        i += 1;
        if i.is_multiple_of(32) {
            db.append(b"zzz-census", b"v");
            db.commit().unwrap();
        }
    }
    close_window_faulting(&db, &r, &keys[0]);
    let c = db.zpage_counts();
    assert!(c.census_windows >= 2, "{c:?}");
    assert_eq!(
        c.census_commit_windows, c.census_windows,
        "every window had a commit: {c:?}"
    );
    assert_eq!(
        (c.census_reads, c.census_read_faults),
        (640, 640),
        "the reads and their faults, one each: {c:?}"
    );
    assert_eq!(
        (c.census_t_f_ns, c.sel_t_f_ns),
        (0, 0),
        "no price from windows with commits: {c:?}"
    );
    assert!(c.census_t_hit_ns > 0 && c.sel_t_hit_ns > 0, "{c:?}");
    assert_eq!(
        (
            c.census_t_z_ns,
            c.sel_t_z_ns,
            c.census_mixed,
            c.census_moved
        ),
        (0, 0, 0, 0),
        "{c:?}"
    );
    assert_eq!(c.sel_threads, 1, "{c:?}");
    // No commits: the price of a fault is the seam's.
    for _ in 0..640 {
        let k = &keys[(i * 7) % keys.len()];
        inject.add_faults(1);
        r.count(k).unwrap();
        i += 1;
    }
    close_window_faulting(&db, &r, &keys[0]);
    let c2 = db.zpage_counts();
    // Windows of sixty-four, all of them commit-free.
    assert!(c2.census_windows > c.census_windows, "{c2:?}");
    assert_eq!(
        c2.census_commit_windows, c.census_commit_windows,
        "commit-free: {c2:?}"
    );
    assert_eq!(
        (c2.census_reads, c2.census_read_faults),
        (1281, 1281),
        "{c2:?}"
    );
    for t in [c2.census_t_f_ns, c2.sel_t_f_ns] {
        assert!(
            (39_990..=40_010).contains(&t),
            "the price of a fault: {c2:?}"
        );
    }
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The price of a fault is taken from the operations' own wall and not
/// the handle's: a handle idle between its calls, with no price set on the
/// seam, prices a fault at what its operations spent and not at its
/// idleness, which would read as milliseconds a fault.
#[cfg(target_os = "linux")]
#[test]
fn the_price_of_a_fault_is_the_operations_wall_and_not_the_handles_idle() {
    let (dir, db, model, inject) = suspect_store("census-idle");
    inject
        .fault_cost_ns
        .store(0, std::sync::atomic::Ordering::Release);
    assert_eq!(inject.fault_cost(), None);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    for i in 0..70 {
        inject.add_faults(1);
        r.count(&keys[(i * 7) % keys.len()]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!((c.census_windows, c.census_reads), (1, 64), "{c:?}");
    assert!(
        c.census_t_f_ns < 100_000,
        "a fault priced at the operations' wall, not the sleeps: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The cost of a read and the price of a fault are taken from the CPU the
/// operations' thread spent inside them, and not from what it spent
/// between them: a handle whose thread works between its reads, as a
/// store's inside a server does around each read of a query, prices a
/// read that hit at the read's own CPU, far under the work around it,
/// and prices a fault at the wall each stamp is given less that CPU. With
/// the CPU read over the window whole the read cost what the work did,
/// and the fault nothing: the busy wall less a CPU larger than itself.
#[cfg(target_os = "linux")]
#[test]
fn the_cost_of_a_read_is_its_own_cpu_and_not_its_threads_between_reads() {
    const WORK: std::time::Duration = std::time::Duration::from_micros(200);
    const STAMP_NS: u64 = 50_000;
    let (dir, db, model, inject) = suspect_store("census-own-cpu");
    // No price of a fault on the seam, so the busy wall is the stamps'
    // own, and each stamp's wall priced, so a fault costs what the test
    // says and not what the host does; the CPU is the thread's clock's.
    inject
        .fault_cost_ns
        .store(0, std::sync::atomic::Ordering::Release);
    inject
        .op_wall_ns
        .store(STAMP_NS, std::sync::atomic::Ordering::Release);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    for i in 0..70 {
        inject.add_faults(1);
        r.count(&keys[(i * 7) % keys.len()]).unwrap();
        // The thread's own work between two reads: on a core, not asleep.
        let t = std::time::Instant::now();
        while t.elapsed() < WORK {
            std::hint::spin_loop();
        }
    }
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!((c.census_windows, c.census_reads), (1, 64), "{c:?}");
    assert_eq!(
        c.census_stamped, 64,
        "every read of a short window stamped: {c:?}"
    );
    assert!(
        c.census_t_hit_ns > 0 && u128::from(c.census_t_hit_ns) < WORK.as_nanos() / 4,
        "a read that hit priced at its own CPU, not the work between the reads: {c:?}"
    );
    assert!(
        c.census_cpu_ns < c.census_busy_ns,
        "the operations' CPU is inside their wall: {c:?}"
    );
    assert!(
        (STAMP_NS * 3 / 4..=STAMP_NS).contains(&c.census_t_f_ns),
        "a fault priced at the stamps' wall less the reads' own CPU: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A partition's resident records stand in for its form file only beside
/// form files attached for half the footprint, so until then nothing asks
/// whether they are resident: a store that buys the form with its builder
/// held is building with no file attached, step after step, and looks at
/// no partition, whatever the look would say. The answer was dropped
/// there and the look taken all the same, a walk of every partition's
/// records at every step.
#[cfg(target_os = "linux")]
#[test]
fn no_partition_is_looked_at_before_half_the_form_is_attached() {
    // A store that buys the form, as `compact_store_with` makes one.
    let (dir, db, model, inject) = auto_store("cover-under-half", 1 << 20, 1_000_000.0, FAULT_1MS);
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT: {c:?}");
    // Every look would say resident, and no build finishes.
    inject.set_records_resident(1.0);
    db.hold_zpage_build(true);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 2, 300),
        "building: {:?}",
        db.zpage_counts()
    );
    wait_steps(&db, 5);
    let c = db.zpage_counts();
    assert!(c.partitions >= 1, "{c:?}");
    assert_eq!(
        (c.phase, c.attached, c.sel_installs),
        (2, 0, 0),
        "building, nothing attached and nothing installed: {c:?}"
    );
    assert_eq!(c.cover_looks, 0, "no look under half attached: {c:?}");
    db.hold_zpage_build(false);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A handle that only scans reaches the census: its windows are scan
/// windows, counted with their faults, and the least CPU a scan took is
/// measured; nothing of the reads.
#[cfg(target_os = "linux")]
#[test]
fn a_scan_only_handle_reaches_the_census() {
    let (dir, db, model, inject) = suspect_store("census-scans");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    for i in 0..200 {
        let from = &keys[(i * 97) % keys.len()];
        let mut n = 0;
        inject.add_faults(3);
        r.scan(from, 50, kv(&mut |_, _| n += 1)).unwrap();
        assert!(n > 0);
    }
    wait_steps(&db, 3);
    r.scan(b"", 1, kv(&mut |_, _| {})).unwrap();
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (c.census_scans, c.census_scan_faults, c.census_reads),
        (200, 600, 0),
        "{c:?}"
    );
    assert!(c.census_windows >= 2 && c.census_mixed == 0, "{c:?}");
    assert!(
        c.census_t_hit_scan_ns > 0 && c.sel_t_hit_scan_ns > 0,
        "{c:?}"
    );
    assert_eq!((c.census_t_hit_ns, c.census_t_z_scan_ns), (0, 0), "{c:?}");
    assert_eq!(c.sel_threads, 1, "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// An operation begun inside another is the outermost one's to the
/// census: a read in a read's callback is no second read, and a read in a
/// scan's callback, or while a cursor stands, makes no window of two
/// kinds. Counted, the inner one was an operation with a start and no end
/// (the end's hook is the outermost's) whose start took the outer one's
/// stamp again: sixty-four reads each with a read inside were a window of
/// thirty-two, stamped sixty-four times and ended thirty-two, so a read
/// that hit cost half of what each end read.
#[cfg(target_os = "linux")]
#[test]
fn an_operation_inside_another_is_the_outer_ones() {
    const CPU_NS: u64 = 1_000;
    let (dir, db, model, inject) = suspect_store("census-nested");
    // Each end's CPU from the seam, so a read's cost is the test's.
    inject
        .op_cpu_ns
        .store(CPU_NS, std::sync::atomic::Ordering::Release);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    for i in 0..70 {
        let inner = &keys[(i * 11 + 3) % keys.len()];
        let mut inside = 0u64;
        inject.add_faults(1);
        r.read_all(&keys[(i * 7) % keys.len()], |_| {
            inside += r.count(inner).unwrap();
        })
        .unwrap();
        assert!(inside > 0, "the read inside ran");
    }
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (c.census_windows, c.census_reads, c.census_stamped),
        (1, 64, 64),
        "sixty-four outermost reads close a window, and each is stamped once: {c:?}"
    );
    assert_eq!(
        c.census_t_hit_ns, CPU_NS,
        "a read costs what its end read, whole: {c:?}"
    );
    // Scans with a read inside each, and cursors with reads while they
    // stand, through a handle of their own, whose windows hold nothing
    // else: scans, every one, and no window of two kinds.
    let r2 = db.reader().unwrap();
    for i in 0..70 {
        let inner = &keys[(i * 11 + 3) % keys.len()];
        let mut inside = 0u64;
        inject.add_faults(1);
        if i % 2 == 0 {
            r2.scan(
                &keys[(i * 7) % keys.len()],
                4,
                kv(&mut |_, _| {
                    inside += r2.count(inner).unwrap();
                }),
            )
            .unwrap();
        } else {
            let mut cur = r2.cursor(&keys[(i * 7) % keys.len()], 4);
            while cur.next_value().unwrap().is_some() {
                inside += r2.count(inner).unwrap();
            }
        }
        assert!(inside > 0, "the reads inside ran");
    }
    close_window(&db, &r2, &keys[0]);
    let c = db.zpage_counts();
    assert_eq!(
        (c.census_scans, c.census_reads, c.census_mixed),
        (70, 64, 0),
        "seventy scans, and the reads inside them no reads of the census's: {c:?}"
    );
    drop(r2);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The read a writer's conditional put makes is a read of the census's,
/// as the writer's own reads are: it begins inside the writer's
/// operation, deeper than a caller's read and deeper than any read in a
/// callback, and it is that operation's outermost read. Sixty-four puts
/// on a condition that fails, so that nothing is written, close a window
/// of sixty-four reads with their faults.
#[cfg(target_os = "linux")]
#[test]
fn a_writers_conditional_put_is_a_read_of_the_censuss() {
    let (dir, mut db, model, inject) = suspect_store("census-writer-cond");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for i in 0..70 {
        let k = &keys[(i * 7) % keys.len()];
        inject.add_faults(1);
        assert!(
            !db.put_if(k, Some(b"no value of the key's"), b"x").unwrap(),
            "refused, nothing written"
        );
    }
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_windows,
            c.census_reads,
            c.census_read_faults,
            c.census_commit_windows
        ),
        (1, 64, 64, 0),
        "{c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// And into a live table a handle's write has made shared
/// (`Options::share_on_write`), where the writer's conditional put reads
/// below the table from inside its own operation with nothing entered
/// above it, one level less deep than the one writer's: a read of the
/// census's all the same.
#[cfg(target_os = "linux")]
#[test]
fn a_writers_conditional_put_into_a_shared_table_is_a_read_of_the_censuss() {
    // Sharing is a held log's with no frames (`Options::share_on_write`).
    let (dir, mut db, model, inject) = auto_store_with(
        "census-writer-cond-shared",
        1 << 20,
        0.0,
        FAULT_40US,
        |o| {
            o.sync = supdb::SyncPolicy::Explicit;
            o.held_frames = false;
        },
        |_| {},
    );
    let c = db.zpage_counts();
    assert_eq!((c.phase, c.gate), (1, 1), "SUSPECT: {c:?}");
    assert!(db.shares(), "the premise: the store shares on demand");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    // A handle's write, refused by the one writer's table and made again
    // after the commit that leaves a shared one.
    let mut tries = 0;
    while !r.put(b"a key of the handle's own", b"v").unwrap() {
        tries += 1;
        assert!(tries < 100, "a handle's write refused past every commit");
        db.commit().unwrap();
    }
    assert!(db.live_shared(), "the live table shared");
    let before = db.zpage_counts();
    for i in 0..70 {
        let k = &keys[(i * 7) % keys.len()];
        inject.add_faults(1);
        assert!(
            !db.put_if(k, Some(b"no value of the key's"), b"x").unwrap(),
            "refused, nothing written"
        );
    }
    assert!(db.live_shared(), "and shared still, at the last of them");
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_reads - before.census_reads,
            c.census_read_faults - before.census_read_faults
        ),
        (64, 64),
        "{c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A window of reads and scans together counts for each class by its
/// own: the thread's faults are read at every change from one class to
/// the other, so the reads' faults are the reads' and the scans' the
/// scans', and each class's cost is its own stamps'. A handle whose every
/// query is reads and then a scan makes no other window, and a window of
/// both was dropped whole: three reads with a fault each and a scan with
/// five, fifty times over, counted nothing, where it is a hundred and
/// fifty reads at a fault each and fifty scans at five, a read that hit
/// at the reads' CPU and a scan at the scans'.
#[cfg(target_os = "linux")]
#[test]
fn a_window_of_reads_and_scans_counts_each_class_by_its_own() {
    const READ_NS: u64 = 1_000;
    const SCAN_NS: u64 = 5_000;
    let (dir, db, model, inject) = suspect_store("census-mixed");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    // Each end's CPU from the seam, a read's and a scan's apart.
    let cpu = |ns: u64| {
        inject
            .op_cpu_ns
            .store(ns, std::sync::atomic::Ordering::Release)
    };
    for i in 0..200 {
        let k = &keys[(i * 13) % keys.len()];
        if i % 4 != 3 {
            cpu(READ_NS);
            inject.add_faults(1);
            r.count(k).unwrap();
        } else {
            cpu(SCAN_NS);
            inject.add_faults(5);
            r.scan(k, 10, kv(&mut |_, _| {})).unwrap();
        }
    }
    cpu(READ_NS);
    close_window(&db, &r, &keys[0]);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_reads,
            c.census_read_faults,
            c.census_scans,
            c.census_scan_faults
        ),
        (150, 150, 50, 250),
        "each class its own operations and its own faults: {c:?}"
    );
    assert!(c.census_windows >= 2, "{c:?}");
    assert_eq!((c.census_mixed, c.census_moved), (0, 0), "{c:?}");
    assert_eq!(c.sel_mixed, c.census_mixed, "{c:?}");
    assert!(
        (READ_NS - 1..=READ_NS).contains(&c.census_t_hit_ns)
            && (SCAN_NS - 1..=SCAN_NS).contains(&c.census_t_hit_scan_ns),
        "each class its own stamps' CPU: {c:?}"
    );
    assert_eq!(
        c.census_t_f_ns,
        FAULT_40US.as_nanos() as u64,
        "a fault priced from the window whole: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A window's scans count the keys they walked, which a scan through the
/// form is priced by: of one key, ten and a thousand, to a bound and by a
/// prefix, by a cursor read to its end and one dropped after a value. A
/// scan inside another read's callback, or while a cursor stands, is that
/// read's and counts for nothing; and in a window long enough to be stamped
/// one operation in sixteen the stamped scans' keys stand for them all.
#[cfg(target_os = "linux")]
#[test]
fn a_windows_scans_count_the_keys_they_walked() {
    let (dir, db, model, inject) = suspect_store("census-scan-keys");
    let window_ops = |n: u64| {
        inject
            .window_ops
            .store(n, std::sync::atomic::Ordering::Release)
    };
    window_ops(64);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    assert!(keys.len() > 2_000, "the fixture: {} keys", keys.len());
    let r = db.reader().unwrap();
    r.count(&keys[0]).unwrap();
    close_window(&db, &r, &keys[0]);
    // The scans and the keys of the windows `ops` fills, `times` over, the
    // last of them closed.
    let counted = |times: usize, ops: &dyn Fn(usize)| {
        let b = db.zpage_counts();
        for i in 0..times {
            ops(i);
        }
        close_window(&db, &r, &keys[0]);
        let c = db.zpage_counts();
        assert_eq!((c.census_moved, c.census_mixed), (0, 0), "{c:?}");
        (
            c.census_scans - b.census_scans,
            c.census_scan_keys - b.census_scan_keys,
        )
    };
    let at = |i: usize| &keys[(i * 13) % 1_000];
    for len in [1usize, 10, 1_000] {
        let got = counted(100, &|i| {
            assert_eq!(r.scan(at(i), len, kv(&mut |_, _| {})).unwrap(), len);
        });
        assert_eq!(got, (100, 100 * len as u64), "scans of {len}");
    }
    let got = counted(50, &|_| {
        assert_eq!(
            r.scan_range(&keys[5], &keys[47], 1_000, kv(&mut |_, _| {}))
                .unwrap(),
            42
        );
    });
    assert_eq!(got, (50, 50 * 42), "scans to a bound");
    let got = counted(50, &|i| {
        assert_eq!(r.scan_prefix(at(i), 1, kv(&mut |_, _| {})).unwrap(), 1);
    });
    assert_eq!(got, (50, 50), "scans of a prefix");

    let got = counted(50, &|i| {
        let mut c = r.cursor(at(i), 30);
        while c.next_value().unwrap().is_some() {}
    });
    assert_eq!(got, (50, 50 * 30), "cursors read to their end");
    let got = counted(50, &|i| {
        let mut c = r.cursor(at(i), 3);
        assert!(c.next_value().unwrap().is_some());
    });
    assert_eq!(got, (50, 50 * 3), "cursors dropped, their page walked");
    let got = counted(50, &|_| {
        let mut c = r.cursor(&keys[keys.len() - 4], 30);
        while c.next_value().unwrap().is_some() {}
    });
    assert_eq!(got, (50, 50 * 4), "cursors that the store's end stops");

    let inner = || {
        assert_eq!(r.scan(&keys[9], 500, kv(&mut |_, _| {})).unwrap(), 500);
    };
    let got = counted(50, &|i| {
        r.read_all(at(i), vf(&mut |_| inner())).unwrap();
    });
    assert_eq!(got, (0, 0), "scans in a point read's callback");
    let got = counted(50, &|i| {
        r.scan(at(i), 2, kv(&mut |_, _| inner())).unwrap();
    });
    assert_eq!(got, (50, 50 * 2), "scans in a scan's callback");
    let got = counted(50, &|i| {
        // The outer's, which ends before the one begun inside it.
        let mut a = r.cursor(at(i), 7);
        let mut b = r.cursor(at(i), 90);
        assert!(a.next_value().unwrap().is_some() && b.next_value().unwrap().is_some());
        inner();
        drop(a);
        while b.next_value().unwrap().is_some() {}
    });
    assert_eq!(got, (50, 50 * 7), "cursors that overlap");

    // A long window: sixty-four stamped, and one in sixteen of the rest.
    window_ops(8192);
    close_window(&db, &r, &keys[0]);
    close_window(&db, &r, &keys[0]);
    let stamped = db.zpage_counts().census_stamped;
    let got = counted(4_000, &|i| {
        assert_eq!(r.scan(at(i), 10, kv(&mut |_, _| {})).unwrap(), 10);
    });
    assert_eq!(got, (4_000, 40_000), "a long window's scans");
    let stamped = db.zpage_counts().census_stamped - stamped;
    assert!(stamped < 1_000, "the premise: {stamped} stamps");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A window of both classes sums both classes' stamps: its stamps are the
/// reads' and the scans' together, and so are its CPU and its busy wall,
/// which price a fault. The first window, of sixty-four operations each
/// stamped, three reads and then a scan sixteen times over, with a wall
/// and a CPU on the seam for each class and no price of a fault there:
/// the sums are forty-eight reads' and sixteen scans', and a fault costs
/// the wall less the CPU over the faults of both.
#[cfg(target_os = "linux")]
#[test]
fn a_window_of_both_classes_sums_the_stamps_of_both() {
    // The wall and the CPU of an operation, by class.
    const READ: (u64, u64) = (51_000, 1_000);
    const SCAN: (u64, u64) = (105_000, 5_000);
    let (dir, db, model, inject) = suspect_store("census-mixed-sums");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let seam = |(wall, cpu): (u64, u64)| {
        for (word, ns) in [(&inject.op_wall_ns, wall), (&inject.op_cpu_ns, cpu)] {
            word.store(ns, std::sync::atomic::Ordering::Release);
        }
    };
    // No price of a fault on the seam: the busy wall is the stamps'.
    inject
        .fault_cost_ns
        .store(0, std::sync::atomic::Ordering::Release);
    for i in 0..64 {
        let k = &keys[(i * 13) % keys.len()];
        if i % 4 != 3 {
            seam(READ);
            inject.add_faults(1);
            r.count(k).unwrap();
        } else {
            seam(SCAN);
            inject.add_faults(5);
            r.scan(k, 10, kv(&mut |_, _| {})).unwrap();
        }
    }
    // The read that closes the window by its count, and five after it.
    seam(READ);
    for i in 0..6 {
        r.count(&keys[(i * 7) % keys.len()]).unwrap();
    }
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_windows,
            c.census_reads,
            c.census_read_faults,
            c.census_scans,
            c.census_scan_faults
        ),
        (1, 48, 48, 16, 80),
        "{c:?}"
    );
    assert_eq!((c.census_mixed, c.census_moved), (0, 0), "{c:?}");
    assert_eq!(c.census_stamped, 64, "both classes' stamps: {c:?}");
    assert_eq!(
        (c.census_busy_ns, c.census_cpu_ns),
        (48 * READ.0 + 16 * SCAN.0, 48 * READ.1 + 16 * SCAN.1),
        "both classes' wall and CPU: {c:?}"
    );
    // 4,128,000 ns of wall less 128,000 of CPU, over 128 faults.
    assert_eq!(c.census_t_f_ns, 31_250, "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long window counts each class by its own stamps, scaled to the
/// class's operations, and the stamps fall at no fixed place. Past the
/// window's first sixty-four, one operation in sixteen is stamped, its
/// faults read at its two ends, and a class's faults there are its
/// stamped operations' over their count, times its operations. Counted
/// off one in sixteen, a handle whose operations
/// repeat with a period sixteen divides was stamped at one place of the
/// period for as long as it ran, and a class that never stood there was
/// never read: a scan and then reads, at a period of two, of four and of
/// sixteen, begun one operation into the window, stood at none of the
/// places counted off, and the window counted no scan. Drawn (`zdrawn`),
/// the stamps take both classes: in a window closed through the ticks at
/// four thousand and ninety-seven operations every operation of both
/// classes is counted and every fault, to the fault, since the operations
/// of a class fault alike -- a scan five and a read one; the stamps past
/// the first sixty-four are an operation in sixteen in the mean; and the
/// wall and the CPU, which the
/// seam gives each stamp, are every operation's, so a fault is priced over
/// the stamps' faults scaled as their wall is.
#[cfg(target_os = "linux")]
#[test]
fn a_long_window_counts_each_class_by_its_stamps_at_no_fixed_place() {
    const WALL_NS: u64 = 51_000;
    const CPU_NS: u64 = 1_000;
    const OPS: u64 = 4096;
    let (dir, db, model, inject) = suspect_store("census-long");
    // Windows of eight thousand, which the ticks close; no price of a
    // fault on the seam, so the busy wall is the stamps'.
    for (seam, n) in [
        (&inject.window_ops, 8192),
        (&inject.fault_cost_ns, 0),
        (&inject.op_wall_ns, WALL_NS),
        (&inject.op_cpu_ns, CPU_NS),
    ] {
        seam.store(n, std::sync::atomic::Ordering::Release);
    }
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    // The read that opens the first window, as the read that closes each
    // window opens the next.
    inject.add_faults(1);
    r.count(&keys[0]).unwrap();
    // The operations and the faults of the windows closed so far.
    let (mut all_ops, mut all_faults) = (0u64, 0u64);
    for period in [2u64, 4, 16] {
        let b = db.zpage_counts();
        for i in 0..OPS {
            let k = &keys[(i as usize * 13) % keys.len()];
            if i % period == 0 {
                inject.add_faults(5);
                r.scan(k, 4, kv(&mut |_, _| {})).unwrap();
            } else {
                inject.add_faults(1);
                r.count(k).unwrap();
            }
        }
        close_window_faulting(&db, &r, &keys[0]);
        let c = db.zpage_counts();
        let scans = OPS / period;
        let reads = OPS - scans + 1;
        assert_eq!(
            (
                c.census_windows - b.census_windows,
                c.census_reads - b.census_reads,
                c.census_read_faults - b.census_read_faults,
                c.census_scans - b.census_scans,
                c.census_scan_faults - b.census_scan_faults,
            ),
            (1, reads, reads, scans, 5 * scans),
            "a scan in {period}: {c:?}"
        );
        assert_eq!(
            (c.census_mixed, c.census_moved, c.census_commit_windows),
            (0, 0, 0),
            "a scan in {period}: {c:?}"
        );
        // The first sixty-four, and an operation in sixteen of the rest in
        // the mean: between one in twenty-four and one in eleven of a
        // window this long.
        let (ops, stamped) = (OPS + 1, c.census_stamped - b.census_stamped);
        let (rest, drawn) = (ops - 64, stamped.saturating_sub(64));
        assert!(
            (rest / 24..=rest / 11).contains(&drawn),
            "a scan in {period}: {stamped} stamps of {ops}: {c:?}"
        );
        assert_eq!(
            (
                c.census_busy_ns - b.census_busy_ns,
                c.census_cpu_ns - b.census_cpu_ns
            ),
            (WALL_NS * ops, CPU_NS * ops),
            "a scan in {period}, every operation's wall and CPU: {c:?}"
        );
        // A fault's price is the wait of every operation since the
        // census began over the faults of every one, as far as the stamps'
        // share of scans is the windows': within a quarter.
        all_ops += ops;
        all_faults += reads + 5 * scans;
        let t_f = (WALL_NS - CPU_NS) * all_ops / all_faults;
        assert!(
            c.census_t_f_ns.abs_diff(t_f) * 4 <= t_f,
            "a scan in {period}, a fault at {t_f} ns: {c:?}"
        );
    }
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A class none of whose operations was stamped has operations and no
/// faults read: it counts for nothing, the window counts for the other
/// class, and it is counted of both classes (`ZCounts::census_mixed`).
/// Twelve long windows of two thousand reads with a fault each and one
/// scan with five among them, past the window's first sixty-four and at a
/// place of its own in each: a window whose stamps took the scan counts
/// it and its five faults, a window whose stamps did not counts no scan
/// and is counted mixed, and the reads are counted whole either way. A
/// stamp in sixteen takes one scan in sixteen, so some window of the
/// twelve is mixed. And twelve with the scan among the first sixty-four,
/// which are stamped every one: the scan and its five faults counted in
/// every window, and none mixed.
#[cfg(target_os = "linux")]
#[test]
fn a_class_with_no_stamp_in_a_window_counts_for_nothing() {
    const READS: u64 = 2000;
    let (dir, db, model, inject) = suspect_store("census-no-stamp");
    inject
        .window_ops
        .store(8192, std::sync::atomic::Ordering::Release);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    reads(&r, &keys, &inject, 1, &mut at, 1);
    let mut mixed = 0;
    for w in 0..12u64 {
        let b = db.zpage_counts();
        // The scan's place, its own in each window.
        let place = (100 + w * 137) as usize;
        reads(&r, &keys, &inject, place, &mut at, 1);
        inject.add_faults(5);
        r.scan(&keys[(at * 7) % keys.len()], 4, kv(&mut |_, _| {}))
            .unwrap();
        reads(&r, &keys, &inject, READS as usize - place, &mut at, 1);
        close_window_faulting(&db, &r, &keys[0]);
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.census_windows - b.census_windows,
                c.census_reads - b.census_reads,
                c.census_read_faults - b.census_read_faults,
                c.census_moved,
            ),
            (1, READS + 1, READS + 1, 0),
            "window {w}, the reads whole: {c:?}"
        );
        let scan = (
            c.census_scans - b.census_scans,
            c.census_scan_faults - b.census_scan_faults,
            c.census_mixed - b.census_mixed,
        );
        assert!(
            scan == (1, 5, 0) || scan == (0, 0, 1),
            "window {w}, the scan stamped and counted or neither: {scan:?}: {c:?}"
        );
        mixed += scan.2;
    }
    let c = db.zpage_counts();
    assert!(mixed >= 1, "a window whose stamps missed the scan: {c:?}");
    assert_eq!((c.census_mixed, c.sel_mixed), (mixed, mixed), "{c:?}");
    for w in 0..12u64 {
        let b = db.zpage_counts();
        // The scan's place among the window's first sixty-four, after the
        // read that opened it.
        let place = (3 + w * 5) as usize;
        reads(&r, &keys, &inject, place, &mut at, 1);
        inject.add_faults(5);
        r.scan(&keys[(at * 7) % keys.len()], 4, kv(&mut |_, _| {}))
            .unwrap();
        reads(&r, &keys, &inject, READS as usize - place, &mut at, 1);
        close_window_faulting(&db, &r, &keys[0]);
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.census_windows - b.census_windows,
                c.census_reads - b.census_reads,
                c.census_read_faults - b.census_read_faults,
                c.census_scans - b.census_scans,
                c.census_scan_faults - b.census_scan_faults,
                c.census_mixed - b.census_mixed,
                c.census_moved,
            ),
            (1, READS + 1, READS + 1, 1, 5, 0, 0),
            "window {w}, the scan among the first sixty-four: {c:?}"
        );
    }
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long window's first sixty-four operations are stamped every one and
/// stand for themselves, and the ones after them, stamped one in sixteen,
/// stand for each other: the two are summed apart (`ZBUSY_HEAD`). Stamped
/// always and scaled with the rest, a window's first operations stood for
/// sixteen each: a handle that sits idle and then reads, whose first
/// reads fault where the ones after them do not, read sixteen faults for
/// each it took. Windows of two thousand reads, sized for eight thousand
/// and closed through the ticks, the seam giving each stamp its wall and
/// its CPU: where the first sixty-four fault, at a thousand nanoseconds
/// of wall and a hundred of CPU, and the rest do not, at ten and one, the
/// window counts sixty-four faults and the wall and the CPU of sixty-four
/// of the one and a thousand nine hundred and thirty-six of the other;
/// and the other way round where the rest fault and the first do not. A
/// read that hit is the least a window's stamps took in the mean, its
/// first sixty-four's and the drawn ones' together.
#[cfg(target_os = "linux")]
#[test]
fn a_long_windows_first_sixty_four_stand_for_themselves() {
    use std::sync::atomic::Ordering::Release;
    const OPS: u64 = 2000;
    const HEAD: u64 = 64;
    // The faults a read, and a stamp's wall and its CPU, ns.
    type Kind = (u64, u64, u64);
    const DEAR: Kind = (1, 1_000, 100);
    const CHEAP: Kind = (0, 10, 1);
    let (dir, db, model, inject) = suspect_store("census-head");
    // Windows of eight thousand, which the ticks close; no price of a
    // fault on the seam, so the busy wall is the stamps'.
    inject.window_ops.store(8192, Release);
    inject.fault_cost_ns.store(0, Release);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    let priced = |(_, wall, cpu): Kind| {
        inject.op_wall_ns.store(wall, Release);
        inject.op_cpu_ns.store(cpu, Release);
    };
    // What a window added, and the CPU a stamp of it took in the mean.
    let counted = |b: &supdb::db::ZCounts, (head, rest): (Kind, Kind)| -> f64 {
        let c = db.zpage_counts();
        let of = |k: fn(Kind) -> u64| HEAD * k(head) + (OPS - HEAD) * k(rest);
        assert_eq!(
            (
                c.census_windows - b.census_windows,
                c.census_reads - b.census_reads,
                c.census_read_faults - b.census_read_faults,
                c.census_busy_ns - b.census_busy_ns,
                c.census_cpu_ns - b.census_cpu_ns,
                c.census_mixed,
                c.census_moved,
            ),
            (1, OPS, of(|k| k.0), of(|k| k.1), of(|k| k.2), 0, 0),
            "the first sixty-four at {head:?} and the rest at {rest:?}: {c:?}"
        );
        // The first sixty-four, and between one in twenty-four and one in
        // eleven of the rest.
        let stamped = c.census_stamped - b.census_stamped;
        let drawn = stamped.saturating_sub(HEAD);
        assert!(
            ((OPS - HEAD) / 24..=(OPS - HEAD) / 11).contains(&drawn),
            "{stamped} stamps of {OPS}: {c:?}"
        );
        (HEAD * head.2 + drawn * rest.2) as f64 / stamped as f64
    };
    let plan = [(DEAR, CHEAP), (CHEAP, DEAR), (DEAR, CHEAP), (CHEAP, DEAR)];
    let mut before = db.zpage_counts();
    let mut least = f64::MAX;
    for (i, &(head, rest)) in plan.iter().enumerate() {
        // The window's first sixty-four, the first of which closes the
        // window before, three ticks old; and the tick that sums that one.
        priced(head);
        reads(&r, &keys, &inject, HEAD as usize, &mut at, head.0);
        wait_steps(&db, 1);
        if i > 0 {
            least = least.min(counted(&before, plan[i - 1]));
        }
        before = db.zpage_counts();
        priced(rest);
        reads(&r, &keys, &inject, (OPS - HEAD) as usize, &mut at, rest.0);
        wait_steps(&db, 3);
    }
    // The last closed, by an operation of a class it had none of.
    r.scan(&keys[0], 2, kv(&mut |_, _| {})).unwrap();
    wait_steps(&db, 1);
    least = least.min(counted(&before, plan[plan.len() - 1]));
    let c = db.zpage_counts();
    assert!(
        (c.census_t_hit_ns as f64 - least).abs() <= 1.0,
        "a read that hit, {least} ns by every stamp of the window that read least: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long window closed after a few operations has every one of them
/// read. A window sized for thousands that the ticks close after two
/// reads -- a handle that slowed -- drew its stamps one in sixteen, so
/// most such windows had no stamp and were no windows, and where the
/// controller took sixty-four operations a second for evidence, four of
/// them were read. The first sixty-four are stamped every one
/// (`ZBUSY_HEAD`): sixty windows of two reads with a fault each are sixty
/// windows, a hundred and twenty reads, as many faults and as many
/// stamps. And a window of sixty-six reads has its first sixty-four
/// counted with their faults whether the draws took either of the two
/// after them or neither: the two count, with theirs, where a draw took
/// one, and for nothing where none did, and the window is of one class
/// either way.
#[cfg(target_os = "linux")]
#[test]
fn a_long_window_closed_after_a_few_operations_reads_every_one() {
    let (dir, db, model, inject) = suspect_store("census-few");
    inject
        .window_ops
        .store(8192, std::sync::atomic::Ordering::Release);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    for _ in 0..60 {
        // The first of the two closes the window before, three ticks old.
        reads(&r, &keys, &inject, 2, &mut at, 1);
        wait_steps(&db, 3);
    }
    // The sixtieth closed, by an operation of a class it had none of.
    r.scan(&keys[0], 2, kv(&mut |_, _| {})).unwrap();
    wait_steps(&db, 1);
    let b = db.zpage_counts();
    assert_eq!(
        (
            b.census_windows,
            b.census_reads,
            b.census_read_faults,
            b.census_stamped,
            b.census_scans,
        ),
        (60, 120, 120, 120, 0),
        "{b:?}"
    );
    assert_eq!((b.census_mixed, b.census_moved), (0, 0), "{b:?}");
    // Forty windows of sixty-six, the first of which closes the scan's.
    wait_steps(&db, 3);
    for _ in 0..40 {
        reads(&r, &keys, &inject, 66, &mut at, 1);
        wait_steps(&db, 3);
    }
    r.scan(&keys[0], 2, kv(&mut |_, _| {})).unwrap();
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    let reads_counted = c.census_reads - b.census_reads;
    assert_eq!(
        (
            c.census_windows - b.census_windows,
            c.census_read_faults - b.census_read_faults,
            c.census_scans,
            c.census_scan_faults,
        ),
        (41, reads_counted, 1, 0),
        "forty windows and the scan's, a fault a read counted: {c:?}"
    );
    // Each window's sixty-four, and the two after them in some windows
    // and not in others.
    let past = reads_counted - 40 * 64;
    assert!(
        past.is_multiple_of(2) && (2..80).contains(&past),
        "{reads_counted} reads counted of forty windows of sixty-six: {c:?}"
    );
    assert_eq!((c.census_mixed, c.census_moved), (0, 0), "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The faults a thread takes between two operations of a handle are no
/// operation's. A server's thread works between two reads of one table's
/// handle -- the query's parse, its answer, another table's reads -- and a
/// count taken at a window's two ends gave the handle every fault of it.
/// A window of sixty-four operations, three reads with a fault each and a
/// scan with five by turns, and a thousand faults of the thread's own
/// before every one of them: forty-eight reads' faults and sixteen scans'
/// eighty, and a fault at the seam's price.
#[cfg(target_os = "linux")]
#[test]
fn the_faults_a_thread_takes_between_operations_are_no_operations() {
    let (dir, db, model, inject) = suspect_store("census-between");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    for i in 0..64 {
        let k = &keys[(i * 13) % keys.len()];
        inject.add_faults_between(1000);
        if i % 4 != 3 {
            inject.add_faults(1);
            r.count(k).unwrap();
        } else {
            inject.add_faults(5);
            r.scan(k, 10, kv(&mut |_, _| {})).unwrap();
        }
    }
    // And between the window's last operation and the read that closes it.
    inject.add_faults_between(1000);
    r.count(&keys[0]).unwrap();
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_windows,
            c.census_reads,
            c.census_read_faults,
            c.census_scans,
            c.census_scan_faults
        ),
        (1, 48, 48, 16, 80),
        "{c:?}"
    );
    assert_eq!((c.census_mixed, c.census_moved), (0, 0), "{c:?}");
    assert_eq!(c.census_t_f_ns, FAULT_40US.as_nanos() as u64, "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A window with a stamped operation whose faults went unread, at either
/// of its ends, counts for nothing and is counted as moved: the operation
/// is one of the window's, and nobody knows what it faulted. Four windows
/// of sixty-four reads with a fault each: the first whole; the second with
/// a scan whose reading failed at its start and not at its end, which the
/// scan's callback arranges from inside it; the third with one whose
/// reading failed at its end alone; the fourth whole again.
#[cfg(target_os = "linux")]
#[test]
fn a_window_with_a_stamped_operation_unread_at_either_end_is_dropped() {
    use std::sync::atomic::Ordering::Release;
    let (dir, db, model, inject) = suspect_store("census-unread");
    inject.window_ops.store(64, Release);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    // A window of sixty-four: ten reads, a scan in which the readings
    // fail from `start` to its first key and from there to its end by
    // `end`, and fifty-three reads; or sixty-four reads.
    let mut window = |unread: Option<(u64, u64)>| {
        let Some((start, end)) = unread else {
            reads(&r, &keys, &inject, 64, &mut at, 1);
            return;
        };
        reads(&r, &keys, &inject, 10, &mut at, 1);
        inject.faults_unread.store(start, Release);
        let mut keys_seen = 0;
        r.scan(
            &keys[5],
            2,
            kv(&mut |_, _| {
                keys_seen += 1;
                inject.faults_unread.store(end, Release);
            }),
        )
        .unwrap();
        inject.faults_unread.store(0, Release);
        assert_eq!(keys_seen, 2, "the scan reached its callback");
        reads(&r, &keys, &inject, 53, &mut at, 1);
    };
    window(None);
    window(Some((1, 0)));
    window(Some((0, 1)));
    window(None);
    // The read that closes the fourth.
    reads(&r, &keys, &inject, 1, &mut at, 1);
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_windows,
            c.census_moved,
            c.census_reads,
            c.census_read_faults,
            c.census_scans,
            c.census_scan_faults,
            c.census_mixed,
        ),
        (2, 2, 128, 128, 0, 0, 0),
        "{c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every operation of a window under a thousand and twenty-four is
/// stamped, and of a window that long its first sixty-four and one in
/// sixteen of the rest (`ZBUSY_SAMPLED_FROM`, `ZBUSY_HEAD`,
/// `ZBUSY_STRIDE`): a window of a thousand and twenty-three reads has as
/// many stamps, and the window of a thousand and twenty-four after it
/// sixty-four and between one in twenty-four and one in eleven of its
/// other nine hundred and sixty.
#[cfg(target_os = "linux")]
#[test]
fn a_window_is_stamped_whole_under_a_thousand_and_twenty_four_operations() {
    use std::sync::atomic::Ordering::Release;
    let (dir, db, model, inject) = suspect_store("census-stride-from");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    inject.window_ops.store(1023, Release);
    reads(&r, &keys, &inject, 1023, &mut at, 1);
    // The read that closes it opens the next, at the length set by then.
    inject.window_ops.store(1024, Release);
    reads(&r, &keys, &inject, 1, &mut at, 1);
    wait_steps(&db, 1);
    let b = db.zpage_counts();
    assert_eq!(
        (
            b.census_windows,
            b.census_reads,
            b.census_read_faults,
            b.census_stamped
        ),
        (1, 1023, 1023, 1023),
        "{b:?}"
    );
    reads(&r, &keys, &inject, 1024, &mut at, 1);
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_windows - b.census_windows,
            c.census_reads - b.census_reads,
            c.census_read_faults - b.census_read_faults,
        ),
        (1, 1024, 1024),
        "{c:?}"
    );
    let stamped = c.census_stamped - b.census_stamped;
    assert!(
        (960 / 24..=960 / 11).contains(&stamped.saturating_sub(64)),
        "{stamped} stamps of 1024: {c:?}"
    );
    assert_eq!((c.census_mixed, c.census_moved), (0, 0), "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scan through the compact form asks for the pages it will cross
/// after its first while its handle's scans fault, and not while they do
/// not (the design's 3.5): the scans of the handle's last window that
/// counted any took a fault in twenty or more (`ZSCAN_AHEAD_PER`), by the
/// faults the census gave the scans and not the reads beside them, and a
/// window with no scan in it leaves the word where it stood. In core,
/// where the advice is a call into the kernel for pages that are there, a
/// handle's scans fault nothing and its walks ask nothing; out of core
/// the walk finds its pages coming in instead of faulting on each.
#[cfg(target_os = "linux")]
#[test]
fn a_scan_asks_ahead_while_its_handles_scans_fault_one_in_twenty() {
    let (dir, db, _model, inject, r, keys, _) =
        compact_store_with("scan-ahead-census", 1 << 20, |_| {});
    // Windows of five hundred and twelve from here on, which the ticks
    // close: under the length the stride skips from, so every operation
    // is stamped and the scans' faults are counted to the fault.
    inject
        .window_ops
        .store(512, std::sync::atomic::Ordering::Release);
    // The window in progress closed, and one opened by the closing read.
    // The fixture's first window, opened under the census's gate and
    // closed under the form's, is the one window counted as moved.
    close_window(&db, &r, &keys[0]);
    let moved = db.zpage_counts().census_moved;
    // A window of `reads` reads with a fault each, then `scans` short
    // scans with `faults` faults among them, which the first takes,
    // beside the read that opened it, closed through the ticks.
    let window = |reads: usize, scans: usize, faults: u64| {
        for i in 0..reads {
            inject.add_faults(1);
            r.count(&keys[(i * 7) % keys.len()]).unwrap();
        }
        assert!(scans > 0 || faults == 0, "faults with no scan to take them");
        inject.add_faults(faults);
        for i in 0..scans {
            r.scan(&keys[(i * 13) % keys.len()], 2, kv(&mut |_, _| {}))
                .unwrap();
        }
        close_window(&db, &r, &keys[0]);
    };
    // Whether a long walk asks, in a window of its own, which its close
    // leaves saying no: one scan, and no fault.
    let asks = || -> bool {
        let before = db.zpage_counts().prefetches;
        r.scan(b"", 500, kv(&mut |_, _| {})).unwrap();
        let asked = db.zpage_counts().prefetches - before;
        close_window(&db, &r, &keys[0]);
        asked > 0
    };
    assert!(!asks(), "no scan has faulted: {:?}", db.zpage_counts());
    // One fault in twenty scans asks, and one in twenty-one does not.
    for (scans, faults, want) in [
        (20, 1, true),
        (21, 1, false),
        (40, 2, true),
        (41, 2, false),
        (5, 5, true),
        (30, 0, false),
    ] {
        window(0, scans, faults);
        assert_eq!(
            asks(),
            want,
            "{faults} faults in {scans} scans: {:?}",
            db.zpage_counts()
        );
    }
    // The reads' faults are the reads': ten reads with a fault each beside
    // twenty scans with none ask nothing, and with one of the scans' own
    // they ask.
    window(10, 20, 0);
    assert!(!asks(), "the reads' faults: {:?}", db.zpage_counts());
    window(10, 20, 1);
    assert!(asks(), "the scans' own fault: {:?}", db.zpage_counts());
    // A window with no scan says nothing of them: after scans that
    // faulted, reads that fault leave the walks asking, and after scans
    // that did not, they leave them not.
    window(0, 20, 1);
    window(10, 0, 0);
    assert!(asks(), "the word stands: {:?}", db.zpage_counts());
    window(10, 0, 0);
    assert!(!asks(), "and stands off: {:?}", db.zpage_counts());
    // In a long window the scans say as the window counts them: those
    // among its first sixty-four operations for themselves, and the ones
    // after them by their stamps, one in sixteen, scaled to their count.
    // A read and sixty-three scans that fault nothing, then eight hundred
    // scans with a fault at every other: some fifty of the eight hundred
    // are stamped, with some twenty-five faults, which scaled are four
    // hundred, and the walks ask; the stamps' faults unscaled are under
    // one in twenty of the scans, and the first sixty-four's are none.
    // The window before the long one closed, the long one opened; then
    // the long one closed and a short one opened.
    let long = |n: u64| {
        inject
            .window_ops
            .store(n, std::sync::atomic::Ordering::Release)
    };
    let scans = |n: usize, faulting: fn(usize) -> bool| {
        for i in 0..n {
            if faulting(i) {
                inject.add_faults(1);
            }
            r.scan(&keys[(i * 13) % keys.len()], 2, kv(&mut |_, _| {}))
                .unwrap();
        }
    };
    long(8192);
    close_window(&db, &r, &keys[0]);
    scans(63, |_| false);
    scans(800, |i| i % 2 == 0);
    long(512);
    close_window(&db, &r, &keys[0]);
    assert!(asks(), "the stamped scans' own: {:?}", db.zpage_counts());
    // And the other way: the walks asking, then a read and sixty-three
    // scans with a fault each and three thousand with none, which are
    // sixty-three faults in three thousand and sixty-three scans and ask
    // nothing; the first sixty-four's alone are a fault a scan, and every
    // stamp's faults over the stamps are one in four.
    window(0, 20, 1);
    long(8192);
    close_window(&db, &r, &keys[0]);
    scans(63, |_| true);
    scans(3000, |_| false);
    long(512);
    close_window(&db, &r, &keys[0]);
    assert!(
        !asks(),
        "sixty-three faults in three thousand scans: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!((c.gate, c.census_moved), (2, moved), "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The ask moves the count it is decided by: a page asked for is no fault
/// of the walk that reaches it. Fed back -- forty walks a window that
/// fault one in two where they did not ask and at a residue where they
/// did -- a residue at the line keeps the handle asking window after
/// window, and one under it has the handle ask in every other window,
/// each window without the ask the look that finds the faults again.
#[cfg(target_os = "linux")]
#[test]
fn a_scans_ask_fed_back_holds_at_the_line_and_alternates_under_it() {
    let (dir, db, _model, inject, r, keys, _) =
        compact_store_with("scan-ahead-fed-back", 1 << 20, |_| {});
    // Every operation stamped, as in the test above.
    inject
        .window_ops
        .store(512, std::sync::atomic::Ordering::Release);
    close_window(&db, &r, &keys[0]);
    let moved = db.zpage_counts().census_moved;
    // A window of forty long walks, with `residue` faults among them where
    // they asked and twenty where they did not: whether they asked. The
    // first walk says which, and the second takes the faults.
    let window = |residue: u64| -> bool {
        let before = db.zpage_counts().prefetches;
        for i in 0..40 {
            if i == 1 {
                let asked = db.zpage_counts().prefetches - before;
                inject.add_faults(if asked > 0 { residue } else { 20 });
            }
            r.scan(&keys[(i * 13) % keys.len()], 500, kv(&mut |_, _| {}))
                .unwrap();
        }
        let asked = db.zpage_counts().prefetches - before;
        assert!(
            asked == 0 || asked == 40,
            "a window's walks ask all or none: {asked}"
        );
        close_window(&db, &r, &keys[0]);
        asked > 0
    };
    // Two faults in forty walks is the line: the first window, which did
    // not ask, turns the ask on, and it stays.
    let held: Vec<bool> = (0..5).map(|_| window(2)).collect();
    assert_eq!(held, [false, true, true, true, true], "at the line");
    // One in forty is under it: the window that asked turns the ask off,
    // and the next, which faults as before, turns it on.
    let turned: Vec<bool> = (0..6).map(|_| window(1)).collect();
    assert_eq!(
        turned,
        [true, false, true, false, true, false],
        "under the line"
    );
    let c = db.zpage_counts();
    assert_eq!((c.gate, c.census_moved), (2, moved), "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A window counts whichever threads its handle's operations ran on. A
/// stamped operation reads its own thread's faults at its two ends, and an
/// operation begins and ends on one thread, so the handle may be on
/// another at every operation: a server gives a table's handle to
/// whichever connection asks next. Bound to the thread that opened it, a
/// window closed on another counted for nothing, three in four at four
/// connections. A handle handed to a new thread at every operation, each
/// thread's counter far from every other's as the platform's are, three
/// reads with a fault each and a scan with three by turns: two windows of
/// sixty-four, opened on one thread and closed on another, both counted,
/// each class its own operations and its own faults.
#[cfg(target_os = "linux")]
#[test]
fn a_handle_handed_from_thread_to_thread_counts_every_window() {
    let (dir, db, model, inject) = suspect_store("census-threads");
    inject
        .window_ops
        .store(64, std::sync::atomic::Ordering::Release);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut r = db.reader().unwrap();
    // Two windows and the two operations that open a third.
    for i in 0..130u64 {
        let k = keys[(i as usize * 13) % keys.len()].clone();
        let inject = inject.clone();
        r = std::thread::spawn(move || {
            // This thread's counter: no other's, and under none.
            supdb::ZInject::set_thread_faults_base((130 - i) * 1_000_003);
            if i % 4 != 3 {
                inject.add_faults(1);
                r.count(&k).unwrap();
            } else {
                inject.add_faults(3);
                r.scan(&k, 4, kv(&mut |_, _| {})).unwrap();
            }
            r
        })
        .join()
        .unwrap();
    }
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.census_moved,
            c.census_windows,
            c.census_reads,
            c.census_read_faults,
            c.census_scans,
            c.census_scan_faults,
            c.census_mixed,
        ),
        (0, 2, 96, 96, 32, 96, 0),
        "{c:?}"
    );
    assert_eq!(c.census_t_f_ns, FAULT_40US.as_nanos() as u64, "{c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The gate decides the form an attached cell serves: a store under
/// `Always` with its form files attached is read raw once the gate is set
/// to the raw form by hand, as the controller's trial reads it, with no
/// read, scan or raw serve counted through the form, and through the form
/// again once the gate is set back; every answer the model's.
#[test]
fn the_gate_decides_the_form_an_attached_cell_serves() {
    let dir = scratch("gate");
    let mut db = Db::create(&dir, forced(|o| o.inline_bytes = 1 << 16)).unwrap();
    let model = ordered_load(&mut db, 9000, 0x6A7);
    db.zpages_settle().unwrap();
    let c0 = db.zpage_counts();
    assert!(
        c0.form_files >= 1 && c0.form_files == c0.partitions,
        "{c0:?}"
    );
    assert_eq!(c0.gate, 2, "{c0:?}");
    let keys: Vec<Vec<u8>> = model.keys().step_by(11).cloned().collect();
    let r = db.reader().unwrap();
    let w: &Reader = &db;
    for (gate, served) in [(1u8, false), (0, false), (2, true)] {
        db.zgate_set(gate);
        let before = db.zpage_counts();
        for who in [w, &r] {
            check(who, &model, &keys, &format!("gate {gate}"));
            check_scan(who, &model, &format!("gate {gate}"));
        }
        let after = db.zpage_counts();
        assert_eq!(census_sum(&after), 0, "no census under Always: {after:?}");
        let through = (after.reads
            + after.counts
            + after.scans
            + after.rawserves
            + after.raw_scans)
            - (before.reads + before.counts + before.scans + before.rawserves + before.raw_scans);
        if served {
            assert!(
                after.reads > before.reads && after.scans > before.scans,
                "{after:?}"
            );
        } else {
            assert_eq!(
                through, 0,
                "gate {gate}: nothing counted through the form: {after:?}"
            );
        }
    }
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bytes of the files under `dir` whose names start with `prefix` that
/// the page cache holds: `mincore` over a read-only mapping of each, which
/// faults nothing in, so the kernel's answer and not the store's record of
/// what it asked.
#[cfg(target_os = "linux")]
fn resident_under(dir: &Path, prefix: &str) -> (u64, u64) {
    let page = 4096u64;
    let (mut size, mut resident) = (0u64, 0u64);
    // Each file where it lies: the directory's own, or for a store in one
    // file that is open here its range of the data file
    // (`common::store_place`).
    for path in common::store_paths(dir) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with(prefix) {
            continue;
        }
        let len = common::store_len(&path);
        if len == 0 {
            continue;
        }
        size += len;
        resident += common::cached_pages(&path, 0, len as usize) as u64 * page;
    }
    (size, resident)
}

/// A partition its form file serves drops its raw file and its ordered index
/// from the page cache when asked (`Options::zpages_drop_raw`): with the
/// option the page cache holds a small share of the raw files it holds
/// without it, every partition's install counted, and every read, count and
/// scan answers as before -- what a raw read needs after it comes back from
/// the file.
#[cfg(target_os = "linux")]
#[test]
fn a_partition_its_form_serves_drops_its_raw_pages_when_asked() {
    let mut held = Vec::new();
    for cold in [false, true] {
        let what = format!("drop raw {cold}");
        let dir = scratch(&format!("drop-raw-{cold}"));
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.partition_bytes = Some(160 << 10);
                o.zpages_drop_raw = cold;
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, 5000, 0xC01D);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.form_files >= 3, "{what}: the form files: {c:?}");
        assert_eq!(
            c.raw_dropped,
            if cold { c.form_files } else { 0 },
            "{what}: every install dropped its raw pages: {c:?}"
        );
        let raw = resident_under(&dir, "par-");
        held.push(raw);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, &what);
        check_scan(&db, &model, &what);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    let ((size, warm), (_, cold)) = (held[0], held[1]);
    assert!(
        size > 0 && warm > 0,
        "the raw partitions are resident without the option: {held:?}"
    );
    assert!(
        cold * 4 < warm,
        "dropped, the page cache holds a small share of the raw partitions: {held:?}"
    );
}

/// A store opened over form files attaches them at the open
/// (`Db::z_attach`), and drops the raw pages of the partitions they serve
/// there only when asked (`Options::zpages_drop_raw`): every attach dropped
/// with the option and none without it, whatever else the options time.
/// The attach's flags were a tuple read by position, and the drop read the
/// decode timer's slot once a flag before them went, so a store opened
/// without the drop dropped every partition (the settle's own attaches,
/// which pass no tuple, were right).
#[cfg(target_os = "linux")]
#[test]
fn an_open_drops_the_raw_pages_of_the_partitions_its_forms_serve_only_when_asked() {
    for cold in [false, true] {
        let what = format!("open drop raw {cold}");
        let dir = scratch(&format!("open-drop-raw-{cold}"));
        let opts = |o: &mut Options| {
            o.partition_bytes = Some(160 << 10);
            o.zpages_drop_raw = cold;
        };
        let mut db = Db::create(&dir, forced(opts)).unwrap();
        let model = ordered_load(&mut db, 5000, 0x0DD5);
        db.zpages_settle().unwrap();
        drop(db);
        let db = Db::open(&dir, forced(opts)).unwrap();
        assert!(
            db.options().zpages_hot_raw || db.options().zpages_stride_convert,
            "{what}: the premise, the form files' decodes are timed"
        );
        let c = db.zpage_counts();
        assert!(c.form_files >= 3, "{what}: the form files attached: {c:?}");
        assert_eq!(
            c.raw_dropped,
            if cold { c.form_files } else { 0 },
            "{what}: the open's attaches drop as asked: {c:?}"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, &what);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The keys of the `i`th partition by key order, as the model has them.
#[cfg(target_os = "linux")]
fn keys_of_partition(db: &Db, model: &Model, i: usize) -> Vec<Vec<u8>> {
    let heat = db.zpage_heat();
    let lo = heat[i].lo.clone();
    let hi = heat.get(i + 1).map(|h| h.lo.clone());
    model
        .keys()
        .filter(|k| **k >= lo && hi.as_ref().is_none_or(|h| *k < h))
        .cloned()
        .collect()
}

/// Every live partition served by a form file installed now
/// (`ZCounts::form_files`), those under the floor apart
/// (`ZCounts::small_partitions`): the one reading of "every partition
/// attached" a wait takes. Never the attaches made (`ZCounts::attached`),
/// a count of every attach the store has made, which keeps one for each
/// partition a merge has since retired and each file the hot-raw policy
/// has since released, and so reads every partition served while some are
/// not: seven attaches over six partitions, a merge's two outputs not yet
/// attached, ended a wait before their file was given back.
#[cfg(target_os = "linux")]
fn all_served(c: &supdb::db::ZCounts) -> bool {
    c.form_files + c.small_partitions >= c.partitions
}

/// Each partition's coding by key order, from its form file.
#[cfg(target_os = "linux")]
fn codings(db: &Db) -> Vec<bool> {
    db.zpage_heat().iter().map(|h| h.coded).collect()
}

/// The hot-raw policy's next look waited for (`Options::zpages_hot_raw`):
/// the injected clock moved `by`, and the counts read once the segment
/// work's turn has looked at it.
///
/// The pages of whatever the policy has asked the kernel for are waited
/// for first, in this process's own time (`Db::zpage_hot_asks_in`). The
/// policy gives an ask two seconds of the store's clock, which ten of
/// these looks move it through in some tens of milliseconds, and drops a
/// release whose pages are under half there when they are out: the looks
/// were a bet that the kernel's read would win, and on a hosted runner it
/// lost once, `hot_dropped` one where every test here holds it to none.
#[cfg(target_os = "linux")]
fn hot_look(db: &Db, by: std::time::Duration) {
    let inject = db.options().zpages_inject.clone().unwrap();
    common::wait_for_with(
        || db.zpage_hot_asks_in(),
        || {
            format!(
                "the kernel brought in the pages the hot-raw policy asked for: {:?}",
                db.zpage_counts()
            )
        },
    );
    jobs_ended(db);
    let was = db.zpage_counts().hot_looks;
    inject.advance(by);
    common::wait_past("the hot-raw policy looked", was, || {
        db.zpage_counts().hot_looks
    });
}

/// Looks of the hot-raw policy, each a period on, until `cond` holds of the
/// counts or `max` looks have gone: whether it holds.
#[cfg(target_os = "linux")]
fn hot_until(db: &Db, max: u32, cond: impl Fn(&supdb::db::ZCounts) -> bool) -> bool {
    for _ in 0..max {
        if settled_or(db, &cond) {
            return true;
        }
        hot_look(db, std::time::Duration::from_millis(200));
    }
    settled_or(db, &cond)
}

/// The store's partitions: each put out of this process's page tables and
/// out of the cache where `out`, and read back into the cache otherwise.
#[cfg(target_os = "linux")]
fn partitions_cached(dir: &Path, out: bool) {
    for p in common::store_paths(dir) {
        if !p.file_name().unwrap().to_string_lossy().starts_with("par-") {
            continue;
        }
        if out {
            unmap_pages(&p);
            evict(&p);
        } else {
            drop(common::store_file(&p));
        }
    }
}

/// What a look waits for is the kernel's own count of the pages the policy
/// asked for (`Db::zpage_hot_asks_in`), not a word the engine keeps of
/// having asked. With a release's ask in flight (`asked`): once the ask's
/// read is in, the partitions out of the cache again read as not in, and
/// read back as in. With none: the partitions out of the cache are nobody's
/// to wait for, the word of an ask being taken back at the look that ends
/// it. The partitions are left in the cache either way, as an ask met
/// leaves the asked one.
#[cfg(target_os = "linux")]
fn hot_asks_follow_the_kernel(db: &Db, dir: &Path, asked: bool, what: &str) {
    common::wait_for_with(
        || db.zpage_hot_asks_in(),
        || {
            format!(
                "{what}: the asked partition's pages came: {:?}",
                db.zpage_counts()
            )
        },
    );
    partitions_cached(dir, true);
    assert_eq!(
        db.zpage_hot_asks_in(),
        !asked,
        "{what}: the partitions out of the cache, an ask in flight {asked}: {:?} {:?}",
        resident_under(dir, "par-"),
        db.zpage_counts()
    );
    partitions_cached(dir, false);
    assert!(
        db.zpage_hot_asks_in(),
        "{what}: the partitions read back: {:?} {:?}",
        resident_under(dir, "par-"),
        db.zpage_counts()
    );
}

/// Under the controller with the hot-raw policy (`Options::zpages_hot_raw`),
/// once the form is installed, the partition whose decodes cost the most is
/// released to the raw form -- its form file taken out of its cell and left
/// on disk, the partition declined under the policy, its reads going raw and
/// counted -- where the form files and the raw partitions together stay
/// within the release share of the budget, and not where they would not;
/// a partition under the floor is left served however much room there is;
/// once the budget falls under the files and the raw partitions past the
/// fill share, the coldest raw partition's file is attached again, and the
/// store serves every partition from its form file as before. Every read
/// and scan answers as the raw form does across each move. Without the
/// option nothing is released however hot a partition reads.
#[cfg(target_os = "linux")]
#[test]
fn the_controller_serves_the_hottest_partition_raw_within_the_budget() {
    for on in [true, false] {
        let what = format!("hot raw {on}");
        let (dir, db, model, inject) = auto_store_with(
            &format!("auto-hotraw-{on}"),
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = on;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        // A decode priced by the seam, so that the heat is the decodes.
        inject.set_decode_cost(std::time::Duration::from_micros(10));
        let c = db.zpage_counts();
        assert!(
            c.form_files >= 5,
            "{what}: partitions to choose from: {c:?}"
        );
        assert_eq!(
            c.form_files, c.partitions,
            "{what}: every partition served: {c:?}"
        );
        let (partitions, total) = (c.partitions, c.file_bytes);
        let hot = keys_of_partition(&db, &model, 2);
        let heat = |db: &Db| heat_up(db, &hot, 100_000);
        if on {
            // The release share of the budget filled by the form files
            // themselves: no room for a raw partition.
            inject.set_budget(total * 100 / 75 + 1);
            hot_look(&db, std::time::Duration::from_millis(200));
            heat(&db);
            hot_look(&db, std::time::Duration::from_millis(200));
            heat(&db);
            hot_look(&db, std::time::Duration::from_millis(200));
            let c = db.zpage_counts();
            assert_eq!((c.hot_raw, c.hot_raw_now), (0, 0), "{what}: no room: {c:?}");
            // Room for one partition's raw form and no more: the line at the
            // files plus one and a half times what a release adds, a raw
            // partition less its form file, the raw partition read as the
            // records and the hash slots the model counts (the ordered index
            // comes with it, a few percent more). The hot one is released at
            // the look after the heat shows.
            let file_one = total / partitions;
            let raw_one = (c.model_record_bytes + c.model_hash_bytes) / partitions;
            assert!(
                raw_one > file_one,
                "{what}: the raw form over the file: {c:?}"
            );
            let line = total + (raw_one - file_one) * 3 / 2;
            inject.set_budget(line * 100 / 75);
            heat(&db);
            // The look asks for the raw pages; the look after, with the
            // pages resident, takes the form file out of its cell.
            hot_look(&db, std::time::Duration::from_millis(200));
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw, c.form_files),
                (1, 0, partitions),
                "{what}: asked, still served: {c:?}"
            );
            hot_asks_follow_the_kernel(&db, &dir, true, &format!("{what}: asked"));
            // And the looks wait for it (`hot_look`). The asked pages are
            // put out of the cache again and come back a third of a second
            // on, a kernel slower than the looks by more than the hosted
            // runner's was: ten looks take some tens of milliseconds and
            // move the store's clock through the whole of the ask's wait,
            // so looks that did not wait would find the pages gone when it
            // is out and drop the ask.
            partitions_cached(&dir, true);
            let late = {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    partitions_cached(&dir, false);
                })
            };
            assert!(
                hot_until(&db, 10, |c| c.hot_raw >= 1),
                "{what}: the hot partition released: {:?}",
                db.zpage_counts()
            );
            late.join().unwrap();
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.hot_asks,
                    c.hot_dropped,
                    c.hot_raw,
                    c.hot_raw_now,
                    c.form_files
                ),
                (1, 0, 1, 1, partitions - 1),
                "{what}: the hot partition released: {c:?}"
            );
            hot_asks_follow_the_kernel(&db, &dir, false, &format!("{what}: released"));
            assert_eq!(c.hot_back, 0, "{what}: {c:?}");
            // Its reads go raw and are counted; the others' still through
            // the form. Every value as the model has it.
            let before = db.zpage_counts();
            check(&r, &model, &hot, &format!("{what}: released, raw"));
            let after = db.zpage_counts();
            assert!(
                after.rawserves > before.rawserves,
                "{what}: the released partition read raw: {before:?} {after:?}"
            );
            let cold = keys_of_partition(&db, &model, 0);
            let before = db.zpage_counts();
            check(&r, &model, &cold, &format!("{what}: served"));
            let after = db.zpage_counts();
            assert!(
                after.reads > before.reads,
                "{what}: a served partition read through the form: {before:?} {after:?}"
            );
            check_scan(&r, &model, &format!("{what}: scans across a raw partition"));
            // Another look with the hot one raw: its own reads keep it the
            // hottest, the checks above read the others past the floor, and
            // there is no room for a second: nothing moves.
            heat(&db);
            hot_look(&db, std::time::Duration::from_millis(200));
            hot_look(&db, std::time::Duration::from_millis(200));
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw, c.hot_back, c.hot_raw_now),
                (1, 1, 0, 1),
                "{what}: one released and nothing more: {c:?}"
            );
            // The budget under the form files and the raw partition past the
            // fill share: the raw one's file attached again. The raw one's
            // form file, out of its cell, is dropped from the cache first,
            // so that only an ask brings its pages before the wait is out
            // (`Maint::z_hot_back_or_ask`); the served ones' mapped
            // pages stay.
            for path in common::store_paths(&dir) {
                if path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("zpg-")
                {
                    evict(&path);
                }
            }
            let evicted = resident_under(&dir, "zpg-");
            assert!(
                evicted.1 + file_one / 2 <= evicted.0,
                "{what}: the raw partition's form file out of the cache: {evicted:?} {file_one}"
            );
            inject.set_budget(total);
            hot_look(&db, std::time::Duration::from_millis(200));
            let c = db.zpage_counts();
            // Asked at the look that decides it, the raw form serving
            // until the pages are there: the reads still go raw.
            assert_eq!(
                (c.hot_back_asks, c.hot_back, c.hot_raw_now, c.form_files),
                (1, 0, 1, partitions - 1),
                "{what}: the way back asked: {c:?}"
            );
            let before = db.zpage_counts();
            check(&r, &model, &hot, &format!("{what}: asked, raw"));
            let after = db.zpage_counts();
            assert!(
                after.rawserves > before.rawserves,
                "{what}: read raw while asked: {before:?} {after:?}"
            );
            // What a look waits for is the kernel's own count of the
            // asked file (`Db::zpage_hot_asks_in`), not a word the
            // engine keeps of having asked: once the ask's read is in,
            // the file out of the cache again reads as not in, and
            // read back as in.
            let zpgs = || {
                common::store_paths(&dir)
                    .into_iter()
                    .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("zpg-"))
            };
            common::wait_for_with(
                || db.zpage_hot_asks_in(),
                || {
                    format!(
                        "{what}: the asked file's pages came: {:?}",
                        db.zpage_counts()
                    )
                },
            );
            zpgs().for_each(|p| evict(&p));
            assert!(
                !db.zpage_hot_asks_in(),
                "{what}: the asked file out of the cache reads as not in: {:?}",
                resident_under(&dir, "zpg-")
            );
            zpgs().for_each(|p| drop(common::store_file(&p)));
            assert!(
                db.zpage_hot_asks_in(),
                "{what}: the asked file read back reads as in: {:?}",
                resident_under(&dir, "zpg-")
            );
            // The pages are there at the next look, which waits for
            // them (`hot_look`), and the file is attached with them.
            assert!(
                hot_until(&db, 8, |c| c.hot_back >= 1),
                "{what}: the way back taken: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_back_asks, c.hot_back_waited),
                (1, 0),
                "{what}: taken with the pages there: {c:?}"
            );
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_back, c.hot_raw_now, c.form_files),
                (1, 0, partitions),
                "{what}: the way back: {c:?}"
            );
            check(&r, &model, &hot, &format!("{what}: served again"));
        } else {
            inject.set_budget(total * 4);
            for _ in 0..3 {
                heat(&db);
                advance_tick(&db, std::time::Duration::from_millis(200));
            }
            wait_steps(&db, 5);
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_raw, c.hot_looks, c.form_files),
                (0, 0, partitions),
                "{what}: {c:?}"
            );
        }
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A budget `auto_store_with`'s form files fit in together and its raw form
/// does not: the page cache of a store out of core whose forms can be asked
/// back whole.
#[cfg(target_os = "linux")]
const FORMS_FIT: u64 = 2 << 20;

/// Form files the page cache cannot hold together are not all asked for when
/// the scans come back (`Maint::z_rewarm_look`): asked whole, each pushes out
/// the one before it, and a store of thirty million keys under 256 MiB asked
/// for 2.2 GB, stalled its scans past `REWARM_QUIET` by it and took the stall
/// for the next quiet stretch. What stands in the cache is counted against
/// the budget, the raw segments with it, and the cold files are asked for
/// while they fit beside it: with everything out of the cache, none under a
/// budget no file fits, all but one at a budget short of the files, and
/// every one at their size; one file out, that one where the budget is short
/// of the files by a page, and none where the raw segments stand in the room
/// it would take.
#[cfg(target_os = "linux")]
#[test]
fn form_files_the_cache_cannot_hold_are_not_asked_for() {
    let ms = std::time::Duration::from_millis;
    let (dir, mut db, model, inject) = auto_store_with(
        "auto-rewarm-unfit",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_hot_raw = false;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
            o.l0_trigger = 64;
            o.merge_plan_idle = false;
        },
        |_| {},
    );
    inject.set_slack(1 << 30);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    let bytes = db.zpage_counts().file_bytes;
    assert!(
        bytes > 1 << 20,
        "past the budget the store runs at: {bytes}"
    );
    let files = form_files(&dir);
    let n = files.len() as u64;
    let pars: Vec<PathBuf> = common::store_paths(&dir)
        .into_iter()
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.ends_with(".sup") || name.starts_with("ord-")
        })
        .collect();
    let out = |files: &[PathBuf]| {
        for p in files {
            unmap_pages(p);
            evict(p);
        }
    };
    let quiet_then_a_scan = |db: &Db, budget: u64| {
        let was = db.zpage_counts();
        inject.set_budget(budget);
        for _ in 0..5 {
            advance_tick(db, ms(300));
        }
        let mut one = 0usize;
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        assert_eq!(one, 1, "the scan");
        advance_tick(db, ms(200));
        advance_tick(db, ms(200));
        let c = db.zpage_counts();
        common::wait_for("the rewarm's asks made", || {
            let c = db.zpage_counts();
            c.rewarm_ends == c.rewarms
        });
        (
            c.rewarms - was.rewarms,
            c.rewarm_files - was.rewarm_files,
            c.rewarms_unfit - was.rewarms_unfit,
        )
    };
    let all_in = |what: &str| {
        common::wait_for(what, || {
            let (size, warm) = resident_under(&dir, "zpg-");
            warm >= size
        });
    };
    out(&pars);
    out(&files);
    let (size, cold) = resident_under(&dir, "zpg-");
    assert!(
        cold * 10 < size,
        "the form files out of the cache: {cold} of {size}"
    );
    assert_eq!(quiet_then_a_scan(&db, 4096), (0, 0, 1), "no file fits");
    let (size, cold) = resident_under(&dir, "zpg-");
    assert!(cold * 4 < size, "nothing asked for: {cold} of {size}");
    out(&pars);
    out(&files);
    assert_eq!(
        quiet_then_a_scan(&db, bytes - 1),
        (1, n - 1, 1),
        "a byte short"
    );
    out(&pars);
    out(&files);
    // With what the scan reads of the raw segments beside them.
    assert_eq!(
        quiet_then_a_scan(&db, bytes + (64 << 10)),
        (1, n, 0),
        "their size"
    );
    all_in("every file back");
    // One file out, and its size past the room by a page.
    out(&files[..1]);
    let one = common::store_len(&files[0]);
    assert!(one > 8 * 4096, "a file of pages: {one}");
    out(&pars);
    assert_eq!(
        quiet_then_a_scan(&db, bytes - one / 20),
        (0, 0, 1),
        "no room"
    );
    assert_eq!(
        quiet_then_a_scan(&db, bytes + (64 << 10)),
        (1, 1, 0),
        "the one file out"
    );
    all_in("the one file back");
    // A level-0 piece larger than the file: it stands in the room.
    let had = common::store_paths(&dir);
    for i in 0..4000 {
        db.append(format!("zz-piece-{i:05}").as_bytes(), &[i as u8; 200]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    let mut piece = 0u64;
    common::wait_for("the piece landed", || {
        wait_steps(&db, 1);
        piece = common::store_paths(&dir)
            .iter()
            .filter(|p| !had.contains(p) && p.extension().is_some_and(|e| e == "sup"))
            .map(common::store_len)
            .sum();
        piece > 0 && db.levels().0 > 0
    });
    assert!(piece > 2 * one, "a piece of {piece} over a file of {one}");
    out(&files[..1]);
    assert_eq!(
        quiet_then_a_scan(&db, bytes + piece / 2),
        (0, 0, 1),
        "the room is the piece's"
    );
    assert_eq!(
        quiet_then_a_scan(&db, bytes + 2 * piece),
        (1, 1, 0),
        "room beside the piece"
    );
    check(&r, &model, &keys, "after");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Out of core with the form installed, the scans that come back after a
/// stretch without one have the form files the page cache has lost asked
/// for whole: every form file dropped from
/// the cache, a second and a half of the injected clock with no scan, then
/// a scan of one entry, and the look after it asks for each file under the
/// share resident and the files come back; a scan with no quiet stretch
/// before it asks for nothing again. The scan that brings the look is of one entry,
/// so that the scan's own faults are not what brings the files back, and
/// the writer's, since a handle counts its scans once a commit. With
/// `Options::zpages_rewarm_trims` the rewarm trims the allocator before it
/// asks, once a rewarm, and without it asks with no trim.
#[cfg(target_os = "linux")]
#[test]
fn scans_after_a_quiet_stretch_have_the_cold_form_files_asked_for() {
    for trims in [true, false] {
        let what = format!("rewarm trims {trims}");
        let (dir, db, model, inject) = auto_store_with(
            &format!("auto-rewarm-true-{trims}"),
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_rewarm_trims = trims;
                o.zpages_hot_raw = false;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        inject.set_slack(1 << 30);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        // Room for the form files together, which the store alone is past.
        inject.set_budget(FORMS_FIT);
        let n = db.zpage_counts().form_files;
        assert!(n >= 5, "{what}: form files: {:?}", db.zpage_counts());
        // Every form file out of the cache: this process's mappings of it
        // unmapped, then its pages dropped.
        for p in form_files(&dir) {
            unmap_pages(&p);
            evict(&p);
        }
        let (size, cold) = resident_under(&dir, "zpg-");
        assert!(
            cold * 10 < size,
            "{what}: the form files out of the cache: {cold} of {size}"
        );
        // A stretch with no scan, then a scan of one entry.
        for _ in 0..5 {
            advance_tick(&db, std::time::Duration::from_millis(300));
        }
        let mut one = 0usize;
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        assert_eq!(one, 1, "{what}: the scan");
        advance_tick(&db, std::time::Duration::from_millis(200));
        advance_tick(&db, std::time::Duration::from_millis(200));
        let c = db.zpage_counts();
        assert_eq!(c.rewarms, 1, "{what}: one rewarm: {c:?}");
        assert!(
            c.rewarm_files + 1 >= n,
            "{what}: every cold file asked for: {c:?}"
        );
        // The asks land in the cache.
        common::wait_for_with(
            || resident_under(&dir, "zpg-").1 * 10 >= size * 9,
            || {
                format!(
                    "{what}: the form files back in the cache: {} of {size}",
                    resident_under(&dir, "zpg-").1
                )
            },
        );
        // The trim runs on the rewarm's thread before its asks, so the
        // files back in the cache are past it.
        assert_eq!(
            db.zpage_counts().rewarm_trims,
            u64::from(trims),
            "{what}: the trim before the asks: {:?}",
            db.zpage_counts()
        );
        // A scan with no quiet stretch before it asks for nothing more, the
        // files out of the cache again so that there would be something to
        // ask for.
        for p in form_files(&dir) {
            unmap_pages(&p);
            evict(&p);
        }
        let (size, cold) = resident_under(&dir, "zpg-");
        assert!(
            cold * 10 < size,
            "{what}: the form files out of the cache again: {cold} of {size}"
        );
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, std::time::Duration::from_millis(200));
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, std::time::Duration::from_millis(200));
        assert_eq!(
            db.zpage_counts().rewarms,
            1,
            "{what}: no rewarm without the quiet: {:?}",
            db.zpage_counts()
        );
        assert_eq!(
            db.zpage_counts().rewarm_trims,
            u64::from(trims),
            "{what}: a trim a rewarm: {:?}",
            db.zpage_counts()
        );
        // A quiet stretch whose scans find every form file in the cache
        // asks for none: the rewarm reads each file's share resident
        // (`ZFile::pages_resident`) and leaves a whole one.
        for p in form_files(&dir) {
            let _ = common::store_file(&p);
        }
        common::wait_for(&format!("{what}: the form files read back whole"), || {
            form_files(&dir).iter().all(|p| {
                let len = common::store_len(p) as usize;
                cached_pages(p, 0, len) >= len.div_ceil(4096)
            })
        });
        for _ in 0..5 {
            advance_tick(&db, std::time::Duration::from_millis(300));
        }
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, std::time::Duration::from_millis(200));
        advance_tick(&db, std::time::Duration::from_millis(200));
        assert_eq!(
            db.zpage_counts().rewarms,
            1,
            "{what}: no rewarm over files in the cache: {:?}",
            db.zpage_counts()
        );
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The store's raw files paged out under it: every partition and ordered
/// index of `dir` with this process's mappings of it unmapped and its pages
/// dropped, and what they hold and what of it the cache holds after.
#[cfg(target_os = "linux")]
fn evict_raw(dir: &Path) -> (u64, u64) {
    for p in common::store_paths(dir) {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("par-") || name.starts_with("ord-") {
            unmap_pages(&p);
            evict(&p);
        }
    }
    raw_resident(dir)
}

/// What the store's partitions and ordered indexes hold, and what of it
/// the page cache holds.
#[cfg(target_os = "linux")]
fn raw_resident(dir: &Path) -> (u64, u64) {
    let (ps, pr) = resident_under(dir, "par-");
    let (os, or) = resident_under(dir, "ord-");
    (ps + os, pr + or)
}

/// A settle that asked for the raw form's files maps what came back.
/// Every partition and ordered index is put out of the cache and out of
/// the store's page tables; the settle asks for them and waits, and the
/// partitions' record regions are mapped when it returns. With no room in the group
/// nothing is asked, and nothing is mapped: the mapping reads no region
/// the ask left out. And a region the scans have faulted in is mapped
/// either way, which is what the count is of.
#[test]
#[cfg(target_os = "linux")]
fn a_settle_maps_the_raw_files_it_asked_back() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Room {
        All,
        /// All, the first file asked coming in after the rest.
        AllLate,
        Half,
        /// For half of the ordered indexes and no partition.
        Indexes,
        None,
    }
    for room in [
        Room::All,
        Room::AllLate,
        Room::Half,
        Room::Indexes,
        Room::None,
    ] {
        let what = format!("raw maps room {room:?}");
        let (dir, db, model, inject) = auto_store_with(
            &format!("auto-rawmaps-true-{room:?}"),
            1 << 30,
            0.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        for _ in 0..3 {
            advance_tick(&db, std::time::Duration::from_millis(100));
        }
        let c = db.zpage_counts();
        assert_eq!(c.gate, 0, "{what}: the raw form serves: {c:?}");
        let (size, cold) = evict_raw(&dir);
        assert!(
            size > 0 && cold * 10 < size,
            "{what}: the raw files out of the cache: {cold} of {size}"
        );
        inject.set_slack(match room {
            Room::All | Room::AllLate => 1 << 30,
            Room::Half => size / 2,
            Room::Indexes => resident_under(&dir, "ord-").0 / 2,
            Room::None => 0,
        });
        let (recs, ord) = db.raw_mapped_share().expect("the page tables are readable");
        assert!(
            recs < 0.1 && ord < 0.1,
            "{what}: the files out of the page tables: records {recs:.2}, indexes {ord:.2}"
        );
        // The first file asked, an ordered index, read in after the rest
        // and inside the wait's stall limit: the wait that ended once the
        // asked bytes together were back left it unmapped.
        if room == Room::AllLate {
            inject.ask_first_late(80);
        }
        let mut db = db;
        db.settle().unwrap();
        let c = db.zpage_counts();
        let (recs, ord) = db.raw_mapped_share().unwrap();
        let warm = raw_resident(&dir).1;
        match room {
            Room::All | Room::AllLate => {
                assert!(c.raw_settles == 1 && c.raw_maps > 0, "{what}: {c:?}");
                assert!(
                    warm * 10 >= size * 9 && recs >= 0.9 && ord >= 0.9,
                    "{what}: the files back and mapped: {warm} of {size} resident, \
                     records {recs:.2} and indexes {ord:.2} mapped"
                );
            }
            Room::Half => {
                // The ordered indexes are asked first and all come back;
                // the room ends among the partitions, and a partition the
                // ask left out is neither read nor mapped.
                assert!(
                    c.raw_settles == 1 && c.raw_maps > 0 && c.raw_rewarm_short > 0,
                    "{what}: {c:?}"
                );
                assert!(
                    warm * 10 < size * 8 && recs > 0.1 && recs < 0.8 && ord >= 0.9,
                    "{what}: what was asked back is mapped and the rest left out: {warm} of \
                     {size} resident, records {recs:.2} and indexes {ord:.2} mapped"
                );
            }
            Room::Indexes => {
                assert!(
                    c.raw_settles == 1 && c.raw_maps > 0 && c.raw_rewarm_short > 0,
                    "{what}: {c:?}"
                );
                assert!(
                    recs < 0.1 && ord > 0.1 && ord < 0.8,
                    "{what}: the indexes asked back are mapped, and no index or partition \
                     the ask left out: records {recs:.2} and indexes {ord:.2} mapped"
                );
            }
            Room::None => {
                assert!(c.raw_settles == 0 && c.raw_maps == 0, "{what}: {c:?}");
                assert!(
                    warm * 10 < size && recs < 0.1 && ord < 0.1,
                    "{what}: nothing asked beyond the room, and nothing read to be \
                     mapped: {warm} of {size} resident, records {recs:.2}"
                );
            }
        }
        // The scans answer the model, and what they read is mapped whatever
        // the option.
        check_scan(&db, &model, &what);
        assert!(
            db.raw_mapped_share().unwrap().0 > 0.5,
            "{what}: a scan of the store maps what it reads"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// With the raw form serving -- the store in core, no form installed --
/// the scans that come back after a stretch without one ask for none of
/// the raw files the page cache has lost, and a settle asks for them and
/// returns with them back: every partition and ordered index out of the
/// cache, a second and a half of the injected clock with no scan, then a
/// scan of one entry, which asks nothing, then a settle. The scan that
/// brings the look is of one entry, so that its own faults are not what
/// brings the files back.
#[cfg(target_os = "linux")]
#[test]
fn a_settle_asks_for_the_cold_raw_files_and_the_scans_after_a_quiet_stretch_do_not() {
    {
        let room = 1u64 << 30;
        let what = format!("raw rewarm room {room}");
        let (dir, db, model, inject) = auto_store_with(
            &format!("auto-rawrewarm-true-false-{room}"),
            1 << 30,
            0.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        inject.set_slack(room);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        for _ in 0..3 {
            advance_tick(&db, std::time::Duration::from_millis(100));
        }
        let c = db.zpage_counts();
        assert_eq!(c.gate, 0, "{what}: the raw form serves: {c:?}");
        assert!(c.partitions >= 4, "{what}: partitions: {c:?}");
        let (size, cold) = evict_raw(&dir);
        assert!(
            size > 0 && cold * 10 < size,
            "{what}: the raw files out of the cache: {cold} of {size}"
        );
        // A stretch with no scan, then a scan of one entry.
        for _ in 0..5 {
            advance_tick(&db, std::time::Duration::from_millis(300));
        }
        let mut one = 0usize;
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        assert_eq!(one, 1, "{what}: the scan");
        advance_tick(&db, std::time::Duration::from_millis(200));
        advance_tick(&db, std::time::Duration::from_millis(200));
        // The scans ask for nothing of the raw form's files.
        let c = db.zpage_counts();
        assert_eq!(
            (c.raw_rewarms, c.raw_rewarm_files, c.raw_rewarm_short),
            (0, 0, 0),
            "{what}: {c:?}"
        );
        let warm = raw_resident(&dir).1;
        assert!(
            warm * 2 < size,
            "{what}: the raw files left out: {warm} of {size}"
        );
        // A scan with no quiet stretch before it asks for nothing more, the
        // files out of the cache again so that there would be something to
        // ask for.
        let (size, cold) = evict_raw(&dir);
        assert!(
            cold * 10 < size,
            "{what}: the raw files out of the cache again: {cold} of {size}"
        );
        let before = db.zpage_counts();
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, std::time::Duration::from_millis(200));
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, std::time::Duration::from_millis(200));
        let c = db.zpage_counts();
        assert_eq!(
            (c.raw_rewarms, c.raw_rewarm_short),
            (before.raw_rewarms, before.raw_rewarm_short),
            "{what}: no raw rewarm without the quiet: {c:?}"
        );
        // A settle is a rest: it asks for the cold raw files within the
        // room and returns with them back, with nothing to wait for after.
        let mut db = db;
        db.settle().unwrap();
        let c = db.zpage_counts();
        let warm = raw_resident(&dir).1;
        assert_eq!(c.raw_settles, 1, "{what}: the settle's asks: {c:?}");
        assert!(
            warm * 10 >= size * 9,
            "{what}: the raw files back as the settle returns: {warm} of {size}"
        );
        let r = db.reader().unwrap();
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Under a cipher a settle's asks for the raw form's files are asks for
/// their envelopes: the store's
/// files are read through its cache from the kernel's cache of the
/// ciphertext, which is what a first read waits on the device for, so the
/// asks go through the mapping each file is read by and reach the envelope
/// behind it. A store reopened with every envelope out of the page cache
/// and room in the group has them asked for and back as the settle
/// returns, with nothing decrypted for the asking; and with no room every
/// one is counted short and left. An
/// ask made of the bytes a paged mapping lends unasked measured files of
/// none and asked for nothing.
///
/// And what the ask brought back is mapped, which under a cipher is the
/// ciphertext a fill reads its chunk through: the envelopes' pages for the
/// record regions and the ordered indexes are in this process's page
/// tables as the settle returns, and where nothing was asked nothing is
/// mapped. A map made of the bytes a paged mapping
/// lends unasked would have mapped none either; it decrypts nothing.
///
/// And the first envelope asked coming in late (`ZInject::ask_first_late`)
/// is waited for and mapped with the rest: the late ask is a mapping of the
/// file by its name, which under a cipher is the vault's (`vault::map`),
/// since a mapping by the path alone opens nothing in a directory that
/// cannot exist and asks for nothing.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_settles_raw_rewarm_under_a_cipher_asks_for_the_envelopes_and_decrypts_nothing() {
    for (room, late) in [(1u64 << 30, false), (1 << 30, true), (0, false)] {
        let what = format!("raw rewarm under a cipher room {room} late {late}");
        let dir = scratch(&format!("rawrewarm-cipher-true-{room}-true-{late}"));
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(1 << 30);
        inject.set_slack(room);
        let opts = || Options {
            zpages_inject: Some(inject.clone()),
            partition_bytes: Some(400 << 10),
            encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
                common::Gcm::new(&[0x5c; 32]),
                common::Gcm::new,
            )),
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts()).unwrap();
        let model = ordered_load(&mut db, 20_000, 0x4A9);
        db.settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (c.raw_settles, c.raw_rewarm_files),
            (0, 0),
            "{what}: nothing asked of files just written: {c:?}"
        );
        db.close().unwrap();
        // Every envelope out of the page cache, with no mapping of this
        // process over it: the store is closed.
        for p in common::store_paths(&dir) {
            if p.file_name().unwrap().to_string_lossy().starts_with("x-") {
                evict(&p);
            }
        }
        let (size, cold) = resident_under(&dir, "x-");
        assert!(
            size > 0 && cold * 10 < size,
            "{what}: the envelopes out of the cache: {cold} of {size}"
        );
        let mut db = Db::open(&dir, opts()).unwrap();
        let (_, opened) = resident_under(&dir, "x-");
        assert!(
            opened * 2 < size,
            "{what}: the open read a few chunks a file: {opened} of {size}"
        );
        let fills = db
            .cipher_counts()
            .expect("a store under a cipher")
            .cache
            .fills;
        // What the open's few reads left a read of the records to fault
        // on. The ordered indexes of this store are a few chunks each and
        // the open has read them whole, so nothing is said of them before.
        let (recs0, _) = db.raw_mapped_share().expect("the page tables are readable");
        assert!(
            recs0 < 0.5,
            "{what}: the records' ciphertext all but out of the page tables: {recs0:.2}"
        );
        if late {
            inject.ask_first_late(80);
        }
        db.settle().unwrap();
        let c = db.zpage_counts();
        let (_, warm) = resident_under(&dir, "x-");
        let (recs, ord) = db.raw_mapped_share().unwrap();
        match room > 0 {
            true => {
                assert_eq!(c.raw_settles, 1, "{what}: the settle's asks: {c:?}");
                assert!(
                    c.raw_rewarm_files >= 4 && c.raw_rewarm_bytes * 2 > size,
                    "{what}: the cold envelopes measured and asked for: {c:?} of {size}"
                );
                assert_eq!(c.raw_rewarm_short, 0, "{what}: {c:?}");
                assert!(
                    warm * 10 >= size * 8,
                    "{what}: the envelopes back as the settle returns: {warm} of {size}"
                );
                assert!(c.raw_maps > 0, "{what}: the settle mapped: {c:?}");
                assert!(
                    recs >= 0.9 && ord >= 0.9,
                    "{what}: what came back is mapped: records {recs:.2}, indexes {ord:.2}"
                );
            }
            false => {
                assert_eq!(
                    (c.raw_settles, c.raw_rewarm_files, c.raw_maps),
                    (0, 0, 0),
                    "{what}: nothing asked beyond the room, and nothing mapped: {c:?}"
                );
                assert!(
                    c.raw_rewarm_short >= 4,
                    "{what}: every cold envelope short: {c:?}"
                );
                assert!(
                    warm * 2 < size && recs <= recs0 + 0.05,
                    "{what}: the envelopes left out and unmapped: {warm} of {size}, \
                     records {recs0:.2} -> {recs:.2}"
                );
            }
        }
        assert_eq!(
            db.cipher_counts().unwrap().cache.fills,
            fills,
            "{what}: the asks and the mapping decrypted nothing"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A rewarm due while a merge is in flight waits for the merge's landing,
/// and is made at the look after it: a stretch of 300 ms of the injected
/// clock with no scan makes one due at the quarter second the quiet is,
/// and the merge, which rewrites the first partition, is held in flight;
/// every form file is out of the cache when the scans come back.
#[cfg(target_os = "linux")]
#[test]
fn a_rewarm_due_beside_a_merge_in_flight_waits_for_its_landing() {
    let ms = std::time::Duration::from_millis;
    {
        let what = "rewarm beside false quiet 250".to_string();
        let (dir, mut db, mut model, inject) = auto_store_with(
            "auto-rewarm-beside-false-250",
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = false;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
                o.l0_trigger = 1;
            },
            |_| {},
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        // Room for the form files together, which the store alone is past.
        inject.set_budget(FORMS_FIT);
        let n = db.zpage_counts().form_files;
        assert!(n >= 5, "{what}: form files: {:?}", db.zpage_counts());
        // A merge of the first partition, held in flight: its lowest keys
        // written again and sealed, the landing planning the merge. The
        // hold is released on the way out of a failed assertion too, since
        // the store's drop joins the merge.
        struct Release<'a>(&'a Db);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.hold_merge_landing(false);
            }
        }
        db.hold_merge_landing(true);
        let mut rng = Rng(0x5EED);
        for k in keys.iter().take(50) {
            let v = suite_value(&mut rng);
            db.put(k, &v);
            model.insert(k.clone(), vec![v]);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        let release = Release(&db);
        common::wait_for("a merge of the first partition", || {
            db.stats().merges_in_flight >= 1
        });
        // A scan the looks have seen, so that the stretch below is
        // counted from it; then every form file out of the cache.
        let mut one = 0usize;
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, ms(100));
        for p in form_files(&dir) {
            unmap_pages(&p);
            evict(&p);
        }
        let r0 = db.zpage_counts().rewarms;
        // 300 ms with no scan, then a scan.
        advance_tick(&db, ms(200));
        advance_tick(&db, ms(200));
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, ms(100));
        advance_tick(&db, ms(100));
        let c = db.zpage_counts();
        assert_eq!(c.rewarms, r0, "{what}: no rewarm yet: {c:?}");
        // 1.6 s with no scan, then a scan: still none beside the merge.
        for _ in 0..8 {
            advance_tick(&db, ms(200));
        }
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, ms(100));
        advance_tick(&db, ms(100));
        let c = db.zpage_counts();
        assert_eq!(c.rewarms, r0, "{what}: waiting for the merge: {c:?}");
        assert!(
            db.stats().merges_in_flight >= 1,
            "{what}: the merge still held"
        );
        // The merge lands; a rewarm waiting for it is made at the next look.
        db.hold_merge_landing(false);
        common::wait_for("the merge's landing", || db.stats().merges_in_flight == 0);
        advance_tick(&db, ms(100));
        advance_tick(&db, ms(100));
        let c = db.zpage_counts();
        assert_eq!(
            c.rewarms - r0,
            1,
            "{what}: the rewarm made at the merge's landing: {c:?}"
        );
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(release);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The rewarm's look taken at every turn of the segment work's loop
/// (`Options::zpages_rewarm_every_turn`): with the injected clock standing
/// still past a quiet stretch, the scan that ends it has the cold form
/// files asked for within a few turns, where without the option the look
/// waits for the controller's next step, which a clock that does not move
/// never brings -- and the step, once the clock moves, makes the same one
/// rewarm. Every form file is out of the cache when the scans come back,
/// so the one rewarm asks for each of them.
#[cfg(target_os = "linux")]
#[test]
fn a_rewarm_is_asked_for_at_the_turn_after_the_scan_and_not_the_step() {
    let ms = std::time::Duration::from_millis;
    for every in [true, false] {
        let what = format!("rewarm every turn {every}");
        let (dir, mut db, mut model, inject) = auto_store_with(
            &format!("auto-rewarm-turn-{every}"),
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_rewarm_every_turn = every;
                o.zpages_hot_raw = false;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until(&db, 400, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        // Room for the form files together, which the store alone is past.
        inject.set_budget(FORMS_FIT);
        let n = db.zpage_counts().form_files;
        assert!(n >= 5, "{what}: form files: {:?}", db.zpage_counts());
        // Keys written and committed and left unsealed, as a burst leaves
        // them: a scan of a store with nothing unsealed takes the drained
        // walk, which the forms' regime does not count, and the look reads
        // the scans by that count (`Shared::scans_life`).
        let mut rng = Rng(0x5EED);
        for k in keys.iter().take(50) {
            let v = suite_value(&mut rng);
            db.put(k, &v);
            model.insert(k.clone(), vec![v]);
        }
        db.commit().unwrap();
        assert_eq!(db.stats().merges_in_flight, 0, "{what}: nothing merging");
        // A scan the looks have seen, then every form file out of the
        // cache and 600 ms of the clock with no scan. The quiet is counted
        // from the first look that finds no scan since the last, and the
        // clock here moves 200 ms at a step with no turn between the
        // steps, so a stretch of two steps measures one of them: 600 ms
        // is a quarter second's quiet by every look's count.
        let mut one = 0usize;
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        advance_tick(&db, ms(100));
        for p in form_files(&dir) {
            unmap_pages(&p);
            evict(&p);
        }
        for _ in 0..3 {
            advance_tick(&db, ms(200));
        }
        let (r0, f0) = (db.zpage_counts().rewarms, db.zpage_counts().rewarm_files);
        // The scan that ends the stretch, and the clock left where it is.
        db.scan(b"", 1, kv(&mut |_, _| one += 1)).unwrap();
        if every {
            common::wait_past(&format!("{what}: the rewarm at a turn"), r0, || {
                db.zpage_counts().rewarms
            });
        } else {
            // Thirty turns and more of the loop, and no step among them.
            std::thread::sleep(ms(300));
            let c = db.zpage_counts();
            assert_eq!(c.rewarms, r0, "{what}: no look between steps: {c:?}");
            advance_tick(&db, ms(100));
        }
        let c = db.zpage_counts();
        assert_eq!(c.rewarms - r0, 1, "{what}: one rewarm: {c:?}");
        let asked = c.rewarm_files - f0;
        assert!(
            asked + 1 >= n && asked <= n,
            "{what}: every cold file, of {n}: {c:?}"
        );
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Under the controller with the hot-raw policy and the skew read over the
/// window's looks (`Options::zpages_hot_raw_slack`), a partition read under
/// the sample floor at every look but steadily across the window's looks is
/// rated on their sum and released; without the option each look's own
/// count is under the floor, and the same reads release nothing. Every read
/// answers as the raw form does across the move.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_policy_rates_a_partitions_skew_over_the_windows_looks() {
    for on in [true, false] {
        let what = format!("hot raw window {on}");
        let (dir, db, model, inject) = auto_store_with(
            &format!("auto-hotwindow-{on}"),
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = true;
                o.zpages_hot_raw_slack = on;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        inject.set_decode_cost(std::time::Duration::from_micros(10));
        let c = db.zpage_counts();
        assert!(
            c.form_files >= 5,
            "{what}: partitions to choose from: {c:?}"
        );
        let (partitions, total) = (c.partitions, c.file_bytes);
        // Room by every measure: the budget four times the files, the
        // group's unused memory as much.
        inject.set_budget(total * 4);
        inject.set_slack(total * 4);
        let hot = keys_of_partition(&db, &model, 2);
        // Reads a look of half the floor's events, one decode a read with
        // the memo off and one event in sixteen sampled: under the floor
        // alone, over it summed across two looks and more.
        let per_look = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16 / 2;
        for _ in 0..supdb::db::HOT_RAW_WINDOW {
            heat_up(&db, &hot, per_look);
            hot_look(&db, std::time::Duration::from_millis(200));
        }
        let c = db.zpage_counts();
        if on {
            assert!(
                c.hot_asks >= 1,
                "{what}: the thin looks summed past the floor: {c:?}"
            );
            assert!(
                hot_until(&db, 10, |c| c.hot_raw >= 1),
                "{what}: the partition released: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_raw, c.hot_raw_now, c.form_files),
                (1, 1, partitions - 1),
                "{what}: released on the window's count: {c:?}"
            );
            let before = db.zpage_counts();
            check(&r, &model, &hot, &format!("{what}: released, raw"));
            let after = db.zpage_counts();
            assert!(
                after.rawserves > before.rawserves,
                "{what}: the released partition read raw: {before:?} {after:?}"
            );
        } else {
            assert_eq!(
                (c.hot_asks, c.hot_raw, c.hot_raw_now, c.form_files),
                (0, 0, 0, partitions),
                "{what}: every look under the floor on its own: {c:?}"
            );
        }
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Under `Options::zpages_hot_raw_slack` a partition's skew is read over
/// the window of `HOT_RAW_WINDOW` looks, so a burst in one look is averaged
/// with the looks before it. Every partition read alike for a window, half
/// the floor's events a look each, and then one look of four times that on
/// one of them: over the window it reads 1.375 times the median, under the
/// bar, and nothing is asked.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_policy_reads_a_burst_over_its_window() {
    let what = "hot raw window";
    let (dir, db, model, inject) = auto_store_with(
        "auto-hotwindow",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_hot_raw = true;
            o.zpages_hot_raw_slack = true;
            o.zpages_hot_fill = false;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "{what}: every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    let c = db.zpage_counts();
    assert!(
        c.form_files >= 5,
        "{what}: partitions to choose from: {c:?}"
    );
    let (partitions, total) = (c.partitions, c.file_bytes);
    inject.set_budget(total * 4);
    inject.set_slack(total * 4);
    let parts: Vec<Vec<Vec<u8>>> = (0..partitions as usize)
        .map(|i| keys_of_partition(&db, &model, i))
        .collect();
    // Half the floor's sampled events a look on the mean partition,
    // every partition read alike a key: one decode a read with the
    // memo off, one event in sixteen sampled.
    let half = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16 / 2;
    let mean = parts.iter().map(Vec::len).sum::<usize>() / parts.len();
    let alike = |p: &Vec<Vec<u8>>| half * p.len() / mean;
    for _ in 0..supdb::db::HOT_RAW_WINDOW {
        for p in &parts {
            heat_up(&db, p, alike(p));
        }
        hot_look(&db, std::time::Duration::from_millis(200));
    }
    let c = db.zpage_counts();
    assert_eq!(c.hot_asks, 0, "{what}: read alike, nothing asked: {c:?}");
    for (i, p) in parts.iter().enumerate() {
        heat_up(&db, p, if i == 2 { 4 * alike(p) } else { alike(p) });
    }
    hot_look(&db, std::time::Duration::from_millis(200));
    let c = db.zpage_counts();
    assert_eq!(
        (c.hot_asks, c.hot_raw),
        (0, 0),
        "{what}: the burst averaged under the bar: {c:?}"
    );
    check(&r, &model, &keys, &format!("{what}: after"));
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw partition's scans count toward its heat as the groups the form
/// file's walk of them would open, not one a scan (`Seg::hot_scan`): the
/// policy holds a raw partition's reads against the form files' opens, so
/// a hundred scans of a hundred records count several times what a hundred
/// point reads do. Without the weighting a raw partition under scans read
/// colder than the partitions beside it it had been released for being
/// hotter than.
#[cfg(target_os = "linux")]
#[test]
fn a_raw_partitions_scans_count_the_groups_a_form_walk_would_open() {
    let (dir, db, model, inject) = auto_store_with(
        "auto-hotscanweight",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_hot_raw = true;
            o.zpages_hot_raw_slack = true;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    let total = db.zpage_counts().file_bytes;
    inject.set_budget(total * 4);
    inject.set_slack(total * 4);
    let base = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16;
    let hot = keys_of_partition(&db, &model, 2);
    let others: Vec<Vec<Vec<u8>>> = [1, 3, 4]
        .iter()
        .map(|&i| keys_of_partition(&db, &model, i))
        .collect();
    for _ in 0..3 {
        for o in &others {
            heat_up(&db, o, base);
        }
        heat_up(&db, &hot, base * 4);
        hot_look(&db, std::time::Duration::from_millis(200));
    }
    assert!(
        hot_until(&db, 10, |c| c.hot_raw_now >= 1),
        "the hot partition released: {:?}",
        db.zpage_counts()
    );
    let heat = |db: &Db| db.zpage_raw_heat().iter().map(|(_, n)| n).sum::<u64>();
    let h0 = heat(&db);
    for i in 0..160 {
        let k = &hot[i % hot.len()];
        assert_eq!(read_vec(&db, k).len(), 1, "a key reads back");
    }
    let h1 = heat(&db);
    let span = hot.len().saturating_sub(100).max(1);
    for i in 0..160 {
        let k = &hot[(i * 37) % span];
        let mut n = 0usize;
        r.scan(k, 100, |_k, _v| n += 1).unwrap();
        assert_eq!(n, 100, "a scan of the raw partition reads its window");
    }
    let h2 = heat(&db);
    let (reads, scans) = (h1 - h0, h2 - h1);
    assert!(reads > 0, "the point reads counted: {reads}");
    assert!(
        scans >= 3 * reads,
        "a scan of a hundred records counts its groups: {scans} for the scans, {reads} for the reads"
    );
    check(&r, &model, &keys, "after");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under the controller with the hot-raw policy and room by every measure, a
/// partition released for its skew and then read less than the others
/// stays raw: with no pressure to send it, a raw partition goes back only
/// once the form files and the raw partitions pass the fill. Every read
/// answers as the raw form does across the move.
#[cfg(target_os = "linux")]
#[test]
fn a_raw_partition_read_under_the_median_stays_raw_until_the_fill() {
    let what = "hot raw cold stays";
    let (dir, db, model, inject) = auto_store_with(
        "auto-hotcold",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_hot_raw = true;
            o.zpages_hot_raw_slack = true;
            // The fill off: with the room ample it releases every
            // partition, and this is the skew's rule and its way back.
            o.zpages_hot_fill = false;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "{what}: every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    let c = db.zpage_counts();
    assert!(
        c.form_files >= 5,
        "{what}: partitions to choose from: {c:?}"
    );
    let (partitions, total) = (c.partitions, c.file_bytes);
    inject.set_budget(total * 4);
    inject.set_slack(total * 4);
    let base = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16;
    let hot = keys_of_partition(&db, &model, 2);
    let others: Vec<Vec<Vec<u8>>> = [1, 3, 4]
        .iter()
        .map(|&i| keys_of_partition(&db, &model, i))
        .collect();
    // Every partition but the hot one, taken while every partition has
    // its form file: the heat lists the served ones alone.
    let rest: Vec<Vec<Vec<u8>>> = (0..usize::try_from(partitions).unwrap())
        .filter(|&i| i != 2)
        .map(|i| keys_of_partition(&db, &model, i))
        .collect();
    // Released: partition 2 read four times the others.
    for _ in 0..3 {
        for o in &others {
            heat_up(&db, o, base);
        }
        heat_up(&db, &hot, base * 4);
        hot_look(&db, std::time::Duration::from_millis(200));
    }
    assert!(
        hot_until(&db, 10, |c| c.hot_raw_now >= 1),
        "{what}: the hot partition released: {:?}",
        db.zpage_counts()
    );
    check(&r, &model, &hot, &format!("{what}: released, raw"));
    // Then every other partition read alike and this one a quarter as
    // much, a window's worth of looks: its reads a key fall under the
    // median's, the room still ample, and no other partition is skewed
    // enough to be asked for.
    let backs0 = db.zpage_counts().hot_back;
    for _ in 0..(supdb::db::HOT_RAW_WINDOW + 4) {
        for o in &rest {
            heat_up(&db, o, base);
        }
        heat_up(&db, &hot, base / 4);
        hot_look(&db, std::time::Duration::from_millis(200));
    }
    let c = db.zpage_counts();
    assert_eq!(
        (c.hot_back - backs0, c.hot_raw_now),
        (0, 1),
        "{what}: raw until the fill: {c:?}"
    );
    check(&r, &model, &keys, &format!("{what}: after"));
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under the controller with the hot-raw policy and room by every measure,
/// the partition read most a key -- a third over the median partition's
/// reads a key, three others read as the median is -- is held cold by the
/// skew bar whatever the room, since a third over is short of
/// `HOT_RAW_SKEW`. Every read answers as the raw form does.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_policy_holds_its_skew_bar_where_the_candidate_fits_the_room() {
    let what = "hot raw skew bar";
    let (dir, db, model, inject) = auto_store_with(
        "auto-hotskew",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_hot_raw = true;
            o.zpages_hot_raw_slack = true;
            // The fill off: it releases into the room whatever the
            // skew, and this is the skew's bar.
            o.zpages_hot_fill = false;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "{what}: every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    let c = db.zpage_counts();
    assert!(
        c.form_files >= 5,
        "{what}: partitions to choose from: {c:?}"
    );
    let (partitions, total) = (c.partitions, c.file_bytes);
    inject.set_budget(total * 4);
    inject.set_slack(total * 4);
    // Four partitions read every look, past the floor each; the
    // second a third more than the other three, so the median is theirs
    // and its skew over it is a third.
    let base = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16;
    let hot = keys_of_partition(&db, &model, 2);
    let others: Vec<Vec<Vec<u8>>> = [1, 3, 4]
        .iter()
        .map(|&i| keys_of_partition(&db, &model, i))
        .collect();
    for _ in 0..3 {
        for o in &others {
            heat_up(&db, o, base);
        }
        heat_up(&db, &hot, base * 4 / 3);
        hot_look(&db, std::time::Duration::from_millis(200));
    }
    let c = db.zpage_counts();
    assert_eq!(
        (c.hot_asks, c.hot_raw, c.form_files),
        (0, 0, partitions),
        "{what}: a third over the median is under the bar: {c:?}"
    );
    check(&r, &model, &keys, &format!("{what}: after"));
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What `filling_store` gives: the store's directory, the store, a handle,
/// the keys, the seam and each partition's keys.
#[cfg(target_os = "linux")]
type FillingStore = (
    PathBuf,
    Db,
    Reader,
    Vec<Vec<u8>>,
    std::sync::Arc<supdb::ZInject>,
    Vec<Vec<Vec<u8>>>,
);

/// A store in COMPACT under the hot-raw fill with every form file warm, its
/// raw partitions out of the cache and room for two of them, and one look
/// made after reads spread alike: two partitions' raw pages asked for.
#[cfg(target_os = "linux")]
fn filling_store(name: &str) -> FillingStore {
    let (dir, db, model, inject) = auto_store_with(
        name,
        1 << 19,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_hot_raw = true;
            o.zpages_hot_raw_slack = true;
            o.zpages_hot_fill = true;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
        },
        |_| {},
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400)
            && tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    inject.set_refault_rate(0.0);
    let c = db.zpage_counts();
    assert!(c.form_files >= 5, "partitions to choose from: {c:?}");
    let raw_one = (c.model_record_bytes + c.model_hash_bytes) / c.partitions;
    partitions_cached(&dir, true);
    let budget = c.file_bytes * 4;
    inject.set_budget(budget);
    inject.set_slack(budget / 10 + raw_one * 5 / 4 + raw_one * 5 / 2);
    let parts: Vec<Vec<Vec<u8>>> = (0..c.partitions as usize)
        .map(|i| keys_of_partition(&db, &model, i))
        .collect();
    let base = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16;
    for _ in 0..4 {
        if db.zpage_counts().hot_asks > 0 {
            break;
        }
        for p in &parts {
            heat_up(&db, p, base);
        }
        hot_look(&db, std::time::Duration::from_millis(200));
    }
    let c = db.zpage_counts();
    assert_eq!((c.hot_asks, c.hot_raw), (2, 0), "two asked for: {c:?}");
    (dir, db, r, keys, inject, parts)
}

/// A settle that waits for the form files a rewarm asked for asks nothing of
/// a partition the hot-raw policy serves raw, one released since the rewarm
/// asked for its file included: its form file's pages were dropped for its
/// raw form's, and stay out.
#[cfg(target_os = "linux")]
#[test]
fn a_settle_asks_no_form_file_back_of_a_partition_served_raw() {
    let ms = std::time::Duration::from_millis;
    let (dir, mut db, r, _, inject, _) = filling_store("auto-join-hot-raw");
    let cached = |f: &PathBuf| cached_pages(f, 0, common::store_len(f) as usize);
    let rewarm = |db: &Db, files: &[PathBuf], what: &str| {
        let was = db.zpage_counts();
        for f in files {
            unmap_pages(f);
            evict(f);
        }
        for _ in 0..3 {
            advance_tick(db, ms(100));
        }
        db.scan(b"", 1, kv(&mut |_, _| {})).unwrap();
        advance_tick(db, ms(100));
        advance_tick(db, ms(100));
        let c = db.zpage_counts();
        assert_eq!(
            (c.rewarms - was.rewarms, c.rewarm_files - was.rewarm_files),
            (1, files.len() as u64),
            "{what}: rewarmed: {c:?}"
        );
        common::wait_for("the rewarm's asks answered", || {
            files.iter().all(|f| cached(f) > 0)
        });
    };
    // Both looks in turn: every file asked for before two are released, and
    // one that serves asked for after.
    // The two asked for keep their files until their raw pages are in, and
    // the room holds no third.
    let files = form_files(&dir);
    let c = db.zpage_counts();
    let raw_one = (c.model_record_bytes + c.model_hash_bytes) / c.partitions;
    inject.set_slack(inject.budget().unwrap() / 10 + raw_one / 8);
    partitions_cached(&dir, true);
    rewarm(&db, &files, "all");
    partitions_cached(&dir, false);
    assert!(
        hot_until(&db, 20, |c| c.hot_raw >= 2),
        "both released: {:?}",
        db.zpage_counts()
    );
    partitions_cached(&dir, true);
    let c = db.zpage_counts();
    let (released, served): (Vec<PathBuf>, Vec<PathBuf>) =
        files.into_iter().partition(|f| cached(f) == 0);
    assert_eq!(
        (released.len() as u64, c.hot_raw_now),
        (2, 2),
        "the released partitions' files out: {c:?}"
    );
    rewarm(&db, &served[..1], "one that serves");
    db.settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!((c.ask_joins, c.hot_raw_now), (1, 2), "waited: {c:?}");
    for f in &released {
        assert_eq!(cached(f), 0, "{}: asked back: {c:?}", f.display());
    }
    assert!(cached(&served[0]) > 0, "the one asked for is in: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The hot-raw fill's asks end with the compact form: partitions asked for
/// before the store left it are not released by the first look after the
/// next install, on reads and a room that are gone.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_fills_asks_end_with_the_form() {
    let (dir, db, r, keys, inject, parts) = filling_store("auto-hotfill-exit");
    let base = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16;
    let mut at = 0usize;
    let small = db.zpage_counts().file_bytes;
    // The budget the fill has its room under holds the raw form: the store
    // leaves. The asked partitions' pages kept out, so that the exit finds an ask in
    // flight: one whose wait runs out before it is made again.
    let mut flying = false;
    for i in 0..200 {
        if i >= 80 {
            for p in &parts {
                heat_up(&db, p, base);
            }
        }
        partitions_cached(&dir, true);
        flying = !db.zpage_hot_asks_in();
        advance_tick(&db, std::time::Duration::from_secs(1));
        if db.zpage_counts().phase == 0 {
            break;
        }
    }
    assert!(
        flying,
        "an ask in flight at the exit: {:?}",
        db.zpage_counts()
    );
    wait_secs(&db, 700, 10);
    let c = db.zpage_counts();
    assert!(
        c.retired >= c.partitions && c.form_files == 0 && c.hot_raw == 0,
        "left and retired: {c:?}"
    );
    let (asks, dropped) = (c.hot_asks, c.hot_dropped);
    inject.set_budget(small);
    inject.set_refault_rate(1_000_000.0);
    // No look takes anything while the store is bought back.
    inject.set_slack(0);
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400)
            && tick_until_built(&db, all_served),
        "bought again: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.hot_raw, c.hot_dropped, c.hot_asks),
        (0, dropped, asks),
        "an ask of the stretch before taken: {c:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under the hot-raw policy's fill (`Options::zpages_hot_fill`), partitions
/// read alike -- none over the median, so the skew releases none -- are
/// released into the room the group leaves: the first look that rates them
/// asks for as many as the room holds at once, the raw bytes of each not
/// resident counted against it, and they are released as their pages come
/// in, though at no look after a write; the room gone sends one back, and
/// with the room full a partition read far over the median makes the
/// coldest raw one give way. Without the option the same reads
/// release nothing. Every read answers as the raw form does across each
/// move.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_fill_releases_partitions_read_alike_into_the_room_and_gives_them_back() {
    for on in [true, false] {
        let what = format!("hot raw fill {on}");
        let (dir, mut db, model, inject) = auto_store_with(
            &format!("auto-hotfill-{on}"),
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = true;
                o.zpages_hot_raw_slack = true;
                o.zpages_hot_fill = on;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        inject.set_decode_cost(std::time::Duration::from_micros(10));
        // The group's refaults pinned under the pressure line, so that the
        // fill's feedback reads the seam's and not the machine's.
        inject.set_refault_rate(0.0);
        let c = db.zpage_counts();
        assert!(
            c.form_files >= 5,
            "{what}: partitions to choose from: {c:?}"
        );
        let (partitions, total) = (c.partitions, c.file_bytes);
        let raw_one = (c.model_record_bytes + c.model_hash_bytes) / partitions;
        // The raw partitions out of the cache, so that each ask's bytes are
        // the room's to find.
        let segs: Vec<std::path::PathBuf> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("par-") && n.ends_with(".sup"))
            })
            .collect();
        assert!(segs.len() >= partitions as usize, "{what}: {segs:?}");
        for p in &segs {
            unmap_pages(p);
            evict(p);
        }
        // Room for two and a half partitions' raw bytes over the growth
        // share and the one the fill leaves for skewed reads.
        let budget = total * 4;
        let growth = budget / 10;
        let raw_max = raw_one * 5 / 4;
        inject.set_budget(budget);
        inject.set_slack(growth + raw_max + raw_one * 5 / 2);
        let base = usize::try_from(supdb::db::HOT_RAW_MIN_SAMPLES).unwrap() * 16;
        let parts: Vec<Vec<Vec<u8>>> = (0..partitions as usize)
            .map(|i| keys_of_partition(&db, &model, i))
            .collect();
        let los: Vec<Vec<u8>> = db.zpage_heat().iter().map(|h| h.lo.clone()).collect();
        let heat_all = |db: &Db| {
            for p in &parts {
                heat_up(db, p, base);
            }
        };
        // A write committed between every look: the store is not quiet, and
        // partitions read alike are asked for at none of them.
        if on {
            for i in 0..4 {
                heat_all(&db);
                db.append(format!("zz-fill-{i}").as_bytes(), b"v");
                db.commit().unwrap();
                hot_look(&db, std::time::Duration::from_millis(200));
            }
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw),
                (0, 0),
                "{what}: a look after a write fills nothing: {c:?}"
            );
        }
        let mut first = None;
        for _ in 0..4 {
            heat_all(&db);
            let before = db.zpage_counts().hot_asks;
            hot_look(&db, std::time::Duration::from_millis(200));
            let asks = db.zpage_counts().hot_asks - before;
            if asks > 0 && first.is_none() {
                first = Some(asks);
                hot_asks_follow_the_kernel(&db, &dir, true, &format!("{what}: the fill's asks"));
            }
        }
        if !on {
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw, c.form_files),
                (0, 0, partitions),
                "{what}: partitions read alike are under the bar: {c:?}"
            );
            check(&r, &model, &keys, &format!("{what}: after"));
            drop(r);
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        assert_eq!(
            first,
            Some(2),
            "{what}: the first look asks for the two the room holds: {:?}",
            db.zpage_counts()
        );
        assert!(
            hot_until(&db, 20, |c| c.hot_raw >= 2),
            "{what}: both released: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(
            c.hot_raw_now >= 2 && c.form_files <= partitions - 2,
            "{what}: two or more raw: {c:?}"
        );
        check(&r, &model, &keys, &format!("{what}: released"));
        // The room gone: one goes back at the look, and the room again
        // holds the rest.
        let backs = c.hot_back_asks + c.hot_back;
        inject.set_slack(growth / 2);
        heat_all(&db);
        hot_look(&db, std::time::Duration::from_millis(200));
        let c = db.zpage_counts();
        assert!(
            c.hot_back_asks + c.hot_back > backs,
            "{what}: the room gone sends one back: {c:?}"
        );
        inject.set_slack(growth + raw_max + raw_one * 5 / 2);
        assert!(
            hot_until(&db, 40, |c| c.hot_back >= 1),
            "{what}: the way back taken: {:?}",
            db.zpage_counts()
        );
        assert!(
            db.zpage_counts().hot_raw_now >= 1,
            "{what}: one raw left: {:?}",
            db.zpage_counts()
        );
        check(&r, &model, &keys, &format!("{what}: one back"));
        // One partition read far over the rest, with the room full: the raw
        // one read least makes way for it, and it is asked for once the way
        // back frees the room.
        inject.set_slack(growth + raw_one / 4);
        let served: Vec<Vec<u8>> = db.zpage_heat().iter().map(|h| h.lo.clone()).collect();
        let i = los.iter().position(|lo| served.contains(lo)).unwrap();
        let hot = &parts[i];
        let raw_before = db.zpage_counts().hot_back;
        for _ in 0..6 {
            heat_up(&db, hot, base * 8);
            hot_look(&db, std::time::Duration::from_millis(200));
        }
        assert!(
            hot_until(&db, 20, |c| c.hot_back > raw_before),
            "{what}: a skewed partition makes way for itself: {:?}",
            db.zpage_counts()
        );
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Under the controller with the hot-raw policy and the release's room read
/// from the group's unused memory (`Options::zpages_hot_raw_slack`), the
/// hottest partition is released where its raw bytes fit in that room,
/// though the form files and the raw partitions together would stand past
/// the policy's line of the budget, and not where the room is short of them;
/// the fill share the way back is taken at still bounds a release, so a
/// second that would cross it is not asked for, and the way back is as it
/// was. Without the option the same room releases nothing past the line.
/// Every read and scan answers as the raw form does across each move.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_policy_releases_into_the_groups_unused_memory_where_the_line_would_not() {
    for on in [true, false] {
        let what = format!("hot raw slack {on}");
        let (dir, db, model, inject) = auto_store_with(
            &format!("auto-hotslack-{on}"),
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = true;
                o.zpages_hot_raw_slack = on;
                // The fill off: it fills whatever room there is, and this
                // is the skew's release counted into the room.
                o.zpages_hot_fill = false;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        inject.set_decode_cost(std::time::Duration::from_micros(10));
        let c = db.zpage_counts();
        assert!(
            c.form_files >= 5,
            "{what}: partitions to choose from: {c:?}"
        );
        assert_eq!(
            c.form_files, c.partitions,
            "{what}: every partition served: {c:?}"
        );
        let (partitions, total) = (c.partitions, c.file_bytes);
        let file_one = total / partitions;
        let raw_one = (c.model_record_bytes + c.model_hash_bytes) / partitions;
        assert!(
            raw_one > file_one,
            "{what}: the raw form over the file: {c:?}"
        );
        let d = raw_one - file_one;
        // A budget whose fill share holds the files and a release and a
        // half, and whose line does not hold one release: the release
        // crosses the line and stays under the fill.
        let budget = (total + d * 3 / 2) * 100 / 85;
        assert!(
            total + d > budget * 75 / 100,
            "{what}: one release crosses the line: total {total} d {d} budget {budget}"
        );
        inject.set_budget(budget);
        let growth = (budget as f64 * supdb::db::HOT_RAW_GROWTH) as u64;
        let hot = keys_of_partition(&db, &model, 2);
        let heat = |db: &Db| heat_up(db, &hot, 100_000);
        // The room short of a partition's raw bytes: nothing asked, under
        // the line as under the room.
        inject.set_slack(raw_one / 2 + growth);
        for _ in 0..3 {
            heat(&db);
            hot_look(&db, std::time::Duration::from_millis(200));
        }
        let c = db.zpage_counts();
        assert_eq!(
            (c.hot_asks, c.hot_raw, c.hot_raw_now),
            (0, 0, 0),
            "{what}: short of room: {c:?}"
        );
        // Room for a partition's raw bytes and half another's.
        inject.set_slack(raw_one * 3 / 2 + growth);
        heat(&db);
        hot_look(&db, std::time::Duration::from_millis(200));
        if on {
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw, c.form_files),
                (1, 0, partitions),
                "{what}: asked into the room, still served: {c:?}"
            );
            assert!(
                hot_until(&db, 10, |c| c.hot_raw >= 1),
                "{what}: the hot partition released: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.hot_asks,
                    c.hot_dropped,
                    c.hot_raw,
                    c.hot_raw_now,
                    c.form_files
                ),
                (1, 0, 1, 1, partitions - 1),
                "{what}: the hot partition released past the line: {c:?}"
            );
            let before = db.zpage_counts();
            check(&r, &model, &hot, &format!("{what}: released, raw"));
            let after = db.zpage_counts();
            assert!(
                after.rawserves > before.rawserves,
                "{what}: the released partition read raw: {before:?} {after:?}"
            );
            check_scan(&r, &model, &format!("{what}: scans across a raw partition"));
            // The room holds another partition's raw bytes, and a second
            // release would cross the fill share: nothing more moves.
            heat(&db);
            hot_look(&db, std::time::Duration::from_millis(200));
            hot_look(&db, std::time::Duration::from_millis(200));
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw, c.hot_back, c.hot_raw_now),
                (1, 1, 0, 1),
                "{what}: one released and nothing more: {c:?}"
            );
            // The budget under the files and the raw partition past the
            // fill share: the way back as before, its form file's pages
            // asked at the look that decides it and the file attached at a
            // look after (`Maint::z_hot_back_or_ask`).
            inject.set_budget(total);
            hot_look(&db, std::time::Duration::from_millis(200));
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_back_asks, c.hot_back),
                (1, 0),
                "{what}: the way back asked: {c:?}"
            );
            assert!(
                hot_until(&db, 8, |c| c.hot_back >= 1),
                "{what}: the way back taken: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_back, c.hot_raw_now, c.form_files),
                (1, 0, partitions),
                "{what}: the way back: {c:?}"
            );
            check(&r, &model, &hot, &format!("{what}: served again"));
        } else {
            for _ in 0..3 {
                heat(&db);
                hot_look(&db, std::time::Duration::from_millis(200));
            }
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw, c.hot_raw_now, c.form_files),
                (0, 0, 0, partitions),
                "{what}: the line refuses the release the room would take: {c:?}"
            );
        }
        check(&r, &model, &keys, &format!("{what}: after"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `n` reads of `keys`, round and round: decodes for the heat.
#[cfg(target_os = "linux")]
fn heat_up(db: &Db, keys: &[Vec<u8>], n: usize) {
    for i in 0..n {
        let k = &keys[i % keys.len()];
        assert_eq!(read_vec(db, k).len(), 1, "a key reads back");
    }
}

/// The record coding with its tails stored raw (`Options::zpages_raw_tails`,
/// off): the form answers reads, counts and scans as the block coding does,
/// its files are larger than the compressed ones, and a scan reads its
/// groups in place, where the block coding's are LZ4 blocks.
#[test]
fn a_form_with_raw_tails_answers_as_the_compressed_one_and_its_scans_read_in_place() {
    let mut bytes = Vec::new();
    for raw in [false, true] {
        let what = format!("raw tails {raw}");
        let dir = scratch(&format!("raw-tails-{raw}"));
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.partition_bytes = Some(160 << 10);
                o.zpages_raw_tails = raw;
            }),
        )
        .unwrap();
        let model = ordered_load(&mut db, 5000, 0x57ED);
        db.zpages_settle().unwrap();
        assert!(db.zpage_counts().form_files >= 3, "{what}: the form files");
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, &what);
        check_scan(&db, &model, &what);
        for (i, limit) in [(1234usize, 70usize), (0, 3), (4990, 40)] {
            same_window(
                &scanned(&db, &keys[i], limit),
                &window(&model, &keys[i], limit),
                &what,
            );
        }
        let c = db.zpage_counts();
        assert!(c.reads > 0, "{what}: the reads went through the form");
        assert!(c.decodes > 0, "{what}: the compressed groups decode");
        assert_eq!(
            c.inplace_groups > 0,
            raw,
            "{what}: the groups a scan read in place: {}",
            c.inplace_groups
        );
        bytes.push(
            form_files(&dir)
                .iter()
                .map(|p| common::store_file(p).len() as u64)
                .sum::<u64>(),
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(
        bytes[0] < bytes[1],
        "the raw-tail form is larger than the compressed one: {bytes:?}"
    );
}

/// The block coding's groups written by the parsing encoder (`db::zlz4`)
/// where the parse wins, many short matches: the same format in fewer
/// sequences, so the form answers every read, count and scan as the model
/// has it; the builder's own check decodes every group it writes against
/// the records, so a group the encoder got wrong would have failed the
/// build. The values are half random bytes and half words of four to seven
/// letters drawn from a dozen, where the motif `suite_value` repeats is one
/// long match either encoder finds.
#[test]
fn a_form_the_parsing_encoder_wrote_over_short_matches_answers_as_the_model() {
    const WORDS: [&[u8]; 12] = [
        b"oak ", b"birch ", b"pine ", b"elm ", b"cedar ", b"fir ", b"ash ", b"larch ", b"maple ",
        b"yew ", b"alder ", b"beech ",
    ];
    {
        let what = "parse".to_string();
        let dir = scratch("parse");
        let mut db = Db::create(
            &dir,
            forced(|o| {
                o.partition_bytes = Some(160 << 10);
            }),
        )
        .unwrap();
        let mut rng = Rng(0x9A25);
        let mut model = Model::new();
        for chunk in (0..5000).collect::<Vec<_>>().chunks(500) {
            for &i in chunk {
                let k = spaced_key(i);
                let mut v: Vec<u8> = (0..50).map(|_| (rng.next() >> 24) as u8).collect();
                while v.len() < 100 {
                    v.extend_from_slice(WORDS[rng.below(WORDS.len())]);
                }
                v.truncate(100);
                db.append(&k, &v);
                model.insert(k, vec![v]);
            }
            db.commit().unwrap();
        }
        db.flush().unwrap();
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.form_files >= 3, "{what}: the form files: {c:?}");
        assert_eq!(c.build_failed, 0, "{what}: every build verified: {c:?}");
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, &what);
        check_scan(&db, &model, &what);
        for (i, limit) in [(1234usize, 70usize), (0, 3), (4990, 40)] {
            same_window(
                &scanned(&db, &keys[i], limit),
                &window(&model, &keys[i], limit),
                &what,
            );
        }
        let c = db.zpage_counts();
        assert!(
            c.reads > 0 && c.decodes > 0,
            "{what}: read and decoded: {c:?}"
        );
        assert_eq!(c.fallbacks, 0, "{what}: nothing fell back to the raw form");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The census window's busy wall and its CPU are taken from one operation
/// in sixteen past the first sixty-four once a window is a thousand
/// operations long, and from every operation of a shorter window. A
/// window closed by its count
/// has its reads' wall alone, so the window after it is a hundred
/// milliseconds of reads, tens of thousands through the compact form of a
/// small store, whatever length the drive to COMPACT left; windows closed
/// through the ticks after it then stamp one read in sixteen in the mean,
/// drawn and not counted off, and the
/// busy wall a read, scaled from the stamps, is within a tenth of the
/// price every stamp is given, since a wall left unscaled would be a
/// sixteenth of it; so is the CPU a read, of the same stamps, which
/// unscaled beside a scaled wall would price a fault at nearly the whole
/// wall. Each stamp is priced by the seam (`ZInject::op_wall_ns`,
/// `ZInject::op_cpu_ns`), so the figures are the scaling's and not the
/// host's, and the figure is the median window's.
#[cfg(target_os = "linux")]
#[test]
fn the_census_stamps_a_long_windows_wall_on_one_operation_in_sixteen() {
    const STAMP_NS: u64 = 500;
    // Under any CPU a read through the form takes with its stamps' two
    // reads of the thread's clock, so the least CPU a read took is this
    // once a window priced by the seam has closed.
    const STAMP_CPU_NS: u64 = 100;
    let (dir, db, _model, inject, r, keys, mut at) =
        compact_store_with("census-sample-true", 1 << 20, |_| {});
    // The window's length the engine's own from here on, resized toward a
    // hundred milliseconds of the host's wall, where the fixture pinned it
    // (`whole_windows`).
    inject
        .window_ops
        .store(0, std::sync::atomic::Ordering::Release);
    // The seam's price of a fault cleared, so a window's busy wall is the
    // stamps' own and not the faults'; no faults are injected.
    inject
        .fault_cost_ns
        .store(0, std::sync::atomic::Ordering::Release);
    // And each stamp priced, so a window's busy wall is the scaling's and
    // not the host's.
    inject
        .op_wall_ns
        .store(STAMP_NS, std::sync::atomic::Ordering::Release);
    inject
        .op_cpu_ns
        .store(STAMP_CPU_NS, std::sync::atomic::Ordering::Release);
    // A window closed by its count, which sizes the next at a hundred
    // milliseconds of these reads.
    let was = db.zpage_counts().census_windows;
    let mut n = 0usize;
    while db.zpage_counts().census_windows == was {
        reads(&r, &keys, &inject, 4096, &mut at, 0);
        n += 4096;
        assert!(
            n <= 4 << 20,
            "a window closed by its count within four million reads: {:?}",
            db.zpage_counts()
        );
    }
    // Five windows closed through the ticks: each window's reads, its
    // stamps, its busy wall and its CPU. Four thousand reads a window, so
    // that the band the stamps are held to is far from what is drawn.
    let mut windows: Vec<(u64, u64, u64, u64, u64)> = Vec::new();
    for _ in 0..5 {
        let b = db.zpage_counts();
        reads(&r, &keys, &inject, 4096, &mut at, 0);
        close_window(&db, &r, &keys[0]);
        let c = db.zpage_counts();
        let (dw, dr, ds, dbusy, dcpu) = (
            c.census_windows - b.census_windows,
            c.census_reads - b.census_reads,
            c.census_stamped - b.census_stamped,
            c.census_busy_ns - b.census_busy_ns,
            c.census_cpu_ns - b.census_cpu_ns,
        );
        assert!(
            dw >= 1 && dr >= 4096 && dbusy > 0 && dcpu > 0,
            "a window closed through the ticks: {c:?}"
        );
        windows.push((dr, ds, dbusy, dcpu, dw));
    }
    // Past a window's first sixty-four, one read in sixteen is stamped in
    // the mean, each drawn by itself: between one read in twenty-four and
    // one in eleven of four thousand.
    for &(dr, ds, _, _, dw) in &windows {
        let (rest, drawn) = (dr.saturating_sub(64 * dw), ds.saturating_sub(64 * dw));
        assert!(
            drawn * 24 >= rest && drawn * 11 <= rest,
            "one read in sixteen stamped past the first sixty-four: {ds} of {dr} in {dw} windows; {windows:?}"
        );
    }
    let median = |of: fn(&(u64, u64, u64, u64, u64)) -> f64| {
        let mut each: Vec<f64> = windows.iter().map(of).collect();
        each.sort_by(f64::total_cmp);
        each[each.len() / 2]
    };
    let per_read = median(|&(dr, _, b, _, _)| b as f64 / dr as f64);
    let cpu_per_read = median(|&(dr, _, _, c, _)| c as f64 / dr as f64);
    let t_z = db.zpage_counts().census_t_z_ns;
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // Every read's wall is the seam's price, so the busy wall a read,
    // scaled from the stamps, is that price; left unscaled it would be a
    // sixteenth of it.
    let ratio = per_read / STAMP_NS as f64;
    assert!(
        (0.9..=1.1).contains(&ratio),
        "the scaled busy wall a read against the stamp's price: {per_read:.0} ns against {STAMP_NS} ns; {windows:?}"
    );
    // And every read's CPU is the seam's, scaled as the wall is.
    let ratio = cpu_per_read / STAMP_CPU_NS as f64;
    assert!(
        (0.9..=1.1).contains(&ratio),
        "the scaled CPU a read against the stamp's: {cpu_per_read:.0} ns against {STAMP_CPU_NS} ns; {windows:?}"
    );
    // The least CPU a read through the form took is a window's CPU over
    // its reads, which is each stamp's.
    assert!(
        (STAMP_CPU_NS - 1..=STAMP_CPU_NS).contains(&t_z),
        "the compact read's cost is the stamps' CPU a read: {t_z} ns; {windows:?}"
    );
}

/// A scan over a covered partition's blocks that no walk of the handle's
/// has built is one dispatch into the form file, the clean run building
/// the blocks it reaches. A partition with no unsealed key over it takes
/// the bulk walk, one dispatch either way, so a few of the lowest keys are
/// written first, far below the scan, as the write mixes leave a few in
/// every cold partition; a fresh handle, whose table holds no form, then
/// scans four blocks and a bit from a key in the middle, and the form's
/// scan count moves by one. The handle builds its own table here
/// (`commit_forms` off), since a canonical table complete at the handle's
/// commit reads every null form as clean already.
#[cfg(target_os = "linux")]
#[test]
fn a_scan_over_unvisited_clean_blocks_is_one_dispatch_into_the_form() {
    {
        let what = "run builds";
        let (dir, mut db, model, _inject, r, keys, _at) =
            compact_store_with("run-builds-true", 1 << 20, |o| {
                o.commit_forms = false;
                // A cursor a block (`Options::zpages_scan_cursor` off), so
                // the dispatches count the runs; held across the scan, one
                // placement is the count whatever the run does.
                o.zpages_scan_cursor = false;
            });
        drop(r);
        for k in &keys[..3] {
            db.append(k, &model[k][0]);
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        let want = 4 * 64 + 10;
        let start = keys.len() / 2;
        assert!(
            start + want < keys.len(),
            "{what}: keys enough: {}",
            keys.len()
        );
        let before = db.zpage_counts();
        let mut got: Vec<Vec<u8>> = Vec::new();
        let n = r
            .scan(&keys[start], want, |k, _v| got.push(k.to_vec()))
            .unwrap();
        let c = db.zpage_counts();
        assert_eq!(n, want, "{what}: the scan's entries");
        assert_eq!(
            got,
            keys[start..start + want].to_vec(),
            "{what}: the keys in order"
        );
        let dispatches = c.scans - before.scans;
        assert_eq!(dispatches, 1, "{what}: one dispatch for the run: {c:?}");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A block-path scan's cursor over a covered partition holds the page's view
/// across the page's groups (`zfile::ZFile::cursor_view`) and asks for the
/// next group's lines at each open (`zfile::ZFile::group_ahead`): a scan of
/// four blocks and a bit through a fresh handle builds fewer views than the
/// groups it decodes, and asks ahead once a group opened -- the groups the
/// cursor opened, the start seek's apart. The entries come back as the
/// model has them.
/// A few of the lowest keys are written first so the partition does not
/// take the bulk walk, and the handle builds its own table (`commit_forms`
/// off), as the cursor's test does.
#[cfg(target_os = "linux")]
#[test]
fn a_cursor_holds_a_pages_view_across_its_groups_and_asks_for_the_next() {
    {
        let what = "cursor view and ahead";
        let (dir, mut db, model, _inject, r, keys, _at) =
            compact_store_with("cursor-view", 1 << 20, |o| {
                o.commit_forms = false;
            });
        drop(r);
        for k in &keys[..3] {
            db.append(k, &model[k][0]);
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        let want = 4 * 64 + 10;
        let start = keys.len() / 2;
        assert!(
            start + want < keys.len(),
            "{what}: keys enough: {}",
            keys.len()
        );
        let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
            .iter()
            .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
            .collect();
        let before = db.zpage_counts();
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let n = r
            .scan(&keys[start], want, |k, v| {
                got.push((k.to_vec(), v.to_vec()))
            })
            .unwrap();
        let c = db.zpage_counts();
        assert_eq!(n, want, "{what}: the scan's entries");
        assert_eq!(got, expect, "{what}: the entries as the model has them");
        let groups = c.scan_groups - before.scan_groups;
        let views = c.scan_views - before.scan_views;
        let aheads = c.group_aheads - before.group_aheads;
        assert!(groups >= 3, "{what}: groups decoded: {groups}");
        assert!(
            views < groups,
            "{what}: a view a page and not a group: {views} views, {groups} groups"
        );
        // The scan's start seek decodes one group through no cursor.
        assert!(
            aheads + 1 >= groups,
            "{what}: a group asked ahead at each open: {aheads} aheads, {groups} groups"
        );
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A block-path scan's cursor over a covered partition steps the fence to
/// the next entry where its walk ran off the end of one
/// (`Options::zpages_cursor_steps`), and searches the fence by rank for it
/// without: a scan of eight blocks and a bit through a fresh handle crosses
/// pages, and with the option every page after the cursor's first is a step
/// -- fewer steps than views, the page the cursor was placed in being a
/// search's, and a step for every other -- and none is without it. The
/// entries come back as the model has them either way, across every page
/// the walk crossed. A few of the lowest keys are written first so the
/// partition does not take the bulk walk, which steps the fence on its
/// own, and the handle builds its own table
/// (`commit_forms` off), as the cursor's other tests do.
#[cfg(target_os = "linux")]
#[test]
fn a_cursor_steps_to_the_next_fence_entry_where_its_walk_ran_off_one() {
    for on in [true, false] {
        let what = format!("cursor steps {on}");
        let (dir, mut db, model, _inject, r, keys, _at) =
            compact_store_with(&format!("cursor-steps-{on}"), 1 << 20, |o| {
                o.zpages_cursor_steps = on;
                o.commit_forms = false;
            });
        drop(r);
        for k in &keys[..3] {
            db.append(k, &model[k][0]);
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        let want = 8 * 64 + 10;
        let start = keys.len() / 3;
        assert!(
            start + want < keys.len(),
            "{what}: keys enough: {}",
            keys.len()
        );
        let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
            .iter()
            .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
            .collect();
        let before = db.zpage_counts();
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let n = r
            .scan(&keys[start], want, |k, v| {
                got.push((k.to_vec(), v.to_vec()))
            })
            .unwrap();
        let c = db.zpage_counts();
        assert_eq!(n, want, "{what}: the scan's entries");
        assert_eq!(got, expect, "{what}: the entries as the model has them");
        let views = c.scan_views - before.scan_views;
        let steps = c.cursor_steps - before.cursor_steps;
        let walks = c.scans - before.scans;
        assert!(
            views >= 3,
            "{what}: the walk crossed pages: {views} views in {walks} walks"
        );
        assert_eq!(
            c.fallbacks - before.fallbacks,
            0,
            "{what}: every walk served by the form"
        );
        if on {
            // A view a page a cursor enters: the first by its placing, a
            // search, and each after it by a step.
            assert!(
                steps >= 1 && steps < views,
                "{what}: a step a page after the first: {steps} steps, {views} views"
            );
            assert!(
                steps + walks >= views,
                "{what}: no page searched for past a cursor's first: {steps} steps, {views} views, {walks} walks"
            );
        } else {
            assert_eq!(steps, 0, "{what}: every page by the fence's search");
        }
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A walk's first touch of a group through a form file is decoded into its
/// cursor's own buffer and put nowhere, and the handle's memo takes the
/// group at its second touch: one scan made three times decodes its groups
/// past the start's as the walk's own, then into the memo at their
/// admission, then not at all. The entries come back as the model has them
/// every time, and the lowest keys are written first so the partition does
/// not take the bulk walk.
#[cfg(target_os = "linux")]
#[test]
fn a_scans_first_touch_of_a_group_is_its_own_decode_and_its_second_the_memos() {
    {
        let what = "scan admit";
        let (dir, mut db, model, _inject, r, keys, _at) =
            compact_store_with("scan-admit", 1 << 20, |o| {
                o.commit_forms = false;
            });
        drop(r);
        for k in &keys[..3] {
            db.append(k, &model[k][0]);
        }
        db.commit().unwrap();
        let want = 4 * 64 + 10;
        let start = keys.len() / 2;
        assert!(
            start + want < keys.len(),
            "{what}: keys enough: {}",
            keys.len()
        );
        let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
            .iter()
            .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
            .collect();
        // One scan: the groups decoded, the walk's own among them, the
        // memo's admissions and its hits.
        let pass = |db: &mut Db, nth: usize| {
            let before = db.zpage_counts();
            let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            let n = db
                .scan(&keys[start], want, |k, v| {
                    got.push((k.to_vec(), v.to_vec()))
                })
                .unwrap();
            let c = db.zpage_counts();
            assert_eq!(n, want, "{what}, scan {nth}: the scan's entries");
            assert_eq!(
                got, expect,
                "{what}, scan {nth}: the entries as the model has them"
            );
            (
                c.scan_groups - before.scan_groups,
                c.walk_owned - before.walk_owned,
                c.point_admits - before.point_admits,
                c.memo_hits - before.memo_hits,
            )
        };
        let (first, second, third) = (pass(&mut db, 1), pass(&mut db, 2), pass(&mut db, 3));
        assert!(first.0 >= 3, "{what}: groups decoded: {first:?}");
        // The start's group and a build's go through the memo, the walk's
        // others are its own; the second scan finds their tags and the memo
        // takes each; the third decodes nothing.
        assert!(
            first.1 >= 1 && first.1 + 3 >= first.0 && first.2 == 0,
            "{what}: the first scan's groups the walk's own: {first:?}"
        );
        assert!(
            second.1 == 0 && second.2 == first.1 && second.0 == first.1,
            "{what}: the second scan's groups the memo's, each admitted: {first:?} then {second:?}"
        );
        // All but the few groups the seek and a build hold by other means.
        assert!(
            third.0 == 0 && third.1 == 0 && third.3 + 3 >= first.0,
            "{what}: the third scan read out of the memo: {third:?} after {first:?}"
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The bulk walk through a form file (`ZFile::scan_at`, a handle's scan of
/// a partition no unsealed key overlays) decodes its first touch of a group
/// into the thread's own buffer and puts it nowhere, the handle's memo
/// taking the group at its second touch, and asks for the next page's head
/// at a page's last group it walks on past (`Options::zpages_bulk_ahead`),
/// and for every next group under `Options::zpages_bulk_ahead_within`: one
/// scan made three times decodes its groups past the start's as its own
/// and asks ahead at each page it leaves, or at each group, then into the
/// memo at their admission, then not at all. Without the asks nothing is
/// asked ahead. The scans are the bulk walk's, which asks through none
/// of the cursor's, and the entries come back as the model has them every
/// time.
#[cfg(target_os = "linux")]
#[test]
fn a_bulk_walks_first_touch_of_a_group_is_its_own_decode_and_it_asks_for_the_next() {
    for (on, within) in [(true, false), (true, true), (false, false)] {
        let what = format!("bulk {on} within {within}");
        let (dir, db, model, _inject, r, keys, _at) =
            compact_store_with(&format!("bulk-admit-{on}-{within}"), 1 << 20, |o| {
                o.zpages_bulk_ahead = on;
                o.zpages_bulk_ahead_within = within;
                o.commit_forms = false;
            });
        // A handle of its own, whose memo and tags no read before has
        // touched.
        drop(r);
        let r = db.reader().unwrap();
        let want = 4 * 64 + 10;
        let start = keys.len() / 2;
        assert!(
            start + want < keys.len(),
            "{what}: keys enough: {}",
            keys.len()
        );
        let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
            .iter()
            .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
            .collect();
        // One scan through the handle: the bulk walks it made, the groups
        // decoded, the walk's own among them, the memo's admissions and
        // hits, and the next groups' lines asked for.
        let pass = |nth: usize| {
            let before = db.zpage_counts();
            let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            let n = r
                .scan(
                    &keys[start],
                    want,
                    kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
                )
                .unwrap();
            let c = db.zpage_counts();
            assert_eq!(n, want, "{what}, scan {nth}: the scan's entries");
            assert_eq!(
                got, expect,
                "{what}, scan {nth}: the entries as the model has them"
            );
            assert!(
                c.scans > before.scans,
                "{what}, scan {nth}: the bulk walk served it: {c:?}"
            );
            (
                c.scan_groups - before.scan_groups,
                c.walk_owned - before.walk_owned,
                c.point_admits - before.point_admits,
                c.memo_hits - before.memo_hits,
                c.group_aheads - before.group_aheads,
            )
        };
        let (first, second, third) = (pass(1), pass(2), pass(3));
        assert!(first.0 >= 3, "{what}: groups decoded: {first:?}");
        // The start's group is the seek's, through the memo, as is the first
        // group of each partition the scan crosses into; the walk's others
        // are its own, the second scan finds their tags and the memo takes
        // each, and the third decodes nothing.
        assert!(
            first.1 >= 1 && first.1 + 3 >= first.0 && first.2 == 0,
            "{what}: the first scan's groups the walk's own: {first:?}"
        );
        assert!(
            second.1 == 0 && second.2 == first.1 && second.0 == first.1,
            "{what}: the second scan's groups the memo's, each admitted: {first:?} then {second:?}"
        );
        // Every open but the last asks for the group after it under
        // `within`, and only a page's last group otherwise.
        if on {
            if within {
                assert!(
                    first.4 + 3 >= first.0,
                    "{what}: the next group asked for at each open: {first:?}"
                );
            } else {
                // A page holds several groups, so the asks come at most
                // one in two of the groups decoded.
                assert!(
                    first.4 >= 1 && first.4 * 2 <= first.0,
                    "{what}: the next page's head asked for at each page left: {first:?}"
                );
            }
        } else {
            assert_eq!(first.4, 0, "{what}: nothing asked ahead: {first:?}");
        }
        assert!(
            third.0 == 0 && third.1 == 0 && third.3 >= first.0,
            "{what}: the third scan read out of the memo: {third:?} after {first:?}"
        );
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A walk's own decode of a group it does not read to the end goes only as
/// far as the walk reads (`zfile::ZMemo::walk_part`): scans of many
/// lengths from starts spread over the store come back as the model has
/// them, and the groups begun in part are counted among the walks' own and
/// their bytes come short of the groups'. The lowest keys are written first so the
/// partition does not take the bulk walk. Then the same over a stretch
/// dense with unsealed keys, where a scan's entries come from the
/// memtable as well and its walk of a block is cut into runs at each of
/// them: the reader tells the cursor what the scan has left at every block
/// and after every run, so the scan's last group is still the one begun in
/// part where a run opens it, and a count taken once at the scan's start,
/// or once a block, wants that group whole.
#[cfg(target_os = "linux")]
#[test]
fn a_scans_last_group_is_decoded_only_as_far_as_the_scan_reads() {
    {
        let what = "walk part";
        let (dir, mut db, model, _inject, r, keys, _at) =
            compact_store_with("walk-part", 1 << 20, |o| {
                o.commit_forms = false;
            });
        drop(r);
        for k in &keys[..3] {
            db.append(k, &model[k][0]);
        }
        db.commit().unwrap();
        let lens = [1usize, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233];
        let scans = 60usize;
        assert!(keys.len() > 1000, "{what}: keys enough: {}", keys.len());
        let before = db.zpage_counts();
        for i in 0..scans {
            let want = lens[i % lens.len()];
            let start = 64 + i * (keys.len() - 400) / scans;
            let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
                .iter()
                .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
                .collect();
            let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            let n = db
                .scan(&keys[start], want, |k, v| {
                    got.push((k.to_vec(), v.to_vec()))
                })
                .unwrap();
            assert_eq!(n, want, "{what}, scan {i}: the scan's entries");
            assert_eq!(
                got, expect,
                "{what}, scan {i}: the entries as the model has them"
            );
        }
        let c = db.zpage_counts();
        let (parts, bytes, of, owned) = (
            c.walk_parts - before.walk_parts,
            c.walk_part_bytes - before.walk_part_bytes,
            c.walk_part_of - before.walk_part_of,
            c.walk_owned - before.walk_owned,
        );
        // A scan begins one group in part at most, its last: its runs
        // tell the cursor what the scan has ahead of them.
        assert!(
            parts as usize >= scans / 6 && parts as usize <= scans && parts <= owned,
            "{what}: groups begun in part: {parts} of {owned} the walks' own, over {scans} scans"
        );
        assert!(
            bytes * 100 < of * 85,
            "{what}: {bytes} of {of} bytes decoded of the groups begun in part"
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // A stretch with an unsealed value at every fifth key, its blocks'
        // forms built at the write by the commit's fill, and the scans a
        // handle's, whose memo holds none of the groups the fill decoded:
        // a scan of forty keys takes eight entries more than its keys from
        // the memtable and walks each block in runs between them.
        let (dir, mut db, mut model, inject, r, keys, _at) =
            compact_store_with("walk-part-dense", 1 << 20, |o| {
                o.upkeep = supdb::Upkeep::Inline;
            });
        drop(r);
        inject.set_refault_rate(0.0);
        inject.set_budget(1 << 50);
        db.scan(&keys[0], 1, |_k, _v| {}).unwrap();
        let lo = keys.len() / 2;
        for (j, k) in keys[lo..lo + 700].iter().enumerate() {
            if j % 5 == 2 {
                db.append(k, b"more");
                model.get_mut(k).unwrap().push(b"more".to_vec());
            }
        }
        db.commit().unwrap();
        assert!(
            db.settle_built() > 0,
            "{what}: the commit's fill built the stretch's forms"
        );
        let h = db.reader().unwrap();
        let dense = 12usize;
        let before = db.zpage_counts();
        for i in 0..dense {
            let (start, want) = (lo + 3 + i * 50, 40);
            let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
                .iter()
                .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
                .collect();
            let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            h.scan(&keys[start], want, |k, v| {
                got.push((k.to_vec(), v.to_vec()))
            })
            .unwrap();
            assert_eq!(
                got, expect,
                "{what}, dense scan {i}: the entries as the model has them"
            );
        }
        let c = db.zpage_counts();
        let (parts, bytes, of) = (
            c.walk_parts - before.walk_parts,
            c.walk_part_bytes - before.walk_part_bytes,
            c.walk_part_of - before.walk_part_of,
        );
        // Where a run of the scan's last block opens the last group:
        // a third of these scans, the rest opening it under the step past
        // an unsealed key's own record, which is told no count and decodes
        // whole. A count not taken down by the entries the memtable gave,
        // or by the runs before in the block, wants the group whole in
        // every one of them.
        assert!(
            parts as usize >= dense / 4 && parts as usize <= dense,
            "{what}: groups begun in part over the dense stretch: {parts} over {dense} scans"
        );
        assert!(
            bytes * 100 < of * 85,
            "{what}: {bytes} of {of} bytes decoded of them"
        );
        drop(h);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A handle's scan over a drained covered store, the clean run every scan
/// over it takes, places the form file's cursor once: the form's scan count
/// moves by one a scan at most, and the entries come back as the model has
/// them. The row's threaded scan passes read two dispatches a scan with the
/// start seek's cursor seeded into the reader, the shape before, which this
/// holds at one.
#[cfg(target_os = "linux")]
#[test]
fn a_handles_clean_run_places_the_cursor_once() {
    let what = "handle clean run";
    let (dir, db, model, _inject, r, keys, _at) =
        compact_store_with("handle-seeds", 1 << 20, |_| {});
    let start = keys.len() / 2;
    let want = 100;
    let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
        .iter()
        .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
        .collect();
    // One scan first, so the handle's table and the partition's cursor
    // state are what a pass's later scans meet.
    r.scan(&keys[start / 2], want, |_k, _v| {}).unwrap();
    let before = db.zpage_counts();
    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let n = r
        .scan(&keys[start], want, |k, v| {
            got.push((k.to_vec(), v.to_vec()))
        })
        .unwrap();
    let c = db.zpage_counts();
    assert_eq!(n, want, "{what}: the scan's entries");
    assert_eq!(got, expect, "{what}: the entries as the model has them");
    let placed = (c.scans - before.scans, c.scan_views - before.scan_views);
    assert!(
        placed.0 <= 1,
        "the clean run places the cursor once: (scans, views) {placed:?}"
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scan's blocks over a covered partition read through one cursor
/// (`Options::zpages_scan_cursor`): a scan of four blocks and a bit whose
/// second block holds an unsealed key, through a fresh handle, places the
/// cursor at most twice -- the form's scan count moves by that -- once for
/// the walk and once more where the sparse block's build moved it to the
/// key's cut, past the walk's start; and four times without the option:
/// the clean run before the sparse block, the block's build, the block's
/// walk, and the clean run after it. The entries come back as the
/// model has them either way, the unsealed key's new value after its
/// loaded one, one entry more than the keys the limit counts. A few of the lowest keys are written first so the partition
/// does not take the bulk walk, and the handle builds its own table
/// (`commit_forms` off), as the clean run's test does.
#[cfg(target_os = "linux")]
#[test]
fn a_scans_blocks_over_a_covered_partition_read_through_one_cursor() {
    for on in [true, false] {
        let what = format!("scan cursor {on}");
        let (dir, mut db, mut model, _inject, r, keys, _at) =
            compact_store_with(&format!("scan-cursor-{on}"), 1 << 20, |o| {
                o.zpages_scan_cursor = on;
                o.commit_forms = false;
            });
        drop(r);
        for k in &keys[..3] {
            db.append(k, &model[k][0]);
        }
        let want = 4 * 64 + 10;
        let start = keys.len() / 2;
        assert!(
            start + want < keys.len(),
            "{what}: keys enough: {}",
            keys.len()
        );
        // A key in the scan's second block, with a value of its own.
        let inner = &keys[start + 70];
        db.append(inner, b"a second value");
        model
            .get_mut(inner)
            .unwrap()
            .push(b"a second value".to_vec());
        db.commit().unwrap();
        let r = db.reader().unwrap();
        // The limit counts keys visited, so the key with two values makes
        // the entries one more than the keys.
        let expect: Vec<(Vec<u8>, Vec<u8>)> = keys[start..start + want]
            .iter()
            .flat_map(|k| model[k].iter().map(move |v| (k.clone(), v.clone())))
            .collect();
        let before = db.zpage_counts();
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let n = r
            .scan(&keys[start], want, |k, v| {
                got.push((k.to_vec(), v.to_vec()))
            })
            .unwrap();
        let c = db.zpage_counts();
        assert_eq!(n, want, "{what}: the scan's entries");
        if got != expect {
            let at = got
                .iter()
                .zip(&expect)
                .position(|(a, b)| a != b)
                .unwrap_or(got.len().min(expect.len()));
            let show = |w: &[(Vec<u8>, Vec<u8>)]| match w.get(at) {
                Some((k, v)) => format!("{:?} ({} bytes)", String::from_utf8_lossy(k), v.len()),
                None => "the end".to_string(),
            };
            panic!(
                "{what}: {} entries, wanted {}; they part at entry {at}, got {}, wanted {}",
                got.len(),
                expect.len(),
                show(&got),
                show(&expect)
            );
        }
        let placed = c.scans - before.scans;
        if on {
            assert!(
                (1..=2).contains(&placed),
                "{what}: the scan's cursor, placed again after the build: {placed}"
            );
        } else {
            assert!(placed >= 4, "{what}: a cursor a run and a build: {placed}");
        }
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---- the stride form ---------------------------------------------------------

use supdb::db::zpages::StrideTrailer;
use supdb::ZStride;

/// `forced`, with every form file's build asking for the stride form
/// (`ZStride::Forced`).
fn stride_forced(extra: impl FnOnce(&mut Options)) -> Options {
    forced(|o| {
        o.zpages_stride = ZStride::Forced;
        extra(o);
    })
}

/// `stride_forced`, as a store of files whatever the one-file switch says
/// (`forced_files`).
fn stride_forced_files(extra: impl FnOnce(&mut Options)) -> Options {
    stride_forced(|o| {
        o.one_file = false;
        extra(o);
    })
}

fn numbered_key(i: usize) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

/// `n` numbered keys from zero in ascending order, one value of `w` random
/// bytes each, committed in batches and flushed: partitions the stride form
/// holds, and the model of them.
fn numbered_load(db: &mut Db, n: usize, w: usize, seed: u64) -> Model {
    let mut rng = Rng(seed);
    let mut model = Model::new();
    for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let v: Vec<u8> = (0..w).map(|_| (rng.next() >> 24) as u8).collect();
            let k = numbered_key(i);
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    model
}

/// A value of `w` bytes, half random and half one byte repeated, as the
/// suite's values are half a repeated phrase: the block form compresses it.
#[cfg(target_os = "linux")]
fn compressible_value(rng: &mut Rng, w: usize) -> Vec<u8> {
    let mut v: Vec<u8> = (0..w / 2).map(|_| (rng.next() >> 24) as u8).collect();
    v.resize(w, b'x');
    v
}

/// `numbered_load` with values that compress (`compressible_value`).
#[cfg(target_os = "linux")]
fn compressible_load(db: &mut Db, n: usize, w: usize, seed: u64) -> Model {
    let mut rng = Rng(seed);
    let mut model = Model::new();
    for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let v = compressible_value(&mut rng, w);
            let k = numbered_key(i);
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    model
}

/// `n` numbered keys from zero as `numbered_load` writes them, and a second
/// value of the same width appended to every key from `n / 2` on, a batch
/// after the first: partitions of the lower half the stride form holds and
/// those of the upper half it declines, each record there two values
/// (`StrideNo::NotOneValue`), with a partition across the line declined too.
fn mixed_load(db: &mut Db, n: usize, seed: u64) -> Model {
    let mut rng = Rng(seed);
    let mut model = Model::new();
    for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let k = numbered_key(i);
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
        for &i in chunk.iter().filter(|&&i| i >= n / 2) {
            let k = numbered_key(i);
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    model
}

/// The code a segment keeps for a record of more than one value
/// (`zfile::StrideNo::NotOneValue`): one more than its slot in
/// `ZCounts::stride_declines`, the third.
const STRIDE_NOT_ONE_VALUE: u8 = 3;

/// A store of one partition of `n` numbered keys of a hundred-byte value
/// each, under the stride form, given its stride file and closed: its
/// directory, the model and the model's keys, in rank order.
fn stride_partition(name: &str, n: usize, seed: u64) -> (PathBuf, Model, Vec<Vec<u8>>) {
    let dir = scratch(name);
    // As `one_partition`: its directory is what the tests change.
    let mut db = Db::create(&dir, stride_forced_files(|_| {})).unwrap();
    let model = numbered_load(&mut db, n, 100, seed);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.partitions, c.form_files, c.stride_files, c.stride_builds),
        (1, 1, 1, 1),
        "{c:?}"
    );
    db.close().unwrap();
    let keys = model.keys().cloned().collect();
    (dir, model, keys)
}

/// The stride file at `path`'s trailer and value pages.
fn stride_of(path: &Path) -> (StrideTrailer, usize) {
    let b = common::store_file(path);
    let t = StrideTrailer::decode(&b[b.len() - ZTRAILER..]).unwrap();
    let v = t.layout().unwrap().v_pages as usize;
    (t, v)
}

/// The value pages of a file of `v` an attach checks
/// (`supdb::db::zpage_samples`, the engine's own choice of them); and
/// whether page `p` is clear of them -- neither one nor the page after one,
/// which the slot an attach reads there may run into, nor the last but one,
/// whose bytes the last page's slot may begin on.
fn stride_samples(v: usize) -> (Vec<usize>, impl Fn(usize) -> bool) {
    let s = supdb::db::zpage_samples(v);
    let clear = {
        let s = s.clone();
        move |p: usize| p + 2 < v && !s.iter().any(|&q| q == p || q + 1 == p)
    };
    (s, clear)
}

/// The keys whose hundred-byte slots touch value page `p`.
fn keys_on_page(p: usize, keys: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let lo = p * ZPAGE / 100;
    let hi = ((p + 1) * ZPAGE).div_ceil(100).min(keys.len());
    keys[lo..hi].to_vec()
}

/// The stride switch (`common::stride_switch`) held to the stores it is
/// for. Under it, the store a test that names no form opens
/// (`common::options`) and the one `forced` opens each give a partition of
/// numbered keys a stride file and answer its reads from it, and the
/// oracle's forced store asks for the form beside the raw store it is held
/// to; without it the first is the default's, whatever form the engine
/// ships under the controller, and the forced ones are the block form's,
/// which is what a test that forces the compact form was written against.
/// A run under the switch that reached no stride file would pass
/// every test it runs and say nothing of the form, so the switch's word is
/// read here a second time only to hold `stride_switch`'s reading of it to
/// it.
#[test]
fn the_stride_switch_gives_the_stores_it_reaches_the_stride_form() {
    let on = std::env::var("SUPDB_TEST_STRIDE").is_ok_and(|v| v == "1");
    assert_eq!(common::stride_switch(), on, "the switch read as set");
    let asked = if on { ZStride::Forced } else { ZStride::Off };
    for raw_tails in [false, true] {
        assert_eq!(
            oracle_opts(true, false, raw_tails).zpages_stride,
            asked,
            "the oracle's forced store"
        );
        assert_eq!(
            oracle_opts(false, false, raw_tails).zpages_stride,
            Options::default().zpages_stride,
            "the oracle's raw store, which names no form"
        );
    }
    let stores = [
        ("switch-options", common::options()),
        ("switch-forced", forced(|_| {})),
    ];
    if !on {
        let d = Options::default();
        assert_eq!(
            stores[0].1.zpages_stride, d.zpages_stride,
            "the options a test builds on are the default's"
        );
        assert_eq!(
            stores[1].1.zpages_stride,
            ZStride::Off,
            "a test that forces the compact form is the block form's"
        );
        assert!(
            stores[0].1.zpages == d.zpages && stores[0].1.zpages_min_bytes == d.zpages_min_bytes,
            "the options a test builds on are the default's"
        );
        return;
    }
    for (name, opts) in stores {
        let dir = scratch(name);
        let mut db = Db::create(&dir, opts).unwrap();
        let model = numbered_load(&mut db, 2000, 100, 0x5717);
        db.zpages_settle().unwrap();
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, name);
        let c = db.zpage_counts();
        assert!(
            c.stride_files > 0 && c.stride_files == c.partitions,
            "{name}: every partition a stride file: {c:?}"
        );
        assert!(c.stride_reads > 0, "{name}: read through them: {c:?}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The oracle of the stride form: a store under `Always` and
/// `ZStride::Forced`, and a store under `Off`, given the same operations
/// and checked against the model after every settle, through the writer
/// and a handle made for the purpose, and scanned. Numbered keys, loaded
/// whole and in order, so that every partition starts as a run the form
/// holds; then a third of the range put only (each put a delete and an
/// append, of one width), a fourth given second values, and the rest
/// deleted or put -- seals, merges, flushes and crashes between, so that
/// partitions of all three are rewritten and declined and given the stride
/// form again in one store. Every write after the load is inside the range
/// it filled, so nothing promotes past the load's own flush: a promotion
/// while stride files stand is a test of its own
/// (`a_promotion_keeps_the_stride_file_of_the_partition_it_closes`). A
/// fallback, a refused file, a failed build, a file out of service and a
/// page that failed are each a failure of the form, over every instance of
/// the store; and the stride form was built, served reads, and was
/// declined. At every check a run of keys in the put-only half is put
/// again, packed inside the windows the scans that follow walk, so that
/// the overlay walk crosses the cursor at most of its records, and every
/// other check seals it and settles first, so that a piece stands over the
/// stride partitions it covers and the scans take the merge path; each
/// window is held to the live model's entries from its start, in order --
/// a deleted key counts against a limit until a merge drops its
/// tombstone, which the two stores do at moments of their own, so the
/// count is not -- and the values the cursor's stride position handed over
/// are counted, under a piece among them.
#[test]
fn the_oracle_holds_with_the_stride_form_forced() {
    stride_oracle("stride-oracle", false, None);
}

/// The stride oracle with the store under a cipher, in a cache of
/// plaintext a small part of the store: the stride form built from records
/// read by the piece, read back, attached and served through the store's
/// cache, every page of a stride file asked for before it is read and
/// asked for again once the cache has given it back -- which it has to
/// have done, a run in a cache that gave nothing back being the test in
/// the clear. The store beside it stays in the clear and in the raw form.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
#[test]
fn the_oracle_holds_with_the_stride_form_forced_under_a_cipher() {
    stride_oracle("stride-oracle-cipher", false, Some(64 << 10));
}

/// The same with the block cache on: its walks, cuts and builds read a
/// stride partition under a cipher through the cursor's stride position,
/// and its builders rest between two blocks, after which what they read
/// is asked for again.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
#[test]
fn the_oracle_holds_with_the_stride_form_forced_and_the_block_cache_on_under_a_cipher() {
    stride_oracle("stride-oracle-cache-cipher", true, Some(64 << 10));
}

/// The stride oracle with the block cache on: the scans are the block
/// path's over the stride partitions, its walks, cuts and replaced records
/// read through the cursor's stride position (`PartReader`), its builds
/// over the unsealed keys and the pieces made from the file, and its
/// settles of the writes filed by the codec's arithmetic.
#[test]
fn the_oracle_holds_with_the_stride_form_forced_and_the_block_cache_on() {
    stride_oracle("stride-oracle-cache", true, None);
}

/// The entries `got` of a window from `start` are the live model's from
/// there, in order, and at least `least` of them.
fn live_prefix(model: &Model, start: &[u8], got: &Window, least: usize, what: &str) {
    let want: Vec<(Vec<u8>, Vec<u8>)> = model
        .range(start.to_vec()..)
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .take(got.0.len())
        .collect();
    assert_eq!(got.0, want, "{what}: the window's entries");
    assert!(
        got.0.len() >= least,
        "{what}: {} entries, wanted {least} at least",
        got.0.len()
    );
}

fn stride_oracle(name: &str, cache: bool, cipher: Option<u64>) {
    const N: usize = 2400;
    let opts = |on: bool| Options {
        // The store under test under a cipher, in a cache of `budget`
        // bytes of plaintext; the store beside it in the clear.
        encryption: match cipher.filter(|_| on) {
            #[cfg(feature = "cipher")]
            Some(budget) => supdb::Encryption::Cipher(
                supdb::StoreCipher::new(common::Gcm::new(&[0x5d; 32]), common::Gcm::new)
                    .cache_bytes(budget),
            ),
            #[cfg(not(feature = "cipher"))]
            Some(_) => unreachable!("an oracle under a cipher in a build without one"),
            None => supdb::Encryption::None,
        },
        zpages: if on { ZPages::Always } else { ZPages::Off },
        zpages_stride: if on { ZStride::Forced } else { ZStride::Off },
        scan_block_cache: cache,
        zpages_min_bytes: 0,
        seal_bytes: 8 << 10,
        partition_bytes: Some(4 << 10),
        l0_trigger: 2,
        ..Options::default()
    };
    let (dz, dr) = (
        scratch(&format!("{name}-z")),
        scratch(&format!("{name}-raw")),
    );
    let mut z = Db::create(&dz, opts(true)).unwrap();
    let mut raw = Db::create(&dr, opts(false)).unwrap();
    let mut model: Model = BTreeMap::new();
    let mut pending: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let keys: Vec<Vec<u8>> = (0..N + 20).map(numbered_key).collect();
    for (i, k) in keys.iter().take(N).enumerate() {
        let v = format!("v{i:08}").into_bytes();
        z.append(k, &v);
        raw.append(k, &v);
        model.insert(k.clone(), vec![v]);
        if i % 300 == 299 {
            z.commit().unwrap();
            raw.commit().unwrap();
        }
    }
    z.commit().unwrap();
    raw.commit().unwrap();
    z.flush().unwrap();
    raw.flush().unwrap();
    z.zpages_settle().unwrap();
    let loaded = z.zpage_counts();
    assert!(
        loaded.partitions >= 2 && loaded.stride_files == loaded.partitions,
        "every partition of the load is a run: {loaded:?}"
    );
    let mut rng = Rng(0x57_01AC);
    let mut sum = supdb::db::ZCounts::default();
    let add = |sum: &mut supdb::db::ZCounts, c: &supdb::db::ZCounts| {
        sum.reads += c.reads;
        sum.stride_reads += c.stride_reads;
        sum.stride_cursor_reads += c.stride_cursor_reads;
        sum.stride_builds += c.stride_builds;
        sum.fallbacks += c.fallbacks
            + c.rejected_damage
            + c.rejected_identity
            + c.build_failed
            + c.damaged
            + c.bad_pages;
        for (s, d) in sum.stride_declines.iter_mut().zip(c.stride_declines) {
            *s += d;
        }
    };
    let (mut crashes, mut settles) = (0, 0);
    // The windows' rounds with a piece standing, and the values the
    // cursor's stride position handed over in them.
    let (mut piece_rounds, mut piece_cursor) = (0, 0u64);
    for step in 0..3000u64 {
        let ix = rng.below(N);
        let key = numbered_key(ix);
        let v = format!("v{step:08}").into_bytes();
        let both = |z: &mut Db, raw: &mut Db, f: &dyn Fn(&mut Db)| {
            f(z);
            f(raw);
        };
        if ix < N / 2 || (ix >= 3 * N / 4 && rng.below(3) != 0) {
            both(&mut z, &mut raw, &|d| d.delete(&key));
            pending.push((key.clone(), None));
            both(&mut z, &mut raw, &|d| d.append(&key, &v));
            pending.push((key, Some(v)));
        } else if ix < 3 * N / 4 {
            both(&mut z, &mut raw, &|d| d.append(&key, &v));
            pending.push((key, Some(v)));
        } else {
            both(&mut z, &mut raw, &|d| d.delete(&key));
            pending.push((key, None));
        }
        match rng.below(100) {
            0..=9 => {
                z.commit().unwrap();
                raw.commit().unwrap();
                apply(&mut model, &mut pending);
            }
            10..=12 => {
                z.commit().unwrap();
                raw.commit().unwrap();
                apply(&mut model, &mut pending);
                z.seal().unwrap();
                raw.seal().unwrap();
            }
            13 if step % 5 == 0 => {
                add(&mut sum, &z.zpage_counts());
                drop(z);
                drop(raw);
                pending.clear();
                z = Db::open(&dz, opts(true)).unwrap();
                raw = Db::open(&dr, opts(false)).unwrap();
                crashes += 1;
                check(&z, &model, &keys, "after a crash");
                check(&raw, &model, &keys, "after a crash, raw");
            }
            _ => {}
        }
        if step % 250 == 249 {
            z.commit().unwrap();
            raw.commit().unwrap();
            apply(&mut model, &mut pending);
            if step % 500 == 499 {
                z.flush().unwrap();
                raw.flush().unwrap();
            }
            z.zpages_settle().unwrap();
            raw.settle().unwrap();
            settles += 1;
            check(&z, &model, &keys, "z, writer");
            check(&raw, &model, &keys, "raw, writer");
            let (hz, hr) = (z.reader().unwrap(), raw.reader().unwrap());
            check(&hz, &model, &keys, "z, handle");
            check(&hr, &model, &keys, "raw, handle");
            check_scan(&z, &model, "z");
            check_scan(&hz, &model, "z, handle");
            drop((hz, hr));
            // A run put again, dense inside the windows below, and every
            // other round sealed into a piece over it.
            const RUN: usize = 48;
            let from = rng.below(N / 2 - 64);
            for i in (from..from + RUN).step_by(2) {
                let (key, v) = (numbered_key(i), format!("w{step:08}").into_bytes());
                both(&mut z, &mut raw, &|d| d.put(&key, &v));
                pending.push((key.clone(), None));
                pending.push((key, Some(v)));
            }
            z.commit().unwrap();
            raw.commit().unwrap();
            apply(&mut model, &mut pending);
            if settles % 2 == 0 {
                z.seal().unwrap();
                raw.seal().unwrap();
                z.settle().unwrap();
                raw.settle().unwrap();
            }
            let pieces = z.levels().1 > 0 && z.zpage_counts().stride_files > 0;
            let before = z.zpage_counts().stride_cursor_reads;
            let hz = z.reader().unwrap();
            // Each start with the first of the run's keys at or after it:
            // no key sorts between two numbered keys, so from `from + 5`
            // and a zero byte that is `from + 6`.
            let starts = [
                (numbered_key(from), from),
                (
                    [numbered_key(from + 5).as_slice(), b"\0"].concat(),
                    from + 6,
                ),
                (numbered_key(from + 20), from + 20),
            ];
            let w: &Reader = &z;
            for (who, label) in [(w, "writer"), (&hz, "handle")] {
                for (start, first) in &starts {
                    for limit in [1usize, 3, 17, 64, 300] {
                        let what = format!(
                            "{label}, round {settles}, from {:?} for {limit}",
                            String::from_utf8_lossy(start)
                        );
                        let got = scanned(who, start, limit);
                        // The run's own keys after the start are live every
                        // other one, the first of them among the live: a
                        // window of `limit` keys holds at least half of the
                        // run's keys it reaches, each with its one value,
                        // whatever the keys between them hold.
                        let least = limit.min(from + RUN - first).div_ceil(2);
                        live_prefix(&model, start, &got, least, &what);
                    }
                }
            }
            drop(hz);
            if pieces {
                piece_rounds += 1;
                piece_cursor += z.zpage_counts().stride_cursor_reads - before;
            }
        }
    }
    z.commit().unwrap();
    raw.commit().unwrap();
    apply(&mut model, &mut pending);
    z.flush().unwrap();
    z.settle().unwrap();
    z.zpages_settle().unwrap();
    raw.settle().unwrap();
    check(&z, &model, &keys, "z, at the end");
    check_scan(&z, &model, "z, at the end");
    let c = z.zpage_counts();
    add(&mut sum, &c);
    assert!(crashes > 0 && settles > 8, "{crashes} {settles}");
    assert_eq!(sum.fallbacks, 0, "no failure of the form: {sum:?}");
    assert_eq!(c.form_files, c.partitions, "a form file each: {c:?}");
    assert!(
        sum.stride_builds > loaded.stride_builds && sum.stride_reads > 0,
        "rewritten partitions built in the stride form again, and read: {sum:?}"
    );
    assert!(
        sum.stride_cursor_reads > 0,
        "the scans read the stride partitions through the cursor: {sum:?}"
    );
    assert!(
        piece_rounds > 0 && piece_cursor > 0,
        "{piece_rounds} rounds over a piece, {piece_cursor} values through the cursor in them"
    );
    // Declines by reason, in `ZCounts::stride_declines`' order: the second
    // values' partitions for a record not one value, the deletes' for the
    // numbers they took out of the run -- holes, since a merge drops the
    // flags a promotion would have kept and nothing promotes here past the
    // load -- and none for a width or a read-back, which no partition of
    // this store can give: one width of inline values, no damage. A run in
    // a block and a partition under the floor are not asserted: under
    // `ZStride::Forced` the build that meets either is the block form's
    // decline and counted there alone, so those two slots stay empty
    // whatever the store holds.
    let [_, holes, not_one, width, tomb, _, _, check_no, _] = sum.stride_declines;
    assert!(
        not_one > 0 && holes + tomb > 0,
        "the second values' and the deletes' partitions declined: {sum:?}"
    );
    assert_eq!(
        (width, check_no),
        (0, 0),
        "declines no partition here can give: {sum:?}"
    );
    assert!(
        c.stride_files > 0 && c.stride_files < c.partitions,
        "both bodies in one store at the end: {c:?}"
    );
    if cipher.is_some() {
        let cc = z.cipher_counts().expect("the store is under a cipher");
        assert!(
            cc.cache.evicted_units > 0 && cc.cache.fills > cc.cache.evicted_units,
            "the cache gave nothing back, and the run was the clear one's: {:?}",
            cc.cache
        );
    }
    let _ = std::fs::remove_dir_all(&dz);
    let _ = std::fs::remove_dir_all(&dr);
}

/// The stride form under the block cache: every read the cache makes of a
/// stride partition -- its walks, its seeks, its cuts and its builds over
/// the unsealed keys -- goes through the form file, the walks and the cuts
/// through the cursor's stride position (`PartReader`), and the values that
/// position hands over are counted; the scans answer as the model does, the
/// point reads are the stride file's, and nothing is decoded, viewed or
/// asked ahead of, since a stride file has no group or page header to open.
#[test]
fn the_block_cache_walks_a_stride_partition_through_its_cursor() {
    let (dir, mut model, keys) = stride_partition("stride-cache-src", 3000, 0x5CAC);
    let work = scratch("stride-cache-work");
    copy_dir(&dir, &work);
    let mut db = Db::open(&work, stride_forced(|o| o.scan_block_cache = true)).unwrap();
    // A first scan, so the tables stand before the writes and the writes
    // reach them through a settle; then a few keys over the run, unsealed,
    // so the walks meet the memtable.
    let _ = scanned(&db, b"", 10);
    for i in (5..3000).step_by(211) {
        let (k, v) = (numbered_key(i), vec![7u8; 100]);
        db.put(&k, &v);
        model.insert(k, vec![v]);
    }
    db.commit().unwrap();
    let before = db.zpage_counts();
    for start in [0usize, 1, 63, 64, 65, 1500, 2999] {
        let from = numbered_key(start);
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        db.scan(
            &from,
            200,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        let want: Vec<(Vec<u8>, Vec<u8>)> = model
            .range(from.clone()..)
            .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
            .take(200)
            .collect();
        assert_eq!(got, want, "a scan from {start}");
    }
    let c = db.zpage_counts();
    assert!(
        c.stride_cursor_reads > before.stride_cursor_reads,
        "the windows read through the cursor's stride position: {c:?}"
    );
    check_scan(&db, &model, "the whole");
    check(&db, &model, &keys, "points");
    let c = db.zpage_counts();
    assert!(
        c.stride_reads > 0,
        "the point reads are the stride file's: {c:?}"
    );
    assert_eq!(
        (c.scan_groups, c.scan_views, c.group_aheads, c.decodes),
        (0, 0, 0, 0),
        "nothing decoded, viewed or asked ahead of: {c:?}"
    );
    assert_eq!(
        (c.fallbacks, c.damaged, c.bad_pages, c.raw_scans),
        (0, 0, 0, 0),
        "{c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

/// A scan over partitions alone that meets an unsealed key equal to a
/// stride partition's own: the emit reads the partition's value at the
/// key's rank through the stride file, then the memtable's -- the covered
/// walk's cursor stands on the record (`Reader::scan_partition_cursor`) and
/// lends it to the emit (`Reader::emit_unsealed`, `PartVals::Cursor`),
/// whose read is the position's (`ZCursor::values`), the one read of a
/// stride record at a position a walk did not hand over. The store is the
/// one partition a closed load leaves,
/// opened again so that its file is the one found on disk and each value
/// page is checked at its first touch; the unsealed writes are second
/// values, with no tombstone in any source, so the emit reads the
/// partition's value before the memtable's. A scan of one key from a
/// written key reaches the partition's record through the emit alone -- the
/// seek and the cut are the codec's arithmetic and touch no page, and no
/// walk runs before the emit -- so the page checks rise by exactly the
/// pages that key's slot spans, through the writer and through a handle,
/// the slot that straddles two pages among them; and the whole store
/// scanned from below every key, through both, answers as the model does.
#[test]
fn a_scan_over_partitions_reads_a_stride_record_under_an_unsealed_key_through_the_file() {
    let (dir, mut model, keys) = stride_partition("stride-emit-src", 3000, 0x5E31);
    let work = scratch("stride-emit-work");
    copy_dir(&dir, &work);
    let mut db = Db::open(&work, stride_forced(|_| {})).unwrap();
    // Ranks whose slots lie on pages no other of them touches: rank 40's
    // hundred bytes run from 4,000 to 4,099, across the first page's end.
    let w = 100usize;
    let slot_pages = |r: usize| (r * w / ZPAGE..=(r * w + w - 1) / ZPAGE).count() as u64;
    let (by_writer, by_handle) = ([40usize, 700], [1500usize, 2999]);
    assert_eq!(slot_pages(40), 2, "rank 40 straddles");
    for &r in by_writer.iter().chain(&by_handle) {
        let (k, v) = (keys[r].clone(), format!("second {r}").into_bytes());
        db.append(&k, &v);
        model.get_mut(&k).unwrap().push(v);
    }
    db.commit().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (db.segments() as u64, c.partitions, c.stride_files),
        (1, 1, 1),
        "one partition and no piece: {c:?}"
    );
    assert_eq!(c.stride_page_checks, 0, "nothing read yet: {c:?}");
    let one = |r: &Reader, rank: usize, what: &str| {
        let before = db.zpage_counts().stride_page_checks;
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        r.scan(
            &keys[rank],
            1,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        let want: Vec<(Vec<u8>, Vec<u8>)> = model[&keys[rank]]
            .iter()
            .map(|v| (keys[rank].clone(), v.clone()))
            .collect();
        assert_eq!(want.len(), 2, "the record's value and the memtable's");
        assert_eq!(got, want, "{what}: a scan of one key from rank {rank}");
        assert_eq!(
            db.zpage_counts().stride_page_checks - before,
            slot_pages(rank),
            "{what}: rank {rank}'s slot read through the stride file"
        );
    };
    for &r in &by_writer {
        one(&db, r, "the writer");
    }
    let h = db.reader().unwrap();
    for &r in &by_handle {
        one(&h, r, "a handle");
    }
    check_scan(&db, &model, "the writer");
    check_scan(&h, &model, "a handle");
    let c = db.zpage_counts();
    assert_eq!(
        (c.fallbacks, c.damaged, c.bad_pages, c.rawserves),
        (0, 0, 0, 0),
        "{c:?}"
    );
    drop(h);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

/// A stride file a build of this process made and kept in the page cache
/// is checked page by page, as one found on disk is, whether the trust in
/// this process's builds is on or off: its read-back read the cache, and an
/// attach marks a trusted page verified for the file's life, so a page the
/// cache gives up after the attach that follows the build is read from the
/// device's copy, which no read of this process has seen
/// (`zfile::Built::left_seal`). The count of checks is the pages the reads
/// touch, once each, at the build and again at a reopen. Under the segment
/// work's thread, whose builds the settle waits for, and with the segment
/// work inline, where the settle builds and attaches itself (`Db::z_give`);
/// both keep their pages, and the builds that drop theirs and are trusted
/// are held where they are made
/// (`a_stride_file_built_ahead_is_trusted_at_its_late_attach_where_its_read_back_read_the_device`,
/// and the word a build leaves, by the kernel's count, in `zfile`'s own
/// tests). What the check sees, the copy a page's first touch reads, is
/// held by
/// `a_kept_stride_files_check_is_of_the_copy_a_pages_first_touch_reads`.
#[test]
fn a_stride_file_a_build_kept_in_the_cache_is_checked_page_by_page_as_one_found_on_disk_is() {
    for (trust, inline) in [(true, false), (false, false), (true, true), (false, true)] {
        let dir = scratch(&format!("stride-trust-{trust}-{inline}"));
        let opts = || {
            stride_forced(|o| {
                o.zpages_stride_trust_built = trust;
                o.publish_in_background = !inline;
            })
        };
        let mut db = Db::create(&dir, opts()).unwrap();
        let model = numbered_load(&mut db, 3000, 100, 0x7357);
        db.zpages_settle().unwrap();
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, "built here");
        let c = db.zpage_counts();
        assert_eq!(c.stride_files, 1, "{c:?}");
        assert!(c.pages > 16, "{c:?}");
        assert_eq!(c.verified_pages, c.pages, "every page verified: {c:?}");
        assert_eq!(
            c.stride_page_checks, c.pages,
            "trust {trust}, inline {inline}: every page checked at its first touch: {c:?}"
        );
        check(&db, &model, &keys, "built here, again");
        assert_eq!(
            db.zpage_counts().stride_page_checks,
            c.pages,
            "and never again"
        );
        assert_eq!(db.zpage_counts().stride_reads, 2 * keys.len() as u64);
        db.close().unwrap();
        let db = Db::open(&dir, opts()).unwrap();
        // Ranks 0 to 200: bytes to 20,100, pages 0 to 4.
        check(&db, &model, &keys[..=200], "found on disk");
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_page_checks, c.verified_pages),
            (5, 5),
            "the pages the reads touched, once each: {c:?}"
        );
        check(&db, &model, &keys[..=200], "again");
        assert_eq!(db.zpage_counts().stride_page_checks, 5);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// One byte of `file` at `at` flipped on the device past the page cache: the
/// page around it read and written back with `O_DIRECT`, which writes the
/// device's copy and drops the cached one and the mappings of it, so that
/// the next touch of the page reads the device.
#[cfg(target_os = "linux")]
fn flip_on_the_device(file: &Path, at: usize) {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    const PAGE: usize = 4096;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(file)
        .unwrap();
    let layout = std::alloc::Layout::from_size_align(PAGE, PAGE).unwrap();
    // SAFETY: a buffer of `PAGE` bytes at the page's alignment, which
    // `O_DIRECT` asks of it, freed below with the same layout.
    let buf = unsafe { std::alloc::alloc_zeroed(layout) };
    assert!(!buf.is_null());
    // SAFETY: `buf` holds `PAGE` initialized bytes until it is freed.
    let page = unsafe { std::slice::from_raw_parts_mut(buf, PAGE) };
    let off = (at / PAGE * PAGE) as u64;
    f.read_exact_at(page, off).unwrap();
    page[at % PAGE] ^= 0x40;
    f.write_all_at(page, off).unwrap();
    // SAFETY: allocated above with `layout`, and no slice of it outlives this.
    unsafe { std::alloc::dealloc(buf, layout) };
}

/// A stride file a build of this process kept in the page cache is checked
/// at each value page's first touch, and the check is of the copy that touch
/// reads and stands for the file's life (`zfile::Built::left_seal`). A value
/// byte of page 1 changed on the device after the page's first touch is not
/// checked: the read of the rank over it serves the device's copy, nothing
/// refused and no check made again. The same byte changed on the device
/// before the page's first touch is: the touch reads the device's copy, the
/// check refuses it, and the read is answered through the raw form. The
/// build's own writeback error, the case a cached copy could check right
/// over a wrong one, fails the build before its read-back
/// (`zfile::read_writeback`, held in `zfile`'s own tests).
#[cfg(target_os = "linux")]
#[test]
fn a_kept_stride_files_check_is_of_the_copy_a_pages_first_touch_reads() {
    // Rank 41's value is bytes 4,100 to 4,200, in value page 1.
    const RANK: usize = 41;
    const AT: usize = 4096 + 100;
    for touched in [true, false] {
        let what = format!("the device's copy changed after the page's first touch {touched}");
        let what = what.as_str();
        let dir = scratch(&format!("stride-copy-{touched}"));
        let mut db = Db::create(&dir, stride_forced_files(|_| {})).unwrap();
        let model = numbered_load(&mut db, 3000, 100, 0x7358);
        db.zpages_settle().unwrap();
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let files = named_form_files(&dir);
        assert_eq!(files.len(), 1, "{what}: {files:?}");
        let key = numbered_key(RANK);
        let want = model.get(&key).cloned().unwrap();
        let mut flipped = want.clone();
        flipped[0][AT - RANK * 100] ^= 0x40;
        if touched {
            check(&db, &model, &keys, what);
        }
        let before = db.zpage_counts();
        assert_eq!(before.stride_files, 1, "{what}: {before:?}");
        flip_on_the_device(&files[0], AT);
        let got = read_vec(&db, &key);
        let c = db.zpage_counts();
        if touched {
            assert_eq!(
                got, flipped,
                "{what}: the device's copy served, the check not made again"
            );
            assert_eq!(
                (
                    c.stride_page_checks,
                    c.bad_pages,
                    c.damaged,
                    c.fallbacks,
                    c.stride_reads
                ),
                (before.stride_page_checks, 0, 0, 0, before.stride_reads + 1),
                "{what}: {c:?}"
            );
        } else {
            assert_eq!(got, want, "{what}: the raw form's answer");
            assert_eq!(
                (c.stride_page_checks, c.bad_pages, c.fallbacks),
                (1, 1, 1),
                "{what}: the page checked at its first touch, in the device's copy, and refused: {c:?}"
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A promotion while stride files stand: a run appended above the store's
/// greatest key and flushed is a piece the flush promotes by link -- the
/// last partition closed at the piece's first key and opened again under
/// its new name with an empty cell, the piece made a partition of its own.
/// A promotion keeps the two fields a form file is named by, so the closed
/// partition's stride file is the one under its name, attached as a file
/// found on disk: the same inode, and its pages checked again at their
/// first touch, where the files that stand installed, their pages verified
/// by the reads before the promotion, are checked nowhere again. The one
/// build is the new partition's, a build that kept its pages and so checked
/// at their first touch as well; every other file stands as it stood. Every
/// partition a stride file, none refused, and the reads through the
/// writer, a handle and a reopen the model's. The oracle's store writes
/// inside its range and never promotes after its load
/// (`the_oracle_holds_with_the_stride_form_forced`); this is the state it
/// cannot reach.
#[cfg(unix)]
#[test]
fn a_promotion_keeps_the_stride_file_of_the_partition_it_closes() {
    use std::os::unix::fs::MetadataExt;
    const N: usize = 3000;
    const MORE: usize = 600;
    let dir = scratch("stride-promote");
    let opts = || stride_forced_files(|o| o.partition_bytes = Some(64 << 10));
    let inodes = || -> BTreeMap<PathBuf, u64> {
        form_files(&dir)
            .into_iter()
            .map(|f| {
                let ino = std::fs::metadata(&f).unwrap().ino();
                (f, ino)
            })
            .collect()
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    let mut model = numbered_load(&mut db, N, 100, 0x9A0E);
    db.zpages_settle().unwrap();
    let loaded = db.zpage_counts();
    assert!(
        loaded.partitions > 1 && loaded.stride_files == loaded.partitions,
        "every partition of the load a stride file: {loaded:?}"
    );
    let keys: Vec<Vec<u8>> = (0..N + MORE + 20).map(numbered_key).collect();
    let before = inodes();
    let pages_of = |files: &mut dyn Iterator<Item = &PathBuf>| -> u64 {
        files.map(|f| stride_of(f).1 as u64).sum()
    };
    check(&db, &model, &keys, "loaded");
    let loaded_checks = db.zpage_counts().stride_page_checks;
    assert_eq!(
        loaded_checks,
        pages_of(&mut before.keys()),
        "the load's files are builds that kept their pages: each page checked at its first touch"
    );
    // The last partition's file, the one the promotion will close: the
    // file whose run starts at the greatest key, and its value pages.
    let closed_pages = before
        .keys()
        .map(|f| {
            let (t, v) = stride_of(f);
            let mut buf = [0u8; supdb::db::zpages::STRIDE_KEY_MAX];
            (t.codec.render(t.codec.base(), &mut buf).to_vec(), v as u64)
        })
        .max()
        .map(|(_, v)| v)
        .unwrap();
    let (promoted, builds) = (db.promotions().0, loaded.stride_builds);
    // The run above the greatest key, one width: a run the form holds.
    let mut rng = Rng(0x9A0F);
    for chunk in (N..N + MORE).collect::<Vec<_>>().chunks(200) {
        for &i in chunk {
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            let k = numbered_key(i);
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let pieces = db.promotions().0 - promoted;
    let c = db.zpage_counts();
    assert!(pieces > 0, "the flush promoted its piece: {c:?}");
    assert_eq!(
        (c.partitions, c.stride_files, c.form_files),
        (
            loaded.partitions + pieces,
            loaded.partitions + pieces,
            loaded.partitions + pieces
        ),
        "a partition for each piece, every one a stride file: {c:?}"
    );
    assert_eq!(
        (c.rejected_damage, c.rejected_identity, c.build_failed),
        (0, 0, 0),
        "{c:?}"
    );
    assert_eq!(
        c.stride_builds - builds,
        pieces,
        "the new partitions' builds and no other: {c:?}"
    );
    let after = inodes();
    for (f, ino) in &before {
        assert_eq!(
            after.get(f),
            Some(ino),
            "{f:?}: the file a promotion keeps the name of stands as it stood"
        );
    }
    assert_eq!(after.len(), before.len() + pieces as usize, "{after:?}");
    // The reads after the promotion: the closed partition's file attached
    // as found, so every page its keys' reads touch is checked, once; the
    // new partition's a build that kept its pages, checked so too; the rest
    // verified by the reads before and checked nowhere again.
    let new_pages = pages_of(&mut after.keys().filter(|f| !before.contains_key(*f)));
    check(&db, &model, &keys, "promoted, writer");
    let c = db.zpage_counts();
    assert_eq!(
        c.stride_page_checks - loaded_checks,
        closed_pages + new_pages,
        "the closed partition's pages and the new partition's checked, and nobody else's: {c:?}"
    );
    assert_eq!((c.fallbacks, c.damaged, c.bad_pages), (0, 0, 0), "{c:?}");
    let r = db.reader().unwrap();
    check(&r, &model, &keys, "promoted, handle");
    check_scan(&r, &model, "promoted, handle");
    drop(r);
    check_scan(&db, &model, "promoted, writer");
    let reads = db.zpage_counts().stride_reads;
    assert!(reads > 0, "the reads were the stride files'");
    db.close().unwrap();
    let db = Db::open(&dir, opts()).unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.partitions,
            c.stride_files,
            c.rejected_damage,
            c.rejected_identity
        ),
        (loaded.partitions + pieces, loaded.partitions + pieces, 0, 0),
        "reopened: {c:?}"
    );
    check(&db, &model, &keys, "reopened, writer");
    let r = db.reader().unwrap();
    check(&r, &model, &keys, "reopened, handle");
    check_scan(&r, &model, "reopened, handle");
    drop(r);
    let c = db.zpage_counts();
    assert!(
        c.stride_reads > 0 && (c.fallbacks, c.damaged, c.bad_pages) == (0, 0, 0),
        "{c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under the controller, a merge's outputs given their form files at their
/// finish (`Options::zpages_build_at_finish`) ask for the stride form as
/// every other build of a partition's form does (`Options::z_stride_ask`):
/// a store of numbered keys past its share of the budget, every key put
/// again with one value of the load's width and the pieces merged, has its
/// outputs built at their finish in the stride form -- and nothing else
/// built, the builds ahead at landing held off by the scans, so that the
/// stride builds are the finishes' alone -- and every form file it holds is
/// a stride file. The controller's attach of those files, ticks later, is
/// the finishes' builds' own attach come late (`Shared::z_left_seals`),
/// with nothing built again in between; whether it trusts them is whether
/// their read-back read the device (`zfile::Built::left_seal`). Under the
/// selector's line the finishes write their files back and drop them as
/// they go, the last piece too before the read-back: each file's word kept
/// until that attach and taken by it, and each file installed with its value
/// pages verified from the attach and none checked as the reads of every key
/// touch them. Past the line they keep their pages, the read-back reads the
/// cache, and no word is kept: the attach checks each page the reads touch,
/// as a file found on disk is checked (`Options::zpages_stride_trust_built`).
#[cfg(target_os = "linux")]
#[test]
fn a_merges_outputs_are_built_in_the_stride_form_at_their_finish() {
    for past in [true, false] {
        let what = format!("the stride form at the outputs' finish, past the line {past}");
        let what = what.as_str();
        let (dir, mut db, mut model, inject, raw) = land_store_loaded(
            &format!("auto-finish-stride-{past}"),
            50,
            |o| {
                // The form files and their temp names read by name in the
                // directory: a store of files.
                o.one_file = false;
                o.zpages_stride = ZStride::Forced;
                o.zpages_build_at_finish = true;
                o.zpages_ahead_builders = 8;
                o.partition_bytes = Some(1 << 20);
                o.l0_trigger = 1;
            },
            |db| numbered_load(db, 20_000, 100, 0x5F1),
        );
        let mut seen = 0usize;
        db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, 10);
        inject.set_decode_cost(std::time::Duration::from_micros(1));
        // Past the line, or a third under the budget: past the share of
        // it the builds ahead and the finishes start at (`zpages_land_pct`
        // fifty) and under the line.
        inject.set_budget(if past { raw / 2 } else { raw * 3 / 2 });
        wait_steps(&db, 2);
        let c = db.zpage_counts();
        assert!(c.partitions >= 2, "{what}: {c:?}");
        assert_eq!(
            (c.stride_builds, c.finish_builds, c.build_starts),
            (0, 0, 0),
            "{what}: nothing built before the rewrite: {c:?}"
        );
        let mut rng = Rng(0x5EED);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        for chunk in keys.chunks(250) {
            for k in chunk {
                let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
                db.put(k, &v);
                model.insert(k.clone(), vec![v]);
            }
            db.commit().unwrap();
        }
        db.seal().unwrap();
        db.settle().unwrap();
        common::wait_for("the builds at the outputs' finish to end", || {
            let c = db.zpage_counts();
            c.finish_builds >= 1 && c.finish_live == 0 && db.stats().merges_in_flight == 0
        });
        let c = db.zpage_counts();
        assert_eq!(
            c.build_starts, 0,
            "{what}: no build but the finishes': {c:?}"
        );
        assert_eq!(
            c.stride_builds, c.finish_builds,
            "{what}: every output built at its finish a stride file: {c:?}"
        );
        let files = live_form_files(&dir);
        assert!(!files.is_empty(), "{what}");
        for f in &files {
            let b = common::store_file(f);
            assert_eq!(
                supdb::db::zpages::trailer_magic(&b[b.len() - ZTRAILER..]),
                Some(supdb::db::zpages::STRIDE_MAGIC),
                "{what}: {f:?} is not a stride file"
            );
        }
        // Under the line a word kept for each live partition's file until
        // the attach that installs it; past it none, live or not.
        let c = db.zpage_counts();
        assert!(c.partitions > c.form_files, "{what}: {c:?}");
        if past {
            assert_eq!(
                db.zpage_left_seals_held(),
                0,
                "{what}: no word for a file whose read-back read the cache: {c:?}"
            );
        } else {
            assert_eq!(
                db.zpage_left_seals() as u64,
                c.partitions - c.form_files,
                "{what}: the finishes' words kept: {c:?}"
            );
            // The controller's buy: past the line, the files on disk.
            inject.set_budget(raw / 2);
        }
        assert!(
            tick_until(&db, 400, |c| c.sel_installs >= 1
                && c.form_files == c.partitions),
            "{what}: the files on disk not installed: {:?}",
            db.zpage_counts()
        );
        assert_eq!(db.zpage_left_seals(), 0, "{what}: the words taken");
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_files, c.build_starts, c.ahead_recoded),
            (c.partitions, 0, 0),
            "{what}: the finishes' files installed, nothing built again: {c:?}"
        );
        let r = db.reader().unwrap();
        check(&r, &model, &keys, what);
        drop(r);
        // Reads through the files, if not every key's: a key a piece still
        // holds, one the merges have not folded yet, is answered by the
        // piece's tombstone and value and never reaches its partition.
        let c = db.zpage_counts();
        assert!(c.stride_reads > 0, "{what}: {c:?}");
        assert_eq!(c.fallbacks, 0, "{what}: {c:?}");
        if past {
            assert!(
                c.verified_pages > 0 && c.stride_page_checks >= c.verified_pages,
                "{what}: every page verified by a check at its first touch: {c:?}"
            );
        } else {
            assert_eq!(
                (c.stride_page_checks, c.verified_pages),
                (0, c.pages),
                "{what}: the files a build of this process left installed trusted: {c:?}"
            );
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A build at a merge's output finish says why the stride form does not
/// hold its partition, as every other build of a partition's form does
/// (`Seg::z_stride_no`, `Db::zpage_stride_nos`): the output's segment is not
/// live while it is built, so the reason waits by the file's name and the
/// attach that installs the file gives it to the segment
/// (`Maint::z_finish_stride`). Every key put again with one value and the
/// upper half's given a second, the pieces merged and each output built at
/// its finish -- a stride file for the lower half's partitions, a block file
/// for the rest -- and the controller's attach of those files leaves each
/// partition its reason: none where its stride file serves it, a record of
/// two values where the block body does. Unnoted, every partition read as
/// one the stride form holds or none had asked of.
#[cfg(target_os = "linux")]
#[test]
fn a_merges_outputs_built_at_their_finish_keep_why_the_stride_form_does_not_hold_them() {
    let what = "the reasons the finishes kept";
    let (dir, mut db, mut model, inject, raw) = land_store_loaded(
        "auto-finish-reasons",
        50,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.zpages_build_at_finish = true;
            o.zpages_ahead_builders = 8;
            o.partition_bytes = Some(1 << 20);
            o.l0_trigger = 1;
        },
        |db| numbered_load(db, 20_000, 100, 0x5F3),
    );
    let mut seen = 0usize;
    db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
    assert_eq!(seen, 10);
    inject.set_decode_cost(std::time::Duration::from_micros(1));
    inject.set_budget(raw / 2);
    wait_steps(&db, 2);
    let mut rng = Rng(0x5EEE);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let half = keys.len() / 2;
    for (c, chunk) in keys.chunks(250).enumerate() {
        for (i, k) in chunk.iter().enumerate() {
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            db.put(k, &v);
            let mut vs = vec![v];
            if c * 250 + i >= half {
                let w: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
                db.append(k, &w);
                vs.push(w);
            }
            model.insert(k.clone(), vs);
        }
        db.commit().unwrap();
    }
    db.seal().unwrap();
    db.settle().unwrap();
    common::wait_for("the builds at the outputs' finish to end", || {
        let c = db.zpage_counts();
        c.finish_builds >= 1 && c.finish_live == 0 && db.stats().merges_in_flight == 0
    });
    let c = db.zpage_counts();
    assert_eq!(
        c.build_starts, 0,
        "{what}: no build but the finishes': {c:?}"
    );
    assert!(
        c.stride_builds > 0 && c.stride_builds < c.finish_builds,
        "{what}: both bodies built at the finishes: {c:?}"
    );
    assert!(
        tick_until(&db, 400, |c| c.sel_installs >= 1
            && c.form_files == c.partitions),
        "{what}: the files on disk not installed: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.build_starts, c.ahead_recoded),
        (0, 0),
        "{what}: the finishes' files installed as they lie: {c:?}"
    );
    let nos = db.zpage_stride_nos();
    assert_eq!(nos.len() as u64, c.partitions, "{what}: {c:?}");
    let held = nos.iter().filter(|&&n| n == 0).count() as u64;
    assert!(
        held > 0 && held < c.partitions,
        "{what}: both bodies: {nos:?} {c:?}"
    );
    assert_eq!(
        held, c.stride_files,
        "{what}: a partition with no reason is one its stride file holds: {nos:?} {c:?}"
    );
    assert!(
        nos.iter().all(|&n| n == 0 || n == STRIDE_NOT_ONE_VALUE),
        "{what}: the upper half's reason, two values: {nos:?}"
    );
    let r = db.reader().unwrap();
    check(&r, &model, &keys, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The builds ahead at landing: a store of numbered keys past the share of
/// its budget the builds ahead start at has every partition's stride file
/// built ahead and left dormant on disk, and the attach that first installs
/// one is its build's own attach come late (`Shared::z_left_seals`), which
/// trusts it only where its read-back read the device
/// (`zfile::Built::left_seal`). Under the selector's line a build ahead
/// writes its file back and drops it as it goes, the last piece too before
/// the read-back (`zfile::BuildPlan::drop_output`): the read-back reads the
/// device's copy, the one every read after the drop reads, and the word is
/// kept. Past the line -- the sample and the suspicion held off so that the
/// builds ahead finish dormant -- a build ahead keeps its pages, the
/// read-back reads the page cache, and no word is kept: a page the cache
/// gives up before the attach is read from the device, which no check has
/// seen. Driven to COMPACT far past the budget by faulting reads, every file
/// is attached, nothing built again, and the reads through the files check
/// no page under the line and each page they touch at its first touch past
/// it, as a file found on disk is checked.
#[cfg(target_os = "linux")]
#[test]
fn a_stride_file_built_ahead_is_trusted_at_its_late_attach_where_its_read_back_read_the_device() {
    for past in [false, true] {
        let what = format!("the stride form built ahead, past the line {past}");
        let what = what.as_str();
        let (dir, db, model, inject, raw) = land_store_loaded(
            &format!("auto-ahead-stride-{past}"),
            50,
            |o| {
                o.zpages_stride = ZStride::Forced;
                o.partition_bytes = Some(160 << 10);
                o.zpages_land_cold_past = false;
                if past {
                    // The sample waits for the builds ahead and nothing is
                    // suspected at the crossing, so that nothing is bought
                    // before every build ahead has finished dormant.
                    o.zpages_cover_resident = false;
                    o.zpages_suspect_at_crossing = false;
                }
                one_build_ahead_in_one_file(o);
            },
            |db| numbered_load(db, 20_000, 100, 0xA4EA),
        );
        inject.set_budget(if past { raw * 2 / 3 } else { raw * 3 / 2 });
        assert!(
            tick_until_built(&db, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        let n = c.partitions;
        assert!(n >= 4, "{what}: {c:?}");
        assert_eq!(
            (c.stride_builds, c.prebuilt, c.attached, c.form_files),
            (n, n, 0, 0),
            "{what}: every partition's stride file built ahead and dormant: {c:?}"
        );
        assert_eq!(
            (
                db.zpage_left_seals() as u64,
                db.zpage_left_seals_held() as u64
            ),
            if past { (0, 0) } else { (n, n) },
            "{what}: a word kept for a file whose read-back read the device alone: {c:?}"
        );
        inject.set_budget(1 << 20);
        inject.set_refault_rate(1_000_000.0);
        inject.set_fault_cost(FAULT_1MS);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until(&db, 400, |c| all_served(c) && c.form_files == n),
            "{what}: every partition attached: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_files, c.build_starts),
            (n, n),
            "{what}: the files built ahead installed, nothing built again: {c:?}"
        );
        assert_eq!(db.zpage_left_seals_held(), 0, "{what}: the words taken");
        check(&r, &model, &keys, what);
        drop(r);
        let c = db.zpage_counts();
        assert!(c.stride_reads > 0, "{what}: through the files: {c:?}");
        if past {
            assert!(
                c.verified_pages > 0 && c.stride_page_checks >= c.verified_pages,
                "{what}: every page verified by a check at its first touch: {c:?}"
            );
        } else {
            assert_eq!(
                (c.stride_page_checks, c.verified_pages),
                (0, c.pages),
                "{what}: every page verified from the attach, none checked: {c:?}"
            );
        }
        assert_eq!(c.fallbacks, 0, "{what}: {c:?}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A form file its build dropped from the page cache as it wrote it is
/// asked back whole where the build is taken in with the store past the
/// selector's line (`Options::zpages_ask_dropped`). A build ahead begun
/// under the line drops its output, so that a raw form that fits keeps its
/// cache; the crossing asks for the files then on disk, and a build in
/// flight at the crossing is not among them. Here the first build ahead
/// is held at its start, the store is taken past the line, and the build
/// is let go: taken in with the form wanted, its file is asked for before
/// the attach and is in the cache soon after; landed dormant, it is
/// swapped as the crossing swaps a file, its records dropped and its
/// pages asked for. Without the option the file is attached, or left,
/// with the pages its build dropped still out: at ten million keys under
/// 1.25 GiB the two such files took four fifths of the read pass's major
/// faults, a page each.
#[cfg(target_os = "linux")]
#[test]
fn a_build_in_flight_at_the_crossing_has_the_file_it_dropped_asked_back() {
    for (on, wanted, crossed) in [
        (true, true, true),
        (true, false, true),
        (false, true, true),
        (false, false, true),
        (true, false, false),
    ] {
        let what = format!(
            "ask dropped {on}, taken in with the form wanted {wanted}, past the line {crossed}"
        );
        let what = what.as_str();
        let (dir, db, model, inject, raw) = land_store_loaded(
            &format!("auto-ask-dropped-{on}-{wanted}-{crossed}"),
            50,
            |o| {
                o.zpages_ask_dropped = on;
                o.partition_bytes = Some(400 << 10);
                o.zpages_ahead_builders = 1;
                // Nothing but the ask brings the file in.
                o.zpages_warm = false;
                if !wanted {
                    // Nothing is bought before the builds ahead are in.
                    o.zpages_cover_resident = false;
                    o.zpages_suspect_at_crossing = false;
                }
            },
            |db| numbered_load(db, 20_000, 100, 0xD809),
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        // Past the percent and under the line: the first build ahead
        // starts, and is held before its first write.
        db.hold_zpage_build(true);
        inject.set_budget(raw * 3 / 2);
        common::wait_for(&format!("{what}: a build ahead at its hold"), || {
            db.zpage_build_waiting() || {
                wait_steps(&db, 1);
                false
            }
        });
        let c = db.zpage_counts();
        assert!(
            db.zpage_build_waiting() && (c.build_starts, c.prebuilt) == (1, 0),
            "{what}: one build ahead, held: {c:?}"
        );
        assert!(named_form_files(&dir).is_empty(), "{what}: nothing on disk");
        // Past the line, with nothing on disk for the crossing to ask for;
        // or, in the last case, still under it, where a file its build
        // dropped is left dropped: the raw form fits and wants the cache.
        if crossed {
            inject.set_budget(raw / 3);
        }
        wait_steps(&db, 5);
        let on = on && crossed;
        let r = db.reader().unwrap();
        if wanted {
            inject.set_refault_rate(1_000_000.0);
            inject.set_fault_cost(FAULT_1MS);
            let mut at = 0usize;
            let mut rounds = 0;
            while db.zpage_counts().phase < 2 && rounds < 400 {
                reads(&r, &keys, &inject, 640, &mut at, 1);
                close_window(&db, &r, &keys[0]);
                rounds += 1;
            }
            let c = db.zpage_counts();
            assert!(
                c.phase >= 2 && db.zpage_build_waiting(),
                "{what}: the form wanted with the build still held: {c:?}"
            );
        }
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.build_starts,
                c.build_collected,
                c.ahead_swapped,
                c.dropped_asks
            ),
            (1, 0, 0, 0),
            "{what}: the crossing swapped nothing and asked for nothing: {c:?}"
        );
        db.hold_zpage_build(false);
        assert!(
            tick_until_built(&db, |c| c.build_collected >= 1),
            "{what}: the held build taken in: {:?}",
            db.zpage_counts()
        );
        // The first file to have a name is the held build's: one builder,
        // and the builds after it start once it is in.
        let first = named_form_files(&dir);
        let c = db.zpage_counts();
        assert!(
            !first.is_empty() && c.builds >= 1,
            "{what}: its file on disk: {c:?} {first:?}"
        );
        let held = first[0].file_name().unwrap().to_string_lossy().into_owned();
        if wanted {
            assert!(c.attached >= 1, "{what}: attached at its collect: {c:?}");
        } else {
            assert_eq!(
                (c.attached, c.prebuilt >= 1),
                (0, true),
                "{what}: landed dormant: {c:?}"
            );
        }
        assert_eq!(
            (c.dropped_asks, c.dropped_ask_bytes > 0),
            (u64::from(on), on),
            "{what}: the dropped file asked for with the option alone: {c:?}"
        );
        if !wanted {
            assert_eq!(
                c.ahead_swapped,
                u64::from(on),
                "{what}: swapped as the crossing swaps a file: {c:?}"
            );
        }
        let share = |dir: &Path| {
            let (size, resident) = resident_under(dir, &held);
            assert!(size > 0, "{what}: {held} is there");
            resident as f64 / size as f64
        };
        if on {
            common::wait_for(&format!("{what}: {held} in the cache"), || {
                share(&dir) >= 0.9
            });
        } else {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let s = share(&dir);
            assert!(
                s < 0.5,
                "{what}: nothing asked for the pages its build dropped: {s}"
            );
        }
        check(&r, &model, &keys, what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `n` numbered keys from `from` on, one value of the load's width each,
/// appended above the store's greatest key in batches and flushed: a run
/// the stride form holds, which the flush promotes into a partition of its
/// own, closing the last partition at the run's first key and opening it
/// again under a new name with the two fields its form file is named by
/// kept.
#[cfg(target_os = "linux")]
fn numbered_run(db: &mut Db, model: &mut Model, from: usize, n: usize, seed: u64) {
    let mut rng = Rng(seed);
    for chunk in (from..from + n).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            let k = numbered_key(i);
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
}

/// The named form files in a store's directory, no build's temporary name
/// among them.
#[cfg(target_os = "linux")]
fn named_form_files(dir: &Path) -> Vec<PathBuf> {
    form_files(dir)
        .into_iter()
        .filter(|f| f.extension().is_some_and(|e| e == "zpg"))
        .collect()
}

/// A store of numbered keys under the stride form whose every partition's
/// file was built ahead under the selector's line, each a build that wrote
/// its output back and dropped it, so that its read-back read the device and
/// its word is kept; then a run appended above the greatest key and
/// promoted, the new partition's build ahead held at its rename -- a build
/// of the same kind, past its read-back with its word in hand. With the
/// named form files from before the run, every one of them a partition's
/// that stands.
#[cfg(target_os = "linux")]
#[allow(clippy::type_complexity)]
fn stride_store_with_a_build_ahead_held(
    name: &str,
    extra: impl FnOnce(&mut Options),
) -> (
    PathBuf,
    Db,
    Model,
    std::sync::Arc<supdb::ZInject>,
    u64,
    Vec<PathBuf>,
) {
    let (dir, mut db, mut model, inject, raw) = land_store_loaded(
        name,
        50,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.partition_bytes = Some(160 << 10);
            o.zpages_land_cold_past = false;
            one_build_ahead_in_one_file(o);
            extra(o);
        },
        |db| numbered_load(db, 20_000, 100, 0xA4EB),
    );
    // The first build's drop of its file as written is not made, as a
    // drop that takes nothing: its read-back finds the file in the cache,
    // drops it again held to the kernel's count, and reads the device.
    inject.skip_drops(1);
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until_built(&db, |c| c.prebuilt >= c.partitions),
        "{name}: built ahead: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.build_starts, c.prebuilt, db.zpage_left_seals() as u64),
        (c.partitions, c.partitions, c.partitions),
        "{name}: each partition built ahead once, its word kept: drops again {}, short {}: {c:?}",
        c.drops_again,
        c.drops_short
    );
    assert_eq!(
        inject.drop_skips.load(std::sync::atomic::Ordering::Acquire),
        0,
        "{name}: the drop not made never came"
    );
    assert!(
        c.drops_again >= 1 && c.drops_short == 0,
        "{name}: the drop not made not made again: {c:?}"
    );
    let before = named_form_files(&dir);
    assert_eq!(before.len() as u64, c.partitions, "{name}: {before:?}");
    let promoted = db.promotions().0;
    db.hold_zpage_rename(true);
    numbered_run(&mut db, &mut model, 20_000, 1_500, 0xA4EC);
    assert!(
        db.promotions().0 > promoted,
        "{name}: the run's piece promoted: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |n| n.build_starts == c.build_starts + 1
            && db.zpage_build_waiting()),
        "{name}: the run's partition's build ahead held at its rename: {:?}",
        db.zpage_counts()
    );
    (dir, db, model, inject, raw, before)
}

/// A promotion while a build ahead of a partition's form file is in flight:
/// the partition is opened again under a new name with the file's fields
/// kept, and the checks of a build in flight ask of the form file, never of
/// the name (`zfile::same_zpg`), so no second build of that file starts
/// beside the held one -- the two would share its temporary name, and the
/// held build's word, its read-back of the device, would stand for the
/// second's file, whose read-back read the cache. A run appended and
/// promoted with the new partition's build held at its rename under the
/// selector's line; the budget then taken past the line, where a build
/// ahead keeps its pages and leaves no word, every build held at its start
/// as well, and a second run promoted over the held build's partition. The
/// held build is the one build of its file: once both holds are lifted,
/// every partition's form file was built once, the held build's file stands
/// under its name as it was named, nothing was orphaned, and every file
/// keeps its word but the second run's partition's, built past the line.
/// Driven to COMPACT, the reads check that partition's pages and no other's,
/// every page verified.
#[cfg(target_os = "linux")]
#[test]
fn a_build_ahead_in_flight_across_a_promotion_is_the_one_build_of_its_form_file() {
    use std::os::unix::fs::MetadataExt;
    let what = "a build ahead held across a promotion";
    let (dir, mut db, mut model, inject, raw, before) =
        stride_store_with_a_build_ahead_held("auto-ahead-promote", |o| {
            // A store of files: the held build's file is known again by
            // its inode.
            o.one_file = false;
            // Nothing bought before the builds ahead have finished dormant.
            o.zpages_cover_resident = false;
            o.zpages_suspect_at_crossing = false;
        });
    let held = db.zpage_counts();
    inject.set_budget(raw * 2 / 3);
    db.hold_zpage_build(true);
    let promoted = db.promotions().0;
    numbered_run(&mut db, &mut model, 21_500, 1_500, 0xA4ED);
    assert!(
        db.promotions().0 > promoted,
        "{what}: the second run's piece promoted over the held build's partition: {:?}",
        db.zpage_counts()
    );
    wait_steps(&db, 10);
    let c = db.zpage_counts();
    assert_eq!(
        c.partitions,
        held.partitions + 1,
        "{what}: the second run's partition: {c:?}"
    );
    db.hold_zpage_rename(false);
    assert!(
        tick_until_built(&db, |c| c.prebuilt > held.prebuilt),
        "{what}: the held build collected: {:?}",
        db.zpage_counts()
    );
    let named: Vec<PathBuf> = named_form_files(&dir)
        .into_iter()
        .filter(|f| !before.contains(f))
        .collect();
    assert_eq!(named.len(), 1, "{what}: the held build's file: {named:?}");
    let first = named[0].clone();
    let ino = std::fs::metadata(&first).unwrap().ino();
    db.hold_zpage_build(false);
    assert!(
        tick_until_built(&db, |c| !building(c)
            && named_form_files(&dir).len() as u64 == c.partitions),
        "{what}: every partition's file on disk: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.build_starts, c.prebuilt, c.build_orphaned),
        (c.partitions, c.partitions, 0),
        "{what}: each partition's form file built once, nothing orphaned: {c:?}"
    );
    assert_eq!(
        std::fs::metadata(&first).unwrap().ino(),
        ino,
        "{what}: the held build's file stands as it was named"
    );
    assert_eq!(
        db.zpage_left_seals() as u64,
        c.partitions - 1,
        "{what}: a word for every file but the one built past the line: {c:?}"
    );
    let last: Vec<PathBuf> = named_form_files(&dir)
        .into_iter()
        .filter(|f| !before.contains(f) && *f != first)
        .collect();
    assert_eq!(last.len(), 1, "{what}: {last:?}");
    let kept_pages = stride_of(&last[0]).1 as u64;
    inject.set_budget(1 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT: {:?}",
        db.zpage_counts()
    );
    let n = c.partitions;
    assert!(
        tick_until(&db, 400, |c| all_served(c) && c.form_files == n),
        "{what}: every partition attached: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.stride_files, c.build_starts),
        (n, n),
        "{what}: the files built ahead installed, nothing built again: {c:?}"
    );
    check(&r, &model, &keys, what);
    drop(r);
    let c = db.zpage_counts();
    assert_eq!(
        (c.stride_page_checks, c.verified_pages, c.fallbacks),
        (kept_pages, c.pages, 0),
        "{what}: the pages of the file built past the line checked, and no other's: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A build ahead the controller buys while it is in flight: built dormant
/// under the selector's line, so its read-back read the device, and held at
/// its rename while faulting reads drive the controller to buy, so that it
/// is collected as the controller's own build and installed at once
/// (`Maint::z_collect`'s general arm) rather than left on disk. That attach
/// takes the word the build leaves (`Options::z_stride_attach_built`): the
/// file installed trusted, its pages verified from the attach, as the files
/// built ahead before it are by the words their late attaches take. Every
/// key read, no page checked.
#[cfg(target_os = "linux")]
#[test]
fn a_build_ahead_bought_while_in_flight_is_trusted_at_once_where_its_read_back_read_the_device() {
    let what = "a build ahead bought in flight";
    let (dir, db, model, inject, _raw, before) =
        stride_store_with_a_build_ahead_held("auto-ahead-bought", |_| {});
    let held = db.zpage_counts();
    inject.set_budget(1 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT with the build held: {:?}",
        db.zpage_counts()
    );
    assert!(db.zpage_build_waiting(), "{what}: still held");
    db.hold_zpage_rename(false);
    let n = held.partitions;
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.form_files == n),
        "{what}: every partition attached: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.prebuilt, c.build_starts, c.stride_files),
        (held.prebuilt, n, n),
        "{what}: the held build collected as the controller's, nothing built again: {c:?}"
    );
    assert_eq!(named_form_files(&dir).len() as u64, n, "{what}: {before:?}");
    assert_eq!(db.zpage_left_seals_held(), 0, "{what}: the words taken");
    check(&r, &model, &keys, what);
    drop(r);
    let c = db.zpage_counts();
    assert!(c.stride_reads > 0, "{what}: through the files: {c:?}");
    assert_eq!(
        (c.stride_page_checks, c.verified_pages, c.fallbacks),
        (0, c.pages, 0),
        "{what}: every page verified from the attach, none checked: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A build at a merge's output finish in flight at the tests' crash
/// (`Db::crash`), as a build ahead is in the test of that name: held at
/// its start it builds nothing, in a store the crash has ended, and let go
/// as the crash is called its file is named when the crash returns. A
/// store whose every partition's file was built ahead; its greatest keys
/// put again, sealed and merged, the outputs' finishes held at their start.
/// The form files named after the crash that were not there before it are
/// the finishes': none where they stayed held, one a finish where they
/// were let go, and the form files stand as they are either way.
#[cfg(target_os = "linux")]
#[test]
fn a_finish_in_flight_at_a_crash_is_through_or_held_when_the_crash_returns() {
    for (name, held) in [("crash-finish", false), ("crash-finish-held", true)] {
        let (dir, mut db, _model, inject, raw) = land_store_loaded(
            name,
            50,
            |o| {
                // The form files and their temp names read by name in the
                // directory: a store of files.
                o.one_file = false;
                o.zpages_stride = ZStride::Forced;
                o.zpages_build_at_finish = true;
                // Partitions of megabytes, so that an output's build
                // outlasts the crash's wait for the store's other
                // threads: a finish nobody waited for built its two
                // hundred kilobytes before the crash returned anyway.
                o.partition_bytes = Some(4 << 20);
                o.zpages_land_cold_past = false;
                o.l0_trigger = 1;
            },
            |db| numbered_load(db, 120_000, 100, 0xF1B0),
        );
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until_built(&db, |c| c.prebuilt >= c.partitions && !building(c)),
            "{name}: built ahead: {:?}",
            db.zpage_counts()
        );
        let c0 = db.zpage_counts();
        db.hold_zpage_build(true);
        let mut rng = Rng(0xF1B1);
        for i in 120_000 - 200..120_000 {
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            db.put(&numbered_key(i), &v);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        common::wait_for("the merge landed with its output's finish held", || {
            let c = db.zpage_counts();
            c.finish_starts > c0.finish_starts
                && db.stats().merges_in_flight == 0
                && db.zpage_build_waiting()
        });
        let started = (db.zpage_counts().finish_starts - c0.finish_starts) as usize;
        let before = named_form_files(&dir);
        if !held {
            db.hold_zpage_build(false);
        }
        db.crash();
        let left = form_files(&dir);
        let new = named_form_files(&dir)
            .iter()
            .filter(|f| !before.contains(f))
            .count();
        // Every finish that had started, and those of the outputs that
        // waited for a builder's place behind them.
        assert!(
            if held { new == 0 } else { new >= started },
            "{name}: {new} files of {started} finishes held, {before:?} then {left:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            form_files(&dir),
            left,
            "{name}: a form file or a temp name moved after the crash returned"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A promotion while a build at a merge's output finish is in flight: the
/// output is opened again under a new name with its form file's fields
/// kept, and the finish is in flight for the form file and not the name
/// (`Maint::z_finishing`, `zfile::same_zpg`), so no build ahead of the same
/// file starts beside it under the output's new name: the two would share
/// the file's temporary name. A store whose every partition's stride file
/// was built ahead under the selector's line; its greatest keys put again,
/// sealed and merged, the outputs' finishes held at their renames, past the
/// open of the output's file a promotion's unlink of its old name would
/// fail; then a run appended above the greatest key and promoted over the
/// last output. Once the hold is lifted, the one build ahead since is the
/// run's partition's, every finish built its output's file, nothing was
/// orphaned, and every partition has its file.
#[cfg(target_os = "linux")]
#[test]
fn a_finish_in_flight_across_a_promotion_is_the_one_build_of_its_form_file() {
    let what = "a finish held across a promotion";
    let (dir, mut db, mut model, inject, raw) = land_store_loaded(
        "auto-finish-promote",
        50,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.zpages_build_at_finish = true;
            o.partition_bytes = Some(160 << 10);
            o.zpages_land_cold_past = false;
            o.l0_trigger = 1;
        },
        |db| numbered_load(db, 20_000, 100, 0xF1A0),
    );
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until_built(&db, |c| c.prebuilt >= c.partitions && !building(c)),
        "{what}: built ahead: {:?}",
        db.zpage_counts()
    );
    let c0 = db.zpage_counts();
    assert_eq!(
        (c0.build_starts, c0.finish_starts),
        (c0.partitions, 0),
        "{what}: {c0:?}"
    );
    // The greatest keys put again, one value of the load's width: the
    // piece the seal makes is merged over the last partition, and the
    // outputs' finishes are held at their renames.
    db.hold_zpage_rename(true);
    let mut rng = Rng(0xF1A1);
    for i in 20_000 - 200..20_000 {
        let k = numbered_key(i);
        let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
        db.put(&k, &v);
        model.insert(k, vec![v]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    common::wait_for("the merge landed with its outputs' finishes held", || {
        let c = db.zpage_counts();
        c.finish_live >= 1 && db.stats().merges_in_flight == 0 && db.zpage_build_waiting()
    });
    let promoted = db.promotions().0;
    numbered_run(&mut db, &mut model, 20_000, 1_500, 0xF1A2);
    assert!(
        db.promotions().0 > promoted,
        "{what}: the run's piece promoted over the output: {:?}",
        db.zpage_counts()
    );
    wait_steps(&db, 10);
    db.hold_zpage_rename(false);
    assert!(
        tick_until_built(&db, |c| !building(c)
            && c.finish_builds >= 1
            && named_form_files(&dir).len() as u64 == c.partitions),
        "{what}: every partition's file on disk: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.build_starts, c.build_orphaned, c.finish_failed),
        (c0.build_starts + 1, 0, 0),
        "{what}: the run's partition's build ahead and no build of the output's file: {c:?}"
    );
    assert_eq!(
        c.finish_builds, c.finish_starts,
        "{what}: every finish built its output's file: {c:?}"
    );
    let r = db.reader().unwrap();
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&r, &model, &keys, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Handles on threads read a store under the stride form while merges
/// retire its stride files under them: round by round half the keys --
/// one parity of their number, the other the next round -- are put again
/// with a value of the load's width that says which round wrote it, each
/// round sealed and its merges landed, so that every partition is
/// rewritten, its stride file retired with its segment and the new
/// partition's built -- the retire list freeing a file past every pin, the
/// cells swapped under handles that hold the old one. The keys a round
/// leaves alone are read from the partitions, so while a round's merges
/// are held before their landing the handles' point reads are served by
/// the stride files those merges will retire, and go on through the
/// landing; a round that put every key would have its piece's tombstones
/// answer every read, and no read would reach a file being retired. The
/// handles' reads, counts and short scans answer each key with a round
/// that wrote it, no older than the last such round whose merges had
/// landed before the read began and no newer than the one being written
/// after it ended: a value read through a retired partition's stride file
/// after its replacement landed is a round behind. Every stride file a
/// round began with is gone from the directory once its merges have landed
/// and their builds are collected, before any settle of the form sweeps
/// it. A snapshot pinned before the first round reads the load's values
/// through the stride files the store began with, after the last round has
/// retired them: each of those files, by its inode, still mapped and
/// unlinked.
#[test]
fn handles_on_threads_read_stride_files_while_merges_retire_them() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    const ROUNDS: u64 = 3;
    let what = "stride files under threads";
    let dir = scratch("stride-threads");
    let mut db = Db::create(
        &dir,
        stride_forced_files(|o| {
            o.partition_bytes = Some(160 << 10);
            o.l0_trigger = 1;
        }),
    )
    .unwrap();
    let model = Arc::new(numbered_load(&mut db, 6000, 100, 0x7D6));
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.partitions >= 3 && c.stride_files == c.partitions,
        "{what}: every partition a stride file: {c:?}"
    );
    #[cfg(target_os = "linux")]
    let began: Vec<u64> = {
        use std::os::unix::fs::MetadataExt;
        form_files(&dir)
            .iter()
            .map(|f| std::fs::metadata(f).unwrap().ino())
            .collect()
    };
    // Round `r`'s value of a key: the load's with every byte flipped by a
    // pattern of the round's, so that no round's value is another's.
    fn val(base: &[u8], r: u64) -> Vec<u8> {
        base.iter().map(|b| b ^ (0x11 * r as u8)).collect()
    }
    fn round_of(base: &[u8], v: &[u8]) -> Option<u64> {
        (0..=ROUNDS).find(|&r| val(base, r) == v)
    }
    // Whether round `r` writes the key at rank `i` (the load, round zero,
    // writes them all), and the last round at or before `x` that did.
    fn writes(i: usize, r: u64) -> bool {
        r == 0 || r % 2 == i as u64 % 2
    }
    fn last_write(i: usize, x: u64) -> u64 {
        (0..=x).rev().find(|&r| writes(i, r)).unwrap_or(0)
    }
    let keys: Arc<Vec<Vec<u8>>> = Arc::new(model.keys().cloned().collect());
    let stop = Arc::new(AtomicBool::new(false));
    // The last round whose merges have landed, and the round being written.
    let landed = Arc::new(AtomicU64::new(0));
    let writing = Arc::new(AtomicU64::new(0));
    let snap = db.reader().unwrap();
    snap.snapshot();
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let r = db.reader().unwrap();
        let (model, keys, stop) = (model.clone(), keys.clone(), stop.clone());
        let (landed, writing) = (landed.clone(), writing.clone());
        threads.push(std::thread::spawn(move || {
            let mut rng = Rng(0x2468 ^ ((t + 1) * 0x9E37));
            let mut n = 0u64;
            let held = |i: usize, v: &[u8], lo: u64, hi: u64, how: &str| {
                let k = &keys[i];
                let round = round_of(&model[k][0], v);
                assert!(
                    round.is_some_and(|r| writes(i, r) && (last_write(i, lo)..=hi).contains(&r)),
                    "{how} of {k:?}: round {round:?}, landed {lo} before it, written {hi} after"
                );
            };
            while !stop.load(Ordering::SeqCst) || n < 200 {
                let i = rng.below(keys.len());
                let k = &keys[i];
                let lo = landed.load(Ordering::SeqCst);
                match n % 3 {
                    0 => {
                        let got = read_vec(&r, k);
                        assert_eq!(got.len(), 1, "a read of {k:?}");
                        held(i, &got[0], lo, writing.load(Ordering::SeqCst), "a read");
                    }
                    1 => assert_eq!(r.count(k).unwrap(), 1, "a count of {k:?}"),
                    _ => {
                        let mut got = Vec::new();
                        r.scan(k, 8, kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))))
                            .unwrap();
                        let hi = writing.load(Ordering::SeqCst);
                        let want: Vec<&Vec<u8>> = keys[i..].iter().take(8).collect();
                        let got_keys: Vec<&Vec<u8>> = got.iter().map(|(k, _)| k).collect();
                        assert_eq!(got_keys, want, "a scan from {k:?}");
                        for (j, (_, gv)) in got.iter().enumerate() {
                            held(i + j, gv, lo, hi, "a scan");
                        }
                    }
                }
                n += 1;
            }
        }));
    }
    // Whether `done` came to hold within the wait's minute
    // (`common::wait_for`). The hold is let go before anything is asserted
    // of it: a merge held at its landing is joined by the store's close,
    // and a panic with the hold on would wait in the drop for ever.
    fn until(db: &Db, done: impl Fn(&Db) -> bool) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            common::wait_for("the round's state", || done(db))
        }))
        .is_ok()
    }
    for round in 1..=ROUNDS {
        let before = form_files(&dir);
        writing.store(round, Ordering::SeqCst);
        let ranks: Vec<usize> = (0..keys.len()).filter(|&i| writes(i, round)).collect();
        for chunk in ranks.chunks(250) {
            for &i in chunk {
                let k = &keys[i];
                db.put(k, &val(&model[k][0], round));
            }
            db.commit().unwrap();
        }
        // The round's merges held before their landing: the partitions the
        // handles read the round's other half from are the ones they will
        // retire, and their stride files serve those reads meanwhile.
        db.hold_merge_landing(true);
        db.seal().unwrap();
        let started = until(&db, |db| db.stats().merges_in_flight > 0);
        let served = db.zpage_counts().stride_reads;
        let read = started && until(&db, |db| db.zpage_counts().stride_reads >= served + 64);
        let c = db.zpage_counts();
        db.hold_merge_landing(false);
        assert!(started, "{what}: round {round}: the merges started: {c:?}");
        assert!(
            read,
            "{what}: round {round}: point reads served by the stride files being retired, {} since the hold: {c:?}",
            c.stride_reads - served
        );
        db.settle().unwrap();
        builds_collected(&db);
        landed.store(round, Ordering::SeqCst);
        // The landings that retired the round's partitions took their
        // files: nothing has swept the directory since the round began.
        let stayed: Vec<&PathBuf> = before.iter().filter(|f| f.exists()).collect();
        assert!(
            stayed.is_empty(),
            "{what}: round {round}: a retired partition's stride file stayed: {stayed:?}"
        );
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!(c.fallbacks, 0, "{what}: round {round}: {c:?}");
    }
    stop.store(true, Ordering::SeqCst);
    for t in threads {
        t.join().unwrap();
    }
    let c = db.zpage_counts();
    assert_eq!(
        (c.fallbacks, c.stride_files),
        (0, c.partitions),
        "{what}: every partition a stride file again: {c:?}"
    );
    // The snapshot holds the load's partitions: their stride files retired,
    // unlinked by the settles since, and mapped all the same -- each by its
    // inode, under the dead name the retire gave it, since every retired
    // file the pin holds is a dead name's and only the inode says which
    // files the store began with.
    #[cfg(target_os = "linux")]
    {
        let maps = common::zpg_mapped_inodes(&dir);
        for ino in &began {
            assert!(
                maps.iter()
                    .any(|(i, p)| i == ino && p.ends_with(" (deleted)")),
                "{what}: the snapshot maps the file of inode {ino} the store began with, unlinked: {maps:?}"
            );
        }
    }
    let reads = db.zpage_counts().stride_reads;
    for k in keys.iter().step_by(37) {
        assert_eq!(
            read_vec(&snap, k),
            model[k],
            "{what}: the snapshot's read of {k:?}"
        );
    }
    assert!(
        db.zpage_counts().stride_reads > reads,
        "{what}: the snapshot read through the retired stride files: {:?}",
        db.zpage_counts()
    );
    drop(snap);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A checkpoint of a store its stride files serve carries them: each
/// linked under its name, the checkpoint's file the store's own by inode as
/// its segments are (`Db::checkpoint`). The store is then opened under a
/// store that refuses the form, which builds each partition again in the
/// block coding under the same name -- a new file renamed over the name,
/// never the bytes under it rewritten -- and the checkpoint, opened under
/// the form, attaches its stride files with nothing built and reads
/// through them: its files are the bytes and the inodes the checkpoint
/// took, where a rebuild written in place under a name the checkpoint
/// shares would have changed them under it. Both stores answer the model.
#[cfg(unix)]
#[test]
fn a_checkpoint_of_a_stride_store_shares_its_stride_files() {
    use std::os::unix::fs::MetadataExt;
    let what = "a stride store's checkpoint";
    let dir = scratch("stride-checkpoint");
    let opts = || stride_forced_files(|o| o.partition_bytes = Some(160 << 10));
    let mut db = Db::create(&dir, opts()).unwrap();
    let model = numbered_load(&mut db, 6000, 100, 0xC4E);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.partitions >= 2 && c.stride_files == c.partitions,
        "{what}: {c:?}"
    );
    let before: Vec<(std::ffi::OsString, u64, Vec<u8>)> = form_files(&dir)
        .iter()
        .map(|f| {
            (
                f.file_name().unwrap().to_owned(),
                std::fs::metadata(f).unwrap().ino(),
                common::store_file(f),
            )
        })
        .collect();
    assert_eq!(before.len() as u64, c.partitions, "{what}");
    let dest = scratch("stride-checkpoint-dest");
    std::fs::remove_dir_all(&dest).unwrap();
    db.checkpoint(&dest).unwrap();
    for (name, ino, _) in &before {
        let m = std::fs::metadata(dest.join(name))
            .unwrap_or_else(|e| panic!("{what}: {name:?} not in the checkpoint: {e}"));
        assert_eq!(m.ino(), *ino, "{what}: {name:?} linked, not copied");
    }
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, "the store after its checkpoint");
    db.close().unwrap();
    // The store under a store that refuses the form: each stride file
    // refused at its attach and its partition built again in the block
    // coding, under the name the checkpoint shares. The form named off, as
    // the test means it whatever switch the run is under
    // (`SUPDB_TEST_STRIDE`).
    let block = || {
        forced_files(|o| {
            o.partition_bytes = Some(160 << 10);
            o.zpages_stride = ZStride::Off;
        })
    };
    let mut db = Db::open(&dir, block()).unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.stride_files, c.form_files),
        (0, c.partitions),
        "{what}: the store's partitions built again in the block coding: {c:?}"
    );
    for (name, ino, _) in &before {
        let f = dir.join(name);
        let b = common::store_file(&f);
        assert_ne!(
            supdb::db::zpages::trailer_magic(&b[b.len() - ZTRAILER..]),
            Some(supdb::db::zpages::STRIDE_MAGIC),
            "{what}: {name:?} in the store a block file"
        );
        assert_ne!(
            std::fs::metadata(&f).unwrap().ino(),
            *ino,
            "{what}: {name:?} in the store a new file"
        );
    }
    check(&db, &model, &keys, "the store under the block coding");
    db.close().unwrap();
    let cp = Db::open(&dest, opts()).unwrap();
    let cc = cp.zpage_counts();
    assert_eq!(
        (cc.stride_files, cc.stride_builds, cc.partitions),
        (c.partitions, 0, c.partitions),
        "{what}: each attached at the open, nothing built: {cc:?}"
    );
    check(&cp, &model, &keys, what);
    let cc = cp.zpage_counts();
    assert!(
        cc.stride_reads > 0 && cc.fallbacks == 0,
        "{what}: read through: {cc:?}"
    );
    cp.close().unwrap();
    for (name, ino, bytes) in &before {
        let f = dest.join(name);
        assert_eq!(
            (
                &common::store_file(&f),
                std::fs::metadata(&f).unwrap().ino()
            ),
            (bytes, *ino),
            "{what}: {name:?} in the checkpoint unchanged under the store's rebuild"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dest);
}

/// Each live partition keeps why the stride form does not hold it
/// (`Seg::z_stride_no`, `Db::zpage_stride_nos`), as the build that served
/// it found: none where its stride file serves it, the reason where the
/// block body does -- here a record of two values. Under the forced form the
/// builds are the segment work's where it has a thread of its own
/// (`Maint::z_collect`) and the writer's where it runs inline (`Db::z_give`),
/// so the store is made both ways; under the controller they are the
/// segment work's builds ahead (`the_reading_from_files_prices_
/// a_stride_file_as_on_disk`). Each is its own site of the record.
#[test]
fn each_partition_keeps_why_the_stride_form_does_not_hold_it() {
    for background in [true, false] {
        partitions_keep_why_the_stride_form_does_not_hold_them(background);
    }
}

fn partitions_keep_why_the_stride_form_does_not_hold_them(background: bool) {
    let what = &format!("the reasons kept, segment work on its own thread {background}");
    let dir = scratch(&format!("stride-reasons-{background}"));
    let mut db = Db::create(
        &dir,
        stride_forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.publish_in_background = background;
        }),
    )
    .unwrap();
    let model = mixed_load(&mut db, 6000, 0x5EA5);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    let nos = db.zpage_stride_nos();
    assert_eq!(nos.len() as u64, c.partitions, "{what}: {c:?}");
    assert_eq!(
        c.form_files, c.partitions,
        "{what}: a form file each: {c:?}"
    );
    let held = nos.iter().filter(|&&n| n == 0).count() as u64;
    assert!(
        held > 0 && held < c.partitions,
        "{what}: both bodies: {nos:?} {c:?}"
    );
    assert_eq!(
        held, c.stride_files,
        "{what}: a partition with no reason is one its stride file holds: {nos:?} {c:?}"
    );
    assert!(
        nos.iter().all(|&n| n == 0 || n == STRIDE_NOT_ONE_VALUE),
        "{what}: the upper half's reason, two values: {nos:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, what);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The stride form asked for only where the store in it fits the room
/// (`Options::zpages_stride_room`): a store written with no form and opened
/// under the forced stride form, so that every partition is built with the
/// store whole and no piece beside it, against an injected budget. The
/// stride form of the store is its values alone, six thousand of a hundred
/// bytes: at a budget of exactly that every partition is asked and holds the
/// stride form, and a byte under it none is asked, each is built in the
/// block form with no reason kept, and the builds that asked nothing are
/// counted. A budget of the payload's size would pass both, and a rule that
/// counted the keys would refuse the first. A store the room moved under
/// between its builds is in two forms, the files on disk attached as they
/// are.
#[cfg(target_os = "linux")]
#[test]
fn a_build_asks_for_the_stride_form_only_where_the_store_in_it_fits_the_room() {
    const KEYS: usize = 6000;
    const WIDTH: usize = 100;
    let values = (KEYS * WIDTH) as u64;
    // Values that compress, so that the block form is the smaller and the
    // room says which to build; over values that do not, the stride form
    // is built whatever the room
    // (`a_store_whose_values_do_not_compress_is_built_in_the_stride_form`).
    let load = compressible_load;
    let room = |budget: u64| {
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(budget);
        let handle = inject.clone();
        let opts = stride_forced(move |o| {
            o.partition_bytes = Some(160 << 10);
            o.publish_in_background = true;
            o.zpages_stride_room = true;
            o.zpages_inject = Some(inject);
        });
        (opts, handle)
    };
    for (budget, fits) in [(values, true), (values - 1, false)] {
        let what = &format!("the stride form held to a room of {budget} bytes");
        let dir = scratch(&format!("stride-room-{fits}"));
        let model = {
            let mut db = Db::create(
                &dir,
                Options {
                    partition_bytes: Some(160 << 10),
                    ..off()
                },
            )
            .unwrap();
            let model = load(&mut db, KEYS, WIDTH, 0x5EA7);
            db.settle().unwrap();
            db.close().unwrap();
            model
        };
        let mut db = Db::open(&dir, room(budget).0).unwrap();
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.partitions > 2, "{what}: several partitions: {c:?}");
        assert_eq!(
            c.form_files, c.partitions,
            "{what}: a form file each: {c:?}"
        );
        if fits {
            assert_eq!(
                (c.stride_files, c.stride_no_room),
                (c.partitions, 0),
                "{what}: every partition asked and held in the stride form: {c:?}"
            );
        } else {
            assert_eq!(c.stride_files, 0, "{what}: none in the stride form: {c:?}");
            assert!(
                c.stride_no_room >= c.partitions,
                "{what}: every build asked nothing, counted: {c:?}"
            );
        }
        let nos = db.zpage_stride_nos();
        assert!(
            nos.iter().all(|&n| n == 0),
            "{what}: a partition not asked keeps no reason: {nos:?}"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        check(&db, &model, &keys, what);
        let c = db.zpage_counts();
        assert_eq!(c.fallbacks, 0, "{what}: {c:?}");
        assert_eq!(
            c.stride_reads > 0,
            fits,
            "{what}: reads through the form the room chose: {c:?}"
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    // The room gone between a store's builds: the first half built with
    // room for it, the second written after the budget fell to a byte (the
    // seam reads zero as no budget injected).
    let what = "the room gone between a store's builds";
    let dir = scratch("stride-room-moved");
    let (opts, inject) = room(u64::MAX);
    let mut db = Db::create(&dir, opts).unwrap();
    let mut model = load(&mut db, KEYS / 2, WIDTH, 0x5EA8);
    db.zpages_settle().unwrap();
    let first = db.zpage_counts();
    assert!(
        first.stride_files > 0 && first.stride_files == first.form_files,
        "{what}: the first half in the stride form: {first:?}"
    );
    inject.set_budget(1);
    let mut rng = Rng(0x5EA9);
    for i in KEYS / 2..KEYS {
        let v = compressible_value(&mut rng, WIDTH);
        let k = numbered_key(i);
        db.append(&k, &v);
        model.insert(k, vec![v]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        c.form_files, c.partitions,
        "{what}: a form file each: {c:?}"
    );
    assert!(
        c.stride_files > 0 && c.stride_files < c.form_files && c.stride_no_room > 0,
        "{what}: a store in two forms: {c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, what);
    let c = db.zpage_counts();
    assert!(
        c.stride_reads > 0 && c.reads > c.stride_reads && c.fallbacks == 0,
        "{what}: reads through both files: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Over values that do not compress the block form is no smaller than the
/// stride form, so the room does not say which to build
/// (`Maint::z_block_no_smaller`): at a budget a byte under the stride form of
/// the store, the builds after the first block ones ask for the stride form.
/// The store is the test above's, its values random.
#[cfg(target_os = "linux")]
#[test]
fn a_store_whose_values_do_not_compress_is_built_in_the_stride_form() {
    const KEYS: usize = 6000;
    const WIDTH: usize = 100;
    let dir = scratch("stride-incompressible");
    let model = {
        let mut db = Db::create(
            &dir,
            Options {
                partition_bytes: Some(160 << 10),
                ..off()
            },
        )
        .unwrap();
        let model = numbered_load(&mut db, KEYS, WIDTH, 0x5EA7);
        db.settle().unwrap();
        db.close().unwrap();
        model
    };
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_budget((KEYS * WIDTH) as u64 - 1);
    let mut db = Db::open(
        &dir,
        stride_forced(move |o| {
            o.partition_bytes = Some(160 << 10);
            o.publish_in_background = true;
            o.zpages_stride_room = true;
            o.zpages_inject = Some(inject);
        }),
    )
    .unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(c.partitions > 2, "several partitions: {c:?}");
    assert_eq!(c.form_files, c.partitions, "a form file each: {c:?}");
    // The first block build is what says so; one more may have begun beside
    // it before it was collected.
    assert!(
        (1..=2).contains(&c.stride_no_room) && c.stride_files + 2 >= c.partitions,
        "the block form until one is built, the stride form after: {c:?}"
    );
    assert!(c.stride_files > 0, "{c:?}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    check(&db, &model, &keys, "incompressible");
    let c = db.zpage_counts();
    assert!(c.stride_reads > 0 && c.fallbacks == 0, "{c:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The room at a merge's output finish (`Options::zpages_stride_room`): the
/// store past a budget its values alone fit with fifty kilobytes to spare,
/// every key put again and the pieces merged. The finish's plan is made
/// with the pieces standing, and it is the pieces the room is short by: the
/// store in the stride form with them beside it does not fit, and every
/// output is built in the block form at its finish with the refusal counted
/// -- where the same store with the room not asked builds its outputs in
/// the stride form
/// (`a_merges_outputs_are_built_in_the_stride_form_at_their_finish`), and a
/// rule that left the pieces out would.
#[cfg(target_os = "linux")]
#[test]
fn a_merges_outputs_are_built_in_the_block_form_where_the_room_is_short() {
    let what = "the room at the outputs' finish";
    let (dir, mut db, mut model, inject, raw) = land_store_loaded(
        "auto-finish-stride-room",
        50,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.zpages_stride_room = true;
            o.zpages_build_at_finish = true;
            o.zpages_ahead_builders = 8;
            o.partition_bytes = Some(1 << 20);
            o.l0_trigger = 1;
        },
        |db| numbered_load(db, 20_000, 100, 0x5F3),
    );
    // The values alone fit it, and the raw records do not, so the store is
    // past its budget and its outputs are given their forms at the finish.
    let budget = 20_000 * 100 + 50_000;
    assert!(raw > budget, "{what}: the store past the budget: {raw}");
    let mut seen = 0usize;
    db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
    assert_eq!(seen, 10);
    inject.set_decode_cost(std::time::Duration::from_micros(1));
    inject.set_budget(budget);
    wait_steps(&db, 2);
    let mut rng = Rng(0x5EEF);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    for chunk in keys.chunks(250) {
        for k in chunk {
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            db.put(k, &v);
            model.insert(k.clone(), vec![v]);
        }
        db.commit().unwrap();
    }
    db.seal().unwrap();
    db.settle().unwrap();
    common::wait_for("the builds at the outputs' finish to end", || {
        let c = db.zpage_counts();
        c.finish_builds >= 1 && c.finish_live == 0 && db.stats().merges_in_flight == 0
    });
    let c = db.zpage_counts();
    assert!(
        c.finish_builds >= 1 && c.stride_builds == 0 && c.stride_no_room >= 1,
        "{what}: every output built in the block form, the refusals counted: {c:?}"
    );
    let stride_on_disk = live_form_files(&dir)
        .iter()
        .filter(|f| {
            let b = common::store_file(f);
            supdb::db::zpages::trailer_magic(&b[b.len() - ZTRAILER..])
                == Some(supdb::db::zpages::STRIDE_MAGIC)
        })
        .count();
    assert_eq!(stride_on_disk, 0, "{what}: no stride file on disk");
    assert!(
        tick_until(&db, 400, |c| c.sel_installs >= 1
            && c.form_files == c.partitions),
        "{what}: the files on disk not installed: {:?}",
        db.zpage_counts()
    );
    let nos = db.zpage_stride_nos();
    assert!(nos.iter().all(|&n| n == 0), "{what}: no reason: {nos:?}");
    let r = db.reader().unwrap();
    check(&r, &model, &keys, what);
    drop(r);
    let c = db.zpage_counts();
    assert_eq!(
        (c.stride_files, c.stride_reads, c.fallbacks),
        (0, 0, 0),
        "{what}: served by the block form: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// `numbered_load` with values the block form compresses: four random
/// bytes and the rest one byte, so that a partition's block form is a
/// fraction of its stride form and the room between the two is a room.
/// With `twice`, the last key is given a second value in a batch of its
/// own, so that the stride form declines the last partition
/// (`StrideNo::NotOneValue`).
#[cfg(target_os = "linux")]
fn numbered_soft_load(db: &mut Db, n: usize, w: usize, seed: u64, twice: bool) -> Model {
    let mut rng = Rng(seed);
    let mut model = Model::new();
    let value = |rng: &mut Rng| {
        let mut v = vec![0x5Au8; w];
        for b in v.iter_mut().take(4) {
            *b = (rng.next() >> 24) as u8;
        }
        v
    };
    for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let v = value(&mut rng);
            let k = numbered_key(i);
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    if twice {
        let k = numbered_key(n - 1);
        let v = value(&mut rng);
        db.append(&k, &v);
        model.get_mut(&k).unwrap().push(v);
        db.commit().unwrap();
    }
    db.flush().unwrap();
    model
}

/// The conversion's next look waited for (`Options::zpages_stride_convert`):
/// the injected clock moved `by`, and the counts read once the segment
/// work's turn has looked at it.
///
/// A look is made only at a tick of the controller, which comes when the
/// injected clock moves, and only with the builder free; a build in flight
/// when the clock moved -- a conversion's, on a thread of the idle class,
/// with its sync -- takes the tick without a look. So where no look has
/// come in a fifth of a second of the wall the clock is moved a census
/// interval more, for as long as a minute.
#[cfg(target_os = "linux")]
fn convert_look(db: &Db, by: std::time::Duration) {
    let inject = db.options().zpages_inject.clone().unwrap();
    jobs_ended(db);
    let was = db.zpage_counts().stride_convert_looks;
    inject.advance(by);
    let mut nudged = std::time::Instant::now();
    common::wait_past("the conversion looked", was, || {
        let looks = db.zpage_counts().stride_convert_looks;
        if looks <= was && nudged.elapsed().as_millis() >= 200 {
            jobs_ended(db);
            inject.advance(std::time::Duration::from_millis(100));
            nudged = std::time::Instant::now();
        }
        looks
    });
}

/// `heat_up` over keys that may hold more than one value: `n` reads of
/// `keys`, round and round, each answering something.
#[cfg(target_os = "linux")]
fn read_round(db: &Db, keys: &[Vec<u8>], n: usize) {
    for i in 0..n {
        let k = &keys[i % keys.len()];
        assert!(!read_vec(db, k).is_empty(), "a key reads back");
    }
}

/// Every key read once and a look of the conversion a second on, round
/// after round, until `cond` holds of the counts or `max` rounds have gone:
/// whether it holds. The reads are alike over the partitions, so each round
/// moves the partitions' touches toward alike whatever heat a partition
/// carried in, which decays as the looks go by.
#[cfg(target_os = "linux")]
fn convert_alike_until(
    db: &Db,
    keys: &[Vec<u8>],
    max: u32,
    cond: impl Fn(&supdb::db::ZCounts) -> bool,
) -> bool {
    for _ in 0..max {
        if cond(&db.zpage_counts()) {
            return true;
        }
        read_round(db, keys, keys.len());
        convert_look(db, std::time::Duration::from_secs(1));
        wait_steps(db, 2);
    }
    cond(&db.zpage_counts())
}

/// Each partition's form by key order: whether a stride file serves it.
#[cfg(target_os = "linux")]
fn strides(db: &Db) -> Vec<bool> {
    db.zpage_heat().iter().map(|h| h.stride).collect()
}

/// A store under the controller in COMPACT with every partition served by
/// a form file -- a block file's under `ZStride::Chosen`, where the stride
/// form is a conversion's alone, and a stride file's under `Forced` but for
/// the last partition, which the stride form declines -- the conversion as
/// `on` says, a decode priced at ten microseconds, a fault at a millisecond
/// and a conversion's build at two hundred milliseconds.
#[cfg(target_os = "linux")]
fn convert_store(
    name: &str,
    stride: ZStride,
    on: bool,
) -> (
    PathBuf,
    Db,
    Model,
    std::sync::Arc<supdb::ZInject>,
    Vec<Vec<u8>>,
) {
    convert_store_with(name, stride, on, |_| {})
}

/// `convert_store` with the caller's options beside.
#[cfg(target_os = "linux")]
fn convert_store_with(
    name: &str,
    stride: ZStride,
    on: bool,
    extra: impl FnOnce(&mut Options),
) -> (
    PathBuf,
    Db,
    Model,
    std::sync::Arc<supdb::ZInject>,
    Vec<Vec<u8>>,
) {
    let (dir, db, model, inject) = auto_store_loaded(
        name,
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_stride = stride;
            o.zpages_stride_convert = on;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
            extra(o);
        },
        |_| {},
        |db| numbered_soft_load(db, 20_000, 100, 0x5C0, true),
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    {
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{name}: COMPACT: {:?}",
            db.zpage_counts()
        );
    }
    assert!(
        tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
        "{name}: every file attached and warmed: {:?}",
        db.zpage_counts()
    );
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    inject.set_convert_price(std::time::Duration::from_millis(200));
    let c = db.zpage_counts();
    let want = if stride == ZStride::Chosen {
        0
    } else {
        c.partitions - 1
    };
    assert!(
        c.form_files >= 5 && c.form_files == c.partitions && c.stride_files == want,
        "{name}: partitions to choose from, each in the form its build asks: {c:?}"
    );
    (dir, db, model, inject, keys)
}

/// `numbered_soft_load` over every other number: keys that are numbers
/// with a gap between each two, which the stride form declines as holes
/// and its sparse form takes (`Options::zpages_stride_sparse`).
fn gapped_soft_load(db: &mut Db, n: usize, w: usize, seed: u64) -> Model {
    let mut rng = Rng(seed);
    let mut model = Model::new();
    for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
        for &i in chunk {
            let mut v = vec![0x5Au8; w];
            for b in v.iter_mut().take(4) {
                *b = (rng.next() >> 24) as u8;
            }
            let k = numbered_key(2 * i);
            db.append(&k, &v);
            model.insert(k, vec![v]);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    model
}

/// The sparse stride form under the controller waits for a reader
/// (`Options::zpages_stride_sparse`, `zfile::StrideNo::Deferred`). A store
/// of keys with gaps between their numbers, loaded with nothing read, has
/// its form files built ahead in the block form, each partition's ask of
/// the sparse form left for a conversion and counted so, and none built
/// sparse: a build made before any reader is of a store still being
/// written. Read, with the files attached, each partition keeps the
/// deferred reason and no other. With no room -- the budget at the block
/// files' own bytes -- no look converts one, however it is read: not read
/// alike, where no move pays, and not with one partition read alone, where
/// the model has that one's move pay and the forms with it moved do not
/// fit the fill, so that the move waits for a rent like any other's. With room
/// every partition read is moved into the sparse form at the first looks,
/// at no rent, under a price for a conversion's build no reads could pay
/// in the time; each then reads through its stride file as the model has
/// it and keeps no reason. And a partition that has been in the form and
/// left it is asked back by the rent like any other: moved out with the
/// room gone and the price paid, it stays out with the room back, under
/// the price no reads pay. Without the option the same store's builds
/// decline for the holes and nothing is ever asked again.
#[cfg(target_os = "linux")]
#[test]
fn a_run_with_gaps_waits_for_a_reader_and_is_converted_at_no_rent_where_it_fits() {
    let deferred = 9u8;
    for on in [true, false] {
        let what = &format!("sparse deferred, option {on}");
        let (dir, db, model, inject, raw) = land_store_loaded(
            &format!("auto-sparse-defer-{on}"),
            50,
            |o| {
                o.zpages_stride = ZStride::Forced;
                o.zpages_stride_convert = true;
                o.zpages_stride_sparse = on;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
                o.zpages_ahead_builders = 1;
            },
            |db| gapped_soft_load(db, 20_000, 100, 0x5DF),
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        // Past the share the builds ahead start at, under the line, and
        // nothing read: every partition's file built ahead.
        inject.set_budget(raw * 3 / 2);
        let parts = db.zpage_counts().partitions;
        assert!(parts >= 5, "{what}: partitions to choose from: {parts}");
        assert!(
            tick_until_built(&db, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_builds, c.stride_sparse_builds),
            (0, 0),
            "{what}: no stride file of a store nothing has read: {c:?}"
        );
        let (holes, left) = (c.stride_declines[1], c.stride_declines[8]);
        if on {
            assert_eq!((holes, left), (0, parts), "{what}: each ask left: {c:?}");
        } else {
            assert_eq!((holes, left), (parts, 0), "{what}: each declined: {c:?}");
        }
        // Past the line, and read: the files attached, each partition's
        // reason its build's.
        inject.set_budget(raw / 2);
        {
            let r = db.reader().unwrap();
            let mut at = 0usize;
            assert!(
                drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
                "{what}: COMPACT: {:?}",
                db.zpage_counts()
            );
        }
        assert!(
            tick_until(&db, 400, all_served),
            "{what}: every file attached: {:?}",
            db.zpage_counts()
        );
        let want = if on { deferred } else { 2 };
        let nos = db.zpage_stride_nos();
        assert!(
            nos.len() as u64 == parts && nos.iter().all(|&n| n == want),
            "{what}: the builds' reason on every partition: {nos:?}"
        );
        let total = db.zpage_counts().file_bytes;
        inject.set_decode_cost(std::time::Duration::from_micros(10));
        // A conversion's build priced past anything the reads here pay.
        inject.set_convert_price(std::time::Duration::from_secs(3600));
        let sec = std::time::Duration::from_secs(1);
        let r = db.reader().unwrap();
        // No room: nothing moves, deferred or not.
        inject.set_budget(total);
        convert_look(&db, sec);
        let starts = db.zpage_counts().build_starts;
        for _ in 0..3 {
            read_round(&db, &keys, keys.len());
            convert_look(&db, sec);
        }
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_converts, c.build_starts, c.stride_files),
            (0, starts, 0),
            "{what}: no move pays without room: {c:?}"
        );
        // The forms as they stand fitting the fill with sixty-four
        // kibibytes over, which no partition's move fits in, and one
        // partition read alone until the others' touches have decayed: by
        // the touches the model has that one's move pay, the read
        // partition in the form and the rest left to fault, and its rent
        // grows. The forms with it moved do not fit the fill, so it is a
        // move for the rent like any other, under a price nothing here
        // pays -- the deferred ask is free where the room has a place for
        // the move and nowhere else, and the room it is held to is the
        // forms' bytes with the move's own.
        let over = 64u64 << 10;
        let c = db.zpage_counts();
        let (held, fill) = (c.stride_convert_held, c.stride_convert_fill);
        assert!(held > fill, "{what}: the forms over the fill: {c:?}");
        // What the look holds a move to is the forms as the partitions
        // stand: every one in the block form here, its file and the heads
        // its scans seek.
        let heads: u64 = common::store_paths(&dir)
            .into_iter()
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy().into_owned();
                n.starts_with("ord-") && n.ends_with(".oidx")
            })
            .map(common::store_len)
            .sum();
        assert_eq!(
            held,
            total + heads,
            "{what}: the block files and their heads: {c:?}"
        );
        inject.set_budget(total + ((held + over - fill) as f64 / 0.85).ceil() as u64);
        let hot = &keys[..keys.len() / (2 * parts as usize)];
        for _ in 0..40 {
            read_round(&db, hot, 4 * hot.len());
            convert_look(&db, sec);
        }
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert!(
            c.stride_convert_held == held
                && c.stride_convert_fill >= held
                && c.stride_convert_fill < held + 2 * over,
            "{what}: the forms fit the fill as they stand, with less than a move over: {c:?}"
        );
        assert_eq!(
            c.stride_convert_rent_us > 0,
            on,
            "{what}: the read partition's move priced as paying: {c:?}"
        );
        assert_eq!(
            (c.stride_converts, c.build_starts, c.stride_files),
            (0, starts, 0),
            "{what}: a move the forms do not fit with waits for its rent: {c:?}"
        );
        // Room, and every partition read.
        inject.set_budget(total * 100);
        if !on {
            for _ in 0..3 {
                read_round(&db, &keys, keys.len());
                convert_look(&db, sec);
            }
            wait_steps(&db, 5);
            let c = db.zpage_counts();
            assert_eq!(
                (c.stride_converts, c.build_starts, c.stride_files),
                (0, starts, 0),
                "{what}: a partition declined for its holes is not asked: {c:?}"
            );
            check(&r, &model, &keys, what);
            drop(r);
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        assert!(
            convert_alike_until(&db, &keys, 400, |c| c.stride_files >= c.partitions),
            "{what}: every partition converted at no rent: {:?} {:?}",
            db.zpage_counts(),
            db.zpage_stride_nos()
        );
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.stride_converts,
                c.stride_sparse_builds,
                c.stride_converts_back
            ),
            (parts, parts, 0),
            "{what}: each moved in once, into the sparse form: {c:?}"
        );
        assert_eq!(c.recode_failed, 0, "{what}: {c:?}");
        assert!(
            db.zpage_stride_nos().iter().all(|&n| n == 0),
            "{what}: no reason left: {:?}",
            db.zpage_stride_nos()
        );
        // And with every partition in the sparse form, the stride files'
        // own bytes.
        read_round(&db, &keys, keys.len());
        convert_look(&db, sec);
        let c = db.zpage_counts();
        assert_eq!(
            c.stride_convert_held, c.file_bytes,
            "{what}: the stride files' bytes: {c:?}"
        );
        let before = c.stride_reads;
        check(&r, &model, &keys, &format!("{what}: in the sparse form"));
        // Keys in the gaps, which the form does not hold.
        for i in (1..40_000usize).step_by(1_999) {
            if i % 2 == 1 {
                assert!(read_vec(&r, &numbered_key(i)).is_empty(), "{what}: {i}");
            }
        }
        let c = db.zpage_counts();
        assert!(
            c.stride_reads >= before + keys.len() as u64 && c.fallbacks == 0,
            "{what}: the reads through the stride files: {c:?}"
        );
        // The room short by a tenth of the sparse files' bytes and a move
        // out priced within reach: a partition leaves the form by the rent.
        let sparse_total = db.zpage_counts().file_bytes;
        assert!(
            sparse_total > total,
            "{what}: the sparse files are the larger"
        );
        inject.set_convert_price(std::time::Duration::from_millis(200));
        inject.set_budget(sparse_total * 9 / 10);
        assert!(
            convert_alike_until(&db, &keys, 400, |c| c.stride_converts_back >= 1),
            "{what}: a partition moved out: {:?}",
            db.zpage_counts()
        );
        // The room back, under the price no reads pay: what has been in
        // the form and left it is the rent's to ask back, and is not.
        inject.set_convert_price(std::time::Duration::from_secs(3600));
        inject.set_budget(total * 100);
        assert!(
            tick_until_built(&db, |c| !building(c)),
            "{what}: the builder idle: {:?}",
            db.zpage_counts()
        );
        let c0 = db.zpage_counts();
        for _ in 0..3 {
            read_round(&db, &keys, keys.len());
            convert_look(&db, sec);
        }
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_converts, c.build_starts),
            (c0.stride_converts, c0.build_starts),
            "{what}: a partition that left the form is not moved back at no rent: {c:?}"
        );
        assert!(c.stride_files < c.partitions, "{what}: {c:?}");
        check(&r, &model, &keys, &format!("{what}: after the move out"));
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A walk of a sparse stride form steps each key by writing its field where
/// it lies (`Options::zpages_stride_step_direct`): a store of keys with gaps
/// between their numbers, its form forced and sparse, scanned whole through
/// the writer and through a handle, over the partitions as built and again
/// with keys written among them -- the bulk walk's steps and the block
/// path's cursor's -- answers every key and value as the model has them,
/// and with the option the handles count the keys they stepped by the
/// field, most of the keys they handed over, and without it none.
#[test]
fn a_sparse_stride_walk_steps_its_keys_by_the_field_where_the_option_says() {
    for on in [true, false] {
        let what = format!("sparse step direct {on}");
        let dir = scratch(&format!("sparse-step-{on}"));
        let mut db = Db::create(
            &dir,
            stride_forced(|o| {
                o.zpages_stride_sparse = true;
                o.zpages_stride_sparse_waits = false;
                o.zpages_stride_step_direct = on;
                o.partition_bytes = Some(400 << 10);
            }),
        )
        .unwrap();
        let mut model = gapped_soft_load(&mut db, 6_000, 100, 0x57E9);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(
            c.partitions >= 2 && c.form_files == c.partitions,
            "{what}: every partition served by a form file: {c:?}"
        );
        assert_eq!(
            (c.stride_files, c.stride_sparse_builds),
            (c.partitions, c.stride_builds),
            "{what}: every file a sparse stride file: {c:?}"
        );
        let flat = |model: &Model| -> Vec<(Vec<u8>, Vec<u8>)> {
            model
                .iter()
                .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
                .collect()
        };
        let whole = |db: &Db, what: &str, model: &Model| {
            let r = db.reader().unwrap();
            let before = db.zpage_counts();
            let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            db.scan(
                b"",
                usize::MAX,
                kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
            )
            .unwrap();
            assert_eq!(got, flat(model), "{what}: the writer's scan");
            got.clear();
            r.scan(
                b"",
                usize::MAX,
                kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
            )
            .unwrap();
            assert_eq!(got, flat(model), "{what}: a handle's scan");
            let c = db.zpage_counts();
            assert_eq!(c.fallbacks, before.fallbacks, "{what}: served by the form");
            c.stride_direct_steps - before.stride_direct_steps
        };
        // The partitions as built: the bulk walk.
        let steps = whole(&db, &what, &model);
        let keys = model.len() as u64;
        if on {
            // Two scans of every key, each stepped to but a partition's
            // first, whose key the walk renders whole.
            assert!(
                steps >= keys && steps <= 2 * keys,
                "{what}: the keys stepped by the field over the built store: {steps} of {keys} twice"
            );
        } else {
            assert_eq!(steps, 0, "{what}: none stepped by the field");
        }
        // Keys written among them, in the gaps and over keys there: the
        // block path's cursor walks the partitions between them.
        let mut rng = Rng(0x57EA);
        for i in (0..6_000usize).step_by(97) {
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            let k = numbered_key(2 * i + 1);
            db.append(&k, &v);
            model.insert(k, vec![v]);
            let k = numbered_key(2 * i + 40);
            let v: Vec<u8> = (0..100).map(|_| (rng.next() >> 24) as u8).collect();
            db.append(&k, &v);
            model.get_mut(&k).unwrap().push(v);
        }
        db.commit().unwrap();
        let steps = whole(
            &db,
            &format!("{what}, with keys written among them"),
            &model,
        );
        if on {
            assert!(
                steps >= keys / 2,
                "{what}: the keys stepped by the field between the written keys: {steps} of {keys}"
            );
        } else {
            assert_eq!(steps, 0, "{what}: none stepped by the field");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The sparse form's ask made at the build
/// (`Options::zpages_stride_sparse_waits` off): the same store of keys with
/// gaps, loaded with nothing read, has every partition's file built ahead
/// in the sparse form, no ask left for later and none declined -- the
/// stride form's own rule, a build taking the form where the store so far
/// fits the room.
#[cfg(target_os = "linux")]
#[test]
fn a_run_with_gaps_is_built_sparse_before_any_reader_without_the_wait() {
    let what = "sparse at the build";
    let (dir, db, _model, inject, raw) = land_store_loaded(
        "auto-sparse-build",
        50,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.zpages_stride_convert = true;
            o.zpages_stride_sparse = true;
            o.zpages_stride_sparse_waits = false;
            o.zpages_memo = false;
            o.partition_bytes = Some(400 << 10);
            o.zpages_ahead_builders = 1;
        },
        |db| gapped_soft_load(db, 20_000, 100, 0x5DF),
    );
    inject.set_budget(raw * 3 / 2);
    let parts = db.zpage_counts().partitions;
    assert!(parts >= 5, "{what}: partitions to choose from: {parts}");
    assert!(
        tick_until_built(&db, |c| c.prebuilt >= c.partitions),
        "{what}: built ahead: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert_eq!(
        (c.stride_builds, c.stride_sparse_builds),
        (parts, parts),
        "{what}: every file a sparse stride file: {c:?}"
    );
    assert_eq!(
        (c.stride_declines[1], c.stride_declines[8]),
        (0, 0),
        "{what}: none declined for its holes and none left for later: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The conversion between the block and the stride forms under the
/// controller (`Options::zpages_stride_convert`, `ZStride::Chosen`). Every
/// partition is built in the block form. With every partition read alike
/// and the budget at the block files' own bytes, no move into the stride
/// form pays -- a partition's extra would be other partitions' faults at a
/// hundred decodes each -- and nothing is converted. With room, the
/// partition whose reads would have saved the price of its build is
/// converted while it serves, alone, and reads through the stride form;
/// the partition the form declines is asked once, keeps the reason and is
/// not asked again however hot it reads. And with the budget back at the
/// block files' bytes and every partition read alike again, the stride
/// form's partition goes back to the block form. Every read answers as the
/// model has it across each swap. Without the option nothing is converted
/// and the policy never looks.
#[cfg(target_os = "linux")]
#[test]
fn the_controller_converts_a_partition_between_the_block_and_the_stride_forms() {
    for on in [true, false] {
        let what = &format!("stride convert {on}");
        let (dir, db, model, inject, keys) =
            convert_store(&format!("auto-convert-{on}"), ZStride::Chosen, on);
        let r = db.reader().unwrap();
        let total = db.zpage_counts().file_bytes;
        let parts = db.zpage_heat().len();
        let hot = keys_of_partition(&db, &model, 2);
        let last = keys_of_partition(&db, &model, parts - 1);
        let sec = std::time::Duration::from_secs(1);
        if !on {
            inject.set_budget(total * 100);
            for _ in 0..3 {
                read_round(&db, &hot, 300_000);
                advance_tick(&db, sec);
            }
            wait_steps(&db, 5);
            let c = db.zpage_counts();
            assert_eq!(
                (c.stride_converts, c.stride_convert_looks, c.stride_files),
                (0, 0, 0),
                "{what}: {c:?}"
            );
            check(&r, &model, &keys, what);
            drop(r);
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        // No room, and every partition read alike.
        inject.set_budget(total);
        convert_look(&db, sec);
        let starts = db.zpage_counts().build_starts;
        read_round(&db, &keys, keys.len());
        convert_look(&db, sec);
        convert_look(&db, sec);
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_converts, c.build_starts),
            (0, starts),
            "{what}: no move pays without room: {c:?}"
        );
        // Room, and one partition hot.
        inject.set_budget(total * 100);
        read_round(&db, &hot, 300_000);
        convert_look(&db, sec);
        assert!(
            tick_until_built(&db, |c| c.stride_converts >= 1),
            "{what}: the hot partition converted: {:?} {:?}",
            db.zpage_counts(),
            db.zpage_heat()
        );
        let st = strides(&db);
        assert!(
            st[2] && st.iter().filter(|s| **s).count() == 1,
            "{what}: the hot partition alone in the stride form: {st:?}"
        );
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_files, c.stride_converts_back, c.recode_failed),
            (1, 0, 0),
            "{what}: {c:?}"
        );
        // Every file synced by its build, the conversion's among them:
        // before its name, or where the files ride the data file's sync
        // once named, the raw pages dropped behind the form
        // (`Options::zpages_drop_raw`).
        assert_eq!(
            c.build_synced, c.builds,
            "{what}: every build's file synced: {c:?}"
        );
        let before = c.stride_reads;
        check(
            &r,
            &model,
            &keys,
            &format!("{what}: one in the stride form"),
        );
        let c = db.zpage_counts();
        assert!(
            c.stride_reads >= before + hot.len() as u64 && c.fallbacks == 0,
            "{what}: its reads through the stride form: {c:?}"
        );
        // The partition the form declines: asked once it is hot, and not
        // again.
        read_round(&db, &last, 300_000);
        convert_look(&db, sec);
        assert!(
            tick_until_built(&db, |c| c.stride_declines.iter().sum::<u64>() >= 1),
            "{what}: the last partition asked and declined: {:?}",
            db.zpage_counts()
        );
        let nos = db.zpage_stride_nos();
        assert!(
            *nos.last().unwrap() != 0 && nos[..nos.len() - 1].iter().all(|&n| n == 0),
            "{what}: the reason kept on the last partition alone: {nos:?}"
        );
        let asked = db.zpage_counts().build_starts;
        read_round(&db, &last, 300_000);
        convert_look(&db, sec);
        convert_look(&db, sec);
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert_eq!(
            (c.build_starts, c.stride_files, c.stride_converts_back),
            (asked, 1, 0),
            "{what}: a declined partition is not asked again, and nothing \
             moves out while it fits: {c:?}"
        );
        // The room gone, and every partition read alike: the stride form's
        // partition goes back.
        inject.set_budget(total);
        assert!(
            convert_alike_until(&db, &keys, 120, |c| c.stride_converts_back >= 1),
            "{what}: gone back: {:?} {:?}",
            db.zpage_counts(),
            db.zpage_heat()
        );
        assert!(
            strides(&db).iter().all(|s| !s),
            "{what}: every partition in the block form again: {:?}",
            strides(&db)
        );
        // By a build, synced as every build's file is.
        let c = db.zpage_counts();
        assert_eq!(
            (c.build_starts, c.build_synced),
            (asked + 1, c.builds),
            "{what}: the way back a build: {c:?}"
        );
        check(&r, &model, &keys, &format!("{what}: after"));
        let c = db.zpage_counts();
        assert_eq!((c.fallbacks, c.recode_failed), (0, 0), "{what}: {c:?}");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A partition built in the stride form goes out of it by a build, and
/// comes in again by one (`Options::zpages_stride_convert` under
/// `ZStride::Forced`): the store's builds ask for the stride form, and with
/// the budget a quarter of what
/// the stride files hold and every partition read alike, a partition's
/// block form is built while its stride file serves and swapped in, its
/// reads through the block form after; then with room and that partition
/// hot, its stride form is built again and swapped back.
#[cfg(target_os = "linux")]
#[test]
fn a_partition_built_in_the_stride_form_is_converted_out_and_in_again() {
    let what = "stride built, converted back";
    let (dir, db, model, inject, keys) =
        convert_store("auto-convert-forced", ZStride::Forced, true);
    let r = db.reader().unwrap();
    let sec = std::time::Duration::from_secs(1);
    let c0 = db.zpage_counts();
    let total = c0.file_bytes;
    inject.set_budget(total / 4);
    convert_look(&db, sec);
    assert!(
        convert_alike_until(&db, &keys, 120, |c| c.stride_converts_back >= 1),
        "{what}: a partition gone back: {:?} {:?}",
        db.zpage_counts(),
        db.zpage_heat()
    );
    let c = db.zpage_counts();
    assert!(
        c.build_starts > c0.build_starts
            && c.build_synced > c0.build_synced
            && c.recode_failed == 0,
        "{what}: by a build, synced: {c:?}"
    );
    let st = strides(&db);
    let back = st[..st.len() - 1]
        .iter()
        .position(|s| !s)
        .expect("one of the stride form's partitions in the block form");
    check(&r, &model, &keys, &format!("{what}: one back"));
    // Room, and that partition hot: built in the stride form again. A
    // look first, over the block file the swap installed: a form file a
    // look has not seen gives it no rate, only a count to take the next
    // one from.
    let hot = keys_of_partition(&db, &model, back);
    inject.set_budget(total * 100);
    convert_look(&db, sec);
    let before = db.zpage_counts();
    // The rent its move out was bought on was spent on that move: the
    // move in is paid for by the reads from here on, and none has been
    // made.
    wait_steps(&db, 3);
    assert_eq!(
        db.zpage_counts().build_starts,
        before.build_starts,
        "{what}: no move in on the rent the move out was paid: {:?}",
        db.zpage_counts()
    );
    read_round(&db, &hot, 300_000);
    convert_look(&db, sec);
    assert!(
        tick_until_built(&db, |c| c.stride_converts > before.stride_converts),
        "{what}: the partition in the stride form again: {:?} {:?}",
        db.zpage_counts(),
        db.zpage_heat()
    );
    let c = db.zpage_counts();
    assert!(
        c.build_starts > before.build_starts && strides(&db)[back],
        "{what}: by a build: {c:?} {:?}",
        strides(&db)
    );
    check(&r, &model, &keys, &format!("{what}: after"));
    check_scan(&r, &model, what);
    let c = db.zpage_counts();
    assert_eq!((c.fallbacks, c.recode_failed), (0, 0), "{what}: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A move's rent grows by what the move would have saved over each period
/// at the reads that period held (`Options::zpages_stride_convert`,
/// `zselect::intensity`): the stride form's partitions over their room and
/// read alike, with a build priced past anything the reads come to, so that
/// nothing is bought and the rents stand to be read. Once the touches have
/// settled, a period of three times the reads adds three times the rent of
/// the period before it, at once, and a period nobody read in adds none.
/// Priced over the smoothed touches alone, which is the shape before, the
/// first added a fifth more and the second went on adding for as long as
/// the touches took to decay -- the rent of a pass came a time constant
/// late, which at ten million keys under 1 GiB was two seconds before the
/// first conversion out began.
#[cfg(target_os = "linux")]
#[test]
fn a_moves_rent_grows_by_the_reads_of_each_period_and_by_nothing_without_them() {
    let what = "rent by the period's reads";
    let (dir, db, model, inject, keys) = convert_store("auto-convert-rent", ZStride::Forced, true);
    let r = db.reader().unwrap();
    let sec = std::time::Duration::from_secs(1);
    let c0 = db.zpage_counts();
    inject.set_convert_price(std::time::Duration::from_secs(1_000_000_000));
    inject.set_budget(c0.file_bytes / 4);
    let rent = |db: &Db| db.zpage_counts().stride_convert_rent_us;
    // The touches settled on reads alike over the partitions, whatever the
    // store's way to COMPACT left them at.
    for _ in 0..40 {
        read_round(&db, &keys, keys.len());
        convert_look(&db, sec);
    }
    let step = |times: usize| {
        let before = rent(&db);
        read_round(&db, &keys, times * keys.len());
        convert_look(&db, sec);
        rent(&db) as f64 - before as f64
    };
    let one = step(1);
    assert!(
        one > 0.0,
        "{what}: moves out on offer, their rent growing: {:?}",
        db.zpage_counts()
    );
    let again = step(1);
    assert!(
        (again / one - 1.0).abs() < 0.05,
        "{what}: the same reads, the same rent: {one} then {again}"
    );
    let three = step(3);
    assert!(
        (three / one - 3.0).abs() < 0.3,
        "{what}: three times the reads, three times the rent, in the period \
         they were read in: {one} then {three}"
    );
    let before = rent(&db);
    for _ in 0..5 {
        convert_look(&db, sec);
    }
    let after = rent(&db);
    assert!(
        after <= before && after as f64 >= before as f64 * 0.99,
        "{what}: no rent for a period nobody read in: {before} then {after}"
    );
    // A rent is a balance. With room for every file no move pays, and a
    // period of reads takes from each move's rent what the partition's
    // block form would have cost those reads in decodes -- something, and
    // little beside faults at a hundred times a decode -- where a period
    // nobody read in takes nothing; and the rent that stands is what the
    // look that offers the moves again adds to.
    inject.set_budget(c0.file_bytes * 100);
    convert_look(&db, sec);
    assert_eq!(
        rent(&db),
        after,
        "{what}: the rents stand through a look that offers nothing and \
         found nothing read"
    );
    read_round(&db, &keys, keys.len());
    convert_look(&db, sec);
    let roomy = rent(&db);
    assert!(
        roomy < after && roomy as f64 > after as f64 * 0.5,
        "{what}: a period of reads the stride form served in room takes \
         its decodes from the rents: {after} then {roomy}"
    );
    inject.set_budget(c0.file_bytes / 4);
    let more = step(1);
    assert!(
        more > 0.0 && rent(&db) > roomy,
        "{what}: and they grow from where they stood: {roomy} then {}",
        rent(&db)
    );
    // And a balance stops at nothing: with room again and a decode priced
    // at a millisecond the rents are spent in a few periods, and the
    // periods after them take nothing more, so that the first period over
    // the room again adds what a period added before.
    inject.set_budget(c0.file_bytes * 100);
    inject.set_decode_cost(std::time::Duration::from_millis(1));
    let mut rounds = 0;
    while rent(&db) > 0 && rounds < 120 {
        read_round(&db, &keys, keys.len());
        convert_look(&db, sec);
        rounds += 1;
    }
    assert_eq!(rent(&db), 0, "{what}: the rents spent");
    for _ in 0..3 {
        read_round(&db, &keys, keys.len());
        convert_look(&db, sec);
    }
    inject.set_decode_cost(std::time::Duration::from_micros(10));
    inject.set_budget(c0.file_bytes / 4);
    let fresh = step(1);
    assert!(
        (fresh / one - 1.0).abs() < 0.1,
        "{what}: a balance spent starts from nothing, not under it: {one} \
         a period then, {fresh} now"
    );
    wait_steps(&db, 5);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.stride_converts,
            c.stride_converts_back,
            c.build_starts,
            c.recode_failed
        ),
        (0, 0, c0.build_starts, 0),
        "{what}: nothing bought at that price: {c:?}"
    );
    check(&r, &model, &keys, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The conversion looks whatever the builder is at, and a move that has
/// paid for its build starts when the builder is free
/// (`Options::zpages_stride_convert`, `Maint::z_convert_tick`). With one
/// conversion's build held in flight and the stride form's partitions over
/// their room and read alike, the looks go on beside the build, the moves'
/// rents pass their price and nothing is started; with the build let go,
/// the held conversion lands and the next begins at the turn that finds
/// the builder free, with no read made since. Looking only with the builder
/// idle, which is the shape before, the first conversion out of a store of
/// ten million keys under 1 GiB waited for the load's last builds and 29
/// warms before its first look, and for two more looks after it.
#[cfg(target_os = "linux")]
#[test]
fn the_conversion_looks_beside_a_build_and_starts_the_move_that_is_due_when_it_ends() {
    let what = "looks beside a build";
    let (dir, db, model, inject, keys) =
        convert_store("auto-convert-beside", ZStride::Forced, true);
    let r = db.reader().unwrap();
    let sec = std::time::Duration::from_secs(1);
    let c0 = db.zpage_counts();
    db.hold_zpage_build(true);
    db.zpages_convert_ask(1);
    common::wait_for(&format!("{what}: a conversion's build at its hold"), || {
        db.zpage_build_waiting() || {
            wait_steps(&db, 1);
            false
        }
    });
    let held = db.zpage_counts();
    assert!(
        db.zpage_build_waiting() && held.build_starts == c0.build_starts + 1,
        "{what}: a conversion's build held at its start: {held:?}"
    );
    // Over the room and read alike until the rents come to ten times a
    // build's price, which over five partitions at most is one move due.
    inject.set_budget(c0.file_bytes / 4);
    let mut rounds = 0;
    while db.zpage_counts().stride_convert_rent_us < 2_000_000 && rounds < 120 {
        read_round(&db, &keys, keys.len());
        convert_look(&db, sec);
        rounds += 1;
    }
    let c = db.zpage_counts();
    assert!(
        c.stride_convert_rent_us >= 2_000_000,
        "{what}: the rents paid beside the build: {c:?}"
    );
    assert_eq!(
        (c.build_starts, c.stride_converts_back, c.build_collected),
        (
            held.build_starts,
            c0.stride_converts_back,
            held.build_collected
        ),
        "{what}: nothing started while the builder holds the build: {c:?}"
    );
    // A look just made, so that the period is not out when the builder
    // comes free: the turn that takes the held build in starts the move
    // that is due, a millisecond of the clock later and not a period.
    // The build is given the wall to end in before the clock moves (each
    // tick waits out the jobs running first, `jobs_ended`), a census tick
    // at a time, each well under the period.
    convert_look(&db, sec);
    db.hold_zpage_build(false);
    common::wait_past(
        &format!("{what}: the held build taken in"),
        held.build_collected,
        || collected_or_step(&db, held.build_collected),
    );
    // One tick more, still inside the period: the turn that took the
    // build in is through, where the count of the collect is read from
    // inside it.
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert!(
        c.build_collected > held.build_collected && c.build_starts > held.build_starts,
        "{what}: the due move started at the turn the builder came free: {c:?}"
    );
    assert!(
        tick_until_built(&db, |c| c.stride_converts_back
            >= c0.stride_converts_back + 2),
        "{what}: the held conversion landed and the due one after it, no \
         read between: {:?} {:?}",
        db.zpage_counts(),
        db.zpage_heat()
    );
    check(&r, &model, &keys, what);
    let c = db.zpage_counts();
    assert_eq!((c.fallbacks, c.recode_failed), (0, 0), "{what}: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A partition's own build comes before a conversion that is due
/// (`Maint::z_convert_tick`): the builder takes a move between the forms
/// only with nothing of the store's own due it. A store whose moves out
/// have been paid many times their price, at a price that kept them from
/// starting, is given a new partition with no form file and the price it
/// can pay: the first build taken in is the new partition's, which a form
/// file serves from then on, and the conversions follow it.
#[cfg(target_os = "linux")]
#[test]
fn a_partitions_own_build_comes_before_a_conversion_that_is_due() {
    let what = "the store's own build first";
    let (dir, mut db, mut model, inject, keys) =
        convert_store("auto-convert-own-first", ZStride::Forced, true);
    let sec = std::time::Duration::from_secs(1);
    let c0 = db.zpage_counts();
    inject.set_convert_price(std::time::Duration::from_secs(1_000_000_000));
    inject.set_budget(c0.file_bytes / 4);
    convert_look(&db, sec);
    let mut rounds = 0;
    while db.zpage_counts().stride_convert_rent_us < 2_000_000 && rounds < 120 {
        read_round(&db, &keys, keys.len());
        convert_look(&db, sec);
        rounds += 1;
    }
    assert!(
        db.zpage_counts().stride_convert_rent_us >= 2_000_000,
        "{what}: moves paid for: {:?}",
        db.zpage_counts()
    );
    // A partition of its own above the store's greatest key, with no form
    // file: the builder's to build. The promotion that made it opened the
    // partition before it again under a new name, whose form file on disk
    // an attach takes up with no build.
    numbered_run(&mut db, &mut model, 20_000, 2_000, 0x0F1);
    let c1 = db.zpage_counts();
    assert!(
        c1.partitions == c0.partitions + 1
            && c1.form_files < c1.partitions
            && c1.build_starts == c0.build_starts,
        "{what}: a partition no form file serves, nothing started: {c1:?}"
    );
    inject.set_convert_price(std::time::Duration::from_millis(200));
    // A look, at a turn that finds the builder free, a move due at the
    // new price and the new partition unbuilt: the move waits. The budget
    // is one that leaves the forms room beside the raw records of the
    // partitions no form file serves yet, and less than they hold: with no
    // room at all no move pays, every touch a fault whatever the forms.
    inject.set_budget(c0.file_bytes * 3 / 4);
    // The builder's first job is held before its rename, and once it is
    // there the job after it is held at its start: the builder's turn
    // comes at a job's end as well as at the controller's step
    // (`Options::zpages_drive_at_job_end`), so the moves that are due
    // follow the first job in milliseconds, and the counts between the
    // first job and the second are read only with the second held.
    db.hold_zpage_rename(true);
    convert_look(&db, sec);
    common::wait_for(&format!("{what}: a job at its hold"), || {
        db.zpage_build_waiting() || {
            wait_steps(&db, 1);
            false
        }
    });
    let held = db.zpage_counts();
    assert!(
        db.zpage_build_waiting()
            && held.build_starts == c1.build_starts + 1
            && held.build_collected == c1.build_collected,
        "{what}: one job started, held before its rename: {held:?}"
    );
    db.hold_zpage_build(true);
    db.hold_zpage_rename(false);
    // The first build to be taken in, and the turn that took it through.
    common::wait_past(
        &format!("{what}: the first build taken in"),
        c1.build_collected,
        || collected_or_step(&db, c1.build_collected),
    );
    wait_steps(&db, 1);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.build_collected,
            c.form_files,
            c.stride_converts_back,
            c.stride_converts
        ),
        (
            c1.build_collected + 1,
            c1.partitions,
            c0.stride_converts_back,
            c0.stride_converts
        ),
        "{what}: the partition's own build taken in first, no conversion yet: {c:?}"
    );
    // The move that waited for it starts at the turn that took the build
    // in, whichever turn that was, and is the one job held now.
    common::wait_for(&format!("{what}: a job at its hold"), || {
        db.zpage_build_waiting() || {
            wait_steps(&db, 1);
            false
        }
    });
    let c = db.zpage_counts();
    assert!(
        db.zpage_build_waiting()
            && c.build_starts == c1.build_starts + 2
            && c.build_collected == c1.build_collected + 1
            && c.stride_converts_back == c0.stride_converts_back,
        "{what}: the due move started behind it and nothing else: {c:?}"
    );
    db.hold_zpage_build(false);
    assert!(
        tick_until_built(&db, |c| c.stride_converts_back > c0.stride_converts_back),
        "{what}: and the due conversion after it: {:?}",
        db.zpage_counts()
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &keys, what);
    let c = db.zpage_counts();
    assert_eq!((c.fallbacks, c.recode_failed), (0, 0), "{what}: {c:?}");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A conversion's file is written back and dropped from the page cache as
/// it is built and asked back where it is taken in
/// (`Options::zpages_convert_drops_output`): a page the cache holds because
/// it was written carries the filesystem's buffer heads, kernel memory the
/// group is charged for, and a page read back carries none. A store whose
/// moves out are due is given the price it can pay with the first
/// conversion held before its rename: its file under the temp name is out
/// of the page cache with the option and in it without. Released, with the
/// job behind it held at its start, the one conversion is taken in: asked
/// back whole and counted with the option, and neither without it. What
/// the ask does to the cache is the dropped build's test's
/// (`a_build_in_flight_at_the_crossing_has_the_file_it_dropped_asked_back`):
/// a file this small the attach's own reads bring in whole. Every read
/// answers as the model has it either way.
#[cfg(target_os = "linux")]
#[test]
fn a_conversions_file_is_dropped_as_it_is_written_and_asked_back() {
    for on in [true, false] {
        let what = &format!("a conversion drops its file {on}");
        let (dir, db, model, inject, keys) = convert_store_with(
            &format!("auto-convert-drops-{on}"),
            ZStride::Forced,
            true,
            |o| o.zpages_convert_drops_output = on,
        );
        let sec = std::time::Duration::from_secs(1);
        let c0 = db.zpage_counts();
        inject.set_convert_price(std::time::Duration::from_secs(1_000_000_000));
        inject.set_budget(c0.file_bytes / 4);
        convert_look(&db, sec);
        let mut rounds = 0;
        while db.zpage_counts().stride_convert_rent_us < 2_000_000 && rounds < 120 {
            read_round(&db, &keys, keys.len());
            convert_look(&db, sec);
            rounds += 1;
        }
        assert!(
            db.zpage_counts().stride_convert_rent_us >= 2_000_000,
            "{what}: moves paid for: {:?}",
            db.zpage_counts()
        );
        // The first move held before its rename: written, under its temp
        // name, past everything its writer does to the cache.
        db.hold_zpage_rename(true);
        inject.set_convert_price(std::time::Duration::from_millis(200));
        convert_look(&db, sec);
        common::wait_for(&format!("{what}: a conversion at its hold"), || {
            db.zpage_build_waiting() || {
                wait_steps(&db, 1);
                false
            }
        });
        let held = db.zpage_counts();
        assert!(
            db.zpage_build_waiting() && held.build_starts == c0.build_starts + 1,
            "{what}: one conversion started, held before its rename: {held:?}"
        );
        let tmp: Vec<PathBuf> = common::store_paths(&dir)
            .into_iter()
            .filter(|p| p.to_string_lossy().ends_with(".zpg.tmp"))
            .collect();
        assert_eq!(tmp.len(), 1, "{what}: the one file being written: {tmp:?}");
        let len = common::store_len(&tmp[0]) as usize;
        let pages = len.div_ceil(4096);
        let cached = common::cached_pages(&tmp[0], 0, len);
        assert!(
            pages >= 8,
            "{what}: a file of pages enough to tell: {pages}"
        );
        if on {
            assert!(
                cached * 10 <= pages,
                "{what}: dropped as it was written: {cached} of {pages} pages cached"
            );
        } else {
            assert!(
                cached * 10 >= pages * 9,
                "{what}: kept as it was written: {cached} of {pages} pages cached"
            );
        }
        // Taken in alone: the job behind it is held at its start.
        db.hold_zpage_build(true);
        db.hold_zpage_rename(false);
        common::wait_past(
            &format!("{what}: the held conversion taken in"),
            held.build_collected,
            || collected_or_step(&db, held.build_collected),
        );
        wait_steps(&db, 1);
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.build_collected,
                c.stride_converts_back + c.stride_converts,
                c.recode_failed
            ),
            (
                held.build_collected + 1,
                c0.stride_converts_back + c0.stride_converts + 1,
                0
            ),
            "{what}: the one conversion taken in: {c:?}"
        );
        let live = PathBuf::from(
            tmp[0]
                .to_string_lossy()
                .trim_end_matches(".tmp")
                .to_string(),
        );
        assert_eq!(
            common::store_len(&live) as usize,
            len,
            "{what}: the file under its name"
        );
        if on {
            assert_eq!(
                (
                    c.convert_dropped,
                    c.dropped_asks - c0.dropped_asks,
                    c.dropped_ask_bytes - c0.dropped_ask_bytes
                ),
                (1, 1, len as u64),
                "{what}: asked back whole where it was taken in: {c:?}"
            );
        } else {
            assert_eq!(
                (
                    c.convert_dropped,
                    c.dropped_asks - c0.dropped_asks,
                    c.dropped_ask_bytes - c0.dropped_ask_bytes
                ),
                (0, 0, 0),
                "{what}: nothing dropped, nothing asked: {c:?}"
            );
        }
        db.hold_zpage_build(false);
        let r = db.reader().unwrap();
        check(&r, &model, &keys, what);
        let c = db.zpage_counts();
        assert_eq!((c.fallbacks, c.recode_failed), (0, 0), "{what}: {c:?}");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A conversion in flight is priced as made
/// (`Options::zpages_stride_convert`, `Maint::z_convert_look`): the looks
/// beside its build model its partition in the form it is going to and
/// offer nothing of it. With the stride form's partitions a page over
/// their room, one move out is all the store needs: the policy starts it,
/// and with its build held and the reads going on no other move is
/// offered -- no rent is paid and nothing else starts -- where a look that
/// priced the partition as it is still served would offer a move the
/// store no longer needs, and start it when the builder was free. And a
/// partition on its way into the stride form is not offered out of it
/// before it has landed, however little room there is.
#[cfg(target_os = "linux")]
#[test]
fn a_conversion_in_flight_is_priced_as_made() {
    let sec = std::time::Duration::from_secs(1);
    {
        let what = "a move out in flight";
        let (dir, db, model, inject, keys) =
            convert_store("auto-convert-flight-out", ZStride::Forced, true);
        let r = db.reader().unwrap();
        let c0 = db.zpage_counts();
        // The first partition's move out asked for and held, and that
        // partition read three times as much as the rest from here on: the
        // last a pricing would take out, so that a look pricing it as still
        // in the stride form offers another's move, whichever the reads'
        // noise puts first among the rest.
        let first = keys_of_partition(&db, &model, 0);
        db.hold_zpage_build(true);
        db.zpages_convert_ask(0);
        common::wait_for(&format!("{what}: a move at its hold"), || {
            db.zpage_build_waiting() || {
                wait_steps(&db, 1);
                false
            }
        });
        let held = db.zpage_counts();
        assert!(
            db.zpage_build_waiting() && held.build_starts == c0.build_starts + 1,
            "{what}: the one move the store needs started and held: {held:?}"
        );
        inject.set_budget(c0.file_bytes - 4096);
        convert_look(&db, sec);
        for _ in 0..8 {
            read_round(&db, &keys, keys.len());
            read_round(&db, &first, 2 * first.len());
            convert_look(&db, sec);
        }
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_convert_rent_us, c.build_starts),
            (0, held.build_starts),
            "{what}: nothing more offered while it is built: {c:?}"
        );
        db.hold_zpage_build(false);
        assert!(
            tick_until_built(&db, |c| c.stride_converts_back
                == c0.stride_converts_back + 1
                && c.build_collected == c.build_starts),
            "{what}: landed: {:?}",
            db.zpage_counts()
        );
        for _ in 0..4 {
            read_round(&db, &keys, keys.len());
            read_round(&db, &first, 2 * first.len());
            convert_look(&db, sec);
        }
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_converts_back, c.build_starts, c.stride_converts),
            (
                c0.stride_converts_back + 1,
                held.build_starts,
                c0.stride_converts
            ),
            "{what}: one move, and the store fits: {c:?}"
        );
        assert!(
            !strides(&db)[0],
            "{what}: the first partition's: {:?}",
            strides(&db)
        );
        check(&r, &model, &keys, what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    {
        let what = "a move in in flight";
        let (dir, db, model, inject, keys) =
            convert_store("auto-convert-flight-in", ZStride::Chosen, true);
        let r = db.reader().unwrap();
        let c0 = db.zpage_counts();
        inject.set_budget(c0.file_bytes * 100);
        db.hold_zpage_build(true);
        db.zpages_convert_ask(1);
        common::wait_for(&format!("{what}: a move at its hold"), || {
            db.zpage_build_waiting() || {
                wait_steps(&db, 1);
                false
            }
        });
        let held = db.zpage_counts();
        assert!(
            db.zpage_build_waiting() && held.build_starts == c0.build_starts + 1,
            "{what}: a conversion in, held at its build's start: {held:?}"
        );
        // No room at all: the one partition priced in the stride form is
        // the one in flight.
        inject.set_budget(c0.file_bytes / 4);
        convert_look(&db, sec);
        for _ in 0..8 {
            read_round(&db, &keys, keys.len());
            convert_look(&db, sec);
        }
        let c = db.zpage_counts();
        assert_eq!(
            (c.stride_convert_rent_us, c.build_starts, c.stride_files),
            (0, held.build_starts, 0),
            "{what}: not offered out before it has landed: {c:?}"
        );
        db.hold_zpage_build(false);
        assert!(
            tick_until_built(&db, |c| c.stride_converts == c0.stride_converts + 1),
            "{what}: landed: {:?}",
            db.zpage_counts()
        );
        check(&r, &model, &keys, what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A settle of the form takes a test's request for a conversion and waits
/// for its build, whichever home the segment work has
/// (`Db::zpages_convert_ask`, `Db::zpages_settle`): on a thread of its own
/// at a turn of its loop or of its answer (`Maint::z_step`), and inline,
/// where the segment work has no turn of its own, at the end of the
/// settle's rounds. Three settled asks of the first partition move it out
/// of the stride form, into it and out again, each by a build of its own,
/// and the handle claimed before them reads every key as the model has it
/// in each form. Inline nothing read the request: it stood through every
/// settle with nothing built and nothing counted, the partition in the
/// stride form throughout, and every seed of the differential fuzz's range
/// beside the readers that draws the segment work inline failed its three
/// settled asks so (`ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_CONVERT=1
/// ZFUZZ_FROM=0 ZFUZZ_TO=30 cargo test --profile checked --test fuzz
/// concurrent_range -- --exact` at `076aa7e4`: seeds 7, 9, 18, 22, 25 and
/// 29), none of them in the gate's four.
#[cfg(target_os = "linux")]
#[test]
fn a_settle_of_the_form_takes_a_conversion_asked_in_either_home() {
    for bg in [true, false] {
        let what = if bg {
            "the segment work on its thread"
        } else {
            "the segment work inline"
        };
        let dir = scratch(if bg {
            "convert-settled-away"
        } else {
            "convert-settled-here"
        });
        let mut db = Db::create(&dir, stride_forced(|o| o.publish_in_background = bg)).unwrap();
        // The home the option names: a thread to pause only where the
        // segment work has one.
        assert_eq!(
            db.pause_segment_work().is_some(),
            bg,
            "{what}: the segment work's home"
        );
        let model = numbered_load(&mut db, 3000, 100, 0x5E77);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        db.zpages_settle().unwrap();
        let c0 = db.zpage_counts();
        assert!(
            c0.partitions >= 1
                && c0.form_files == c0.partitions
                && c0.stride_files == c0.partitions,
            "{what}: every partition served by a stride file: {c0:?}"
        );
        let r = db.reader().unwrap();
        check(&r, &model, &keys, what);
        // Out, in, out: the moves counted into the stride form and out of
        // it, and the partitions it serves, after each settled ask.
        for (i, want) in [(0, 1, 1), (1, 1, 0), (1, 2, 1)].into_iter().enumerate() {
            db.zpages_convert_ask(0);
            db.zpages_settle().unwrap();
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.stride_converts - c0.stride_converts,
                    c.stride_converts_back - c0.stride_converts_back,
                    c0.stride_files - c.stride_files,
                    c.recode_failed,
                ),
                (want.0, want.1, want.2, 0),
                "{what}: settled ask {i} moved the first partition to the form it was not in: {c:?}"
            );
            assert_eq!(
                (c.partitions, c.form_files),
                (c0.partitions, c0.form_files),
                "{what}: every partition served after settled ask {i}: {c:?}"
            );
            check(&r, &model, &keys, &format!("{what}, after settled ask {i}"));
        }
        // And a settle with nothing asked moves nothing.
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (
                c.stride_converts - c0.stride_converts,
                c.stride_converts_back - c0.stride_converts_back
            ),
            (1, 2),
            "{what}: a settle with no request standing converts nothing: {c:?}"
        );
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The settle of the form that waits for a conversion's build says, while
/// it waits, that it holds nothing of the store's files (`Maint::z_collect`
/// through `Reader::unlent`): inline the wait is the writer's own, a
/// build's length under its pin, and a pin the cache takes for a reader's
/// stops the evictor for as long. A store under a cipher several times its
/// cache, the segment work inline; the conversion's build held on its
/// thread before its first read, so that the settle waits in its collect
/// for as long as the test says; and a second handle on a thread of its
/// own reading keys the length of the store while it waits. The cache
/// gives back behind those reads and holds its budget and a slack; with
/// the wait pinned and silent it gave nothing back, and held what the
/// reads read.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_settle_waiting_for_a_conversions_build_holds_nothing_of_the_cache() {
    let n = 240_000;
    let cache: u64 = 1 << 20;
    let slack: u64 = 8 << 20;
    let dir = scratch("convert-collect-unlent");
    let mut db = Db::create(
        &dir,
        stride_forced(|o| {
            o.publish_in_background = false;
            o.encryption = supdb::Encryption::Cipher(
                supdb::StoreCipher::new(common::Gcm::new(&[0x5c; 32]), common::Gcm::new)
                    .cache_bytes(cache),
            );
        }),
    )
    .unwrap();
    let model = numbered_load(&mut db, n, 100, 0xC011);
    db.zpages_settle().unwrap();
    let c0 = db.zpage_counts();
    assert!(
        c0.stride_files >= 1 && db.zpage_stride_nos().first() == Some(&0),
        "the first partition a stride file's: {c0:?}"
    );
    assert!(
        c0.file_bytes > 2 * (cache + slack),
        "the premise: a store the cache and its slack hold a part of: {c0:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().step_by(500).cloned().collect();
    let r = db.reader().unwrap();
    db.hold_zpage_build(true);
    db.zpages_convert_ask(0);
    // The window opens on a cache at its budget. The load's files are
    // taken whole as they are written, tens of megabytes of them, and the
    // evictor gives them back behind the load: beside seven other
    // processes it was still giving back when the peak was started, and
    // the peak the window read was the 24 megabytes the cache held at its
    // start, one run in eighty, with nothing in the window past the line
    // the build breathes at.
    common::wait_for(
        "the cache given back to its budget before the window",
        || db.cipher_counts().unwrap().cache.held <= cache,
    );
    db.restart_cipher_peak();
    let p0 = db.cipher_counts().unwrap().cache;
    assert!(
        p0.peak <= cache,
        "the premise: the window opens on a cache at its budget: {p0:?}"
    );
    let read = std::thread::scope(|s| {
        let reads = s.spawn(move || {
            // Lifted whatever becomes of this thread: the writer waits for
            // the build under it.
            struct Lift<'a>(&'a Reader);
            impl Drop for Lift<'_> {
                fn drop(&mut self) {
                    self.0.hold_zpage_build(false);
                }
            }
            let lift = Lift(&r);
            common::wait_past("the conversion's build started", c0.build_starts, || {
                lift.0.zpage_counts().build_starts
            });
            let mut read = 0u64;
            for k in &keys {
                read += lift.0.count(k).unwrap();
            }
            read
        });
        db.zpages_settle().unwrap();
        reads.join().unwrap()
    });
    assert_eq!(
        read,
        n as u64 / 500,
        "the keys read while the settle waited"
    );
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.stride_converts_back - c0.stride_converts_back,
            c.build_starts - c0.build_starts
        ),
        (1, 1),
        "the settle took the request and waited for its one build: {c:?}"
    );
    let p = db.cipher_counts().unwrap().cache;
    assert!(
        p.evicted_units > 0,
        "the cache gave nothing back behind the reads: {p:?}"
    );
    assert!(
        p.peak < cache + slack,
        "the cache held {} bytes of a budget of {cache} while the settle waited: {p:?}",
        p.peak
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A request for a conversion that the segment work takes and cannot make
/// is dropped, and counted by why (`ZCounts::convert_ask_unserved`,
/// `convert_ask_unmoved`), in either home: asked of a store with no
/// partition yet, where no form file serves anything; and asked of a
/// partition a block file serves whose records the stride form has
/// declined, each two values (`mixed_load`), which may not move into it.
/// Neither builds or moves anything, and the first partition, a stride
/// file's, still moves when it is asked after them. The differential
/// fuzz's "moved it in and out" names these two counts beside the moves.
#[cfg(target_os = "linux")]
#[test]
fn a_conversion_asked_that_cannot_be_made_is_counted_by_why() {
    for bg in [true, false] {
        let what = if bg {
            "the segment work on its thread"
        } else {
            "the segment work inline"
        };
        let dir = scratch(if bg {
            "convert-unmade-away"
        } else {
            "convert-unmade-here"
        });
        let mut db = Db::create(
            &dir,
            stride_forced(|o| {
                o.publish_in_background = bg;
                o.partition_bytes = Some(160 << 10);
            }),
        )
        .unwrap();
        let dropped = |db: &Db| {
            let c = db.zpage_counts();
            (
                c.convert_ask_unserved,
                c.convert_ask_unmoved,
                c.stride_converts,
                c.stride_converts_back,
            )
        };
        db.zpages_convert_ask(0);
        db.zpages_settle().unwrap();
        assert_eq!(
            dropped(&db),
            (1, 0, 0, 0),
            "{what}: asked with no partition served: {:?}",
            db.zpage_counts()
        );
        let model = mixed_load(&mut db, 6000, 0xA5C);
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        db.zpages_settle().unwrap();
        let c0 = db.zpage_counts();
        let nos = db.zpage_stride_nos();
        assert!(
            c0.form_files == c0.partitions
                && c0.stride_files >= 1
                && c0.stride_files < c0.partitions
                && nos.first() == Some(&0)
                && nos.last().is_some_and(|&n| n != 0),
            "{what}: the first partition a stride file's and the last declined: {nos:?} {c0:?}"
        );
        let builds = c0.builds;
        db.zpages_convert_ask(c0.partitions as usize - 1);
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            dropped(&db),
            (1, 1, 0, 0),
            "{what}: asked of a partition the stride form declined: {c:?}"
        );
        assert_eq!(
            (c.builds, c.stride_files),
            (builds, c0.stride_files),
            "{what}: and nothing built for it: {c:?}"
        );
        db.zpages_convert_ask(0);
        db.zpages_settle().unwrap();
        assert_eq!(
            dropped(&db),
            (1, 1, 0, 1),
            "{what}: the first partition moved out of the stride form: {:?}",
            db.zpage_counts()
        );
        let r = db.reader().unwrap();
        check(&r, &model, &keys, what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Readers on threads of their own read through a store's partitions while
/// the conversion moves them between the two forms under them
/// (`Options::zpages_stride_convert`): point reads, counts and scans across
/// the partitions' fences, each held to the model, while the main thread
/// gives the store room until partitions have moved into the stride form,
/// takes it away until they have moved out, and gives it back. A swap
/// replaces the form file in the partition's cell, and a reader that began
/// in the old one finishes in it under its pin; a read that took the cell
/// between two forms' files, or a file freed under it, answers wrong or
/// faults here.
#[cfg(target_os = "linux")]
#[test]
fn readers_read_through_a_partitions_conversions_both_ways() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    let what = "readers across conversions";
    let (dir, db, model, inject, keys) =
        convert_store("auto-convert-readers", ZStride::Chosen, true);
    // A price the reads below pay in a few looks: the store's own is past
    // what they pay before the selector's dwell ends (`until`).
    inject.set_convert_price(std::time::Duration::from_millis(20));
    let total = db.zpage_counts().file_bytes;
    let model = Arc::new(model);
    let keys = Arc::new(keys);
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();
    for t in 0..2u64 {
        let r = db.reader().unwrap();
        let (model, keys, stop, done) = (model.clone(), keys.clone(), stop.clone(), done.clone());
        threads.push(std::thread::spawn(move || {
            let mut rng = Rng(0x13579 ^ ((t + 1) * 0x9E37));
            let mut n = 0u64;
            // The last key holds two values, so the scans stop short of it.
            let span = keys.len() - 16;
            while !stop.load(Ordering::SeqCst) || n < 200 {
                let i = rng.below(span);
                let k = &keys[i];
                match n % 3 {
                    0 => assert_eq!(read_vec(&r, k), model[k], "a read of {k:?}"),
                    1 => assert_eq!(r.count(k).unwrap(), 1, "a count of {k:?}"),
                    _ => {
                        let mut got = Vec::new();
                        r.scan(k, 8, kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))))
                            .unwrap();
                        let want: Vec<(Vec<u8>, Vec<u8>)> = keys[i..]
                            .iter()
                            .take(8)
                            .map(|k| (k.clone(), model[k][0].clone()))
                            .collect();
                        assert_eq!(got, want, "a scan from {k:?}");
                    }
                }
                n += 1;
                if n.is_multiple_of(64) {
                    done.fetch_add(64, Ordering::Relaxed);
                }
            }
        }));
    }
    // Looks, a period of the injected clock apart, until `cond` holds or
    // fifty were made: the four waits' looks stay inside the minute the
    // selector dwells in the form (`zselect::DWELL_FLOOR`), past which it
    // tries the other and no conversion starts. A move's rent is paid by
    // the reads a look finds, so each look waits for its share of them,
    // however little of the processor the readers get.
    let until = |cond: &dyn Fn(&supdb::db::ZCounts) -> bool| {
        for _ in 0..50 {
            if cond(&db.zpage_counts()) {
                return true;
            }
            let was = done.load(Ordering::Relaxed);
            common::wait_past("the readers' reads before a look", was + 511, || {
                done.load(Ordering::Relaxed)
            });
            advance_tick(&db, std::time::Duration::from_millis(250));
        }
        cond(&db.zpage_counts())
    };
    let mut held = Vec::new();
    for round in 1..=2u64 {
        inject.set_budget(total * 100);
        let moved_in = until(&|c| c.stride_converts >= 2 * round);
        held.push((round, "in", moved_in, db.zpage_counts()));
        inject.set_budget(total);
        let moved_out = until(&|c| c.stride_converts_back >= 2 * round);
        held.push((round, "out", moved_out, db.zpage_counts()));
    }
    stop.store(true, Ordering::SeqCst);
    for t in threads {
        t.join().expect("a reader thread");
    }
    for (round, way, ok, c) in &held {
        assert!(
            ok,
            "{what}: round {round}, two partitions moved {way}: {c:?}"
        );
    }
    let c = db.zpage_counts();
    assert!(
        done.load(Ordering::Relaxed) >= 400 && c.stride_reads > 0 && c.fallbacks == 0,
        "{what}: the readers read through both forms: {} {c:?}",
        done.load(Ordering::Relaxed)
    );
    assert_eq!(c.recode_failed, 0, "{what}: {c:?}");
    let r = db.reader().unwrap();
    check(&r, &model, &keys, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge's outputs are built in the form the partition they rewrite is
/// served in (`ZStride::Chosen`, `Maint::z_stride_ask_finish`): the first
/// partition converted to the stride form, every key put again and the
/// pieces merged, with room, and the outputs whose first key lies in that
/// partition's range are built in the stride form at their finish and the
/// rest in the block form -- no conversion's build after the merge -- and
/// so are the outputs of a second rewrite planned before any of the first's
/// files is attached, which a plan that read only the served partitions
/// would build in the block form, every one. With
/// the budget under what the forms and the pieces hold as the merge begins,
/// every output is built in the block form and the refusal counted: the way
/// out of the stride form that costs no build of its own.
#[cfg(target_os = "linux")]
#[test]
fn a_merges_outputs_keep_the_form_of_the_partition_they_rewrite() {
    for room in [true, false] {
        let what = &format!("the form kept across a merge, room {room}");
        let (dir, mut db, mut model, inject, raw) = land_store_loaded(
            &format!("auto-convert-finish-{room}"),
            50,
            |o| {
                o.zpages_stride = ZStride::Chosen;
                o.zpages_stride_convert = true;
                o.zpages_build_at_finish = true;
                o.zpages_ahead_builders = 8;
                o.zpages_memo = false;
                o.partition_bytes = Some(1 << 20);
                o.l0_trigger = 1;
            },
            |db| numbered_soft_load(db, 20_000, 100, 0x5C3, false),
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        inject.set_fault_cost(FAULT_1MS);
        inject.set_budget(raw / 2);
        {
            let r = db.reader().unwrap();
            let mut at = 0usize;
            assert!(
                drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
                "{what}: COMPACT: {:?}",
                db.zpage_counts()
            );
        }
        assert!(
            tick_until(&db, 400, |c| c.form_files == c.partitions
                && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert!(
            c.partitions >= 2 && c.stride_files == 0,
            "{what}: partitions in the block form: {c:?}"
        );
        // The first partition into the stride form.
        inject.set_decode_cost(std::time::Duration::from_micros(10));
        inject.set_convert_price(std::time::Duration::from_millis(200));
        inject.set_budget(raw * 8);
        let first = keys_of_partition(&db, &model, 0);
        let fence = db.zpage_heat()[1].lo.clone();
        let sec = std::time::Duration::from_secs(1);
        convert_look(&db, sec);
        read_round(&db, &first, 300_000);
        convert_look(&db, sec);
        assert!(
            tick_until_built(&db, |c| c.stride_converts >= 1),
            "{what}: the first partition converted: {:?}",
            db.zpage_counts()
        );
        let st = strides(&db);
        assert!(
            st[0] && st.iter().filter(|s| **s).count() == 1,
            "{what}: the first partition alone in the stride form: {st:?}"
        );
        // A rent paid a partition the merges below retire: the second
        // partition read hot with room for it, at a price no rent comes to.
        inject.set_convert_price(std::time::Duration::from_secs(1_000_000_000));
        let second = keys_of_partition(&db, &model, 1);
        convert_look(&db, sec);
        read_round(&db, &second, 100_000);
        convert_look(&db, sec);
        assert!(
            db.zpage_counts().stride_convert_rent_us > 0,
            "{what}: a rent standing: {:?}",
            db.zpage_counts()
        );
        let before = db.zpage_counts();
        if !room {
            inject.set_budget(before.file_bytes);
        }
        // Every key put again, a value of the same width, and merged; and
        // again, with no tick of the controller between the two, so that
        // the second round's merges are planned over the first round's
        // outputs with their files on disk and attached to nothing -- the
        // state a chain of merges plans in, each at the landing before it.
        let mut rng = Rng(0x5EF0);
        for round in 0..2u64 {
            let was = db.zpage_counts().finish_builds;
            for chunk in keys.chunks(250) {
                for k in chunk {
                    let mut v = vec![0x5Au8; 100];
                    for b in v.iter_mut().take(4) {
                        *b = (rng.next() >> 24) as u8;
                    }
                    db.put(k, &v);
                    model.insert(k.clone(), vec![v]);
                }
                db.commit().unwrap();
            }
            db.seal().unwrap();
            db.settle().unwrap();
            common::wait_for("the builds at the outputs' finish to end", || {
                let c = db.zpage_counts();
                c.finish_builds > was && c.finish_live == 0 && db.stats().merges_in_flight == 0
            });
            if round == 0 {
                let c = db.zpage_counts();
                assert!(
                    c.form_files < c.partitions,
                    "{what}: the first round's outputs not attached yet: {c:?}"
                );
            }
        }
        assert!(
            tick_until(&db, 400, |c| c.form_files == c.partitions),
            "{what}: the finishes' files installed: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        let heat = db.zpage_heat();
        if room {
            assert!(
                c.stride_files >= 1 && c.stride_files < c.partitions,
                "{what}: outputs in both forms: {c:?}"
            );
            for h in &heat {
                assert_eq!(
                    h.stride,
                    h.lo < fence,
                    "{what}: the stride form where the partition rewritten had it: {:?} against {:?}",
                    String::from_utf8_lossy(&h.lo),
                    String::from_utf8_lossy(&fence)
                );
            }
            assert_eq!(
                (c.stride_converts, c.stride_no_room),
                (before.stride_converts, before.stride_no_room),
                "{what}: by the finish's builds, no conversion's: {c:?}"
            );
        } else {
            assert_eq!(
                c.stride_files, 0,
                "{what}: every output in the block form: {c:?}"
            );
            assert!(
                c.stride_no_room > before.stride_no_room,
                "{what}: the refusal counted: {c:?}"
            );
        }
        let nos = db.zpage_stride_nos();
        assert!(nos.iter().all(|&n| n == 0), "{what}: no reason: {nos:?}");
        // The rent went with the partition it was paid: the outputs have
        // names of their own, and nothing has been read since.
        convert_look(&db, sec);
        let c = db.zpage_counts();
        assert_eq!(
            c.stride_convert_rent_us, 0,
            "{what}: no rent kept for a partition a merge retired: {c:?}"
        );
        let r = db.reader().unwrap();
        check(&r, &model, &keys, what);
        check_scan(&r, &model, what);
        drop(r);
        let c = db.zpage_counts();
        assert_eq!(c.fallbacks, 0, "{what}: {c:?}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A reading made from the form files on disk at the crossing
/// (`Maint::z_reading_from_files`) takes a stride file as on disk, as the
/// files' cover counts it and as the attach takes it: by its own trailer,
/// read by the last page's magic. Its bytes are the form's in the reading,
/// so the reading's form bytes are the files' own, every one on disk; read
/// as a block trailer alone, each stride partition was missing to the
/// reading while the cover counted it, and the reading put the block files'
/// bytes to its keys in its place. A store that holds both bodies, the
/// stride files' partitions keeping no reason and the block files' theirs,
/// and a store whose every partition is a stride file, where no file holds
/// a group to time a decode on: its reads decode nothing, and the reading
/// stands at a decode price of nothing where it once waited for a timed
/// group and left the store to the fill sample.
#[cfg(target_os = "linux")]
#[test]
fn the_reading_from_files_prices_a_stride_file_as_on_disk() {
    for all in [false, true] {
        let what = if all {
            "a reading from stride files alone"
        } else {
            "a reading from stride and block files"
        };
        let (dir, db, model, inject, raw) = land_store_loaded(
            &format!("auto-reading-stride-{all}"),
            50,
            |o| {
                o.zpages_stride = ZStride::Forced;
                o.partition_bytes = Some(160 << 10);
                o.zpages_land_cold_past = false;
            },
            |db| {
                if all {
                    numbered_load(db, 20_000, 100, 0x2EAE)
                } else {
                    mixed_load(db, 20_000, 0x2EAD)
                }
            },
        );
        inject.set_budget(raw * 3 / 2);
        assert!(
            tick_until_built(&db, |c| c.prebuilt >= c.partitions),
            "{what}: built ahead: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        let n = c.partitions;
        if all {
            assert_eq!(
                c.stride_builds, n,
                "{what}: every partition a stride file: {c:?}"
            );
        } else {
            assert!(
                c.stride_builds > 0 && c.stride_builds < n,
                "{what}: both bodies built ahead: {c:?}"
            );
        }
        let nos = db.zpage_stride_nos();
        assert_eq!(
            nos.iter().filter(|&&r| r == 0).count() as u64,
            c.stride_builds,
            "{what}: the builds ahead kept each partition's reason: {nos:?} {c:?}"
        );
        inject.set_records_resident(0.0);
        let on_disk: u64 = form_files(&dir).iter().map(common::store_len).sum();
        assert_eq!(form_files(&dir).len() as u64, n, "{what}");
        inject.set_budget(1 << 20);
        inject.set_refault_rate(1_000_000.0);
        inject.set_fault_cost(FAULT_1MS);
        assert!(
            tick_until(&db, 400, |c| c.sample_from_files + c.samples >= 1),
            "{what}: a reading: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert_eq!(
            (c.sample_from_files, c.samples),
            (1, 0),
            "{what}: the reading from the files: {c:?}"
        );
        // And, for the block files, the heap their attach makes over the
        // fence, a word a page and what the tree rounds up.
        let heap = c.sample_w_z_bytes.checked_sub(on_disk);
        assert!(
            heap.is_some_and(|h| if all {
                h == 0
            } else {
                h > 0 && h < on_disk / 100
            }),
            "{what}: the reading's form bytes the files' own, {on_disk}: {c:?}"
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
        let r = db.reader().unwrap();
        check(&r, &model, &some, what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Under the controller the hot-raw policy (`Options::zpages_hot_raw`)
/// stands down beside the stride form: a stride file counts no decode or
/// open, so it rates no heat and sat in the median a block file's skew is
/// read against at nothing. A store driven to COMPACT with the policy on
/// looks through its period without the stride form, and a store of
/// numbered keys driven there with it asked for, every partition a stride
/// file, makes no look in the same periods: the stand-down is the
/// option's, held where the files it is for serve the store.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_policy_stands_down_beside_the_stride_form() {
    for stride in [false, true] {
        let what = format!("hot raw beside the stride form {stride}");
        let (dir, db, model, r, keys) = if stride {
            let (dir, db, model, inject) = auto_store_loaded(
                "auto-hot-stride-true",
                1 << 20,
                1_000_000.0,
                FAULT_1MS,
                |o| {
                    o.zpages_hot_raw = true;
                    o.zpages_stride = ZStride::Forced;
                },
                |_| {},
                |db| numbered_load(db, 20_000, 100, 0x4A9),
            );
            let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
            let r = db.reader().unwrap();
            let mut at = 0usize;
            assert!(
                drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
                "{what}: COMPACT: {:?}",
                db.zpage_counts()
            );
            assert!(
                tick_until_built(&db, |c| c.form_files == c.partitions),
                "{what}: every partition served: {:?}",
                db.zpage_counts()
            );
            let c = db.zpage_counts();
            assert!(
                c.partitions > 0 && c.stride_files == c.partitions,
                "{what}: every partition a stride file: {c:?}"
            );
            (dir, db, model, r, keys)
        } else {
            let (dir, db, model, _inject, r, keys, _) =
                compact_store_with("auto-hot-stride-false", 1 << 20, |o| {
                    o.zpages_hot_raw = true
                });
            (dir, db, model, r, keys)
        };
        for _ in 0..5 {
            advance_tick(&db, std::time::Duration::from_millis(200));
        }
        let c = db.zpage_counts();
        if stride {
            assert_eq!((c.hot_looks, c.hot_raw), (0, 0), "{what}: {c:?}");
        } else {
            assert!(c.hot_looks > 0, "{what}: the periods reach the look: {c:?}");
        }
        check(&r, &model, &keys, &what);
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The hot-raw policy beside the stride form
/// (`Options::zpages_hot_raw_beside_stride`): a store whose lower
/// partitions are stride files and upper ones block files, with room for a
/// release. With the option the policy looks; a partition a stride file
/// serves is rated with the rest and is not released however hot it reads
/// -- its reads are a raw partition's already, in less room -- under the
/// skew's release and under the fill alike, and a hot partition a block
/// file serves is asked for and released as in a store with no stride
/// file, every stride file still serving. Without the option the policy
/// makes no look there.
#[cfg(target_os = "linux")]
#[test]
fn the_hot_raw_policy_releases_a_block_partition_beside_stride_files_and_never_a_stride_one() {
    for (beside, fill) in [(true, false), (true, true), (false, false)] {
        let what = format!("hot raw beside stride files {beside}, the fill {fill}");
        let what = what.as_str();
        let (dir, db, model, inject) = auto_store_loaded(
            &format!("auto-hot-beside-{beside}-{fill}"),
            1 << 20,
            1_000_000.0,
            FAULT_1MS,
            |o| {
                o.zpages_hot_raw = true;
                o.zpages_hot_raw_slack = true;
                o.zpages_hot_raw_beside_stride = beside;
                o.zpages_hot_fill = fill;
                o.zpages_stride = ZStride::Forced;
                o.zpages_memo = false;
                o.partition_bytes = Some(400 << 10);
            },
            |_| {},
            |db| mixed_load(db, 20_000, 0x4B5),
        );
        let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
        let r = db.reader().unwrap();
        let mut at = 0usize;
        assert!(
            drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
            "{what}: COMPACT: {:?}",
            db.zpage_counts()
        );
        assert!(
            tick_until_built(&db, |c| all_served(c) && c.warms >= c.partitions),
            "{what}: every file attached and warmed: {:?}",
            db.zpage_counts()
        );
        inject.set_decode_cost(std::time::Duration::from_micros(10));
        let c0 = db.zpage_counts();
        let st = strides(&db);
        let parts = st.len();
        assert!(
            c0.form_files == c0.partitions && st[0] && st[1] && !st[parts - 2],
            "{what}: stride files below and block files above: {st:?} {c0:?}"
        );
        // Room for a release and more, by the budget and by the group.
        let raw_one = (c0.model_record_bytes + c0.model_hash_bytes) / c0.partitions;
        let budget = c0.file_bytes * 100;
        inject.set_budget(budget);
        let growth = (budget as f64 * supdb::db::HOT_RAW_GROWTH) as u64;
        inject.set_slack(raw_one * 3 + growth);
        let tick = std::time::Duration::from_millis(200);
        if !beside {
            let hot = keys_of_partition(&db, &model, parts - 2);
            for _ in 0..4 {
                read_round(&db, &hot, 100_000);
                advance_tick(&db, tick);
            }
            wait_steps(&db, 5);
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_looks, c.hot_asks, c.hot_raw),
                (0, 0, 0),
                "{what}: the policy stands down: {c:?}"
            );
            check(&r, &model, &keys, what);
            drop(r);
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        // The stride files' partitions and one block file's read alike,
        // under the skew's release: the stride files' reads are counted, so
        // the median partition is one of them and the block one is no
        // hotter than it. Counted at nothing they would leave the median
        // at nothing, and any block partition read at all would be skewed.
        hot_look(&db, tick);
        if !fill {
            let alike: Vec<Vec<u8>> = (0..parts)
                .filter(|&i| st[i] || i == parts - 2)
                .flat_map(|i| keys_of_partition(&db, &model, i))
                .collect();
            assert!(
                st.iter().filter(|s| **s).count() * 2 > parts - 1,
                "{what}: the stride files' partitions are the median's side: {st:?}"
            );
            for _ in 0..4 {
                read_round(&db, &alike, 8 * alike.len());
                hot_look(&db, tick);
            }
            wait_steps(&db, 5);
            let c = db.zpage_counts();
            assert_eq!(
                (c.hot_asks, c.hot_raw),
                (0, 0),
                "{what}: a block partition read as the stride ones are is not skewed: {c:?}"
            );
        }
        // A stride file's partition read hot: rated, and left as it is.
        let hot_stride = keys_of_partition(&db, &model, 0);
        hot_look(&db, tick);
        for _ in 0..4 {
            read_round(&db, &hot_stride, 100_000);
            hot_look(&db, tick);
        }
        wait_steps(&db, 5);
        let c = db.zpage_counts();
        assert!(c.hot_looks > 0, "{what}: the policy looks: {c:?}");
        assert_eq!(
            (c.hot_asks, c.hot_raw, c.hot_raw_now, c.stride_files),
            (0, 0, 0, c0.stride_files),
            "{what}: a stride file's partition is not released: {c:?}"
        );
        // A block file's partition read hot: asked for and released.
        let hot_block = keys_of_partition(&db, &model, parts - 2);
        for _ in 0..3 {
            read_round(&db, &hot_block, 100_000);
            hot_look(&db, tick);
        }
        assert!(
            hot_until(&db, 10, |c| c.hot_raw >= 1),
            "{what}: the hot block partition released: {:?}",
            db.zpage_counts()
        );
        let c = db.zpage_counts();
        assert_eq!(
            (c.hot_raw_now, c.stride_files, c.form_files),
            (1, c0.stride_files, c0.partitions - 1),
            "{what}: one partition raw, every stride file serving: {c:?}"
        );
        assert_eq!(
            strides(&db).iter().filter(|s| **s).count() as u64,
            c0.stride_files
        );
        check(&r, &model, &keys, what);
        let c = db.zpage_counts();
        assert_eq!(c.fallbacks, 0, "{what}: {c:?}");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// E2's footprint (`Maint::z_footprint`) counts a stride partition's raw
/// footprint whole: its reads touch no page the handles count, and its
/// value pages hold the values alone, so in the division of the keys over
/// the served pages its keys would thin every touched block page's records
/// and leave its own raw footprint out of the bound. A store whose lower
/// half's partitions are stride files and upper half's block files, driven
/// to COMPACT, then read over a few keys of the block files: the part of
/// the bound counted whole is the stride partitions' hash and records to
/// the byte (`ZCounts::footprint_held`, `Db::zpage_stride_foot`), a third of
/// the store's records among them, and the touched pages' share of the
/// block partitions is beside it.
#[cfg(target_os = "linux")]
#[test]
fn the_footprint_counts_a_stride_partition_whole() {
    let what = "the footprint beside stride files";
    let (dir, db, model, inject) = auto_store_loaded(
        "auto-footprint-stride",
        1 << 20,
        1_000_000.0,
        FAULT_1MS,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.partition_bytes = Some(160 << 10);
        },
        |_| {},
        |db| mixed_load(db, 20_000, 0xF00D),
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until_built(&db, |c| c.form_files == c.partitions),
        "{what}: every partition served: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert!(
        c.stride_files > 0 && c.stride_files < c.form_files,
        "{what}: both bodies served: {c:?}"
    );
    // Ten keys of the upper half, whose partitions the block body serves.
    let hot: Vec<Vec<u8>> = keys[keys.len() / 2..]
        .iter()
        .step_by(1000)
        .take(10)
        .cloned()
        .collect();
    hot_reads(&db, &r, &hot, &inject, 2, 0);
    let c = db.zpage_counts();
    assert!(
        (1..=10).contains(&c.footprint_pages),
        "{what}: ten keys touch at most ten pages: {c:?}"
    );
    // No partition is held raw, so what the bound counts whole is the
    // stride partitions' hash and records, every byte of both.
    assert_eq!(c.hot_raw_now, 0, "{what}: {c:?}");
    let stride_foot = db.zpage_stride_foot();
    assert!(
        stride_foot * 4 >= c.model_record_bytes,
        "{what}: the stride partitions a third of the store: {c:?}"
    );
    assert_eq!(
        c.footprint_held, stride_foot,
        "{what}: the stride partitions' hash and records counted whole: {c:?}"
    );
    assert!(
        c.footprint_bytes > c.footprint_held,
        "{what}: and the touched block pages' share beside them: {c:?}"
    );
    check(&r, &model, &keys, what);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The words kept for stride files left on disk (`Shared::z_left_seals`)
/// are held to the live partitions' names once they outgrow them: a word
/// whose partition a merge retired before its attach is taken by no attach,
/// and the record would grow by one for every such file for the store's
/// life. Words under names no live partition has, more than the bound's
/// share of the live, are dropped at the next look that takes the
/// finishes' codings (`Maint::z_take_finish_codings`), and the live
/// partitions' are kept: every partition's stride file built ahead under
/// the selector's line, read back from the device and its word kept, the
/// dead words planted beside them, and the store driven to COMPACT -- the
/// first attach's look prunes, every attach takes its partition's word and
/// installs its file trusted, and no word is left. A prune that dropped
/// every word would leave each file to be checked page by page.
#[cfg(target_os = "linux")]
#[test]
fn the_words_kept_for_stride_files_are_held_to_the_live_partitions() {
    let what = "the left words pruned";
    let (dir, db, model, inject, raw) = land_store_loaded(
        "auto-left-seals",
        50,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.partition_bytes = Some(160 << 10);
            o.zpages_land_cold_past = false;
            one_build_ahead_in_one_file(o);
        },
        |db| numbered_load(db, 20_000, 100, 0x5EA1),
    );
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until_built(&db, |c| c.prebuilt >= c.partitions),
        "{what}: built ahead: {:?}",
        db.zpage_counts()
    );
    let n = db.zpage_counts().partitions as usize;
    assert!(n >= 4, "{what}");
    assert_eq!(
        (db.zpage_left_seals_held(), db.zpage_left_seals()),
        (n, n),
        "{what}: a word for each live partition's file"
    );
    let dead: Vec<String> = (0..4 * n.max(8) + 8)
        .map(|i| format!("zpg-dead-{i:04}.zpg"))
        .collect();
    db.zpage_leave_seals(&dead);
    assert_eq!(
        (db.zpage_left_seals_held(), db.zpage_left_seals()),
        (n + dead.len(), n),
        "{what}: words for no live partition beside the live"
    );
    inject.set_budget(1 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let r = db.reader().unwrap();
    let mut at = 0usize;
    assert!(
        drive_to(&db, &r, &keys, &inject, &mut at, 640, 1, 3, 400),
        "{what}: COMPACT: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until(&db, 400, |c| all_served(c) && c.form_files == n as u64),
        "{what}: every partition attached: {:?}",
        db.zpage_counts()
    );
    assert_eq!(
        db.zpage_left_seals_held(),
        0,
        "{what}: the dead words dropped, the live taken by their attaches"
    );
    check(&r, &model, &keys, what);
    drop(r);
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.stride_files,
            c.stride_page_checks,
            c.verified_pages,
            c.fallbacks
        ),
        (n as u64, 0, c.pages, 0),
        "{what}: every file installed trusted, its word kept through the prune: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stride file built ahead at landing is on no record of the block
/// body's two codings (`Maint::z_ahead_coding`): the record took the plan's
/// coding before the body was known, and a build that made a stride file
/// takes it out. Where the sampler's pick is then the raw tails, the buy
/// attaches every stride file as it lies -- nothing given back, nothing
/// built again -- where on the plan's record each was given back as a file
/// in the refused coding and built again into the same bytes.
#[cfg(target_os = "linux")]
#[test]
fn a_stride_file_built_ahead_is_not_given_back_when_the_pick_moves() {
    let what = "a stride file built ahead, the pick the raw tails";
    let (dir, db, model, inject, raw) = land_store_loaded(
        "auto-land-stride-pick",
        50,
        |o| {
            o.zpages_stride = ZStride::Forced;
            o.partition_bytes = Some(160 << 10);
            o.zpages_build_eager = true;
        },
        |db| numbered_load(db, 20_000, 100, 0x91C),
    );
    inject.set_budget(raw * 3 / 2);
    assert!(
        tick_until_built(&db, |c| c.prebuilt >= c.partitions),
        "{what}: built ahead: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    let n = c.partitions;
    assert!(n >= 4, "{what}: {c:?}");
    assert_eq!(
        (c.stride_builds, c.builds_raw_tails, c.phase),
        (n, 0, 0),
        "{what}: every partition's stride file built ahead, FITS: {c:?}"
    );
    let mut seen = 0usize;
    db.scan(b"", 10, kv(&mut |_, _| seen += 1)).unwrap();
    assert_eq!(seen, 10);
    inject.set_budget(64 << 20);
    inject.set_refault_rate(1_000_000.0);
    inject.set_fault_cost(FAULT_1MS);
    assert!(
        tick_until(&db, 400, |c| c.sel_installs >= 1),
        "{what}: bought and installed: {:?}",
        db.zpage_counts()
    );
    assert!(
        tick_until(&db, 400, all_served),
        "{what}: every partition attached: {:?}",
        db.zpage_counts()
    );
    let c = db.zpage_counts();
    assert!(
        c.coding_picks_raw >= 1,
        "{what}: the raw tails picked: {c:?}"
    );
    assert_eq!(
        (
            c.ahead_recoded,
            c.build_starts,
            c.stride_builds,
            c.stride_files
        ),
        (0, n, n, n),
        "{what}: each stride file attached as built ahead, none given back: {c:?}"
    );
    assert_eq!(
        form_files(&dir).len() as u64,
        n,
        "{what}: one form file each"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let some: Vec<Vec<u8>> = keys.iter().step_by(97).cloned().collect();
    let r = db.reader().unwrap();
    check(&r, &model, &some, what);
    drop(r);
    assert!(
        db.zpage_counts().stride_reads > 0,
        "{what}: through the files"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Bytes of a stride file, one at a time in a copy, its value pages, its
/// row and its trailer: a flip the attach reads -- a sampled page, the row,
/// the trailer -- is a refusal and the partition is read raw; a flip in any
/// other value page is met at the page's first touch, which falls back,
/// marks the page bad and takes the file out of service, so that a read of
/// a key on another page, an intact one, is the raw form's after it. Every
/// read answers as the model does.
#[test]
fn a_flipped_byte_in_a_stride_file_is_never_an_answer() {
    let (dir, model, keys) = stride_partition("stride-flips-src", 3000, 0x5F11);
    let file = form_files(&dir).remove(0);
    let good = common::store_file(&file);
    let (_, v) = stride_of(&file);
    let (samples, clear) = stride_samples(v);
    let work = scratch("stride-flips-work");
    copy_dir(&dir, &work);
    let target = form_files(&work).remove(0);
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&target)
        .unwrap();
    use std::os::unix::fs::FileExt;
    let (mut refused, mut fell_back) = (0, 0);
    for at in (0..good.len()).step_by(997) {
        let p = at / ZPAGE;
        f.write_at(&[good[at] ^ 0x40], at as u64).unwrap();
        let db = Db::open(&work, stride_forced(|o| o.zpages_eager = false)).unwrap();
        let probe = if p < v {
            keys_on_page(p, &keys)
        } else {
            keys.iter().step_by(97).cloned().collect()
        };
        if (at / 997) % 2 == 1 {
            check_counts_first(&db, &model, &probe, &format!("byte {at}"));
        } else {
            check(&db, &model, &probe, &format!("byte {at}"));
        }
        let c = db.zpage_counts();
        if p >= v || samples.contains(&p) {
            assert_eq!(
                (c.rejected_damage, c.form_files, c.reads),
                (1, 0, 0),
                "byte {at}: {c:?}"
            );
            refused += 1;
        } else if clear(p) && at < keys.len() * 100 {
            assert_eq!(
                (
                    c.rejected_damage,
                    c.form_files,
                    c.fallbacks,
                    c.bad_pages,
                    c.damaged
                ),
                (0, 1, 1, 1, 1),
                "byte {at}: {c:?}"
            );
            // A key on the first page, which the flip left intact: the file
            // is out of service, and the read is the raw form's.
            let before = db.zpage_counts();
            check(&db, &model, &keys[..1], &format!("byte {at}, another page"));
            let c = db.zpage_counts();
            assert_eq!(
                (c.reads - before.reads, c.rawserves - before.rawserves),
                (0, 2),
                "byte {at}: {c:?}"
            );
            fell_back += 1;
        }
        drop(db);
        f.write_at(&[good[at]], at as u64).unwrap();
    }
    assert!(refused > 3 && fell_back > 20, "{refused} {fell_back}");
    let db = Db::open(&work, stride_forced(|o| o.zpages_eager = false)).unwrap();
    check(&db, &model, &keys[..300], "restored");
    let c = db.zpage_counts();
    assert_eq!(
        (c.rejected_damage, c.fallbacks, c.rawserves, c.stride_files),
        (0, 0, 0, 1),
        "{c:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

/// A value page of a stride file that fails its check takes the file out of
/// service and the settle retires it and builds the partition's stride file
/// again, three times a segment; the fourth damage declines the partition
/// for the segment's life. With the trust in this process's builds off, so
/// that each rebuilt file's pages are checked at their first touch as one
/// found on disk is: a trusted file damaged in place after its build is
/// served as it reads, the trust's limit.
#[test]
fn a_damaged_stride_file_is_rebuilt_at_most_three_times_and_then_declined() {
    let (dir, model, keys) = stride_partition("stride-rebuild-src", 3000, 0x5EB1);
    let work = scratch("stride-rebuild-work");
    copy_dir(&dir, &work);
    let opts = || stride_forced(|o| o.zpages_stride_trust_built = false);
    let mut db = Db::open(&work, opts()).unwrap();
    let live = |dir: &Path| {
        form_files(dir)
            .into_iter()
            .filter(|p| !p.to_string_lossy().contains("dead"))
            .collect::<Vec<_>>()
    };
    let (_, v) = stride_of(&live(&work)[0]);
    let (_, clear) = stride_samples(v);
    // Pages two apart and more: a read of a page's keys verifies the page
    // before it and the one after where a slot straddles, and a page this
    // process has verified is not checked again, a flip under it after the
    // fact served as it reads, as the block form's verified pages are.
    let mut pages: Vec<usize> = Vec::new();
    for p in (0..v).filter(|&p| clear(p)) {
        if pages.last().is_none_or(|&q| p >= q + 3) {
            pages.push(p);
        }
    }
    pages.truncate(4);
    assert_eq!(pages.len(), 4, "{v} pages");
    for (round, &p) in (1..=4u64).zip(&pages) {
        let file = live(&work).remove(0);
        {
            use std::os::unix::fs::FileExt;
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&file)
                .unwrap();
            let at = (p * ZPAGE + 50) as u64;
            let mut b = [0u8; 1];
            f.read_exact_at(&mut b, at).unwrap();
            f.write_at(&[b[0] ^ 0x40], at).unwrap();
        }
        let probe = keys_on_page(p, &keys);
        let before = db.zpage_counts();
        check(&db, &model, &probe, &format!("round {round}, damaged"));
        let c = db.zpage_counts();
        assert_eq!(
            (c.fallbacks - before.fallbacks, c.damaged, c.form_files),
            (1, 1, 1),
            "round {round}: {c:?}"
        );
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        if round <= 3 {
            assert_eq!(
                (
                    c.rebuilds,
                    c.damaged,
                    c.form_files,
                    c.stride_files,
                    c.declined_damage
                ),
                (round, 0, 1, 1, 0),
                "round {round}: {c:?}"
            );
            let before = db.zpage_counts();
            check(&db, &model, &probe, &format!("round {round}, rebuilt"));
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.fallbacks - before.fallbacks,
                    c.rawserves - before.rawserves
                ),
                (0, 0),
                "round {round}: served from the new file: {c:?}"
            );
            assert!(c.stride_reads > before.stride_reads, "{c:?}");
        } else {
            assert_eq!(
                (c.rebuilds, c.damaged, c.form_files, c.declined_damage),
                (3, 0, 0, 1),
                "round {round}: {c:?}"
            );
            assert!(live(&work).is_empty());
            let before = db.zpage_counts();
            check(&db, &model, &probe, "declined");
            let c = db.zpage_counts();
            assert_eq!(
                c.rawserves - before.rawserves,
                2 * probe.len() as u64,
                "{c:?}"
            );
        }
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

/// The windows of a stride file's life a crash can fall in, built on disk
/// from a store that has its stride file, and opened under the stride form
/// and without it: a build's temp name alone, a torn trailer, a torn row, a
/// zeroed value page, and a rebuild's temp name beside the intact file it
/// was to replace -- a build over a refused file, or after its cell was
/// retired. What the open finds is counted, every read answers
/// as the model does, and a settle leaves one form file under the live name
/// and nothing else of the form's -- the stride file where the store takes
/// the form, and where it does not, the stride file refused as another
/// engine's and the partition built again in the block coding.
#[test]
fn every_crash_window_of_a_stride_file_is_survived_at_open_with_the_form_or_without() {
    let (dir, model, keys) = stride_partition("stride-crash-src", 3000, 0x5C2A);
    let seg = partition_name(&dir);
    let (id, end) = fields_of(&seg);
    let live = format!("zpg-{id:08}-{end:016}.zpg");
    let (t, v) = stride_of(&dir.join(&live));
    let lay = t.layout().unwrap();
    let (_, clear) = stride_samples(v);
    let zeroed = (0..v).find(|&p| clear(p)).unwrap();
    let mut probe: Vec<Vec<u8>> = keys.iter().step_by(37).cloned().collect();
    probe.extend(keys_on_page(zeroed, &keys));
    use std::os::unix::fs::FileExt;
    let write_at = |d: &Path, bytes: &[u8], at: u64| {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join(&live))
            .unwrap();
        f.write_all_at(bytes, at).unwrap();
    };
    // Each case: the window's state, and what an open under the form and one
    // without it count: (swept, attached, rejected_damage, rejected_identity).
    type Make<'a> = Box<dyn Fn(&Path) + 'a>;
    type AtOpen = (u64, u64, u64, u64);
    let cases: Vec<(&str, Make, AtOpen, AtOpen)> = vec![
        (
            "a temp name and no final file",
            Box::new(|d: &Path| {
                std::fs::rename(d.join(&live), d.join(format!("{live}.tmp"))).unwrap();
            }),
            (1, 0, 0, 0),
            (1, 0, 0, 0),
        ),
        (
            "a torn trailer",
            Box::new(|d: &Path| write_at(d, &[0u8; ZTRAILER], lay.file_len - ZTRAILER as u64)),
            (0, 0, 1, 0),
            (0, 0, 1, 0),
        ),
        (
            "a torn row",
            Box::new(|d: &Path| write_at(d, &[0u8; ZPAGE], lay.res_off)),
            (0, 0, 1, 0),
            (0, 0, 0, 1),
        ),
        (
            "a zeroed value page",
            Box::new(|d: &Path| write_at(d, &[0u8; ZPAGE], (zeroed * ZPAGE) as u64)),
            (0, 1, 0, 0),
            (0, 0, 0, 1),
        ),
        (
            "a rebuild's temp name beside the intact file",
            Box::new(|d: &Path| {
                let half = std::fs::read(d.join(&live)).unwrap();
                std::fs::write(d.join(format!("{live}.tmp")), &half[..half.len() / 2]).unwrap();
            }),
            (1, 1, 0, 0),
            (1, 0, 0, 1),
        ),
    ];
    for (i, (name, make, with, without)) in cases.iter().enumerate() {
        for form in [ZStride::Forced, ZStride::Off] {
            let what = format!("{name}, {form:?}");
            let work = scratch(&format!("stride-crash-{i}-{form:?}"));
            copy_dir(&dir, &work);
            make(&work);
            let opts = || {
                forced(|o| {
                    o.zpages_stride = form;
                    o.zpages_eager = false;
                })
            };
            let mut db = Db::open(&work, opts()).unwrap();
            let c = db.zpage_counts();
            let want = if form == ZStride::Forced {
                with
            } else {
                without
            };
            assert_eq!(
                (c.swept, c.attached, c.rejected_damage, c.rejected_identity),
                *want,
                "{what}: at the open: {c:?}"
            );
            check(&db, &model, &probe, &what);
            let c = db.zpage_counts();
            if want.1 == 1 && *name == "a zeroed value page" {
                // The zeroed page is met at its first touch.
                assert_eq!(
                    (c.fallbacks, c.bad_pages, c.damaged),
                    (1, 1, 1),
                    "{what}: {c:?}"
                );
            } else if want.1 == 1 {
                // The intact file serves every read.
                assert_eq!(
                    (c.fallbacks, c.bad_pages, c.damaged),
                    (0, 0, 0),
                    "{what}: {c:?}"
                );
                assert!(c.stride_reads > 0, "{what}: {c:?}");
            } else {
                assert_eq!(c.reads + c.counts, 0, "{what}: {c:?}");
            }
            db.zpages_settle().unwrap();
            let c = db.zpage_counts();
            assert_eq!(
                (c.form_files, c.partitions, c.damaged, c.stride_files),
                (1, 1, 0, u64::from(form == ZStride::Forced)),
                "{what}: after the settle: {c:?}"
            );
            let files: Vec<String> = form_files(&work)
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            assert_eq!(files, vec![live.clone()], "{what}: after the settle");
            let bytes = std::fs::read(work.join(&live)).unwrap();
            let tail = &bytes[bytes.len() - ZTRAILER..];
            assert_eq!(
                StrideTrailer::decode(tail).is_ok(),
                form == ZStride::Forced,
                "{what}: the body under the name"
            );
            assert_eq!(
                Trailer::decode(tail).is_ok(),
                form == ZStride::Off,
                "{what}"
            );
            let before = db.zpage_counts();
            check(&db, &model, &probe, &format!("{what}, settled"));
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.rawserves - before.rawserves,
                    c.fallbacks - before.fallbacks
                ),
                (0, 0),
                "{what}: served from the form file after the settle: {c:?}"
            );
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&work);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first and the last key of every partition a stride file holds in
/// `dir`, rendered by each file's codec from its trailer.
fn stride_ends(dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; supdb::db::zpages::STRIDE_KEY_MAX];
    for f in form_files(dir) {
        let bytes = common::store_file(&f);
        let Ok(t) = StrideTrailer::decode(&bytes[bytes.len() - ZTRAILER..]) else {
            continue;
        };
        let (base, n) = (t.codec.base(), t.seg.nkeys);
        out.push(t.codec.render(base, &mut buf).to_vec());
        out.push(t.codec.render(base + n - 1, &mut buf).to_vec());
    }
    out
}

/// A hundred random bytes, the width every numbered load here writes.
fn hundred(rng: &mut Rng) -> Vec<u8> {
    (0..100).map(|_| (rng.next() >> 24) as u8).collect()
}

/// The scans of stride partitions answer as the model does over every
/// window, with the unsealed keys laid over them dense -- updates of the
/// run's width, inserts between records, second values and deletes, in a
/// frozen table and the live one, and a run of fifty-six consecutive keys
/// put again across a block's edge -- and then over a piece the frozen
/// table lands as, with more writes over it. Windows begin at every key of
/// the dense run and a byte either side, at each partition's ends, at keys
/// a page apart and at the edges of the key space, and end after the counts
/// a block and a page make interesting; through the writer and a handle.
/// Where a cursor walks -- the block cache's reader, the covered walk
/// without the cache, and the merge path over the piece -- it walks the
/// stride partitions at its stride position, the values it hands over
/// counted. Nothing is decoded, no walk is the raw form's, and the raw
/// form is touched by none of it.
fn stride_windows(name: &str, cache: bool) {
    let counts = cfg!(debug_assertions);
    let dir = scratch(name);
    let mut db = Db::create(
        &dir,
        stride_forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.scan_block_cache = cache;
        }),
    )
    .unwrap();
    let mut model = numbered_load(&mut db, 5000, 100, 0x5717);
    db.zpages_settle().unwrap();
    db.settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.partitions >= 3 && c.stride_files == c.partitions,
        "{name}: every partition a run the form holds: {c:?}"
    );
    let ends = stride_ends(&dir);
    assert_eq!(ends.len() as u64, 2 * c.partitions, "{name}");
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    // The seal is held short of its landing until the piece phase: a piece
    // merged back into its partition drops the tombstones the windows are
    // held to counting.
    db.hold_seal_landing(true);
    let mut rng = Rng(0x57171);
    // A short scan first, so the tables stand before the writes and the
    // writes reach them through a settle.
    same_window(
        &scanned(&db, b"", 10),
        &window(&model, b"", 10),
        "before the writes",
    );
    let write = |db: &mut Db, model: &mut Model, rng: &mut Rng, n: usize| {
        for _ in 0..n {
            let k = keys[rng.below(keys.len())].clone();
            match rng.below(7) {
                0 => {
                    db.delete(&k);
                    model.insert(k, Vec::new());
                }
                1 => {
                    let new = [k.as_slice(), b"+"].concat();
                    let v = hundred(rng);
                    db.append(&new, &v);
                    model.entry(new).or_default().push(v);
                }
                2 => {
                    let v = hundred(rng);
                    db.append(&k, &v);
                    model.entry(k).or_default().push(v);
                }
                _ => {
                    let v = hundred(rng);
                    db.put(&k, &v);
                    model.insert(k, vec![v]);
                }
            }
        }
    };
    for round in 0..3 {
        write(&mut db, &mut model, &mut rng, 120);
        if round == 2 {
            for k in &keys[2020..2076] {
                let v = hundred(&mut rng);
                db.put(k, &v);
                model.insert(k.clone(), vec![v]);
            }
        }
        db.commit().unwrap();
        if round == 1 {
            db.seal().unwrap();
        }
    }
    assert_eq!(db.frozen_tables(), 1, "the seal is held, its table frozen");
    let mut starts: Vec<Vec<u8>> =
        vec![b"".to_vec(), b"a".to_vec(), b"zzz".to_vec(), vec![0xff; 8]];
    for k in keys[2016..2080].iter().chain(&ends) {
        starts.extend(around(k));
    }
    for k in keys.iter().step_by(397) {
        starts.extend(around(k));
    }
    let limits = [1usize, 2, 3, 5, 17, 56, 63, 64, 65, 114, usize::MAX];
    // Every window through the writer and a handle, and the values the
    // cursor's stride position handed over meanwhile.
    let windows = |db: &Db, model: &Model, what: &str| -> u64 {
        let latest = db.reader().unwrap();
        let w: &Reader = db;
        let before = db.zpage_counts();
        let touches = (db.raw_touches(), latest.raw_touches());
        for start in &starts {
            for &limit in &limits {
                let cap = limit.min(1500);
                let want = window(model, start, cap);
                let at = format!(
                    "{what}, from {:?} for {cap}",
                    String::from_utf8_lossy(start)
                );
                same_window(&scanned(w, start, cap), &want, &format!("writer, {at}"));
                same_window(
                    &scanned(&latest, start, cap),
                    &want,
                    &format!("handle, {at}"),
                );
            }
        }
        let c = db.zpage_counts();
        assert!(
            !counts || (db.raw_touches(), latest.raw_touches()) == touches,
            "{name}, {what}: the raw form touched"
        );
        assert_eq!(
            (c.fallbacks, c.damaged, c.bad_pages, c.scan_groups),
            (0, 0, 0, 0),
            "{name}, {what}: {c:?}"
        );
        assert_eq!(
            c.raw_scans, before.raw_scans,
            "{name}, {what}: no walk the raw form's: {c:?}"
        );
        c.stride_cursor_reads - before.stride_cursor_reads
    };
    let through = windows(&db, &model, "over a frozen table and the live one");
    assert!(
        through > 0,
        "{name}: {through} values through the cursor's stride position"
    );
    // The seal lands: a piece over the partitions, and more writes over it.
    db.hold_seal_landing(false);
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    assert!(
        db.levels().1 >= 1,
        "a piece landed and stays one: {:?}",
        db.levels()
    );
    write(&mut db, &mut model, &mut rng, 120);
    db.commit().unwrap();
    let through = windows(&db, &model, "over a piece");
    assert!(
        through > 0,
        "{name}: over a piece, {through} values through the cursor's stride position"
    );
    assert!(db.levels().1 >= 1, "the piece stood through the windows");
    let c = db.zpage_counts();
    assert_eq!(c.stride_files, c.partitions, "{name}: {c:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stride_scans_through_the_block_cursor_agree_with_the_model_over_every_window() {
    stride_windows("stride-windows-cursor", true);
}

#[test]
fn stride_scans_without_the_block_cache_agree_with_the_model_over_every_window() {
    stride_windows("stride-windows-nocache", false);
}

/// What a read of a stride partition touches of the raw form, counted at
/// the one door (`Seg::raw`, under debug assertions): nothing, for every
/// kind of read -- point reads and counts of the run's keys and of keys
/// beside them, scans from the partitions' ends and from keys a page apart
/// at limits a block and a page make interesting -- over every shape of
/// store: drained; with unsealed keys inside the windows, written after a
/// scan so that, with the block cache on, the commits file them into the
/// forms (the settles' resolves and the forms' patches, by the codec's
/// arithmetic), counted in a window of their own from before the first
/// write to the upkeep joined, since the upkeep thread files them before
/// any read begins (`settled_without_raw`); over a level-0 piece (the merge
/// path, or the block cache's builds over the piece's keys), its writes'
/// settles counted the same way; and after the piece merges, where the
/// partitions it made the form declines are block files. On the writer and
/// a handle. The control: under the raw gate the same reads touch the raw
/// form and the counter moves, so the zeros are the form's.
fn stride_raw_touches(name: &str, cache: bool) {
    if !cfg!(debug_assertions) {
        return;
    }
    let dir = scratch(name);
    let mut db = Db::create(
        &dir,
        stride_forced(|o| {
            o.partition_bytes = Some(160 << 10);
            o.inline_bytes = 1 << 16;
            o.scan_block_cache = cache;
        }),
    )
    .unwrap();
    let mut model = numbered_load(&mut db, 5000, 100, 0x7A15);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert!(
        c.partitions >= 3 && c.stride_files == c.partitions,
        "every partition a run the form holds: {c:?}"
    );
    let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut probes: Vec<Vec<u8>> = vec![b"".to_vec(), b"a".to_vec(), vec![0xff; 8]];
    for k in &stride_ends(&dir) {
        probes.extend(around(k));
    }
    // A hundred-byte slot a key: a page's keys are forty-one apart.
    for k in keys.iter().step_by(41) {
        probes.extend(around(k));
    }
    let limits = [1usize, 3, 57, 114, 1500];
    // Each reader's window held to no touch of the raw form -- through
    // `Seg::raw` or through a stride cursor's door (`Reader::raw_touches`
    // sums both) -- and to no read or walk that went to the raw form by
    // another way: a fallback, a read served raw for want of a file, a
    // partition walked raw. A stride cursor that fell at every placing
    // answered every key right through the raw form, so the answers say
    // nothing of which form gave them.
    let held = |db: &Db, model: &Model, what: &str| {
        let r = db.reader().unwrap();
        let w: &Reader = db;
        for who in [w, &r] {
            let before = who.raw_touches();
            let counted = db.zpage_counts();
            check(who, model, &keys, what);
            check(who, model, &probes, what);
            for start in &probes {
                for &limit in &limits {
                    let at = format!(
                        "{what}, from {:?} for {limit}",
                        String::from_utf8_lossy(start)
                    );
                    same_window(
                        &scanned(who, start, limit),
                        &window(model, start, limit),
                        &at,
                    );
                }
            }
            check_scan(who, model, what);
            assert_eq!(
                who.raw_touches(),
                before,
                "{name}, {what}: touches of the raw form"
            );
            let c = db.zpage_counts();
            assert_eq!(
                (
                    c.fallbacks,
                    c.rawserves,
                    c.raw_scans,
                    c.damaged,
                    c.bad_pages
                ),
                (
                    counted.fallbacks,
                    counted.rawserves,
                    counted.raw_scans,
                    0,
                    0
                ),
                "{name}, {what}: reads and walks gone to the raw form: {c:?}"
            );
        }
    };
    // Every landing in flight joined before a count begins: a landing's own
    // passes read the raw form on purpose.
    db.settle().unwrap();
    held(&db, &model, "drained");
    let mut rng = Rng(0x7A151);
    settled_without_raw(
        &mut db,
        cache,
        &format!("{name}, with unsealed keys"),
        |db| {
            for i in 0..300 {
                let k = keys[rng.below(keys.len())].clone();
                match i % 4 {
                    0 => {
                        let new = [k.as_slice(), b"+"].concat();
                        let v = hundred(&mut rng);
                        db.append(&new, &v);
                        model.entry(new).or_default().push(v);
                    }
                    1 => {
                        let v = hundred(&mut rng);
                        db.append(&k, &v);
                        model.entry(k).or_default().push(v);
                    }
                    2 => {
                        db.delete(&k);
                        model.insert(k, Vec::new());
                    }
                    _ => {
                        let v = hundred(&mut rng);
                        db.put(&k, &v);
                        model.insert(k, vec![v]);
                    }
                }
                if i % 50 == 49 {
                    db.commit().unwrap();
                }
            }
            db.commit().unwrap();
        },
    );
    assert_eq!(db.levels().1, 0, "{name}: no piece yet");
    held(&db, &model, "with unsealed keys");
    // The control: under the raw gate the reads are the raw form's, through
    // the door, and the counter moves.
    {
        let r = db.reader().unwrap();
        db.zgate_set(0);
        let before = r.raw_touches();
        check(&r, &model, &keys[..50], "under the raw gate");
        same_window(
            &scanned(&r, b"", 300),
            &window(&model, b"", 300),
            "under the raw gate",
        );
        assert!(
            r.raw_touches() > before,
            "{name}: under the raw gate the reads touched the raw form"
        );
        db.zgate_set(2);
    }
    // The same keys sealed into a piece: the merge path.
    db.seal().unwrap();
    db.zpages_settle().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 >= 1, "a piece landed: {:?}", db.levels());
    let c = db.zpage_counts();
    assert_eq!(
        c.stride_files, c.partitions,
        "{name}: beside the piece: {c:?}"
    );
    settled_without_raw(&mut db, cache, &format!("{name}, over a piece"), |db| {
        for i in 0..100 {
            let k = keys[rng.below(keys.len())].clone();
            let v = hundred(&mut rng);
            if i % 2 == 0 {
                db.append(&k, &v);
                model.entry(k).or_default().push(v);
            } else {
                db.put(&k, &v);
                model.insert(k, vec![v]);
            }
        }
        db.commit().unwrap();
    });
    held(&db, &model, "over a piece");
    let c = db.zpage_counts();
    assert!(
        c.stride_cursor_reads > 0 && c.stride_reads > 0,
        "{name}: the stride files read by key and through the cursor: {c:?}"
    );
    // The piece merged into its partitions.
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    db.settle().unwrap();
    model.retain(|_, v| !v.is_empty());
    let c = db.zpage_counts();
    assert_eq!(db.levels().1, 0, "merged: {:?}", db.levels());
    assert_eq!(c.form_files, c.partitions, "{c:?}");
    held(&db, &model, "after the merge");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The writes `write` makes and commits, over a stride-served store, held
/// to no touch of the raw form from before the first write to the upkeep
/// joined: the commits' own fills and the upkeep thread's passes, which
/// resolve each written key to its block by the codec's arithmetic and
/// patch it into the block's form through the form file, run inside this
/// window and in no window of `held`, whose reads come after them. Joined
/// by `settle`, which joins the upkeep first, with no seal in flight for it
/// to land (a landing's passes read the raw form on purpose), the store's
/// shape the same on either side; and with the block cache on, the
/// settles counted, so that the zero is of settles that ran.
fn settled_without_raw(db: &mut Db, cache: bool, what: &str, write: impl FnOnce(&mut Db)) {
    let shape = db.levels();
    let touches = db.raw_touches();
    let settled = db.settle_density();
    write(db);
    db.settle().unwrap();
    assert_eq!(db.levels(), shape, "{what}: nothing landed in the window");
    assert_eq!(
        db.raw_touches(),
        touches,
        "{what}: the settles' and the patches' touches of the raw form"
    );
    let after = db.settle_density();
    assert!(
        !cache || (after[0] > settled[0] && after[1] > settled[1]),
        "{what}: the settles filed the writes into the stride partitions' forms: {settled:?} -> {after:?}"
    );
}

#[test]
fn the_stride_form_touches_no_raw_page() {
    stride_raw_touches("stride-rawtouches", false);
}

#[test]
fn the_block_cache_over_the_stride_form_touches_no_raw_page() {
    stride_raw_touches("stride-rawtouches-cache", true);
}

/// A partition whose keys are a prefix and a big-endian number gets a
/// stride file whose codec is the big-endian kind, and a store of them
/// answers as a store without the form given the same operations, and as
/// the model: every point read and count of the run's keys and of keys
/// beside them -- a byte either side, a key a byte longer and one a byte
/// shorter, renderings below and past the runs -- and every window, from
/// the partitions' ends, from keys a page apart and from the edges of the
/// key space; drained, with unsealed keys inside the windows (updates of
/// the width, inserts between records, second values and deletes), and
/// over a piece; through the writer and a handle, with the block cache on
/// and off. The stride files served the point reads and the cursor's
/// walks.
#[test]
fn a_big_endian_keyed_partition_is_a_stride_file_and_agrees_with_the_raw_form_everywhere() {
    use supdb::db::zpages::KeyKind;
    let be = |i: u64| {
        [
            b"be".as_slice(),
            &(0x0102_0304_0506_0000u64 + i).to_be_bytes(),
        ]
        .concat()
    };
    const N: u64 = 4000;
    for cache in [false, true] {
        let (dz, dr) = (
            scratch(&format!("stride-be-{cache}-z")),
            scratch(&format!("stride-be-{cache}-raw")),
        );
        let opts = |on: bool| Options {
            zpages: if on { ZPages::Always } else { ZPages::Off },
            zpages_stride: if on { ZStride::Forced } else { ZStride::Off },
            zpages_min_bytes: 0,
            scan_block_cache: cache,
            partition_bytes: Some(160 << 10),
            inline_bytes: 1 << 16,
            ..Options::default()
        };
        let mut z = Db::create(&dz, opts(true)).unwrap();
        let mut raw = Db::create(&dr, opts(false)).unwrap();
        let mut model = Model::new();
        let mut rng = Rng(0xBE5);
        let keys: Vec<Vec<u8>> = (0..N).map(be).collect();
        for chunk in keys.chunks(500) {
            for k in chunk {
                let v = hundred(&mut rng);
                z.append(k, &v);
                raw.append(k, &v);
                model.insert(k.clone(), vec![v]);
            }
            z.commit().unwrap();
            raw.commit().unwrap();
        }
        for d in [&mut z, &mut raw] {
            d.flush().unwrap();
            d.settle().unwrap();
        }
        z.zpages_settle().unwrap();
        let c = z.zpage_counts();
        assert!(
            c.partitions >= 2 && c.stride_files == c.partitions,
            "cache {cache}: every partition a run the form holds: {c:?}"
        );
        for f in form_files(&dz) {
            let (t, _) = stride_of(&f);
            assert_eq!(t.codec.kind(), KeyKind::BigEndian, "{f:?}");
        }
        let mut probes: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"be".to_vec(),
            be(0)[..9].to_vec(),
            be(N + 5),
            be(u64::MAX - 0x0102_0304_0506_0000),
            vec![0xff; 12],
        ];
        for k in stride_ends(&dz) {
            probes.extend(around(&k));
        }
        for k in keys.iter().step_by(41) {
            probes.extend(around(k));
        }
        let limits = [1usize, 3, 40, 64, 65, 300, 5000];
        let agree = |z: &Db, raw: &Db, model: &Model, what: &str| {
            let (hz, hr) = (z.reader().unwrap(), raw.reader().unwrap());
            let (wz, wr): (&Reader, &Reader) = (z, raw);
            for (who, other, label) in [(wz, wr, "writer"), (&hz, &hr, "handle")] {
                let at = format!("cache {cache}, {what}, {label}");
                check(who, model, &keys, &at);
                check(who, model, &probes, &at);
                for k in &probes {
                    assert_eq!(read_vec(who, k), read_vec(other, k), "{at}: {k:?}");
                }
                for start in &probes {
                    for &limit in &limits {
                        let got = scanned(who, start, limit);
                        let w = format!("{at}, from {start:?} for {limit}");
                        same_window(&got, &scanned(other, start, limit), &w);
                        same_window(&got, &window(model, start, limit), &w);
                    }
                }
            }
        };
        agree(&z, &raw, &model, "drained");
        // A scan first, so the writes after it are settled into the block
        // cache's forms where it is on.
        let _ = scanned(&z, b"", 10);
        let _ = scanned(&raw, b"", 10);
        let writes = |z: &mut Db, raw: &mut Db, model: &mut Model, rng: &mut Rng| {
            for i in 0..240 {
                let k = keys[rng.below(keys.len())].clone();
                match i % 4 {
                    0 => {
                        let v = hundred(rng);
                        z.put(&k, &v);
                        raw.put(&k, &v);
                        model.insert(k, vec![v]);
                    }
                    1 => {
                        let new = [k.as_slice(), &[0u8]].concat();
                        let v = hundred(rng);
                        z.append(&new, &v);
                        raw.append(&new, &v);
                        model.entry(new).or_default().push(v);
                    }
                    2 => {
                        let v = hundred(rng);
                        z.append(&k, &v);
                        raw.append(&k, &v);
                        model.entry(k).or_default().push(v);
                    }
                    _ => {
                        z.delete(&k);
                        raw.delete(&k);
                        model.insert(k, Vec::new());
                    }
                }
            }
            z.commit().unwrap();
            raw.commit().unwrap();
        };
        writes(&mut z, &mut raw, &mut model, &mut rng);
        agree(&z, &raw, &model, "with unsealed keys");
        for d in [&mut z, &mut raw] {
            d.seal().unwrap();
            d.settle().unwrap();
        }
        z.zpages_settle().unwrap();
        assert!(z.levels().1 >= 1, "a piece landed: {:?}", z.levels());
        writes(&mut z, &mut raw, &mut model, &mut rng);
        agree(&z, &raw, &model, "over a piece");
        let c = z.zpage_counts();
        assert_eq!(c.stride_files, c.partitions, "cache {cache}: {c:?}");
        assert!(
            c.stride_reads > 0 && c.stride_cursor_reads > 0,
            "cache {cache}: the stride files read by key and through the cursor: {c:?}"
        );
        assert_eq!(
            (
                c.fallbacks,
                c.damaged,
                c.bad_pages,
                c.decodes,
                c.scan_groups
            ),
            (0, 0, 0, 0, 0),
            "cache {cache}: {c:?}"
        );
        z.close().unwrap();
        raw.close().unwrap();
        let _ = std::fs::remove_dir_all(&dz);
        let _ = std::fs::remove_dir_all(&dr);
    }
}

/// A scan through a form file that leaves service, by each of the two ways
/// the walk hands the rest to the raw form (`Reader::part_scan_z`), held by
/// the store's state rather than met when a schedule puts it there. One
/// page, not one the attach samples, is damaged in a copy. Through the
/// block cache (`Options::scan_block_cache`) the cache's walk is the form
/// file's, in service at its start: it meets the page, the form file
/// leaves service there, and the rest is walked raw, a fallback. Over the
/// bare partitions, with the page met first by a read, the form file is out
/// of service before the walk: the cursor's seek is refused and the
/// partition's walk is the raw form's from its first record. Every scan
/// answers as the model does, and the walks are counted raw.
#[test]
fn a_scan_through_a_form_file_that_leaves_service_is_walked_raw_from_where_it_stopped() {
    let (dir, model, keys) = one_partition("scan-leaves-src", 4500, 0x5CA7);
    let file = form_files(&dir).remove(0);
    let good = common::store_file(&file);
    let t = Trailer::decode(&good[good.len() - ZTRAILER..]).unwrap();
    let pages = t.n_pages as usize;
    let sampled = supdb::db::zpage_samples(pages);
    let p = (pages / 2..pages)
        .find(|p| !sampled.contains(p))
        .expect("a page the attach does not sample");
    assert!(p > 0, "premise: the walk crosses sound pages before it");
    let want: Vec<(Vec<u8>, Vec<u8>)> = model
        .iter()
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .collect();
    let scan_all = |db: &Db, what: &str| {
        let mut got = Vec::new();
        db.scan(
            b"",
            keys.len() + 1,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        assert!(got == want, "{what}: the scan answers as the model does");
    };
    for cache in [true, false] {
        let work = scratch(&format!("scan-leaves-{cache}"));
        copy_dir(&dir, &work);
        let target = form_files(&work).remove(0);
        {
            use std::os::unix::fs::FileExt;
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .unwrap();
            let at = p * ZPAGE + 100;
            f.write_at(&[good[at] ^ 0x40], at as u64).unwrap();
        }
        let db = Db::open(
            &work,
            forced_files(|o| {
                o.zpages_eager = false;
                o.zpages_stride = supdb::ZStride::Off;
                o.scan_block_cache = cache;
            }),
        )
        .unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (c.form_files, c.rejected_damage, c.damaged),
            (1, 0, 0),
            "cache {cache}: premise: the form file attached, in service: {c:?}"
        );
        if !cache {
            // The page met by a read first: out of service before the walk.
            let probe = keys_of_page(&target, p, &keys);
            check(&db, &model, &probe, "the read that meets the page");
            let c = db.zpage_counts();
            assert_eq!(
                (c.fallbacks, c.damaged),
                (1, 1),
                "premise: the read took the form file out of service: {c:?}"
            );
        }
        let before = db.zpage_counts();
        scan_all(&db, &format!("cache {cache}"));
        let after = db.zpage_counts();
        assert_eq!(after.damaged, 1, "cache {cache}: {after:?}");
        assert!(
            after.raw_scans > before.raw_scans,
            "cache {cache}: the walk counted raw: {before:?} {after:?}"
        );
        if cache {
            assert_eq!(
                (before.fallbacks, after.fallbacks),
                (0, 1),
                "the walk met the page and fell back: {after:?}"
            );
        } else {
            assert_eq!(
                after.fallbacks, before.fallbacks,
                "out of service before the walk, no check failed in it: {after:?}"
            );
            assert_eq!(
                after.scans, before.scans,
                "no walk served by the form file: {after:?}"
            );
        }
        // And again, the form file out of service from the start.
        scan_all(&db, &format!("cache {cache}, again"));
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&work);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key in the range of a fence entry no page holds that is not the
/// entry's record is absent, answered from the fence (`ZFile::locate`):
/// held here with the point filter off, where with it on the filter
/// answers such a key first and the fence is asked only on the filter's
/// false positive, which the keys and the filter's hash decide. With the
/// fence's answer taken out, the read goes to the raw form, which the
/// count of reads served raw for their entry says.
#[test]
fn a_key_beside_a_record_no_page_holds_is_absent_by_the_fence() {
    let dir = scratch("nopage-fence");
    let mut db = Db::create(
        &dir,
        forced(|o| {
            o.inline_bytes = 1 << 17;
            o.zpages_point_filter = false;
            o.zpages_stride = supdb::ZStride::Off;
        }),
    )
    .unwrap();
    let mut model = Model::new();
    let mut rng = Rng(0x0A9F);
    for i in 0..3000 {
        let (k, v) = (spaced_key(i), suite_value(&mut rng));
        db.append(&k, &v);
        model.entry(k).or_default().push(v);
    }
    let big = b"o-seventy-thousand".to_vec();
    db.append(&big, &vec![b'o'; 70_000]);
    model
        .entry(big.clone())
        .or_default()
        .push(vec![b'o'; 70_000]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.partitions, c.form_files, c.build_nopage),
        (1, 1, 1),
        "premise: one record no page holds: {c:?}"
    );
    let probes = vec![[&big[..], &[0u8]].concat(), [&big[..], &[0xffu8]].concat()];
    let before = db.zpage_counts();
    check(&db, &model, &probes, "keys beside the record no page holds");
    let c = db.zpage_counts();
    assert_eq!(
        (c.nopage_reads, c.decodes, c.rawserves, c.fallbacks),
        (
            before.nopage_reads,
            before.decodes,
            before.rawserves,
            before.fallbacks
        ),
        "answered from the fence, nothing decoded and nothing read raw: {c:?}"
    );
    assert!(
        c.reads + c.counts >= before.reads + before.counts + 4,
        "each read and count served: {c:?}"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
