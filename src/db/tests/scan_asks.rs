use super::*;
use std::ops::Range;
use std::sync::Arc;

/// The keys loaded, in partitions of some hundreds of pages each: three asks
/// of a scan's or more.
const KEYS: usize = 40_000;

/// A store whose every scan asks for its pages, its partitions with the
/// loaded keys each holds, and whether the keys' numbers are a whole run or
/// lie apart (a sparse stride form, of which the pages looked at here are
/// the values').
struct Watched {
    db: Db,
    dir: std::path::PathBuf,
    parts: Vec<(Arc<Seg>, Range<usize>)>,
    apart: bool,
    name: String,
}

/// What a scan's asks came to: how many it made, and whether it made one
/// between its seek and its walk.
#[derive(Default)]
struct Made {
    what: String,
    /// The unsealed keys lie thick over the store: a scan goes past pages it
    /// asked for with no read of them, comes to a last page that it wants
    /// alone, which it asks for by its read, and has blocks copied, each read
    /// whole, with what lies past the scan's own ends not asked for.
    thick: bool,
    asks: usize,
    seconds: usize,
}

impl Watched {
    fn key(&self, i: usize) -> Vec<u8> {
        let n = if self.apart { 3 * i + i % 2 } else { i };
        format!("k{n:07}").into_bytes()
    }

    /// The loaded key `k` is, or lies after.
    fn number(&self, k: &[u8]) -> usize {
        let n: usize = std::str::from_utf8(&k[1..8]).unwrap().parse().unwrap();
        if self.apart {
            n / 3
        } else {
            n
        }
    }

    fn value(i: usize, round: usize) -> Vec<u8> {
        let mut x = (i * 31 + round + 1) as u64;
        (0..100)
            .map(|b| {
                x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(23) ^ b;
                if b < 60 {
                    x as u8
                } else {
                    b'v'
                }
            })
            .collect()
    }

