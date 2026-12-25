use super::*;

/// One write of a log: a key and its value, none for a delete.
type Wrote = (Vec<u8>, Option<Vec<u8>>);

/// The frames of a log file, laid batch by batch.
struct Stream {
    id: u64,
    /// The header and the frames behind it, as a log without pages.
    bytes: Vec<u8>,
    /// The number the next frame takes.
    seq: u64,
}

impl Stream {
    /// A file of id `id` whose header says `kind`, from sequence `seq` on.
    fn new(kind: u8, id: u64, seq: u64) -> Stream {
        Stream {
            id,
            bytes: wal_header(kind | WAL_PAGED).to_vec(),
            seq,
        }
    }

    /// A batch behind its commit frame, as a store lays one.
    fn batch(&mut self, writes: &[Wrote]) {
        self.numbered(writes, |first, i| first + i);
    }

    /// `batch`, whose `i`th record is numbered `number(first, i)`, the commit
    /// frame past as many as there are.
    fn numbered(&mut self, writes: &[Wrote], number: impl Fn(u64, u64) -> u64) {
        let at = self.bytes.len();
        for (i, (k, v)) in writes.iter().enumerate() {
            let kind = if v.is_some() { WAL_PUT } else { WAL_DEL };
            let seq = number(self.seq, i as u64);
            wal_record(&mut self.bytes, seq, kind, k, v.as_deref().unwrap_or(&[]));
        }
        self.commit(at, writes.len() as u64);
    }

    /// The commit frame of the batch from `at` on, of `records` frames.
    fn commit(&mut self, at: usize, records: u64) {
        let seq = self.seq + records;
        let seed = wal_seed(self.id);
        wal_frame(&mut self.bytes, at, seq, seed, WAL_COMMIT, &[], &[]);
        self.seq = seq + 1;
    }

    /// The file, its frames laid in pages.
    fn file(&self) -> Vec<u8> {
        let (head, frames) = self.bytes.split_at(WAL_MAGIC.len());
        let mut file = head.to_vec();
        file.extend_from_slice(&wal_page_header(self.id, 0, 0));
        let mut laid = Vec::new();
        wal_lay(&mut laid, file.len() as u64, frames, self.id, self.seq);
        file.extend_from_slice(&laid);
        file
    }
}

/// A log file laid as a store lays one: `batches`, each behind its commit
/// frame, from sequence `seq` on. Answers the sequence past them.
fn lay(path: &Path, id: u64, seq: u64, batches: &[Vec<Wrote>]) -> u64 {
    let mut stream = Stream::new(WAL_CHAINED, id, seq);
    for b in batches {
        stream.batch(b);
    }
    std::fs::write(path, stream.file()).unwrap();
    stream.seq
}

/// The proof for a table of this test's, written on its one thread.
fn w() -> Writing<'static> {
    // SAFETY: as above; no two are used at once.
    unsafe { Writing::for_test() }
}

fn shape(seed: u64) -> BlockShape {
    BlockShape {
        index_populated: false,
        seed: flatindex::Seed::from_words([seed, 2]),
        pool: None,
        tables: None,
    }
}

/// The table an open makes of the log files `logs`, and the table it made
/// before there was one: the same records laid into a hashed table.
struct Both {
    found: MemTable,
    hashed: MemTable,
    keys: std::collections::BTreeSet<Vec<u8>>,
    /// The records that lie whole in their file, and those the notes copied.
    whole: usize,
    copied: usize,
}

