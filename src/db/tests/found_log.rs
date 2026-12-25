use super::*;

/// One write of a log: a key and its value, none for a delete.
type Wrote = (Vec<u8>, Option<Vec<u8>>);

/// A log file laid as a store lays one: `batches`, each behind its commit
/// frame, from sequence `seq` on. Answers the sequence past them.
fn lay(path: &Path, id: u64, mut seq: u64, batches: &[Vec<Wrote>]) -> u64 {
    let head = WAL_MAGIC.len();
    let mut stream = wal_header(WAL_MAGIC[7] | WAL_PAGED).to_vec();
    for b in batches {
        let at = stream.len();
        for (k, v) in b {
            match v {
                Some(v) => wal_record(&mut stream, seq, WAL_PUT, k, v),
                None => wal_record(&mut stream, seq, WAL_DEL, k, &[]),
            }
            seq += 1;
        }
        wal_frame(&mut stream, at, seq, wal_seed(id), WAL_COMMIT, &[], &[]);
        seq += 1;
    }
    let mut file = stream[..head].to_vec();
    file.extend_from_slice(&wal_page_header(id, 0, 0));
    let mut laid = Vec::new();
    wal_lay(&mut laid, file.len() as u64, &stream[head..], id, seq);
    file.extend_from_slice(&laid);
    std::fs::write(path, file).unwrap();
    seq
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
    let (mut whole, mut copied) = (0, 0);
    let mut seq = 7;
    for (id, batches) in logs.iter().enumerate() {
        let path = Db::wal_path(&dir, id as u64);
        let end = lay(&path, id as u64, seq, batches);
        let log = LogMap::open(&path).unwrap().expect("the file laid above");
        let mut notes = Notes::new();
        let within = log.bytes().as_ptr_range();
        let got = Wal::replay(
            Some(&log),
            &path,
            id as u64,
            seq,
            seq,
            id == 0,
            None,
            &mut None,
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
                notes.note(log.bytes(), hash, del, k, v).unwrap();
                if within.contains(&k.as_ptr()) {
                    whole += 1;
                } else {
                    copied += 1;
                }
            },
            |n, _| Ok(n),
        )
        .unwrap();
        assert_eq!((got.0, got.2), (end, false), "premise: every batch applies");
        seq = end;
        found.add(log, notes);
    }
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
        assert!(fs.arena.len() as usize <= scan);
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
    for _ in 0..WINDOWS {
        assert!(t.found.window_due(100));
        t.found.window(n, b"", 128);
    }
    assert!(!t.found.window_due(100), "after {WINDOWS} passes over it");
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
    let mut notes = Notes::new();
    Wal::replay(
        Some(&log),
        &path,
        3,
        0,
        0,
        true,
        None,
        &mut None,
        |kind, _, k, v| {
            notes
                .note(log.bytes(), shape.seed.table_hash(k), kind == WAL_DEL, k, v)
                .unwrap()
        },
        |n, _| Ok(n),
    )
    .unwrap();
    let mut found = FoundLog::new(shape.seed);
    found.add(log, notes);
    let bytes = found.note_bytes();
    assert!(bytes >= 500 * 16);
    let t = MemTable::of_found(w(), shape, found, 0);
    assert_eq!(count.load(AtomicOrdering::Relaxed), bytes);
    assert_eq!(t.census()[3], bytes as u64);
    assert_eq!(t.committed_at(), (500, 500, u64::MAX));
    // The links an order leaves were counted from the start.
    assert_eq!(t.slots_in_key_order(true.into()).len(), 500);
    assert_eq!(count.load(AtomicOrdering::Relaxed), bytes);
    drop(t);
    assert_eq!(count.load(AtomicOrdering::Relaxed), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
