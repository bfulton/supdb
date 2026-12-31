//! What a handle's isolation promises (`Isolation`), held to its answers.
//!
//! Each test makes a history whose every state is known beforehand, reads it
//! from other handles while it is being made, and holds each answer to the
//! states it may be of. Nothing here knows how the engine answers, so a
//! wrong answer is found whatever path gave it.
//!
//! - One writer and handles that read (`read_beside`): commits and reads
//!   are linearizable. A commit is seen whole or not at all; an answer is
//!   of a commit no older than the last one that returned before the read
//!   began, or than one a read that ended before it was of, through
//!   whichever handle, and no newer than the last one that began before the
//!   read ended. A snapshot stays where it was taken, and is taken as a
//!   read is made. Nothing taken back by a rollback is seen outside
//!   `Isolation::Dirty`, whose answer is of one moment between the last
//!   commit and the batch being staged, as far as the batch had come.
//! - A handle under `Isolation::Dirty` on the writer's own thread
//!   (`a_dirty_handle_reads_the_batch_being_staged`): its scans are the
//!   model's, staged writes and all.
//! - Handles that write one live table beside the writer
//!   (`handles_that_write_lose_nothing`): no update is lost under a
//!   conditional write or a read-modify-write, no append is lost or handed
//!   over twice, and a thread reads what it wrote, by key and by scan,
//!   with a cursor of its own standing or a snapshot let go inside a scan,
//!   and is refused once the store has ended.
//! - Handles that read-modify-write one key at one moment
//!   (`no_value_is_handed_to_two_read_modify_writes`): each value a key ever
//!   held is handed to one of them or stands at the end, wherever the key's
//!   older values lie, and no read beside them is of a state the key never
//!   had.
//!
//! `SUPDB_HISTORY=FROM..TO` runs those seeds in place of the few the gate
//! runs, and `SUPDB_HISTORY_SCALE=N` makes each history `N` times as long:
//!
//! ```text
//! SUPDB_HISTORY=100..200 cargo test --profile checked --test history
//! ```

use std::collections::BTreeMap;
use std::ops::{Range, RangeInclusive};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use supdb::{
    Atomicity, CondWrite, Db, Isolation, Options, Reader, SyncPolicy, Upkeep, ZPages, ZStride,
};

mod common;
use common::{kv, scratch, vf};

/// The seed's own generator: a history is a function of its seed.
struct Draw(u64);