    /// `db` with `load` run over it and its partitions' form files built, in
    /// the form `opts` names.
    fn new(name: String, opts: Options, apart: bool, load: impl FnOnce(&mut Watched)) -> Watched {
        let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stride = opts.zpages_stride;
        let opts = Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            // A page a scan crosses is read by it, whatever its handle
            // decoded before.
            zpages_memo: false,
            // No thread beside the scans reads the pages, or forms a block
            // they come to.
            scan_cache_ahead: false,
            upkeep: Upkeep::Inline,
            partition_bytes: Some(3_400_000),
            zpages_stride_sparse: apart,
            zpages_stride_sparse_waits: false,
            ..opts
        };
        let mut w = Watched {
            db: Db::create(&dir, opts).unwrap(),
            dir,
            parts: Vec::new(),
            apart,
            name,
        };
        load(&mut w);
        w.db.settle().unwrap();
        w.db.zpages_settle().unwrap();
        // From here on no merge lands: the scans would plan one over the
        // pieces they meet, and its partitions be other files.
        w.db.hold_merge_start(true);
        w.parts = w.partitions();
        let c = w.db.zpage_counts();
        let strides = if stride == ZStride::Off {
            0
        } else {
            c.form_files
        };
        assert_eq!(c.stride_files, strides, "{}: {c:?}", w.name);
        assert_eq!(c.stride_sparse_builds > 0, apart, "{}: {c:?}", w.name);
        w
    }

    /// The store closed and gone.
    fn close(self) {
        self.db.hold_merge_start(false);
        self.db.close().unwrap();
        std::fs::remove_dir_all(&self.dir).unwrap();
    }

    /// The loaded keys, in order.
    fn load(&mut self) {
        for i in 0..KEYS {
            self.db.append(&self.key(i), &Watched::value(i, 0));
            if i % 1_000 == 999 {
                self.db.commit().unwrap();
            }
        }
    }

    /// Writes over the loaded keys, one or two in a block at most, so that
    /// none is held as a copy and most blocks have none.
    fn write_over(&mut self, round: usize) {
        for i in (round * 17..KEYS).step_by(211) {
            self.db.put(&self.key(i), &Watched::value(i, round));
        }
        for i in (round * 23 + 5..KEYS).step_by(307) {
            let between = [&self.key(i)[..], b"+"].concat();
            self.db.put(&between, &Watched::value(i, round));
        }
        for i in (round * 29 + 9..KEYS).step_by(503) {
            self.db.delete(&self.key(i));
        }
        self.db.commit().unwrap();
    }

    /// Writes over the first partition's keys in the ways that take a walk
    /// past a page with nothing handed over from it, or up to its end and no
    /// further: a thousand keys side by side deleted, and beyond them the last
    /// key to end on each ninth page put, which it returns the numbers of.
    fn write_edges(&mut self) -> Vec<usize> {
        for i in 5_100..6_100 {
            self.db.delete(&self.key(i));
        }
        let z = self.parts[0].0.z.get().unwrap();
        let on = |i: usize| z.pages_of(i..i + 1);
        let ends: Vec<usize> = (6_200..self.parts[0].1.end - 1)
            .filter(|&i| on(i).end < on(i + 1).end && on(i).end % 9 == 0)
            .collect();
        assert!(ends.len() > 10, "{}: {ends:?}", self.name);
        for &i in &ends {
            self.db.put(&self.key(i), &Watched::value(i, 40));
        }
        self.db.commit().unwrap();
        ends
    }

    /// Writes over the first partition's keys so that every third block is
    /// held as a copy once it has a form: twenty keys side by side in the
    /// middle of each, which leaves a key to read on each of its pages.
    fn write_dense(&mut self) {
        for i in
            (0..self.parts[0].1.end).filter(|i| i / 64 % 3 == 1 && (22..42).contains(&(i % 64)))
        {
            self.db.put(&self.key(i), &Watched::value(i, 50));
        }
        self.db.commit().unwrap();
    }

    /// A handle whose table of the first partition's blocks is made, by a scan
    /// of its last key, and that has formed none of the others.
    fn fresh(&self) -> Reader {
        let r = self.db.reader().unwrap();
        let last = self.key(self.parts[0].1.end - 1);
        r.scan(&last, 1, |_: &[u8], _: &[u8]| {}).unwrap();
        r
    }

    /// The partitions as they stand, each with its form file and the numbers
    /// of the loaded keys it holds.
    fn partitions(&self) -> Vec<(Arc<Seg>, Range<usize>)> {
        let _op = self.db.op();
        let mut at = 0;
        let parts = self.db.r.segs().iter().filter(|s| s.level > 0);
        let parts: Vec<_> = parts
            .map(|s| {
                assert!(s.z.get().is_some(), "{}: a form file each", self.name);
                at += s.blob.keys();
                (s.clone(), at - s.blob.keys()..at)
            })
            .collect();
        assert_eq!(at, KEYS, "{}: the loaded keys", self.name);
        parts
    }

    /// Seals what is unsealed, which lands beside the partitions.
    fn seal_beside(&mut self) {
        self.db.seal().unwrap();
        crate::bytes::wait_for("the seal's landing", || self.db.frozen_tables() == 0);
    }

    /// One scan of `limit` keys by `r` from `from`, at or after which the
    /// loaded key numbered `first` comes first, held to what it read.
    fn scan(&self, r: &Reader, (from, first): (&[u8], usize), limit: usize, made: &mut Made) {
        let what = format!("{}: {}: {limit} keys from {first}", self.name, made.what);
        for (s, _) in &self.parts {
            s.z.get().unwrap().unread();
        }
        zfile::ASKED.take();
        let (mut last, mut between) = (Vec::new(), 0usize);
        let n = r
            .scan(from, limit, |k: &[u8], _: &[u8]| {
                between += usize::from(k.len() > 8);
                last.clear();
                last.extend_from_slice(k);
            })
            .unwrap();
        let asked = zfile::ASKED.take();
        let end = if n < limit {
            KEYS
        } else {
            self.number(&last) + 1
        };
        for (s, held) in &self.parts {
            let z = s.z.get().unwrap();
            let ranks = first.max(held.start) - held.start.min(first.max(held.start))
                ..end.clamp(held.start, held.end) - held.start;
            let wanted = z.pages_of(ranks.clone());
            let mut to = 0;
            let mut before = 0;
            let mut all: Vec<usize> = Vec::new();
            for (_, pages, read) in asked.iter().filter(|(at, ..)| *at == z.addr()) {
                assert!(
                    pages.start >= to && !pages.is_empty() && pages.len() <= 128,
                    "{what}: {pages:?} asked for after what ends at {to}"
                );
                assert!(
                    !read.iter().any(|p| pages.contains(p)),
                    "{what}: {pages:?} asked for with {read:?} read"
                );
                // The next pages while 64 are still ahead of the walk, and
                // sooner by a block's at most, which lies in three.
                let last = read.last().map_or(0, |p| p + 1);
                let ahead = pages.start - last.min(pages.start);
                if before == 128 && limit == usize::MAX {
                    assert!(
                        ahead >= 64 && (made.thick || ahead <= 67),
                        "{what}: {pages:?} asked for with {ahead} still to read"
                    );
                }
                made.asks += 1;
                made.seconds += usize::from(read.len() == 1 && all.len() < 128);
                before = pages.len();
                to = pages.end;
                all.extend(pages.clone());
            }
            // One page of the system's at most, which it began on; and of a
            // thick store those of the blocks its first and last keys are in.
            let read = z.pages_read();
            let unasked: Vec<usize> = read.iter().copied().filter(|p| !all.contains(p)).collect();
            let unit = crate::bytes::os_page_size();
            let block = |rank: usize| rank / 64 * 64..((rank / 64 + 1) * 64).min(held.len());
            let of_an_end = |p: &usize| {
                let ends = [ranks.start, ranks.end - 1];
                made.thick && ends.iter().any(|&r| z.pages_of(block(r)).contains(p))
            };
            assert!(
                unasked.is_empty()
                    || zfile::system_pages(&(read[0]..unasked[unasked.len() - 1] + 1), unit) == 1
                    || unasked.iter().all(of_an_end),
                "{what}: {unasked:?} of {read:?} read and not asked for, of {all:?}"
            );
            // What it asked for and did not come to: what lies past its last
            // key in the pages its first key's place was guessed by, of a
            // block form file, and what the unsealed keys stood in for.
            let over = all.iter().filter(|p| !wanted.contains(p)).count();
            let spare = usize::from(!z.is_stride()) + between.div_ceil(30);
            assert!(
                over <= spare,
                "{what}: {all:?} asked for, {wanted:?} wanted"
            );
            if limit == usize::MAX && ranks.start == 0 {
                assert_eq!(
                    all.len(),
                    wanted.len(),
                    "{what}: a whole partition asked for"
                );
            }
        }
    }

    /// Scans of every length from every place in a page, by the writer's
    /// handle and a reader's, each after one of the whole store that leaves
    /// the blocks' forms built.
    fn watch(&self, what: &str) {
        let watched = |now: &[(Arc<Seg>, Range<usize>)]| {
            let same = |(a, b): (&(Arc<Seg>, _), &(Arc<Seg>, _))| Arc::ptr_eq(&a.0, &b.0);
            now.len() == self.parts.len() && now.iter().zip(&self.parts).all(same)
        };
        let reader = self.db.reader().unwrap();
        for (r, who) in [(&*self.db, "the writer's"), (&reader, "a reader's")] {
            let mut made = Made {
                what: format!("{what}, {who} handle"),
                ..Made::default()
            };
            r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
            let edge = self.parts[0].1.end;
            for at in (700..790).chain(edge - 3..edge + 3).chain(KEYS - 3..KEYS) {
                for limit in [1, 2, 5, 20, 90, 700] {
                    self.scan(r, (&self.key(at), at), limit, &mut made);
                }
                let after = [&self.key(at)[..], b"!"].concat();
                self.scan(r, (&after, at + 1), 30, &mut made);
            }
            for at in [1, 5_003, edge - 3_000, edge - 70, edge + 9_001] {
                for limit in [7_000, 12_000, usize::MAX] {
                    self.scan(r, (&self.key(at), at), limit, &mut made);
                }
            }
            self.scan(r, (b"", 0), usize::MAX, &mut made);
            // A whole stride run's first ask is exact, and a sparse one's is
            // made once its seek is, which reads no page of values.
            let exact = self.db.zpage_counts().stride_files > 0;
            assert!(watched(&self.partitions()), "{}: the files read", self.name);
            assert!(
                made.asks > 300 && (made.seconds == 0) == exact,
                "{}, {what}, {who}: {} asks, {} after a seek",
                self.name,
                made.asks,
                made.seconds
            );
        }
    }
}