fn both(name: &str, logs: &[Vec<Vec<Wrote>>]) -> Both {
    let dir = std::env::temp_dir().join(format!("supdb-next-found-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rd = Readers::new(false);
    let shape = shape(0x5eed);
    let hashed = MemTable::new(shape.clone()).unwrap();
    let mut found = FoundLog::new(shape.seed);
    let mut keys = std::collections::BTreeSet::new();
    let mut seq = 7;
    for (id, batches) in logs.iter().enumerate() {
        let path = Db::wal_path(&dir, id as u64);
        let end = lay(&path, id as u64, seq, batches);
        let log = LogMap::open(&path).unwrap().expect("the file laid above");
        let got = Wal::replay(
            Some(&log),
            &path,
            id as u64,
            seq,
            seq,
            id == 0,
            None,
            None,
            &mut None,
            &Default::default(),
            |kind, _, k, v| {
                let hash = hashed.hash(k);
                let del = kind == WAL_DEL;
                if del {
                    let n = MemTable::DELETE_BYTES;
                    hashed.room(w(), k.len(), n, &rd).unwrap();
                    hashed.delete(w(), hash, k, &rd);
                } else {
                    let n = MemTable::append_bytes(v);
                    hashed.room(w(), k.len(), n, &rd).unwrap();
                    hashed.append(w(), hash, k, v, &rd);
                }
                keys.insert(k.to_vec());
            },
            |n, _| Ok(n),
        )
        .unwrap();
        assert_eq!((got.0, got.2), (end, false), "premise: every batch applies");
        let told = found
            .read(&path, log, id as u64, seq, None, id == 0, &[], |n, _| Ok(n))
            .unwrap();
        assert_eq!((told.next, told.end, told.ended), got);
        seq = end;
    }
    let copied = found.made_of().1;
    let whole = found.len() - copied;
    hashed.commit(w());
    let found = MemTable::of_found(w(), shape, found, 7);
    let _ = std::fs::remove_dir_all(&dir);
    Both {
        found,
        hashed,
        keys,
        whole,
        copied,
    }
}

/// A key's chain as a reader has it: the live values, oldest first, whether
/// a tombstone cuts it, and whether one is anywhere in it.
fn chain(t: &MemTable, e: Entry<'_>) -> (Vec<Vec<u8>>, bool, bool) {
    let (offs, cut) = t.live_chain(e, SEE_ALL);
    (
        offs.iter().map(|&o| t.value_at(o).to_vec()).collect(),
        cut,
        t.has_tomb(e, SEE_ALL),
    )
}

impl Both {
    /// Every read a reader makes of a frozen table by key, the same of the
    /// two: the entry's key, its chain, the walks of a short one, and none
    /// for a key neither holds.
    fn read_alike(&self, when: &str) {
        for k in &self.keys {
            let hash = self.hashed.hash(k);
            assert_eq!(hash, self.found.hash(k), "one seed");
            let h = self.hashed.get_with(hash, k, MemTable::ALL).unwrap();
            let f = self.found.get_with(hash, k, MemTable::ALL).unwrap();
            assert_eq!(self.found.key_of(f), k.as_slice(), "{when}");
            assert_eq!(f.key_len(), k.len() as u32);
            assert_eq!(
                chain(&self.found, f),
                chain(&self.hashed, h),
                "{when}: {k:?}"
            );
            let slot = self.found.slot_of(k, MemTable::ALL).unwrap();
            assert_eq!(self.found.entry(slot).head, f.head);
            let mut a = [0; LIVE_SMALL];
            let mut b = [0; LIVE_SMALL];
            let small = self.found.live_offs_small(f, SEE_ALL, &mut a);
            assert_eq!(small, self.hashed.live_offs_small(h, SEE_ALL, &mut b));
            for i in 0..small.map_or(0, |s| s.0) {
                assert_eq!(self.found.value_at(a[i]), self.hashed.value_at(b[i]));
            }
            assert_eq!(
                self.found
                    .put_value_off(f, SEE_ALL)
                    .map(|o| self.found.value_at(o as usize)),
                self.hashed
                    .put_value_off(h, SEE_ALL)
                    .map(|o| self.hashed.value_at(o as usize)),
            );
            // A key beside it, which neither holds unless it was written.
            let mut other = k.clone();
            other.push(0);
            assert_eq!(
                self.found
                    .get_with(self.found.hash(&other), &other, MemTable::ALL)
                    .is_some(),
                self.keys.contains(&other)
            );
        }
        assert_eq!(self.found.tombs() > 0, self.hashed.tombs() > 0);
        assert!(!self.found.is_empty() || self.keys.is_empty());
    }

    /// The keys a scan takes of either: the least at or past its start, each
    /// by its newest record, and the last of them said wherever there are
    /// more past it.
    fn windows_alike(&self, when: &str) {
        let keys: Vec<&[u8]> = self.keys.iter().map(|k| k.as_slice()).collect();
        let mut draw = draws(11);
        for i in 0..12 {
            let mut from = match i {
                0 => Vec::new(),
                1 => vec![0xff; 40],
                _ => keys[draw(keys.len() as u64) as usize].to_vec(),
            };
            match draw(3) {
                0 => from.push(0),
                1 => drop(from.pop()),
                _ => {}
            }
            let left = &keys[keys.partition_point(|k| *k < from.as_slice())..];
            for want in [1, 2, 30, 1_000, left.len().max(1), left.len() + 1] {
                for t in [&self.found, &self.hashed] {
                    let (slots, last) = t.window(t.len(), &from, want);
                    let got: Vec<&[u8]> = slots
                        .iter()
                        .map(|&i| t.key_of(t.entry(i as usize)))
                        .collect();
                    assert!(got == left[..left.len().min(want)], "{when}: {want} keys");
                    for (&k, &i) in got.iter().zip(&slots) {
                        assert_eq!(t.slot_of(k, MemTable::ALL), Some(i as usize), "{when}");
                    }
                    match last {
                        Some(k) => assert!(got.len() == want && got.last() == Some(&k), "{when}"),
                        None => assert!(left.len() <= want, "{when}: more keys than it says"),
                    }
                }
            }
        }
    }

    /// What the seal writes of the two is the same: each key once, in order,
    /// and the copy of its whole chain.
    fn seal_alike(&self) {
        let order = |t: &MemTable| t.slots_in_key_order(true.into()).to_vec();
        let (f, h) = (order(&self.found), order(&self.hashed));
        let keys = |t: &MemTable, o: &[u32]| -> Vec<Vec<u8>> {
            o.iter()
                .map(|&i| t.key_of(t.entry(i as usize)).to_vec())
                .collect()
        };
        let want: Vec<Vec<u8>> = self.keys.iter().cloned().collect();
        assert_eq!(keys(&self.hashed, &h), want);
        assert_eq!(keys(&self.found, &f), want);
        // What says whether the seal cuts its pieces at a segment's limit: a
        // record's room for each write, and no less than the laid table's.
        assert!(self.found.records_most(100) >= self.hashed.records_most(100));
        let fs = Snapshot::from_frozen(&self.found, &f, None).unwrap();
        let hs = Snapshot::from_frozen(&self.hashed, &h, None).unwrap();
        for (a, b) in fs.ents.iter().zip(&hs.ents) {
            assert_eq!(fs.key_of(a), hs.key_of(b));
            let vals = |s: &Snapshot, e: &SnapKey| {
                let mut v: Vec<Vec<u8>> = Vec::new();
                s.run_values(e.frun, SEE_ALL, |x| v.push(x.to_vec()));
                (v, s.run_has_tomb(e.frun, SEE_ALL), s.arena.run(e.frun).0)
            };
            assert_eq!(vals(&fs, a), vals(&hs, b), "{:?}", fs.key_of(a));
        }
        assert_eq!(fs.ents.len(), hs.ents.len());
        // The copy a scan makes of the table's keys, each once.
        let scan = Snapshot::copy_bytes(&self.found, f.len()).unwrap();
        assert!(fs.arena.len() <= scan);
    }
}

fn draws(mut x: u64) -> impl FnMut(u64) -> u64 {
    move |n| {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (x >> 33) % n
    }
}

/// The table an open makes of a found log reads as the table a replay lays
/// of the same records, before an order is taken of it and after, and the
/// seal writes the same of both: over two files and more records than a
/// block of the notes holds, with keys written once and many times, keys of
/// no bytes, of a few and of the most a key holds, keys that agree in the
/// sixteen bytes a sort starts with, empty values, values of pages, deletes
/// of keys the log holds and of keys it does not, and frames that cross a
/// page's end in their bodies and in their headers.
#[test]
fn a_found_log_reads_as_the_table_of_its_records() {
    let mut draw = draws(0xf0_0d);
    let mut pool: Vec<Vec<u8>> = vec![Vec::new(), vec![7; MAX_KEY_LEN], b"a".to_vec()];
    for i in 0..9_000u32 {
        let mut k = format!("{:016}", i.wrapping_mul(2_654_435_761)).into_bytes();
        match draw(12) {
            0 => k.truncate(1 + draw(15) as usize),
            1 => k.extend_from_slice(&[0; 3][..1 + draw(3) as usize]),
            2 => k.extend((0..draw(300)).map(|j| j as u8)),
            _ => {}
        }
        pool.push(k);
    }
    let mut value = {
        let mut draw = draws(3);
        move || -> Vec<u8> {
            let n = match draw(400) {
                0 => 9_000 + draw(70_000),
                1..=30 => 0,
                _ => draw(60),
            };
            (0..n).map(|j| (j + n) as u8).collect()
        }
    };
    let mut logs = Vec::new();
    for _ in 0..2 {
        let mut batches = Vec::new();
        let mut n = 0;
        while n < FOUND_BLOCK + 5_000 {
            let mut b: Vec<Wrote> = Vec::new();
            for _ in 0..1 + draw(700) {
                // A few keys written over and over, and the pool's rest.
                let k = if draw(20) == 0 {
                    pool[draw(6) as usize].clone()
                } else {
                    pool[draw(pool.len() as u64) as usize].clone()
                };
                match draw(10) {
                    0 => b.push((k, None)),
                    1..=6 => {
                        // As a put of a key the store may hold is logged.
                        b.push((k.clone(), None));
                        b.push((k, Some(value())));
                    }
                    _ => b.push((k, Some(value()))),
                }
            }
            n += b.len();
            batches.push(b);
        }
        logs.push(batches);
    }
    let t = both("reads", &logs);
    assert!(
        t.found.len() > 2 * FOUND_BLOCK && t.copied > 500 && t.whole > 20 * t.copied,
        "premise: {} records, {} whole in the file and {} copied",
        t.found.len(),
        t.whole,
        t.copied
    );
    assert!(t.keys.contains(&Vec::new()) && t.keys.contains(&vec![7; MAX_KEY_LEN]));
    t.read_alike("before an order");
    t.windows_alike("before an order");
    t.seal_alike();
    t.read_alike("after one");
    t.windows_alike("after one");
}

/// How an open is to read a log file (`FoundLog::read`), and which of them.
#[derive(Clone, Copy)]
struct Asked<'a> {
    id: u64,
    from: u64,
    first: bool,
    runs: &'a [(u64, Vec<u8>)],
    /// Up to where a run holds the numbers a gap leaves.
    filled: u64,
}

/// What came of a file read both ways.
#[derive(Default, Clone, Copy, Debug)]
struct Came {
    refused: usize,
    ended: usize,
    records: usize,
    /// The stretches walked apart, the mappings they are read by, and those
    /// walked again.
    parts: usize,
    maps: usize,
    again: usize,
    /// The records read from pages of the process's own, in doubt of the
    /// device, and those of such a read that were not.
    own: usize,
    left: usize,
    /// The reads in doubt from inside a batch, which are refused.
    inside: usize,
    /// The files the device was held to what was read of them in doubt.
    asked: usize,
}

impl std::ops::AddAssign for Came {
    fn add_assign(&mut self, c: Came) {
        self.refused += c.refused;
        self.ended += c.ended;
        self.records += c.records;
        self.parts += c.parts;
        self.maps += c.maps;
        self.again += c.again;
        self.own += c.own;
        self.left += c.left;
        self.inside += c.inside;
        self.asked += c.asked;
    }
}

/// The bytes `file` read as a log file by the walk that notes its records,
/// held to the replay that hands them on: the same answer, or the same
/// refusal in the same words, the same said of the file, and the same
/// records in order, each behind the one of its key before it.
fn read_as_replayed(dir: &Path, file: &[u8], ask: Asked<'_>, when: &str) -> Came {
    let Asked { id, runs, .. } = ask;
    let path = Db::wal_path(dir, id);
    std::fs::write(&path, file).unwrap();
    let fill = |next: u64, upto: u64| Ok(next.max(ask.filled.min(upto)));
    let mut told = Told {
        next: 0,
        end: 0,
        ended: false,
        named: 0,
        commits: 0,
        covered: 0,
        stale: 0,
        most: Vec::new(),
    };
    let mut named = 0;
    let mut last: Option<u64> = None;
    let mut recs: Vec<Wrote> = Vec::new();
    // The number each batch begins with, and the records before it.
    let mut firsts: Vec<(u64, usize)> = Vec::new();
    let want = Wal::replay(
        LogMap::open(&path).unwrap().as_ref(),
        &path,
        id,
        ask.from,
        ask.from,
        ask.first,
        None,
        Some(&mut named),
        &mut None,
        &Default::default(),
        |kind, seq, k, v| {
            if last.map(|s| s + 1) != Some(seq) {
                told.commits += 1;
                firsts.push((seq, recs.len()));
            }
            last = Some(seq);
            let del = kind == WAL_DEL;
            if del && stale_delete(runs, seq, k) {
                told.stale += 1;
                return;
            }
            if k > told.most.as_slice() {
                told.most = k.to_vec();
            }
            recs.push((k.to_vec(), (!del).then(|| v.to_vec())));
        },
        fill,
    );
    let mut came = Came::default();
    let Some(log) = LogMap::open(&path).unwrap() else {
        assert_eq!(want.unwrap(), (ask.from, 0, false), "{when}: an empty file");
        return came;
    };
    let seed = flatindex::Seed::from_words([id, 5]);
    let mut found = FoundLog::new(seed);
    AGAIN.with(|n| n.set(0));
    let got = found.read(&path, log, id, ask.from, None, ask.first, runs, fill);
    came.again = AGAIN.with(|n| n.get());
    // And in doubt of the device from a batch on, or from past the last.
    let nth = (file.len() as u64 ^ ask.from) as usize % (firsts.len() + 1);
    let end = (u64::MAX, recs.len());
    let doubt = firsts.get(nth).copied().unwrap_or(end);
    let log = LogMap::left(&path, true).unwrap().unwrap();
    let mut own = FoundLog::new(seed);
    let theirs = own.read(
        &path,
        log,
        id,
        ask.from,
        Some(doubt.0),
        ask.first,
        runs,
        fill,
    );
    let same = |a: &Result<Told>, b: &Result<Told>| match (a, b) {
        (Ok(a), Ok(b)) => a.same(b),
        (Err(a), Err(b)) => (a.kind(), a.to_string()) == (b.kind(), b.to_string()),
        _ => false,
    };
    let inside = |e: &std::io::Error| e.to_string().contains("inside a batch");
    match &theirs {
        // A walk from inside a batch is from where no sync's word can be.
        Err(e) if inside(e) && doubt.0 == ask.from => came.inside = 1,
        _ => assert!(same(&got, &theirs), "{when}: in doubt from {}", doubt.0),
    }
    if theirs.is_ok() {
        came.own = recs.len() - doubt.1;
        came.left = doubt.1;
        read_from_its_own(&own, &path, doubt, &recs, when);
    }
    let (want, got) = match (want, got) {
        (Ok(want), Ok(got)) => (want, got),
        (Err(want), Err(got)) => {
            assert_eq!(got.to_string(), want.to_string(), "{when}");
            assert_eq!(got.kind(), want.kind(), "{when}");
            came.refused = 1;
            return came;
        }
        (want, got) => panic!(
            "{when}: {want:?} replayed, and {:?} read",
            got.map(|t| t.next)
        ),
    };
    assert_eq!((got.next, got.end, got.ended), want, "{when}");
    assert_eq!(got.named, named, "{when}");
    assert_eq!(
        (got.commits, got.stale),
        (told.commits, told.stale),
        "{when}"
    );
    assert!(got.most == told.most, "{when}: the greatest key");
    assert_eq!(found.len(), recs.len(), "{when}");
    let mut newest = std::collections::HashMap::new();
    for (i, (k, v)) in recs.iter().enumerate() {
        let r = found.rec(i);
        let same = r.key == k && r.del == v.is_none() && r.value == v.as_deref().unwrap_or(&[]);
        assert!(same, "{when}: record {i}");
        assert_eq!(found.before(i), newest.insert(k, i), "{when}: before {i}");
    }
    for (k, i) in newest {
        assert_eq!(found.find(seed.table_hash(k), k), Some(i), "{when}: {k:?}");
    }
    came.ended = usize::from(got.ended);
    came.records = recs.len();
    came.parts = found.made_of().0;
    came.maps = found.mappings();
    // The other read of the file lets go of it first: pages one more mapping
    // holds are not given back.
    drop(found);
    if let Ok(told) = &theirs {
        let batches = firsts.len() - nth;
        came.asked = asked_of_the_device(own, &path, file, (ask.from, told), batches, when);
    }
    came
}

impl Told {
    fn same(&self, o: &Told) -> bool {
        (self.next, self.end, self.ended, self.named) == (o.next, o.end, o.ended, o.named)
            && (self.commits, self.covered) == (o.commits, o.covered)
            && (self.stale, &self.most) == (o.stale, &o.most)
    }
}

/// The records `recs` of the log file at `path`, read into `own` in doubt of
/// the device from the number `doubt` says on, which the records from the
/// place it says hold: those read as they did once the file reads as nothing
/// but zeroes, and the ones before them until then.
fn read_from_its_own(own: &FoundLog, path: &Path, doubt: (u64, usize), recs: &[Wrote], when: &str) {
    let alike = |i: usize| {
        let (k, v) = &recs[i];
        let r = own.rec(i);
        assert!(
            r.key == k && r.del == v.is_none() && r.value == v.as_deref().unwrap_or(&[]),
            "{when}: record {i}, in doubt from {doubt:?}"
        );
    };
    assert_eq!(own.len(), recs.len(), "{when}: in doubt from {doubt:?}");
    (0..recs.len()).for_each(alike);
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let kept = std::fs::read(path).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&f, &vec![0; kept.len()], 0).unwrap();
    (doubt.1..recs.len()).for_each(alike);
    std::os::unix::fs::FileExt::write_all_at(&f, &kept, 0).unwrap();
}