impl Draw {
    fn new(seed: u64, of: u64) -> Draw {
        let mut d = Draw(
            seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ of.wrapping_mul(0xD6E8_FEB8_6659_FD93) ^ 1,
        );
        d.next();
        d
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// The seeds a test runs: its own, or the range the environment names.
fn seeds(own: Range<u64>) -> Range<u64> {
    let Ok(s) = std::env::var("SUPDB_HISTORY") else {
        return own;
    };
    let (from, to) = s.split_once("..").expect("SUPDB_HISTORY=FROM..TO");
    from.parse().expect("a seed")..to.parse().expect("a seed")
}

/// How many times as long as the gate's each history is.
fn scale() -> u64 {
    std::env::var("SUPDB_HISTORY_SCALE").map_or(1, |s| s.parse().expect("a number"))
}

/// What a version holds of a group: the version that wrote it last, or
/// nothing where no version has, or where the last one deleted it.
#[derive(Clone, Copy)]
struct Last {
    by: u32,
    gone: bool,
}

/// A history of numbered versions, each one commit: a version writes its
/// number under every key of one to three groups, or deletes them.
struct History {
    seed: u64,
    groups: usize,
    /// Keys a group has.
    keys: usize,
    /// Bytes a value has: the version's number, then its low byte.
    value: usize,
    /// `groups` a version, from version zero, which holds nothing.
    last: Vec<Last>,
}

/// The key every version writes its number under, past every other.
const VERSION: &[u8] = b"zz-version";

impl History {
    fn new(seed: u64, versions: u64, groups: usize, keys: usize, value: usize) -> History {
        let mut last = vec![Last { by: 0, gone: true }; groups];
        for v in 1..=versions {
            let at = last.len();
            last.extend_from_within(at - groups..);
            let (of, gone) = History::writes(seed, v, groups);
            for g in of {
                last[at + g] = Last { by: v as u32, gone };
            }
        }
        History {
            seed,
            groups,
            keys,
            value,
            last,
        }
    }

    /// The groups version `v` writes, and whether it deletes them.
    fn writes(seed: u64, v: u64, groups: usize) -> (Vec<usize>, bool) {
        let mut d = Draw::new(seed, v);
        let n = 1 + d.below(3);
        let mut of: Vec<usize> = (0..n).map(|_| d.below(groups as u64) as usize).collect();
        of.sort_unstable();
        of.dedup();
        (of, d.one_in(9))
    }

    /// Group `g`'s key number `k`. The number comes first, so a group is
    /// spread over the store and a scan meets every group again and again.
    fn key(k: usize, g: usize) -> Vec<u8> {
        format!("k{k:03}:g{g:03}").into_bytes()
    }

    /// The value version `v` writes; `taken_back` marks one a rollback is
    /// to take back.
    fn value(&self, v: u64, taken_back: bool) -> Vec<u8> {
        let n = (v as u32).to_le_bytes();
        let mut b = vec![if taken_back { !n[0] } else { n[0] }; self.value];
        b[..4].copy_from_slice(&n);
        b
    }

    /// The version whose value `b` is, and whether it is one taken back.
    fn read(&self, b: &[u8]) -> Result<(u64, bool), String> {
        let n: [u8; 4] = b
            .get(..4)
            .and_then(|n| n.try_into().ok())
            .ok_or("a value cut short")?;
        let fill = b.get(4).copied().unwrap_or(n[0]);
        if b.len() != self.value
            || b[4..].iter().any(|&x| x != fill)
            || fill != n[0] && fill != !n[0]
        {
            return Err(format!("a value no write made: {b:?}"));
        }
        Ok((u32::from_le_bytes(n) as u64, fill != n[0]))
    }

    fn at(&self, v: u64, g: usize) -> Last {
        self.last[v as usize * self.groups + g]
    }

    /// What every key of group `g` holds at version `v`.
    fn holds(&self, v: u64, g: usize) -> Option<u64> {
        let l = self.at(v, g);
        (!l.gone).then_some(l.by as u64)
    }

    /// Whether some version of `of` holds just `value` under a key of `g`.
    fn some_holds(&self, of: &RangeInclusive<u64>, g: usize, value: Option<u64>) -> bool {
        let mut v = *of.end();
        loop {
            if self.holds(v, g) == value {
                return true;
            }
            // The version before the one that wrote what `v` holds.
            let by = self.at(v, g).by as u64;
            if by <= *of.start() {
                return false;
            }
            v = by - 1;
        }
    }

    /// Where `got`, every key of `span` in order, parts from version `v`.
    fn parts(&self, v: u64, span: &Range<usize>, got: &[(Vec<u8>, u64)]) -> Option<String> {
        let mut at = got.iter().peekable();
        for k in span.clone() {
            for g in 0..self.groups {
                let have = at.next_if(|x| x.0 == History::key(k, g)).map(|x| x.1);
                let want = self.holds(v, g);
                if have != want {
                    let key = String::from_utf8(History::key(k, g)).unwrap();
                    return Some(format!(
                        "{key} reads {have:?} where version {v} holds {want:?}"
                    ));
                }
            }
        }
        at.next()
            .map(|x| format!("a key too many, {:?}", String::from_utf8_lossy(&x.0)))
    }

    /// Writes version `v` through the writer, uncommitted.
    fn stage(&self, db: &mut Db, v: u64, taken_back: bool) {
        let (of, gone) = History::writes(self.seed, v, self.groups);
        let b = self.value(v, taken_back);
        for g in of {
            for k in 0..self.keys {
                let key = History::key(k, g);
                if gone {
                    db.delete(&key);
                } else {
                    db.put(&key, &b);
                }
            }
        }
        db.put(VERSION, &b);
    }
}

/// How far the writer has come: the newest version it may have begun to
/// stage, to commit, and the newest whose commit has returned. And the
/// newest version a read or a snapshot that has ended is known to have been
/// of, through whichever handle: one that begins after it is of no older.
#[derive(Default)]
struct Clock {
    staged: AtomicU64,
    begun: AtomicU64,
    done: AtomicU64,
    seen: AtomicU64,
    /// The threads that have made every kind of write the end asks of each.
    wrote: AtomicU64,
    stop: AtomicBool,
}

impl Clock {
    /// The oldest version a read that begins now may be of.
    fn oldest(&self) -> u64 {
        let seen = self.seen.load(SeqCst);
        self.done.load(SeqCst).max(seen)
    }

    /// A read that has ended was of `v`, or of a newer version.
    fn read(&self, v: u64) {
        self.seen.fetch_max(v, SeqCst);
    }
}

/// One read through a handle: the keys it covers, each key's one value.
struct Answer {
    what: &'static str,
    span: Range<usize>,
    /// Whether it ran to the store's end, and so over the version's key.
    to_end: bool,
    got: Vec<(Vec<u8>, u64)>,
    taken_back: bool,
}

fn ask(h: &History, r: &Reader, d: &mut Draw) -> Result<Answer, String> {
    let keys = h.keys as u64;
    let mut raw: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut take = |k: &[u8], v: &[u8]| raw.push((k.to_vec(), v.to_vec()));
    let k = d.below(keys) as usize;
    let (what, span, to_end, read) = match d.below(5) {
        0 | 1 => (
            "scan",
            0..h.keys,
            true,
            r.scan(b"", usize::MAX, kv(&mut take)),
        ),
        2 => {
            let p = format!("k{k:03}:");
            let read = r.scan_prefix(p.as_bytes(), usize::MAX, kv(&mut take));
            ("scan_prefix", k..k + 1, false, read)
        }
        3 => {
            let end = k + 1 + d.below(keys - k as u64) as usize;
            let (lo, hi) = (format!("k{k:03}:"), format!("k{end:03}:"));
            let read = r.scan_range(lo.as_bytes(), hi.as_bytes(), usize::MAX, kv(&mut take));
            ("scan_range", k..end, false, read)
        }
        _ => {
            // A cursor is one operation, so it is of one commit too.
            let from = format!("k{k:03}:");
            let mut c = r.cursor(from.as_bytes(), usize::MAX);
            let read = loop {
                match c.next_value() {
                    Ok(Some((k, v))) => take(k, v),
                    Ok(None) => break Ok(0),
                    Err(e) => break Err(e),
                }
            };
            ("cursor", k..h.keys, true, read)
        }
    };
    read.map_err(|e| format!("{what}: {e}"))?;
    if let Some(w) = raw.windows(2).find(|w| w[0].0 >= w[1].0) {
        let (a, b) = (
            String::from_utf8_lossy(&w[0].0),
            String::from_utf8_lossy(&w[1].0),
        );
        return Err(format!("{what}: {a:?} and then {b:?}"));
    }
    let mut taken_back = false;
    let mut got = Vec::with_capacity(raw.len());
    for (k, v) in raw {
        let (v, back) = h.read(&v)?;
        taken_back |= back;
        got.push((k, v));
    }
    Ok(Answer {
        what,
        span,
        to_end,
        got,
        taken_back,
    })
}

/// Reads through `r` until the writer is done, each answer held to the
/// versions it may be of. How many it asked, and of how many of those the
/// writer was between a commit's beginning and its return, or came to a
/// newer one, before the read ended: more than one version was allowed, and
/// a read of two of them is told from one of each. Or the first that is
/// wrong.
fn read_until_done(
    h: &History,
    clock: &Clock,
    r: Reader,
    iso: Isolation,
    mut d: Draw,
) -> Result<(u64, u64), String> {
    let snapshots = iso == Isolation::Snapshot;
    if !snapshots {
        r.set_isolation(iso);
    }
    let mut asked = 0;
    let mut open = 0;
    // Once at the least: a thread may first run once the writer is done.
    while asked == 0 || !clock.stop.load(SeqCst) {
        let mut from = clock.oldest();
        let mut to = 0;
        let mut of = None; // the version the snapshot turned out to be of
        let mut rounds = 1;
        if snapshots {
            r.snapshot();
            to = clock.begun.load(SeqCst);
            rounds += d.below(12);
        }
        for _ in 0..rounds {
            if !snapshots {
                from = clock.oldest();
            }
            asked += 1;
            let newest = |to: u64| match iso {
                Isolation::Snapshot => to,
                Isolation::Latest => clock.begun.load(SeqCst),
                Isolation::Dirty => clock.staged.load(SeqCst),
            };
            if d.one_in(3) {
                let (k, g) = (
                    d.below(h.keys as u64) as usize,
                    d.below(h.groups as u64) as usize,
                );
                let mut raw = Vec::new();
                r.read_all(&History::key(k, g), vf(&mut |v| raw.push(v.to_vec())))
                    .map_err(|e| format!("read_all: {e}"))?;
                let to = newest(to);
                open += u64::from(to > from);
                let got: Vec<(u64, bool)> =
                    raw.iter().map(|v| h.read(v)).collect::<Result<_, _>>()?;
                let may = of.map_or(from..=to, |v| v..=v);
                let one = got.first().map(|v| v.0);
                if got.len() > 1
                    || iso != Isolation::Dirty && got.iter().any(|v| v.1)
                    || !h.some_holds(&may, g, one)
                {
                    return Err(format!(
                        "{iso:?}: read_all of group {g} at {may:?} answers {got:?}"
                    ));
                }
                if iso != Isolation::Dirty {
                    clock.read(one.unwrap_or(0));
                }
                continue;
            }
            let mut a = ask(h, &r, &mut d)?;
            let to = newest(to);
            open += u64::from(to > from);
            let what = format!("{iso:?}: {} of keys {:?} at {from}..={to}", a.what, a.span);
            // The version a read that reached the store's end says it is of.
            let version = a
                .to_end
                .then(|| a.got.pop_if(|x| x.0 == VERSION).map(|x| x.1));
            if iso == Isolation::Dirty {
                let mut at = a.got.iter().peekable();
                let mut have = Vec::new();
                for k in a.span.clone() {
                    for g in 0..h.groups {
                        let v = at.next_if(|x| x.0 == History::key(k, g)).map(|x| x.1);
                        if !h.some_holds(&(from..=to), g, v) {
                            return Err(format!("{what}: key {k} of group {g} reads {v:?}"));
                        }
                        have.push((g, v));
                    }
                }
                // And all of one moment: a version, some of its writes
                // made and the rest still the version's before it.
                let of_one = |n: u64| {
                    let may = n.saturating_sub(1).max(from)..=n;
                    have.iter().all(|&(g, v)| h.some_holds(&may, g, v))
                };
                if !(from..=to).any(of_one) {
                    return Err(format!("{what}: of no one moment, {have:?}"));
                }
                if let Some(x) = at.next() {
                    return Err(format!(
                        "{what}: a key too many, {:?}",
                        String::from_utf8_lossy(&x.0)
                    ));
                }
                continue;
            }
            if a.taken_back {
                return Err(format!("{what}: a write a rollback took back"));
            }
            if version == Some(None) && from > 0 {
                return Err(format!("{what}: no version's key"));
            }
            match of.or(version.flatten()) {
                Some(v) => {
                    if version.flatten().is_some_and(|w| w != v) {
                        return Err(format!(
                            "{what}: the snapshot of {v} reads version {version:?}"
                        ));
                    }
                    if !(from..=to).contains(&v) {
                        return Err(format!("{what}: of version {v}"));
                    }
                    if let Some(p) = h.parts(v, &a.span, &a.got) {
                        return Err(format!("{what}: {p}"));
                    }
                    clock.read(v);
                    if snapshots {
                        of = Some(v);
                    }
                }
                None if (from..=to).any(|v| h.parts(v, &a.span, &a.got).is_none()) => {}
                None => {
                    let p = h.parts(to, &a.span, &a.got).unwrap();
                    return Err(format!("{what}: of no version; of the last, {p}"));
                }
            }
        }
        if snapshots {
            r.release();
        }
    }
    Ok((asked, open))
}

/// One history made by a writer of a store under `o`, and read by four
/// handles on threads of their own while it is.
fn read_beside(name: &str, own: Range<u64>, o: impl Fn(&mut Draw) -> Options) {
    for seed in seeds(own) {
        let mut d = Draw::new(seed, 0);
        let o = o(&mut d);
        let pick = |d: &mut Draw, of: &[usize]| of[d.below(of.len() as u64) as usize];
        let (groups, keys) = (pick(&mut d, &[4, 16, 64]), pick(&mut d, &[4, 16, 100]));
        let versions = scale() * 600_000 / (groups * keys + 600) as u64;
        let h = Arc::new(History::new(
            seed,
            versions,
            groups,
            keys,
            pick(&mut d, &[5, 16, 100, 300]),
        ));
        let dir = scratch(&format!("history-{name}"));
        let mut db = Db::create(&dir, o.clone()).unwrap();
        let clock = Arc::new(Clock::default());
        let readers: Vec<_> = [
            Isolation::Latest,
            Isolation::Latest,
            Isolation::Snapshot,
            Isolation::Dirty,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, iso)| {
            let (h, clock, r) = (h.clone(), clock.clone(), db.reader().unwrap());
            let d = Draw::new(seed, u64::MAX - i as u64);
            std::thread::spawn(move || read_until_done(&h, &clock, r, iso, d))
        })
        .collect();
        for v in 1..=versions {
            if readers.iter().any(|r| r.is_finished()) {
                break;
            }
            clock.staged.store(v, SeqCst);
            if d.one_in(40) {
                h.stage(&mut db, v, true);
                db.rollback().unwrap();
            }
            h.stage(&mut db, v, false);
            clock.begun.store(v, SeqCst);
            db.commit().unwrap();
            clock.done.store(v, SeqCst);
            if d.one_in(200) {
                match d.below(4) {
                    0 => db.flush().unwrap(),
                    1 => db.seal().unwrap(),
                    2 => db.settle().unwrap(),
                    _ => db.sync().unwrap(),
                }
            }
        }
        clock.stop.store(true, SeqCst);
        let asked: Vec<(u64, u64)> = readers
            .into_iter()
            .map(|r| {
                r.join()
                    .unwrap()
                    .unwrap_or_else(|e| panic!("seed {seed}: {e}"))
            })
            .collect();
        assert!(
            asked.iter().all(|&(n, _)| n > 0) && asked.iter().any(|&(_, open)| open > 0),
            "seed {seed}: a handle never read, or none beside a commit: {asked:?}"
        );
        db.close().unwrap();
        let db = Db::open(&dir, o).unwrap();
        let mut got = Vec::new();
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| got.push((k.to_vec(), h.read(v).unwrap().0))),
        )
        .unwrap();
        assert_eq!(
            got.pop(),
            Some((VERSION.to_vec(), versions)),
            "seed {seed}: reopened"
        );
        assert_eq!(
            h.parts(versions, &(0..keys), &got),
            None,
            "seed {seed}: reopened"
        );
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn a_history_read_on_the_default_options() {
    read_beside("default", 0..3, |d| Options {
        sync: SyncPolicy::EveryN(1 + d.below(1000) as u32),
        ..common::defaults()
    });
}

/// Tables and partitions so small that every few commits seal and merge.
fn small(d: &mut Draw) -> Options {
    Options {
        sync: SyncPolicy::EveryN(1000),
        seal_bytes: 16 << 10 << d.below(4),
        partition_bytes: Some(16 << 10 << (2 * d.below(3))),
        l0_trigger: 1 + d.below(4) as usize,
        ..common::defaults()
    }
}

#[test]
fn a_history_read_across_seals_and_merges() {
    read_beside("small", 10..14, small);
}

#[test]
fn a_history_read_through_the_compact_forms() {
    read_beside("forms", 20..24, |d| Options {
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        zpages_stride: if d.one_in(2) {
            ZStride::Forced
        } else {
            ZStride::Off
        },
        ..small(d)
    });
}

#[test]
fn a_history_read_with_the_block_cache_built_by_its_readers() {
    read_beside("inline", 30..34, |d| Options {
        upkeep: Upkeep::Inline,
        scan_cache_bytes: 1 << (14 + 6 * d.below(3)),
        ..small(d)
    });
}

#[test]
fn a_history_read_with_no_block_cache() {
    read_beside("nocache", 40..42, |d| Options {
        scan_block_cache: false,
        inline_bytes: 0,
        ..small(d)
    });
}

#[test]
fn a_history_read_in_a_store_of_one_file() {
    read_beside("onefile", 50..52, |d| Options {
        one_file: true,
        ..small(d)
    });
}

#[test]
fn a_history_read_under_a_log_held_in_the_process() {
    read_beside("explicit", 60..62, |d| Options {
        sync: SyncPolicy::Explicit,
        ..small(d)
    });
}

/// Every key's values, as a store holds them.
type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

fn flat<'a>(m: impl Iterator<Item = (&'a Vec<u8>, &'a Vec<Vec<u8>>)>) -> Vec<(Vec<u8>, Vec<u8>)> {
    m.flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .collect()
}