/// The stores the asks are watched in, by the form their partitions' files
/// take -- the block form, a whole stride run and a sparse one -- with the
/// block cache and without it: each scan of theirs asks, whatever its handle
/// would find of its pages.
fn stores(name: &str) -> Vec<(String, Options, bool)> {
    let forms = [
        (ZStride::Off, false),
        (ZStride::Forced, false),
        (ZStride::Forced, true),
    ];
    let mut stores = Vec::new();
    for (stride, apart) in forms {
        for cache in [true, false] {
            let opts = Options {
                zpages_scan_prefetch: true,
                zpages_stride: stride,
                scan_block_cache: cache,
                ..Options::default()
            };
            stores.push((format!("{name}-{stride:?}-{apart}-{cache}"), opts, apart));
        }
    }
    stores
}

/// A scan asks for every page it reads before it reads it, once each and in
/// their order, and for next to none that it does not come to, on every path
/// a scan takes through a form file: the walk of a partition with nothing
/// over it, the blocks' with unsealed keys over them and then a piece to a
/// partition, and without the block cache the cursor's walk and the merged
/// one.
#[test]
fn every_path_of_a_scan_asks_for_its_pages_before_it_reads_them() {
    for (name, opts, apart) in stores("scan-asks") {
        let opts = Options {
            l0_trigger: 8,
            ..opts
        };
        let mut w = Watched::new(name, opts, apart, |w| {
            w.load();
            w.db.flush().unwrap();
        });
        assert!(w.parts.len() >= 2, "{}: partitions", w.name);
        w.watch("clean");
        w.db.hold_seal_landing(true);
        w.write_over(1);
        w.db.seal().unwrap();
        w.write_over(2);
        assert_eq!(w.db.frozen_tables(), 1);
        w.watch("unsealed keys");
        w.db.hold_seal_landing(false);
        w.seal_beside();
        let pieces = w.db.levels().1;
        assert!(pieces >= w.parts.len() && w.db.pieces_aligned(), "{pieces}");
        w.watch("a piece to a partition");
        w.close();
    }
}

