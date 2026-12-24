use super::*;
use std::ops::Range;
use std::sync::Arc;

/// The keys loaded, in partitions of some hundreds of pages each: more than
/// two asks of a scan's.
const KEYS: usize = 30_000;

/// A store whose every scan asks for its pages, its partitions with the
/// loaded keys each holds, and whether the keys' numbers are a whole run or
/// lie apart (a sparse stride form).
struct Watched {
    db: Db,
    parts: Vec<(Arc<Seg>, Range<usize>)>,
    apart: bool,
    name: String,
}

/// What a scan's asks came to: how many it made, and whether it made one
/// between its seek and its walk.
#[derive(Default)]
struct Made {
    what: String,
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

    /// `db` with `load` run over it and its partitions' form files built.
    fn new(name: String, opts: Options, apart: bool, load: impl FnOnce(&mut Watched)) -> Watched {
        let dir = std::env::temp_dir().join(format!("supdb-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            // A page a scan crosses is read by it, whatever its handle
            // decoded before.
            zpages_memo: false,
            // No thread beside the scans reads the pages.
            scan_cache_ahead: false,
            partition_bytes: Some(1_700_000),
            ..opts
        };
        let mut w = Watched {
            db: Db::create(&dir, opts).unwrap(),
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
        w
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
                // The next pages while some are still ahead of the walk, and
                // no sooner: a page of a scan's block lies within three.
                let ahead = all.iter().filter(|p| !read.contains(p)).count();
                if before == 128 && limit == usize::MAX {
                    assert!(
                        (61..=66).contains(&ahead),
                        "{what}: {pages:?} asked for with {ahead} still to read"
                    );
                }
                made.asks += 1;
                made.seconds += usize::from(read.len() == 1 && all.len() < 128);
                before = pages.len();
                to = pages.end;
                all.extend(pages.clone());
            }
            let read = z.pages_read();
            let unasked: Vec<usize> = read.iter().copied().filter(|p| !all.contains(p)).collect();
            assert!(
                unasked.is_empty() || unasked == read[..1],
                "{what}: {unasked:?} of {read:?} read and not asked for, of {all:?}"
            );
            // What it asked for and did not come to: what lies past its last
            // key in the pages its first key's place was guessed by, and what
            // the unsealed keys stood in for.
            let over = all.iter().filter(|p| !wanted.contains(p)).count();
            let spare = 1 + usize::from(self.apart) + between.div_ceil(30);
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
            for at in [1, 5_003, edge - 70, edge + 9_001] {
                for limit in [7_000, 12_000, usize::MAX] {
                    self.scan(r, (&self.key(at), at), limit, &mut made);
                }
            }
            self.scan(r, (b"", 0), usize::MAX, &mut made);
            // A stride run whole is arithmetic, and its first ask exact.
            let exact = self.db.zpage_counts().stride_files > 0 && !self.apart;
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
/// take, with the block cache and without it: each scan of theirs asks,
/// whatever its handle would find of its pages.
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
        w.db.hold_merge_start(false);
        w.db.close().unwrap();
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
        w.db.hold_merge_start(false);
        w.db.close().unwrap();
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
            assert_eq!((whole.len(), asks), (held.len(), 2), "{}", w.name);
            assert!(z.pages() > 128 && !z.damaged(), "{}", w.name);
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
            w.db.hold_merge_start(false);
            w.db.close().unwrap();
        }
    }
}

/// A walk of more records than its partition has is refused, through the
/// form file and through the raw form alike: a scan asks for what the
/// partition says it has, and one that ends short of that is damage.
#[test]
fn a_walk_that_ends_short_of_its_records_is_refused() {
    let w = Watched::new("short-walk".to_string(), Options::default(), false, |w| {
        w.load();
        w.db.flush().unwrap();
    });
    let _op = w.db.op();
    let (s, last) = (&w.parts[0].0, w.parts[0].1.end - 1);
    for n in [1, 2] {
        let mut f = |_: &[u8], _: &[u8]| {};
        let z = w.db.r.cache_scan(s, last, n, &mut f);
        let raw = w.db.r.raw_run(s, last, n, &mut f);
        assert_eq!(
            (z.is_ok(), raw.is_ok()),
            (n == 1, n == 1),
            "{n} from {last}"
        );
    }
}