/// What a read in doubt keeps of the log file at `path`, whose bytes are `file`,
/// to hold the device to, where the slot covers all below the first number of
/// `told` and `batches` of what was read are in doubt: that many commits, up to
/// the last batch's end. A file that is on the device as it was read is let be;
/// one that is not, in one byte of what is in doubt, is made anew with what
/// was read, and with whatever it holds before that; and so is one whose pages
/// the kernel does not give back, which may read as the cache has them. Answers
/// whether there was anything to ask.
fn asked_of_the_device(
    mut own: FoundLog,
    path: &Path,
    file: &[u8],
    (from, told): (u64, &Told),
    batches: usize,
    when: &str,
) -> usize {
    use std::os::unix::fs::{FileExt, MetadataExt};
    let read = own.doubted();
    drop(own);
    let Some(read) = read else {
        let none = batches == 0 || told.next == from;
        assert!(none, "{when}: {batches} batches nobody keeps");
        return 0;
    };
    assert_eq!(
        read.commits() as usize,
        batches,
        "{when}: the commits in doubt"
    );
    let kept = read.of(path).expect("the file read");
    let (at, end) = kept.reach();
    assert_eq!(end, told.end as usize, "{when}: up to the last batch's end");
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    f.sync_all().unwrap();
    let ino = |p: &Path| std::fs::metadata(p).unwrap().ino();
    let was = ino(path);
    let ask = || {
        let f = crate::db::vault::open_rw(path).unwrap();
        kept.synced(&f).unwrap()
    };
    assert!(!ask(), "{when}: a file the device has is made anew");
    assert_eq!(
        (ino(path), std::fs::read(path).unwrap()),
        (was, file.to_vec())
    );
    let one = at + (told.next as usize).wrapping_mul(7919) % (end - at);
    f.write_all_at(&[!file[one]], one as u64).unwrap();
    f.sync_all().unwrap();
    assert!(ask(), "{when}: byte {one} is not what was read, and let be");
    assert_ne!(ino(path), was, "{when}: written over where it lies");
    let anew = |why: &str| {
        let is = std::fs::read(path).unwrap();
        assert!(is == file[..end], "{when}: made anew, {why}");
    };
    anew("where the device has another byte");
    // Which a filesystem that is memory has no device to answer for.
    if !crate::db::vault::open(path).unwrap().in_memory() {
        let now = ino(path);
        let other = LogMap::open(path).unwrap().expect("a file with a batch");
        let read = other.bytes().iter().fold(0u8, |s, b| s.wrapping_add(*b));
        assert!(ask(), "{when}: held by another mapping, {read}, and let be");
        assert_ne!(ino(path), now, "{when}: held by another mapping");
        anew("where the pages are held");
    }
    std::fs::write(path, file).unwrap();
    1
}