/// And where the walk comes to a page and hands nothing over from it, or
/// hands over all it wants at a page's end: over a thousand deleted keys a
/// scan of more than a page asks for each before it steps onto it, past what
/// it wanted when it began, and at a last key that an unsealed one stands in
/// for it opens no page behind it.
#[test]
fn a_scan_asks_past_deleted_keys_and_opens_no_page_past_its_last() {
    for (name, opts, apart) in stores("scan-asks-edges") {
        let mut w = Watched::new(name, opts, apart, |w| {
            w.load();
            w.db.flush().unwrap();
        });
        let ends = w.write_edges();
        w.db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
        let mut past = Made {
            what: "past deleted keys".to_string(),
            thick: true,
            ..Made::default()
        };
        for limit in [100, 300, 3_000, usize::MAX] {
            for at in [4_000, 5_000, 5_099, 5_100, 5_101, 5_700, 6_099] {
                w.scan(&w.db, (&w.key(at), at), limit, &mut past);
            }
        }
        let mut to_its_end = Made {
            what: "to a page's last key".to_string(),
            ..Made::default()
        };
        for &end in &ends {
            for limit in [1, 2, 39, 120, 700] {
                let at = end + 1 - limit;
                if at >= 6_100 {
                    w.scan(&w.db, (&w.key(at), at), limit, &mut to_its_end);
                }
            }
        }
        let asks = [past.asks, to_its_end.asks];
        assert!(asks.iter().all(|&n| n > 40), "{}: {asks:?} asks", w.name);
        w.close();
    }
}

