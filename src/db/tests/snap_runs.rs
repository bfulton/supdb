use super::*;

/// A table a test writes straight, with the room the engine makes before
/// each write.
pub(super) struct Written {
    pub(super) mem: MemTable,
    rd: Readers,
}

impl Written {
    pub(super) fn new() -> Written {
        Written {
            mem: MemTable::new(BlockShape {
                index_populated: true,
                seed: crate::db::test_seed(),
                pool: None,
                tables: None,
            })
            .unwrap(),
            rd: Readers::new(false),
        }
    }

    pub(super) fn put(&self, k: &[u8]) {
        // SAFETY: this thread alone writes the table.
        let w = || unsafe { super::Writing::for_test() };
        self.mem
            .room(w(), k.len(), MemTable::put_bytes(b"v"), &self.rd)
            .unwrap();
        self.mem.put(w(), mem_hash(k), k, b"v", &self.rd, false);
    }

    /// The table's entries `slots` as a plain sort orders them.
    pub(super) fn sorted(&self, slots: std::ops::Range<usize>) -> Vec<(Vec<u8>, u32)> {
        let mut v: Vec<_> = slots
            .map(|i| (self.mem.key_of(self.mem.entry(i)).to_vec(), i as u32))
            .collect();
        v.sort();
        v
    }
}

/// What a run holds, read as a scan reads it.
fn held(a: &SnapArena, run: &[SnapKey]) -> Vec<(Vec<u8>, u32)> {
    run.iter()
        .map(|e| {
            assert_eq!(e.run, NO_RUN, "no chain was copied");
            (a.slice(e.off, e.len).to_vec(), e.slot)
        })
        .collect()
}

/// Keys of every shape an order meets, none twice: digits alike but for
/// their last bytes, keys shorter than the prefix words and alike with them
/// once padded, keys alike through every byte the words hold, and any bytes.
pub(super) fn keys(n: usize, rng: &mut impl FnMut() -> u64) -> Vec<Vec<u8>> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    while out.len() < n {
        let r = rng();
        let k = match rng() % 4 {
            0 => format!("{:016}", r % 300_000).into_bytes(),
            1 => vec![0; (r % 24) as usize],
            2 => format!("alike-through-sixteen-bytes-{:x}", r % 100_000).into_bytes(),
            _ => r.to_le_bytes()[..(rng() % 9) as usize].to_vec(),
        };
        if seen.insert(k.clone()) {
            out.push(k);
        }
    }
    out
}

pub(super) fn rng() -> impl FnMut() -> u64 {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    }
}

/// A batch of a table's entries is put in the order a plain sort of its keys
/// puts it in, whichever way it is ordered -- by comparing for a few, by the
/// radix for more -- and wherever in the table it starts, each entry with its
/// key's bytes and its slot.
#[test]
fn a_batch_is_ordered_as_a_plain_sort_orders_it() {
    let mut rng = rng();
    let t = Written::new();
    for k in keys(4_000, &mut rng) {
        t.put(&k);
    }
    for n in [0, 1, 2, 3, SNAP_FEW - 1, SNAP_FEW, SNAP_FEW + 1, 700, 4_000] {
        for from in [0, (4_000 - n) / 2, 4_000 - n] {
            let a = SnapArena::default();
            let run = Snapshot::ordered(&a, &t.mem, from..from + n).unwrap();
            assert_eq!(held(&a, &run), t.sorted(from..from + n), "{n} from {from}");
        }
    }
}

/// Two runs of one table merge into the order a plain sort of both puts them
/// in, whichever is the longer and however sparse the shorter is in it: the
/// shorter's keys below every key of the longer, above every one, and among
/// them.
#[test]
fn two_runs_merge_as_one_sort_of_both() {
    let mut rng = rng();
    let t = Written::new();
    let mut all = keys(3_000, &mut rng);
    // The first and the last hundred entries made lie below and above every
    // other: runs that meet the longer at one end alone.
    all.sort();
    let mut order: Vec<usize> = (0..100).chain(2_900..3_000).collect();
    let mut mid: Vec<usize> = (100..2_900).collect();
    for i in (1..mid.len()).rev() {
        mid.swap(i, (rng() % (i as u64 + 1)) as usize);
    }
    order.extend(mid);
    for i in order {
        t.put(&all[i]);
    }
    let s = Snapshot::default();
    for (a, b) in [
        (0..0, 0..0),
        (0..0, 0..9),
        (0..100, 200..3_000),
        (100..200, 200..3_000),
        (0..100, 100..200),
        (0..200, 200..3_000),
        (200..201, 201..3_000),
        (200..230, 230..3_000),
        (200..700, 700..3_000),
        (200..1_600, 1_600..3_000),
    ] {
        let run = |r: &std::ops::Range<usize>| Snapshot::ordered(&s.arena, &t.mem, r.clone());
        let (ra, rb) = (run(&a).unwrap(), run(&b).unwrap());
        let mut want = t.sorted(a.clone());
        want.extend(t.sorted(b.clone()));
        want.sort();
        assert_eq!(held(&s.arena, &s.merged(&ra, &rb)), want, "{a:?} and {b:?}");
        assert_eq!(held(&s.arena, &s.merged(&rb, &ra)), want, "{b:?} and {a:?}");
    }
}

/// A run is shared by whoever takes a copy of it, and lives as long as the
/// last of them; one of no entry owns nothing.
#[test]
fn a_run_is_shared_and_outlives_whoever_made_it() {
    let t = Written::new();
    for i in 0..50 {
        t.put(format!("{i:03}").as_bytes());
    }
    let a = SnapArena::default();
    let made = SnapRun::from(Snapshot::ordered(&a, &t.mem, 0..50).unwrap());
    let taken = made.clone();
    assert!(
        std::ptr::eq(&made[..], &taken[..]),
        "one copy of the entries"
    );
    let own = taken.own.clone().expect("a run of entries owns them");
    assert_eq!(std::sync::Arc::strong_count(&own), 3);
    drop(made);
    assert_eq!(held(&a, &taken), t.sorted(0..50));
    drop(taken);
    assert_eq!(std::sync::Arc::strong_count(&own), 1);
    let none = SnapRun::from(Vec::with_capacity(8));
    assert!(none.is_empty() && none.own.is_none());
    assert!(SnapRun::default().is_empty());
}