/// Bytes for a value of the log `s`, whose batches end at `ends`, that read
/// as frames of it: some of its own; batches of the numbers it comes to
/// about there, whole and with right checksums; a commit frame, and behind
/// it one that says it holds all that follows; commits of the last two
/// numbers there are; one under another file's seed; and a frame of a kind
/// this release does not read, in a batch that checks.
fn crafted(s: &Stream, ends: &[usize], draw: &mut impl FnMut(u64) -> u64) -> Vec<u8> {
    let mut t = Stream {
        id: s.id,
        bytes: vec![0xc3; draw(40) as usize],
        seq: (s.seq + draw(8)).saturating_sub(4),
    };
    let seed = wal_seed(s.id);
    match draw(8) {
        0 => {
            let a = draw(ends.len() as u64) as usize;
            let b = (a + 1 + draw(4) as usize).min(ends.len() - 1);
            t.bytes.extend_from_slice(&s.bytes[ends[a.min(b)]..ends[b]]);
        }
        1 | 2 => {
            for _ in 0..1 + draw(5) {
                let one = (b"crafted".to_vec(), Some(vec![1; draw(20) as usize]));
                t.batch(&vec![one; draw(4) as usize]);
            }
        }
        3 | 4 => {
            t.batch(&[]);
            let len = [draw(90_000), draw(5_000), 13][draw(3) as usize] as u32;
            t.bytes.extend_from_slice(&len.to_le_bytes());
            t.bytes.extend_from_slice(&[0; 4]);
            t.bytes.extend_from_slice(&t.seq.to_le_bytes());
            t.bytes
                .push([WAL_PUT, WAL_DEL, WAL_COMMIT, 9][draw(4) as usize]);
            t.bytes.push(draw(256) as u8);
        }
        5 => {
            for seq in [u64::MAX - 1, u64::MAX] {
                let at = t.bytes.len();
                wal_frame(&mut t.bytes, at, seq, seed, WAL_COMMIT, &[], &[]);
            }
        }
        6 => {
            t.id += 1;
            t.batch(&[]);
        }
        _ => {
            t.batch(&[]);
            let at = t.bytes.len();
            wal_frame(&mut t.bytes, at, t.seq, seed, 7, b"newer", b"");
            t.commit(at, 1);
        }
    }
    t.bytes
}