/// A block's build asks for its block's pages itself, once and before it
/// reads one, where no scan is behind it: a copy's, out of the partition and
/// the overlay as out of a sparse form. A sparse form's reads no page but its
/// keys' own and asks for none, and a build inside a scan leaves the asks to
/// the scan, which are then one to a page like any scan's.
#[test]
fn a_build_asks_for_its_block_where_no_scan_has() {
    for (name, opts, apart) in stores("scan-asks-builds") {
        if !opts.scan_block_cache {
            continue;
        }
        // Each handle forms the blocks it comes to itself, and a table's seal
        // puts it in order with no scan before it.
        let opts = Options {
            commit_forms: false,
            seal_snapshot_far: true,
            ..opts
        };
        let mut w = Watched::new(name, opts, apart, |w| {
            w.load();
            w.db.flush().unwrap();
        });
        w.write_dense();
        w.write_over(1);
        {
            let r = w.db.reader().unwrap();
            let _op = r.enter();
            let seg = &w.parts[0].0;
            let z = seg.z.get().unwrap();
            let unsealed = r.snapshot_to(r.commit_at().1, None).unwrap();
            let table = r.make_table(seg, &[], &unsealed).unwrap();
            // What `build` asked for, held to its count, with the pages it
            // had read by then and those it read in all.
            let asked = |build: &mut dyn FnMut()| {
                z.unread();
                zfile::ASKED.take();
                let was = w.db.zpage_counts().prefetches;
                build();
                let asked = zfile::ASKED.take();
                let count = w.db.zpage_counts().prefetches - was;
                assert_eq!(count, asked.len() as u64, "{}", w.name);
                (asked, z.pages_read())
            };
            let (mut copies, mut sparse) = (0, 0);
            for b in 0..40 {
                let what = format!("{}: block {b}", w.name);
                let pages = z.pages_of(b * 64..(b + 1) * 64);
                assert!(pages.len() > 1, "{what}: {pages:?}");
                for scanned in [false, true] {
                    let src = || Sources { seg, l0: &[] };
                    let ctx = BuildCtx {
                        asked: scanned,
                        ..r.build_ctx()
                    };
                    let whole = if scanned {
                        vec![]
                    } else {
                        vec![(z.addr(), pages.clone(), vec![])]
                    };
                    let mut built = None;
                    let (asks, read) = asked(&mut || {
                        built = Some(ctx.materialize(src(), None, &table, b, &unsealed).unwrap());
                    });
                    match built.unwrap() {
                        Cached::Block(_) => {
                            assert_eq!(b % 3, 1, "{what}: a copy");
                            assert_eq!(asks, whole, "{what}: {scanned}");
                            assert_eq!(read, Vec::from_iter(pages.clone()), "{what}");
                            copies += 1;
                        }
                        Cached::Sparse(form) => {
                            assert_eq!(asks, [], "{what}: a sparse form's");
                            let mut copy = || {
                                let ranks = b * 64..(b + 1) * 64;
                                ctx.copy_from_deltas(src(), ranks, &form).unwrap();
                            };
                            let (asks, read) = asked(&mut copy);
                            assert_eq!(asks, whole, "{what}: from its form, {scanned}");
                            assert_eq!(read, Vec::from_iter(pages.clone()), "{what}");
                            sparse += 1;
                        }
                        Cached::Clean => assert_eq!((asks, read), (vec![], vec![]), "{what}"),
                        Cached::Wide(_) => panic!("{what}: a wide form"),
                    }
                }
            }
            assert!(copies > 20 && sparse > 10, "{copies} and {sparse}");
        }
        // Each scan by a handle that has formed no block of those it comes to
        // yet.
        let mut made = Made {
            what: "blocks with no form".to_string(),
            thick: true,
            ..Made::default()
        };
        for at in [0, 64, 70, 100, 700, 5_003] {
            for limit in [20, 90, 700, 12_000] {
                let fresh = w.fresh();
                w.scan(&fresh, (&w.key(at), at), limit, &mut made);
            }
        }
        assert!(made.asks > 24, "{}: {} asks", w.name, made.asks);
        // And of blocks nearly all of whose keys are in a frozen table,
        // which holds them in order: walked at a scan's first touch and
        // copied at its second.
        for i in (0..6_400).filter(|i| i / 64 % 3 == 2 && (4..60).contains(&(i % 64))) {
            w.db.put(&w.key(i), &Watched::value(i, 60));
        }
        w.db.commit().unwrap();
        w.db.hold_seal_landing(true);
        w.db.seal().unwrap();
        crate::bytes::wait_for("the seal's copy of the table in order", || {
            let _op = w.db.op();
            w.db.r.frozen()[0].snaps.best().is_some_and(|s| s.runs)
        });
        let again = w.fresh();
        made.what = "blocks copied at a second walk".to_string();
        for _ in 0..3 {
            for at in [130, 1_000] {
                w.scan(&again, (&w.key(at), at), 1_500, &mut made);
            }
        }
        let copied = again.fs().recopies.get();
        assert!(copied > 10, "{}: {copied} copied", w.name);
        drop(again);
        w.db.hold_seal_landing(false);
        w.close();
    }
}