fn scanned(r: &Reader, from: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut got = Vec::new();
    r.scan(
        from,
        limit,
        kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    got
}

fn read(r: &Reader, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    r.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
    got
}

/// A handle under `Isolation::Dirty` on the writer's own thread reads what
/// the writer reads: every commit and the batch it is staging, by a scan
/// that meets the block cache's published forms as by one that builds its
/// own, and by a point read.
#[test]
fn a_dirty_handle_reads_the_batch_being_staged() {
    for seed in seeds(0..6) {
        let mut d = Draw::new(seed, 0);
        let o = Options {
            upkeep: if seed % 2 == 0 {
                Upkeep::Inline
            } else {
                Options::default().upkeep
            },
            ..if seed % 3 == 0 {
                Options::default()
            } else {
                small(&mut d)
            }
        };
        let dir = scratch("history-dirty");
        let mut db = Db::create(
            &dir,
            Options {
                sync: SyncPolicy::EveryN(1000),
                ..o
            },
        )
        .unwrap();
        let dirty = db.reader().unwrap();
        dirty.set_isolation(Isolation::Dirty);
        let mut m = Model::new();
        for round in 0..1500 * scale() {
            for _ in 0..d.below(60) {
                let k = format!("k{:04}", d.below(500)).into_bytes();
                let v = vec![d.next() as u8; d.below(300) as usize];
                match d.below(6) {
                    0 => {
                        db.delete(&k);
                        m.remove(&k);
                    }
                    1 | 2 => {
                        db.append(&k, &v);
                        m.entry(k).or_default().push(v);
                    }
                    _ => {
                        db.put(&k, &v);
                        m.insert(k, vec![v]);
                    }
                }
            }
            if d.one_in(50) {
                db.flush().unwrap();
            }
            for _ in 0..1 + d.below(3) {
                let from = format!("k{:04}", d.below(500)).into_bytes();
                let limit = [1, 10, 100, usize::MAX][d.below(4) as usize];
                let want = flat(m.range(from.clone()..).take(limit));
                let got = scanned(&dirty, &from, limit);
                let at = got
                    .iter()
                    .zip(&want)
                    .position(|(a, b)| a != b)
                    .unwrap_or(got.len().min(want.len()));
                assert!(
                    got == want,
                    "seed {seed} round {round}: a scan of {limit} from {:?} is {} values of {}, apart at {:?}",
                    String::from_utf8_lossy(&from),
                    got.len(),
                    want.len(),
                    want.get(at).or(got.get(at)).map(|x| String::from_utf8_lossy(&x.0))
                );
                assert_eq!(
                    read(&dirty, &from),
                    m.get(&from).cloned().unwrap_or_default(),
                    "seed {seed} round {round}"
                );
            }
            if d.one_in(3) {
                db.commit().unwrap();
            }
        }
        drop((dirty, db));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// What a thread that writes through its handle did, for the end's count.
#[derive(Default)]
struct Did {
    /// Increments of each counter by `Reader::put_if`.
    counted: Vec<u64>,
    /// Each read-modify-write: its key, the token it replaced and its own.
    chained: Vec<(u64, Vec<u8>, Vec<u8>)>,
    /// Appends to each shared list.
    listed: Vec<u64>,
    /// The keys no other thread writes.
    own: Model,
    /// Writes a full table refused, made again after a commit.
    full: u64,
}

/// The values of a shared list, each a thread and its count of appends to
/// it: how many of each thread's stand, where every thread's are in order.
fn listed(r: &Reader, list: u64, threads: usize) -> Result<Vec<u64>, String> {
    let mut next = vec![0; threads];
    for v in read(r, format!("list-{list}").as_bytes()) {
        let (t, n) = (
            v[0] as usize,
            u64::from_le_bytes(v[1..].try_into().unwrap()),
        );
        if n != next[t] {
            return Err(format!(
                "list {list}: append {n} of thread {t} follows its {}",
                next[t]
            ));
        }
        next[t] += 1;
    }
    Ok(next)
}

fn number(v: &[u8]) -> u64 {
    u64::from_le_bytes(v[..8].try_into().unwrap())
}

/// Writes and reads through `r` until the writer says stop. A write a full
/// table refuses is made again: the writer's commits make room.
fn write_until_done(
    r: &Reader,
    t: usize,
    threads: usize,
    keys: u64,
    own: u64,
    clock: &Clock,
    mut d: Draw,
) -> Result<Did, String> {
    let mut did = Did {
        counted: vec![0; keys as usize],
        listed: vec![0; keys as usize],
        ..Did::default()
    };
    let mut most = vec![0; keys as usize];
    let mut unique = 0u64;
    let mut tag = || {
        unique += 1;
        (unique << 8 | t as u64).to_le_bytes()
    };
    // One write, again until a table takes it.
    macro_rules! until {
        ($write:expr) => {
            while !$write.map_err(|e| e.to_string())? {
                did.full += 1;
                std::thread::yield_now();
            }
        };
    }
    let mut wrote = false;
    while !clock.stop.load(SeqCst) {
        if !wrote && !did.chained.is_empty() && did.counted.iter().any(|&n| n > 0) {
            wrote = true;
            clock.wrote.fetch_add(1, SeqCst);
        }
        let c = d.below(keys);
        let mine = format!("own-{t}-{:05}", d.below(own)).into_bytes();
        match d.below(14) {
            0 | 1 => loop {
                // A counter by compare and swap: its number, then a tag no
                // other write has, so no value stands twice.
                let k = format!("count-{c}").into_bytes();
                let mut held = read(r, &k);
                if held.len() > 1 {
                    return Err(format!(
                        "counter {c} reads {} values of one put",
                        held.len()
                    ));
                }
                let old = held.pop();
                let n = old.as_deref().map_or(0, number);
                if n < most[c as usize] {
                    return Err(format!(
                        "counter {c} went back from {} to {n}",
                        most[c as usize]
                    ));
                }
                most[c as usize] = n;
                let new = [(n + 1).to_le_bytes(), tag()].concat();
                match r
                    .put_if(&k, old.as_deref(), &new)
                    .map_err(|e| e.to_string())?
                {
                    CondWrite::Applied => {
                        did.counted[c as usize] += 1;
                        most[c as usize] = n + 1;
                        break;
                    }
                    CondWrite::Refused => {}
                    CondWrite::Full => {
                        did.full += 1;
                        std::thread::yield_now();
                    }
                }
            },
            2 | 3 => {
                let new = tag().to_vec();
                let k = format!("chain-{c}").into_bytes();
                let mut old = Vec::new();
                until!(r.rmw(&k, &new, |v| old = v.to_vec()));
                did.chained.push((c, old, new));
            }
            4 if did.listed[c as usize] < 2000 => {
                let k = format!("list-{c}").into_bytes();
                let v = [&[t as u8][..], &did.listed[c as usize].to_le_bytes()].concat();
                until!(r.append(&k, &v));
                did.listed[c as usize] += 1;
            }
            5 => {
                let next = listed(r, c, threads)?;
                if next[t] != did.listed[c as usize] {
                    return Err(format!(
                        "list {c} holds {} of its {} appends",
                        next[t], did.listed[c as usize]
                    ));
                }
            }
            6 => {
                until!(r.delete(&mine));
                did.own.remove(&mine);
            }
            7 => {
                let v = vec![d.next() as u8; d.below(200) as usize];
                until!(r.append(&mine, &v));
                did.own.entry(mine).or_default().push(v);
            }
            8 | 9 => {
                let v = vec![d.next() as u8; d.below(200) as usize];
                until!(r.put(&mine, &v));
                did.own.insert(mine, vec![v]);
            }
            // Writes made with a cursor of the handle's standing, over as
            // many of the writer's freezes as they meet.
            12 => {
                let mut cursor = r.cursor(b"own-", 4);
                cursor.next_value().map_err(|e| e.to_string())?;
                for _ in 0..1 + d.below(4) {
                    let v = vec![d.next() as u8; d.below(200) as usize];
                    until!(r.append(&mine, &v));
                    did.own.entry(mine.clone()).or_default().push(v);
                }
                if read(r, &mine) != did.own[&mine] {
                    return Err("a write under a cursor does not read there".into());
                }
                drop(cursor);
            }
            // A put past a snapshot let go inside the scan it is made in.
            13 if did.own.keys().next().is_some() => {
                let v = vec![d.next() as u8; d.below(200) as usize];
                let (mut put, mut full) = (None, 0);
                r.snapshot();
                let of = format!("own-{t}-").into_bytes();
                r.scan_prefix(
                    &of,
                    1,
                    kv(&mut |_, _| {
                        r.release();
                        let mut done = r.put(&mine, &v);
                        while let Ok(false) = done {
                            full += 1;
                            std::thread::yield_now();
                            done = r.put(&mine, &v);
                        }
                        put = Some(done);
                    }),
                )
                .map_err(|e| e.to_string())?;
                did.full += full;
                match put {
                    Some(Ok(_)) => did.own.insert(mine, vec![v]),
                    other => return Err(format!("a put inside a scan: {other:?}")),
                };
            }
            10 if d.one_in(1 + own / 50) => {
                let mut got = Vec::new();
                let of = format!("own-{t}-").into_bytes();
                r.scan_prefix(
                    &of,
                    usize::MAX,
                    kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
                )
                .map_err(|e| e.to_string())?;
                let want = flat(did.own.iter());
                if got != want {
                    let lost = want
                        .iter()
                        .find(|x| !got.contains(x))
                        .map(|x| String::from_utf8_lossy(&x.0));
                    return Err(format!(
                        "a scan of its own keys is {} values of {}, without {lost:?}",
                        got.len(),
                        want.len()
                    ));
                }
            }
            _ => {
                let want = did.own.get(&mine).cloned().unwrap_or_default();
                let got = read(r, &mine);
                if got != want {
                    let key = String::from_utf8_lossy(&mine).into_owned();
                    return Err(format!(
                        "its own key {key} reads {} values of {}",
                        got.len(),
                        want.len()
                    ));
                }
            }
        }
    }
    Ok(did)
}

/// The store against everything the threads and the writer did.
fn hold(r: &Reader, dids: &[Did], keys: u64, writer: &Model) -> Result<(), String> {
    for c in 0..keys {
        let counts = read(r, format!("count-{c}").as_bytes());
        let want: u64 = dids.iter().map(|d| d.counted[c as usize]).sum();
        if counts.len() > 1 || counts.first().map_or(0, |v| number(v)) != want {
            return Err(format!(
                "counter {c} holds {counts:?} after {want} increments"
            ));
        }
        // Each read-modify-write replaced another's token or none, no two
        // the same one: a chain, whose end is what the key holds.
        let mut next: BTreeMap<&[u8], &[u8]> = BTreeMap::new();
        for (_, old, new) in dids.iter().flat_map(|d| &d.chained).filter(|x| x.0 == c) {
            if next.insert(old, new).is_some() {
                return Err(format!(
                    "chain {c}: two writes replaced the one value {old:?}"
                ));
            }
        }
        let (mut end, mut links): (&[u8], usize) = (&[], 0);
        while let Some(n) = next.get(end) {
            (end, links) = (n, links + 1);
        }
        let held = read(r, format!("chain-{c}").as_bytes()).concat();
        if links != next.len() || held != end {
            return Err(format!(
                "chain {c}: {links} links of {}, ending {end:?}, and {held:?} held",
                next.len()
            ));
        }
        let got = listed(r, c, dids.len())?;
        let want: Vec<u64> = dids.iter().map(|d| d.listed[c as usize]).collect();
        if got != want {
            return Err(format!("list {c} holds {got:?} appends of {want:?}"));
        }
    }
    let mut want = writer.clone();
    want.extend(dids.iter().flat_map(|d| d.own.clone()));
    let mut got = Vec::new();
    r.scan_prefix(
        b"own-",
        usize::MAX,
        kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
    )
    .map_err(|e| e.to_string())?;
    if got != flat(want.iter()) {
        return Err(format!(
            "the threads' own keys: {} values of {}",
            got.len(),
            flat(want.iter()).len()
        ));
    }
    Ok(())
}

/// Three handles that write the live table beside the writer, under a table
/// every handle writes from the start and under one shared as they ask.
fn write_beside(name: &str, own_seeds: Range<u64>, o: impl Fn(&mut Draw) -> Options) {
    const THREADS: usize = 3;
    for seed in seeds(own_seeds) {
        let mut d = Draw::new(seed, 0);
        let o = Options {
            sync: SyncPolicy::Unlogged,
            seal_max_pct: 0,
            ..o(&mut d)
        };
        let (keys, own) = (
            [1, 4, 64][d.below(3) as usize],
            [10, 300, 3000][d.below(3) as usize],
        );
        let dir = scratch(&format!("history-{name}"));
        let mut db = Db::create(&dir, o.clone()).unwrap();
        let clock = Arc::new(Clock::default());
        let threads: Vec<_> = (0..THREADS)
            .map(|t| {
                let (r, clock) = (db.writer().unwrap(), clock.clone());
                let d = Draw::new(seed, 1 + t as u64);
                std::thread::spawn(move || {
                    write_until_done(&r, t, THREADS, keys, own, &clock, d)
                        .map_err(|e| format!("thread {t}: {e}"))
                })
            })
            .collect();
        let mut m = Model::new();
        let mut wrong = None;
        let mut past = None;
        for n in 0.. {
            // Past the rounds asked for, on until every thread has written:
            // how many rounds that takes is the scheduler's.
            if n >= 3000 * scale() {
                let since = *past.get_or_insert_with(std::time::Instant::now);
                let wrote = clock.wrote.load(SeqCst) == THREADS as u64;
                if wrote || since.elapsed() > common::WAIT {
                    break;
                }
            }
            if threads.iter().any(|t| t.is_finished()) {
                break;
            }
            for _ in 0..d.below(20) {
                let k = format!("own-w-{:05}", d.below(own)).into_bytes();
                let v = vec![d.next() as u8; d.below(100) as usize];
                if d.one_in(4) {
                    db.delete(&k);
                    m.remove(&k);
                } else {
                    db.put(&k, &v);
                    m.insert(k, vec![v]);
                }
            }
            db.commit().unwrap();
            if d.one_in(200) {
                match d.below(3) {
                    0 => db.flush().unwrap(),
                    1 => db.seal().unwrap(),
                    _ => db.sync().unwrap(),
                }
            }
            if d.one_in(50) {
                let mut n = 0;
                db.scan_prefix(b"own-w-", usize::MAX, kv(&mut |_, _| n += 1))
                    .unwrap();
                if n != m.len() {
                    wrong = Some(format!(
                        "the writer's scan of its own keys is {n} of {}",
                        m.len()
                    ));
                    break;
                }
            }
        }
        clock.stop.store(true, SeqCst);
        // The writer goes on making room until every thread is out.
        while threads.iter().any(|t| !t.is_finished()) {
            db.commit().unwrap();
        }
        let dids: Result<Vec<Did>, String> =
            threads.into_iter().map(|t| t.join().unwrap()).collect();
        let dids = dids.unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert_eq!(wrong, None, "seed {seed}");
        assert!(
            dids.iter()
                .all(|d| !d.chained.is_empty() && d.counted.iter().any(|&n| n > 0)),
            "seed {seed}: a thread that made no counted or no chained write"
        );
        hold(&db, &dids, keys, &m).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        db.sync().unwrap();
        // What is written past the store's end is refused, and not lost.
        let r = db.reader().unwrap();
        if seed % 2 == 0 {
            db.close().unwrap();
        } else {
            drop(db);
        }
        assert!(r.put(b"own-w-late", b"v").is_err(), "seed {seed}");
        hold(&r, &dids, keys, &m).unwrap_or_else(|e| panic!("seed {seed}, ended: {e}"));
        drop(r);
        let db = Db::open(&dir, o).unwrap();
        hold(&db, &dids, keys, &m).unwrap_or_else(|e| panic!("seed {seed}, reopened: {e}"));
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn handles_that_write_lose_nothing() {
    write_beside("shared", 0..4, |d| Options {
        atomicity: Atomicity::Write,
        shared_writers: true,
        scan_block_cache: false,
        upkeep: Upkeep::Inline,
        direct_ingest: false,
        seal_bytes: 64 << 10 << (2 * d.below(4)),
        ..common::defaults()
    });
}

#[test]
fn handles_that_ask_to_write_lose_nothing() {
    write_beside("share", 10..14, |d| Options {
        atomicity: Atomicity::Write,
        ..small(d)
    });
}

/// Three handles on three threads meet at each key and each makes one
/// read-modify-write of it with a token of its own, while a fourth reads
/// it and counts it: over a key with values below the live table, in a
/// piece or in a partition, and one or more than a frame keeps in it. Every
/// value the key ever held is handed over once or stands at the end; the
/// values from before are handed over together, to one; and a read is of
/// those whole or of one token.
#[test]
fn no_value_is_handed_to_two_read_modify_writes() {
    const THREADS: usize = 3;
    const KEYS: usize = 400;
    let key = |i: usize| format!("k{i:04}").into_bytes();
    for shape in 0..4 {
        let (flushed, live) = (shape & 1 != 0, if shape & 2 != 0 { 12 } else { 1 });
        let what = format!("flushed {flushed}, {live} live");
        let dir = scratch("history-meet");
        let o = Options {
            sync: SyncPolicy::Unlogged,
            atomicity: Atomicity::Write,
            shared_writers: true,
            scan_block_cache: false,
            direct_ingest: false,
            upkeep: Upkeep::Inline,
            seal_bytes: 64 << 20,
            ..Options::default()
        };
        let mut db = Db::create(&dir, o).unwrap();
        for i in 0..KEYS {
            db.put(&key(i), b"base");
        }
        db.commit().unwrap();
        if flushed {
            db.flush().unwrap();
        } else {
            db.seal().unwrap();
        }
        let mut before = vec![b"base".to_vec()];
        before.extend((0..live).map(|j| format!("appended-{j}").into_bytes()));
        for i in 0..KEYS {
            for v in &before[1..] {
                db.append(&key(i), v);
            }
        }
        db.commit().unwrap();
        let met = std::sync::Barrier::new(THREADS + 1);
        let (given, wrong) = std::thread::scope(|s| {
            let writers: Vec<_> = (0..THREADS)
                .map(|t| {
                    let (r, met) = (db.reader().unwrap(), &met);
                    s.spawn(move || {
                        let mut given: Vec<Vec<Vec<u8>>> = Vec::new();
                        for i in 0..KEYS {
                            let mut got = Vec::new();
                            met.wait();
                            let made = r.rmw(
                                &key(i),
                                format!("token-{t}").as_bytes(),
                                vf(&mut |v| got.push(v.to_vec())),
                            );
                            assert!(made.unwrap(), "a table with room");
                            given.push(got);
                        }
                        given
                    })
                })
                .collect();
            let (r, met, before) = (db.reader().unwrap(), &met, &before);
            let reader = s.spawn(move || {
                let mut wrong = Vec::new();
                let whole =
                    |got: &[Vec<u8>]| got == before || got.len() == 1 && got[0].starts_with(b"tok");
                for i in 0..KEYS {
                    met.wait();
                    for _ in 0..4 {
                        let mut got = Vec::new();
                        r.read_all(&key(i), vf(&mut |v| got.push(v.to_vec())))
                            .unwrap();
                        if !whole(&got) {
                            wrong.push(format!("read_all of {i}: {} values", got.len()));
                        }
                        got.clear();
                        r.scan(&key(i), 1, kv(&mut |_, v| got.push(v.to_vec())))
                            .unwrap();
                        if !whole(&got) {
                            wrong.push(format!("scan of {i}: {} values", got.len()));
                        }
                        let n = r.count(&key(i)).unwrap() as usize;
                        if n != 1 && n != before.len() {
                            wrong.push(format!("count of {i}: {n}"));
                        }
                    }
                }
                wrong
            });
            let given: Vec<_> = writers.into_iter().map(|h| h.join().unwrap()).collect();
            (given, reader.join().unwrap())
        });
        let mut twice = 0;
        for i in 0..KEYS {
            let mut all: Vec<Vec<u8>> = given.iter().flat_map(|g| g[i].clone()).collect();
            db.read_all(&key(i), vf(&mut |v| all.push(v.to_vec())))
                .unwrap();
            let mut want = before.clone();
            want.extend((0..THREADS).map(|t| format!("token-{t}").into_bytes()));
            all.sort();
            want.sort();
            twice += usize::from(all != want);
            let whole = given.iter().filter(|g| g[i] == before).count();
            assert!(all != want || whole == 1, "{what}: key {i}, handed apart");
        }
        assert_eq!(twice, 0, "{what}: keys with a value given twice or lost");
        assert!(
            wrong.is_empty(),
            "{what}: {} reads of no state the key had, the first {}",
            wrong.len(),
            wrong[0]
        );
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