/// A value is a value whatever it holds. Logs with frames in their values
/// made to be taken for the log's own (`crafted`), under every kind of header
/// and over gaps that a run fills and that nothing does, read as they replay:
/// each as it is or damaged. Among them a value of nothing but commits of the
/// last numbers there are, one behind another, where a thread that began
/// behind the first of two counted on past the second; one of zeros and ones
/// as long as a stretch, every place of which names a frame that ends in the
/// file; and one of commits that are each followed by the header of a frame
/// as long as the rest of it, which a thread that begins there copies no more
/// of than a stretch or two.
#[test]
fn a_log_with_frames_made_up_in_its_values_is_the_log_replayed() {
    let dir = std::env::temp_dir().join(format!("supdb-next-found-made-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut all = Came::default();
    for seed in 0..400u64 {
        let mut draw = draws(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x0dd);
        let kind = [WAL_CHAINED, WAL_LOOSE, WAL_LOOSE_RUN][draw(3) as usize];
        let mut s = Stream::new(kind, draw(5), 1 + draw(50));
        let begin = s.seq;
        let mut ends = vec![s.bytes.len()];
        for _ in 0..4 + draw(60) {
            if draw(90) == 0 {
                s.seq += 1 + draw(30);
            }
            let n = [0, 60 + draw(200), draw(12)][(draw(9) as usize).min(2)];
            let mut b: Vec<Wrote> = Vec::new();
            for _ in 0..n {
                let k = format!("k{:03}", draw(200)).into_bytes();
                b.push(match draw(24) {
                    0..=4 => (k, None),
                    5..=7 => (k, Some(crafted(&s, &ends, &mut draw))),
                    8 => (k, Some(vec![7; draw(9_000) as usize])),
                    _ => (k, Some(vec![draw(256) as u8; draw(100) as usize])),
                });
            }
            s.batch(&b);
            ends.push(s.bytes.len());
        }
        let mut file = s.file();
        let len = file.len() as u64;
        match draw(5) {
            0 => file.truncate(1 + draw(len) as usize),
            1 => file[draw(len) as usize] ^= 1 << draw(8),
            2 => file.resize(file.len() + draw(90_000) as usize, 0),
            _ => {}
        }
        let runs = [(begin + draw(400), b"k100".to_vec()), (3, b"k0".to_vec())];
        let ask = Asked {
            id: s.id,
            from: begin + [0, 0, draw(s.seq)][draw(3) as usize],
            first: draw(2) == 0,
            runs: &runs[..[0, 0, 2][draw(3) as usize]],
            filled: [0, 0, draw(s.seq), u64::MAX][draw(4) as usize],
        };
        all += read_as_replayed(&dir, &file, ask, &format!("log {seed}"));
    }
    assert!(
        all.refused > 20 && all.records > 20_000 && all.parts > 500 && all.again > 40,
        "premise: every answer given often: {all:?}"
    );
    assert!(
        all.own > 5_000 && all.left > 5_000 && all.asked > 50,
        "premise: both sides of a doubt read often: {all:?}"
    );

    let mut pairs = Vec::new();
    while pairs.len() < 30 * 4_080 {
        for seq in [u64::MAX - 1, u64::MAX] {
            let at = pairs.len();
            wal_frame(&mut pairs, at, seq, wal_seed(3), WAL_COMMIT, &[], &[]);
        }
    }
    let mut draw = draws(9);
    let mask = (0..200_000).map(|_| draw(2) as u8).collect();
    let mut rests = Vec::new();
    while rests.len() < 199_000 {
        let at = rests.len();
        wal_frame(&mut rests, at, 1 << 40, wal_seed(3), WAL_COMMIT, &[], &[]);
        let rest = 200_000 - rests.len() - FRAME_HEADER;
        rests.extend_from_slice(&(rest as u32).to_le_bytes());
        rests.extend_from_slice(&[0; 4]);
    }
    rests.resize(200_000, 0);
    let long = [
        ("the last numbers", pairs),
        ("a mask", mask),
        ("the rest of the value", rests),
    ];
    for (name, long) in long {
        let mut s = Stream::new(WAL_CHAINED, 3, 1);
        s.batch(&[(b"before".to_vec(), Some(vec![1; 9]))]);
        s.batch(&[(b"long".to_vec(), Some(long))]);
        s.batch(&[(b"after".to_vec(), None)]);
        let ask = Asked {
            id: 3,
            from: 1,
            first: true,
            runs: &[],
            filled: 0,
        };
        let came = read_as_replayed(&dir, &s.file(), ask, name);
        assert_eq!((came.records, came.refused), (3, 0), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The walk that notes a log's records reads every file as the replay does
/// that lays them, the file cut in stretches and a thread at each: over
/// batches from one record to more than some stretches hold, values that
/// hold frames of the log itself, batches numbered past a gap that a run
/// fills, in part or whole, and one that nothing does, under each kind of
/// header, a batch numbered as no writer numbers one, a frame this release
/// does not read, deletes a run makes stale, a walk from inside a batch and
/// from past the log's end, and room or a last life's pages behind it; each
/// whole, cut short, and with a bit changed.
#[test]
fn a_log_read_in_stretches_is_the_log_replayed() {
    let dir = std::env::temp_dir().join(format!("supdb-next-found-cut-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let id = 7;
    let runs = [(1_400, b"key0150".to_vec()), (90, b"key0020".to_vec())];
    let plain = Asked {
        id,
        from: 5,
        first: true,
        runs: &[],
        filled: 0,
    };
    let mut draw = draws(0xcab);
    // A batch of `n` records, a few keys written again and again among them.
    let mut some = |n: u64, most: u64| -> Vec<Wrote> {
        let rec = |_| {
            let mut k = format!("key{:04}", draw(300)).into_bytes();
            match draw(20) {
                0 => k.clear(),
                1 => k.extend_from_slice(b", and more than sixteen bytes of it"),
                2 => k.push(draw(3) as u8),
                _ => {}
            }
            let v = (0..draw(most)).map(|j| (j ^ n) as u8).collect();
            (k, (draw(4) > 0).then_some(v))
        };
        (0..n).map(rec).collect()
    };
    let mut files: Vec<(&str, Stream, Asked<'_>)> = Vec::new();
    let mut shapes = draws(0x5a);
    let mut small = |s: &mut Stream, batches: u64| {
        for _ in 0..batches {
            s.batch(&some(1 + shapes(30), 120));
        }
    };
    let start = |kind: u8| Stream::new(kind, id, 5);

    let mut s = start(WAL_CHAINED);
    small(&mut s, 80);
    let (all, end) = (s.bytes.clone(), s.seq);
    let again = |kind: u8| Stream {
        id,
        bytes: [&wal_header(kind | WAL_PAGED)[..], &all[WAL_MAGIC.len()..]].concat(),
        seq: end,
    };
    files.push(("small batches", s, plain));
    for from in [6, 300, end / 2, end - 1, end, end + 40] {
        files.push((
            "a walk from inside",
            again(WAL_LOOSE),
            Asked { from, ..plain },
        ));
    }
    let stale = Asked {
        runs: &runs,
        ..plain
    };
    files.push(("stale deletes", again(WAL_CHAINED), stale));

    // A gap at the file's start and one behind some of its stretches.
    for kind in [WAL_CHAINED, WAL_LOOSE, WAL_LOOSE_RUN] {
        for (first, filled) in [(true, 0), (false, 0), (false, 20), (false, u64::MAX)] {
            for before in [0, 30] {
                let mut s = start(kind);
                small(&mut s, before);
                s.seq += 40;
                small(&mut s, 45);
                let ask = Asked {
                    first,
                    filled,
                    ..plain
                };
                files.push(("a gap", s, ask));
            }
        }
    }

    let mut s = start(WAL_CHAINED);
    for n in [1, 700, 2, 1_100, 30] {
        let mut b: Vec<Wrote> = Vec::new();
        b.resize(n, (b"key0007".to_vec(), Some(vec![9; 60])));
        s.batch(&b);
    }
    files.push(("batches longer than a stretch", s, plain));

    let mut s = start(WAL_CHAINED);
    let mut ends = vec![s.bytes.len()];
    for i in 0..60 {
        // The end of a batch before and its commit frame, whose own checksum
        // holds wherever it stands, as a value; and frames cut off short.
        let mut b = vec![(b"in".to_vec(), Some(vec![i; 30]))];
        if ends.len() > 3 {
            let at = ends.len() - 3;
            let end = ends[at + 1] + 7 * usize::from(i % 3 == 0);
            b.push((b"frames".to_vec(), Some(s.bytes[ends[at]..end].to_vec())));
        }
        b.push((b"key0001".to_vec(), None));
        s.batch(&b);
        ends.push(s.bytes.len());
        if i % 8 == 7 {
            // The frames grow with the frames in them.
            ends.truncate(1);
            ends.push(s.bytes.len());
        }
    }
    small(&mut s, 30);
    files.push(("frames in the values", s, plain));

    let mut s = start(WAL_CHAINED);
    small(&mut s, 30);
    let n = s.seq;
    s.numbered(&vec![(b"key".to_vec(), None); 12], |first, i| {
        first + 11 - i
    });
    let odd = s.seq;
    small(&mut s, 40);
    files.push(("numbers that fall", s, plain));
    for from in [n + 3, odd - 1, odd] {
        let mut s = again(WAL_CHAINED);
        s.numbered(&vec![(b"key".to_vec(), None); 12], |_, i| i % 4);
        let from = from.max(s.seq);
        s.batch(&[(b"after".to_vec(), None)]);
        files.push((
            "numbers that fall below the walk",
            s,
            Asked { from, ..plain },
        ));
    }

    let mut s = start(WAL_CHAINED);
    small(&mut s, 45);
    let at = s.bytes.len();
    let seed = wal_seed(id);
    wal_record(&mut s.bytes, s.seq, WAL_PUT, b"key", b"value");
    wal_frame(&mut s.bytes, at, s.seq + 1, seed, 7, b"newer", b"");
    s.commit(at, 2);
    small(&mut s, 40);
    files.push(("a frame of a kind this release does not read", s, plain));

    // No release writes a key past the longest a store holds, and the table
    // names a key's length in no more bits than that takes.
    for (name, len) in [
        ("the longest key", MAX_KEY_LEN),
        ("a key past the longest", MAX_KEY_LEN + 1),
    ] {
        let mut s = start(WAL_CHAINED);
        small(&mut s, 45);
        s.batch(&[(vec![b'k'; len], Some(b"value".to_vec()))]);
        small(&mut s, 40);
        files.push((name, s, plain));
    }

    let (mut all, mut whole) = (Came::default(), Came::default());
    let mut draw = draws(0xbad);
    let mut check = |name: &str, file: &[u8], ask: Asked<'_>| {
        let came = read_as_replayed(&dir, file, ask, &format!("{name}, whole"));
        let len = file.len() as u64;
        for i in 0..24 {
            // Anywhere, and at a page's end or a few bytes around it.
            let page = draw(len / WAL_PAGE + 1) * WAL_PAGE;
            let cut = match i % 3 {
                0 => draw(len),
                1 => page.min(len),
                _ => (page + draw(40)).min(len),
            };
            let when = format!("{name}, cut at {cut} of {len}");
            all += read_as_replayed(&dir, &file[..cut as usize], ask, &when);
            let (at, bit) = (draw(len), draw(8));
            let mut bad = file.to_vec();
            bad[at as usize] ^= 1 << bit;
            let when = format!("{name}, bit {bit} of byte {at} of {len} changed");
            all += read_as_replayed(&dir, &bad, ask, &when);
        }
        came
    };
    let mut of = std::collections::BTreeMap::<&str, Came>::new();
    for (name, s, ask) in &files {
        let came = check(name, &s.file(), *ask);
        *of.entry(name).or_default() += came;
        whole += came;
    }
    // What stands behind the log's end: the room a writer keeps, and the
    // pages of the life of the file before this one.
    let file = files[0].1.file();
    let mut other = Stream::new(WAL_CHAINED, id + 1, 1);
    small(&mut other, 200);
    let other = other.file();
    for behind in [
        vec![0; 90_000],
        other[file.len().next_multiple_of(4096)..].to_vec(),
    ] {
        let mut file = file.clone();
        file.resize(file.len().next_multiple_of(4096), 0);
        file.extend_from_slice(&behind);
        let came = check("something behind the end", &file, plain);
        assert_eq!((came.records, came.again), (of["small batches"].records, 0));
        assert!(came.parts > 5, "cut where the log is: {} parts", came.parts);
    }
    // No pages, no header to speak of, and headers of nothing known.
    let mut bare = files[0].1.bytes.clone();
    bare[7] &= !WAL_PAGED;
    assert_eq!(check("no pages", &bare, plain).refused, 1);
    for n in [0, 5, 8, 20, 24] {
        check("hardly a header", &[&file[..n], &[0; 9]].concat(), plain);
        read_as_replayed(&dir, &file[..n], plain, "a header cut short");
    }
    check("a header lost", &vec![0; 9_000], plain);
    check(
        "not a log",
        &[b"SUPDBWLzzzzzz", &file[13..]].concat(),
        plain,
    );

    let premise = |held: bool, what: &str| assert!(held, "{what}: {all:?} of {of:#?}");
    let of_name = |name| *of.get(name).expect("a log of that name");
    let small = of_name("small batches");
    premise(
        small.parts > 5 && small.again == 0,
        "each stretch walked once",
    );
    premise(
        small.maps == small.parts,
        "each thread with a mapping of its own",
    );
    premise(
        of_name("the longest key").refused == 0 && of_name("a key past the longest").refused == 1,
        "a key longer than a store holds",
    );
    let frames = of_name("frames in the values");
    premise(
        frames.again > 0,
        "a frame in a value taken for one of the log's",
    );
    let gap = of_name("a gap");
    premise(
        gap.again > 0 && gap.refused > 0 && gap.ended > 0,
        "a gap met by a thread",
    );
    let long = of_name("batches longer than a stretch");
    premise(long.parts < 8, "a stretch no batch ends in");
    premise(
        long.again > 0,
        "a batch that ends past the stretch behind a thread's own",
    );
    premise(
        all.refused > 100 && all.ended > 20 && all.records > 100_000 && all.parts > 1_000,
        "every answer given often",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where every key has one length and the sort's sixteen bytes hold it, the
/// order is taken without a compare of two keys, and is the same.
#[test]
fn a_found_logs_order_of_keys_of_one_length() {
    for len in [16usize, 9, 24] {
        let mut draw = draws(len as u64);
        let key = |i: u64| format!("{i:0len$}").into_bytes();
        let batches: Vec<Vec<Wrote>> = (0..40)
            .map(|_| {
                (0..100)
                    .flat_map(|_| {
                        let k = key(draw(1_500));
                        [(k.clone(), None), (k, Some(vec![draw(256) as u8; 5]))]
                    })
                    .collect()
            })
            .collect();
        let t = both(&format!("order-{len}"), &[batches]);
        assert_eq!(t.found.len(), 8_000);
        t.windows_alike("before an order");
        t.seal_alike();
        t.read_alike("after an order");
    }
}

/// A window is right whatever the keys are that a group's words are made by
/// -- in order, up or down; few, and over and over; alike in more bytes than
/// the words are taken from -- and where the keys can be told apart by four
/// bytes it looks at few besides the ones it answers: numbers in digits, by
/// themselves and behind a name, with keys of another kind among them, and
/// bytes of any value.
#[test]
fn a_found_logs_window_looks_at_few_keys() {
    let n = FOUND_BLOCK as u64 + 3_000;
    let mixed = |i: u64| i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    // Each number under `n` once, in no order.
    let shuffled = |i: u64| i * 7_919 % n;
    type Keys<'a> = &'a dyn Fn(u64) -> Vec<u8>;
    let all: [(&str, bool, Keys); 9] = [
        ("digits", true, &|i| {
            format!("{:016}", shuffled(i)).into_bytes()
        }),
        ("named", true, &|i| {
            format!("user:{:06}", shuffled(i)).into_bytes()
        }),
        ("two kinds", true, &|i| match i % 20 {
            0 => format!("meta/{i}").into_bytes(),
            1 => format!("zone/{i}").into_bytes(),
            _ => format!("page/{:09}", shuffled(i)).into_bytes(),
        }),
        ("any bytes", true, &|i| mixed(i).to_be_bytes().to_vec()),
        ("in order", true, &|i| i.to_be_bytes().to_vec()),
        ("in order down", true, &|i| (n - i).to_be_bytes().to_vec()),
        ("alike at first", false, &|i| {
            [&[7; 16][..], &mixed(i).to_be_bytes()].concat()
        }),
        ("few", false, &|i| {
            vec![(mixed(i) >> 40) as u8 % 90; 1 + i as usize % 2]
        }),
        ("low bytes first", false, &|i| i.to_le_bytes().to_vec()),
    ];
    for (name, few, key) in all {
        let batch: Vec<Wrote> = (0..n).map(|i| (key(i), Some(vec![i as u8; 3]))).collect();
        let t = both("looks", &[vec![batch]]);
        t.windows_alike(name);
        // From the start of the keys most of them have, and from others.
        for from in [n / 2, 2, n - 1].map(key) {
            let looked = || t.found.found.as_ref().map_or(0, |f| f.looked());
            let before = looked();
            t.found.window(t.found.len(), &from, 100);
            let looks = looked() - before;
            assert!(!few || looks < n as usize / 8, "{name}: {looks} looks");
        }
    }
}

/// A log that holds no record makes a table of none, which holds no key and
/// whose order is empty.
#[test]
fn a_found_log_of_no_records_is_an_empty_table() {
    let t = both("none", &[vec![], vec![vec![]]]);
    assert!(t.found.is_empty());
    assert_eq!(t.found.len(), 0);
    let k = b"any";
    assert!(t
        .found
        .get_with(t.found.hash(k), k, MemTable::ALL)
        .is_none());
    assert!(t.found.slots_in_key_order(true.into()).is_empty());
    assert_eq!(t.found.window(0, k, 5), (Vec::new(), None));
}

/// A scan takes windows of a found log while it is short beside the table
/// and what the windows went through is less than the table's order and a
/// copy of its keys would cost; and none once somebody has made that copy.
#[test]
fn a_found_log_gives_windows_until_its_order_would_have_paid() {
    let batch: Vec<Wrote> = (0..6_400u32)
        .map(|i| (i.reverse_bits().to_be_bytes().to_vec(), Some(vec![2; 9])))
        .collect();
    let logs = [vec![batch]];
    let t = both("due", &logs);
    let n = t.found.len();
    assert!(!t.hashed.window_due(1), "no other table's scan takes one");
    assert!(t.found.window_due(n / WINDOW_SHARE - 1) && !t.found.window_due(n / WINDOW_SHARE));
    let mut windows = 0;
    while t.found.window_due(100) {
        t.found.window(n, b"", 128);
        windows += 1;
    }
    // Each a look at every record's word, and at a tenth of the keys or
    // fewer.
    let least = 8 * WINDOWS;
    assert!(
        (least..=32 * WINDOWS).contains(&windows),
        "{windows} windows"
    );
    // Out of the order a window costs its own keys, and what a scan went
    // through beside the table counts as well.
    let t = both("due-ordered", &logs);
    t.seal_alike();
    let mut windows = 0;
    while t.found.window_due(100) {
        t.found.window(n, b"", 128);
        t.found.went_through(72);
        windows += 1;
    }
    assert_eq!(windows, (WINDOWS * n).div_ceil(WINDOWS * 128 + 72));
    let t = both("due-copied", &logs);
    let order = t.found.slots_in_key_order(true.into());
    let snap = Snapshot::of_order(&t.found, &order, false).unwrap();
    assert!(t.found.snapshot_owed() && t.found.window_due(100));
    t.found.snaps.sorted.set(std::sync::Arc::new(snap));
    assert!(!t.found.snapshot_owed() && !t.found.window_due(100));
}

/// Pages of a log file made the process's own stay as they were read, whatever
/// the file has there after it, and are read once however many walks ask for
/// them; the pages around them are the file's. A page that is not there to be
/// read is an error.
#[test]
fn a_page_of_a_log_made_the_processs_own_is_read_once() {
    use std::os::unix::fs::FileExt;
    let page = crate::bytes::os_page_size();
    let path = std::env::temp_dir().join(format!("supdb-next-own-pages-{}", std::process::id()));
    let len = 6 * page + 10;
    let file = std::fs::File::create(&path).unwrap();
    let all = |b: u8| file.write_all_at(&vec![b; len], 0).unwrap();
    all(b'a');
    let log = LogMap::open(&path).unwrap().unwrap();
    let reads = |log: &LogMap| -> String {
        let bytes = std::hint::black_box(log).bytes();
        bytes.chunks(page).map(|p| p[0] as char).collect()
    };
    // Two pages, by a byte or two of each.
    let of_two = 3 * page - 1..3 * page + 1;
    log.owning(&path, of_two.start)
        .and_then(|mut pages| pages.upto(of_two.end))
        .unwrap();
    all(b'b');
    assert_eq!(reads(&log), "bbaabbb");
    assert_eq!(log.own_bytes(), 2 * page);
    // Among others now, a piece at a time.
    let mut pages = log.owning(&path, page + 7).unwrap();
    for upto in [2 * page - 1, 2 * page, 5 * page, len] {
        pages.upto(upto).unwrap();
    }
    drop(pages);
    all(b'c');
    assert_eq!(reads(&log), "cbaabbb");
    assert_eq!(log.own_bytes(), 6 * page);
    log.let_go(0);
    assert_eq!(reads(&log), "cbaabbb", "and none of them goes");
    // Nor with the end of the file, as the next life may cut it, nor with what
    // that lays there.
    file.set_len(page as u64).unwrap();
    assert_eq!(reads(&log), "cbaabbb", "the file cut under them");
    all(b'd');
    assert_eq!(reads(&log), "dbaabbb", "and grown again");
    let log = LogMap::open(&path).unwrap().unwrap();
    file.set_len(2 * page as u64).unwrap();
    let mut pages = log.owning(&path, 0).unwrap();
    pages.upto(2 * page).unwrap();
    assert!(pages.upto(len).is_err(), "the file ends before it");
    drop(pages);
    assert_eq!(log.own_bytes(), 2 * page);
    let _ = std::fs::remove_file(&path);
}

/// The store's count of its tables' bytes takes what the notes hold while
/// the table stands, and has it back when the table goes.
#[test]
fn a_found_logs_notes_are_counted_while_it_stands() {
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let dir = std::env::temp_dir().join(format!("supdb-next-found-count-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = Db::wal_path(&dir, 3);
    let batch: Vec<Wrote> = (0..500u32)
        .map(|i| (i.to_be_bytes().to_vec(), Some(vec![1; 40])))
        .collect();
    lay(&path, 3, 0, &[batch]);
    let mut shape = shape(9);
    shape.tables = Some(count.clone());
    let log = LogMap::open(&path).unwrap().unwrap();
    let mut found = FoundLog::new(shape.seed);
    found
        .read(&path, log, 3, 0, None, true, &[], |n, _| Ok(n))
        .unwrap();
    let bytes = found.note_bytes();
    assert!(bytes >= 500 * 16);
    // In doubt of the device, the pages of the file it is read from too, which
    // are the process's own.
    let mut own = FoundLog::new(shape.seed);
    let log = LogMap::left(&path, true).unwrap().unwrap();
    let len = log.bytes().len();
    own.read(&path, log, 3, 0, Some(0), true, &[], |n, _| Ok(n))
        .unwrap();
    let page = crate::bytes::os_page_size();
    let paged = own.note_bytes() - bytes;
    assert_eq!(paged, len.next_multiple_of(page), "each page of it once");
    let t = MemTable::of_found(w(), shape.clone(), own, 0);
    assert_eq!(count.load(AtomicOrdering::Relaxed), bytes + paged);
    let (records, held) = (t.arena_used() as u64, (2 * bytes + paged) as u64);
    assert_eq!(t.kept_bytes(), records + held, "and once to the budget");
    drop(t);
    assert_eq!(count.load(AtomicOrdering::Relaxed), 0);
    let t = MemTable::of_found(w(), shape, found, 0);
    assert_eq!(count.load(AtomicOrdering::Relaxed), bytes);
    let (records, notes) = (t.arena_used() as u64, bytes as u64);
    assert_eq!(t.census(), [records, 0, notes, notes, 0]);
    assert_eq!(t.kept_bytes(), records + 2 * notes);
    assert_eq!(t.committed_at(), (500, 500, u64::MAX));
    // The links an order leaves were counted from the start.
    assert_eq!(t.slots_in_key_order(true.into()).len(), 500);
    assert_eq!(count.load(AtomicOrdering::Relaxed), bytes);
    drop(t);
    assert_eq!(count.load(AtomicOrdering::Relaxed), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