/// And beside a piece that lies over every partition, cut at no fence of
/// theirs: sealed while the merge that made the partitions was under way.
#[test]
fn a_scan_beside_a_piece_over_every_partition_asks_for_its_pages_before_it_reads_them() {
    for (name, opts, apart) in stores("scan-asks-over") {
        let opts = Options {
            direct_ingest: false,
            l0_trigger: 2,
            // A settle merges a piece over every partition that holds a
            // delete, and this one is to stand.
            merge_chains: false,
            ..opts
        };
        let w = Watched::new(name, opts, apart, |w| {
            w.db.hold_merge_start(true);
            w.load();
            w.db.seal().unwrap();
            for i in (3..KEYS).step_by(997) {
                w.db.put(&w.key(i), &Watched::value(i, 9));
            }
            w.db.commit().unwrap();
            w.db.seal().unwrap();
            crate::bytes::wait_for("the merge that makes the partitions", || {
                w.db.stats().merges_in_flight == 1 && !w.db.in_flight().0
            });
            w.write_over(1);
            w.seal_beside();
            assert_eq!(w.db.levels(), (0, 3), "{}: beside the merge", w.name);
            w.db.hold_merge_start(false);
        });
        assert!(
            w.parts.len() >= 2 && w.db.levels().1 == 1 && !w.db.pieces_aligned(),
            "{}: {:?}",
            w.name,
            w.db.levels()
        );
        w.watch("a piece over all");
        w.close();
    }
}

/// A form file found damaged under a scan leaves the rest of its partition to
/// the raw form, for which the scan asks nothing more: it hands over every
/// key, with nothing over the partition and with unsealed keys there.
#[test]
fn a_scan_whose_form_file_goes_out_of_service_reads_on_and_asks_no_more() {
    for (name, opts, apart) in stores("scan-asks-out") {
        for over in [false, true] {
            let name = format!("{name}-{over}");
            let mut w = Watched::new(name, opts.clone(), apart, |w| {
                w.load();
                w.db.flush().unwrap();
            });
            if over {
                w.write_over(1);
            }
            let (s, held) = &w.parts[1];
            let z = s.z.get().unwrap();
            let scan = |out_at: usize| {
                zfile::ASKED.take();
                let mut keys = Vec::new();
                w.db.scan(&w.key(held.start), held.len(), |k: &[u8], _: &[u8]| {
                    if keys.len() == out_at {
                        z.damage(0);
                    }
                    keys.push(k.to_vec());
                })
                .unwrap();
                let asked = zfile::ASKED.take();
                let asks = asked.iter().filter(|(at, ..)| *at == z.addr()).count();
                (keys, asks)
            };
            let (whole, asks) = scan(usize::MAX);
            assert_eq!(whole.len(), held.len(), "{}", w.name);
            assert!(asks > 2, "{}: {asks} asks", w.name);
            assert!(!z.damaged(), "{}", w.name);
            let (keys, asks) = scan(100);
            assert!(z.damaged(), "{}: out of service", w.name);
            assert!(
                keys == whole,
                "{}: {} keys of {}",
                w.name,
                keys.len(),
                whole.len()
            );
            assert_eq!(asks, 1, "{}: the first ask alone", w.name);
            w.close();
        }
    }
}

/// What a scan asked for of a partition the raw form serves counts for the
/// census once a span of the partition's records, a walk's or a block's
/// build's; and the runs of the pieces over it that a build asks for beside
/// them do not, which come in with them and are waited for together. Each scan
/// begins with nothing of the store in memory. Not under qemu-user
/// (`supdb_emulated`), which passes no advice to the kernel.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_raw_partitions_asks_count_for_the_census_and_its_pieces_do_not() {
    let dir = std::env::temp_dir().join(format!("supdb-next-asks-raw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = || Options {
        zpages: ZPages::Off,
        scan_cache_ahead: false,
        commit_forms: false,
        partition_bytes: Some(3_400_000),
        ..Options::default()
    };
    let key = |i: usize| format!("k{i:07}").into_bytes();
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..KEYS {
        db.append(&key(i), &Watched::value(i, 0));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    for pieces in [0, 1u64] {
        let mut db = Db::open(&dir, opts()).unwrap();
        db.hold_merge_start(true);
        if pieces > 0 {
            // One in each block, of more than a page.
            for i in (7..KEYS).step_by(64) {
                db.put(&key(i), &[b'p'; 5_000]);
            }
            db.commit().unwrap();
            db.seal().unwrap();
            crate::bytes::wait_for("the seal's landing", || db.frozen_tables() == 0);
        }
        // Synced, so that a drop takes it.
        for file in std::fs::read_dir(&dir).unwrap() {
            let file = std::fs::File::open(file.unwrap().path()).unwrap();
            file.sync_all().unwrap();
        }
        let r = db.reader().unwrap();
        let segs = {
            let _op = r.enter();
            r.segs().to_vec()
        };
        // The gate as the census leaves it out of memory.
        db.zgate_set(1);
        let read = || {
            let c = db.zpage_counts();
            let asks = r.zcensus_reads().unwrap().asks;
            [asks, c.block_willneeds, c.piece_willneeds, c.willneed_asks]
        };
        let (mut whole, mut scans) = (0, 0);
        for b in (1..KEYS / 64).step_by(16) {
            for seg in &segs {
                seg.drop_raw_pages(&dir, &zfile::ZEvents::default());
            }
            let was = read();
            r.scan(&key(b * 64 + 1), 10, |_: &[u8], _: &[u8]| {})
                .unwrap();
            let now = read();
            let [asks, spans, runs, asked] = std::array::from_fn(|i| now[i] - was[i]);
            assert_eq!((spans, runs), (1, pieces), "block {b}");
            assert!(asks <= 1, "block {b}: {asks} asks for one span");
            // The kernel asked for all of it, where nothing was there, or
            // for none, where all was.
            if asked == spans + runs {
                assert_eq!(asks, 1, "block {b}, beside {runs} runs");
                whole += 1;
            }
            let was = read();
            r.scan(&key(b * 64 + 1), 10, |_: &[u8], _: &[u8]| {})
                .unwrap();
            let now = read();
            assert_eq!((now[0], now[3]), (was[0], was[3]), "block {b} in memory");
            scans += 1;
        }
        assert!(
            whole * 2 > scans,
            "{pieces}: {whole} of {scans} out of memory"
        );
        drop((segs, r));
        db.hold_merge_start(false);
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A walk of more records than its partition has is refused, through the
/// form file and through the raw form alike: a scan asks for what the
/// partition says it has, and one that ends short of that is damage.
#[test]
fn a_walk_that_ends_short_of_its_records_is_refused() {
    for zpages_stride in [ZStride::Off, ZStride::Forced] {
        let opts = Options {
            zpages_stride,
            ..Options::default()
        };
        let name = format!("short-walk-{zpages_stride:?}");
        let w = Watched::new(name, opts, false, |w| {
            w.load();
            w.db.flush().unwrap();
        });
        let (s, last) = (&w.parts[0].0, w.parts[0].1.end - 1);
        for n in [1, 2] {
            let _op = w.db.op();
            let mut f = |_: &[u8], _: &[u8]| {};
            let z = w.db.r.cache_scan(s, last, n, &mut f);
            let raw = w.db.r.raw_run(s, last, n, &mut f);
            assert_eq!(
                (z.is_ok(), raw.is_ok()),
                (n == 1, n == 1),
                "{}: {n} from {last}",
                w.name
            );
        }
        w.close();
    }
}
