//! What a handle's scan does with the writes of the whole store it settles
//! before its walk (`HANDLE_EXACT_MOST`).

use super::*;
use std::collections::BTreeMap;

thread_local! {
    /// The major faults each look of a settle on this thread finds past those
    /// of the look before, where a test says so.
    static FAULTS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// What `Reader::resolves_fault` adds to the thread's own count.
pub(super) fn faults_added() -> u64 {
    FAULTS.with(|f| {
        let (each, so_far) = f.get();
        f.set((each, so_far + each));
        so_far + each
    })
}

fn key(k: u32) -> Vec<u8> {
    // Of several lengths, so that no head alone says a key is the one asked.
    let mut key = format!("key-{k:06}").into_bytes();
    key.resize(10 + k as usize % 5, b'x');
    key
}

/// Out of core a handle's scan files a write into a block it holds no form
/// of by the heads alone, reading no record for it. Of the writes over forms
/// it resolves so many and drops the form under each past them; a settle of
/// fewer drops none. In core no settle files a write so or drops a form. The
/// handle answers what was written each time.
#[test]
fn a_handles_settle_reads_no_more_records_than_its_bound() {
    const KEYS: u32 = 32_000;
    const BLOCKS: u32 = KEYS / 64;
    const RAW: u8 = zselect::GATE_RAW;
    const CENSUS: u8 = zselect::GATE_CENSUS;
    const { assert!(BLOCKS > HANDLE_EXACT_MOST + 100) };
    for gate in [CENSUS, RAW] {
        let what = format!("gate {gate}");
        let d = std::env::temp_dir().join(format!(
            "supdb-next-handle-settles-{gate}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        let o = Options {
            partition_bytes: Some(256 << 10),
            l0_trigger: 100,
            upkeep: Upkeep::Inline,
            // The handle's forms its own, none taken of the writer's, and
            // room for all of them.
            commit_forms: false,
            memory_budget: Some(8 << 30),
            // No controller, whose every step stores its own gate.
            zpages: ZPages::Off,
            ..Options::default()
        };
        let mut db = Db::create(&d, o).unwrap();
        let mut model = BTreeMap::new();
        for k in 0..KEYS {
            db.put(&key(k), &[b'0'; 100]);
            model.insert(key(k), vec![b'0'; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.shared.zgate.store(gate);
        assert!(db.levels().0 >= 4, "premise: partitions apart");
        // A write into each of the blocks named, at a rank of its own in each,
        // or as many as `each` says past that one.
        let mut round = |db: &mut Db, blocks: std::ops::Range<u32>, each: u32, v: &[u8]| {
            for b in blocks {
                for n in 0..each {
                    let k = key(b * 64 + 1 + (b * 7 + n) % 62);
                    db.put(&k, v);
                    model.insert(k, v.to_vec());
                }
            }
            db.commit().unwrap();
            model.clone()
        };
        round(&mut db, 0..BLOCKS, 1, b"first");
        let h = db.reader().unwrap();
        let whole = |want: &BTreeMap<Vec<u8>, Vec<u8>>, at: &str| {
            let mut got = Vec::new();
            h.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
                .unwrap();
            assert!(
                got.iter().map(|(k, v)| (k, v)).eq(want),
                "{what}: the store {at}"
            );
        };
        let nudge = || assert_eq!(h.scan(b"", 10, |_, _| ()).unwrap(), 10, "{what}");
        let counts = || (h.fs().lazy_cuts.get()[0], h.fs().uncut_dropped.get());

        // Forms of the first partition's first blocks alone, and a write into
        // every block.
        nudge();
        let want = round(&mut db, 0..BLOCKS, 1, b"second");
        nudge();
        let (filed, dropped) = counts();
        assert_eq!(dropped, 0, "{what}: a form dropped of few");
        match gate == CENSUS {
            // But the few whose heads tie a sample's.
            true => assert!(filed > u64::from(BLOCKS) * 9 / 10, "{what}: {filed}"),
            false => assert_eq!(filed, 0, "{what}"),
        }
        whole(&want, "past the blocks with no form");

        // A form of every block, and fewer writes than the bound.
        let want = round(&mut db, 0..100, 1, b"third");
        nudge();
        assert_eq!(counts(), (filed, 0), "{what}: fewer than the bound");
        whole(&want, "past a settle under the bound");

        // And more.
        let want = round(&mut db, 0..BLOCKS, 1, b"fourth");
        nudge();
        let (more, dropped) = counts();
        let past = u64::from(BLOCKS - HANDLE_EXACT_MOST);
        match gate == CENSUS {
            // But for two writes of one block, and the ties again.
            true => assert!(
                (past * 3 / 4..=past).contains(&dropped),
                "{what}: {dropped} of {past}"
            ),
            false => assert_eq!((more, dropped), (filed, 0), "{what}"),
        }
        whole(&want, "past a settle over the bound");

        // Past the bound in blocks written densely: a form the settle drops
        // is not made a copy first, as one it patches is.
        let copied = || h.shared.settle_converted.load(AtomicOrdering::Relaxed);
        let before = copied();
        round(&mut db, 0..HANDLE_EXACT_MOST + 40, 1, b"few");
        let want = round(&mut db, HANDLE_EXACT_MOST + 60..BLOCKS, 24, b"many");
        nudge();
        match gate == CENSUS {
            true => assert_eq!(copied(), before, "{what}: copies of forms dropped"),
            false => assert!(copied() > before + 100, "{what}: premise: copies made"),
        }
        whole(&want, "past a settle of dense writes");

        // And as many as before once the store is in core.
        db.shared.zgate.store(RAW);
        let before = counts();
        let want = round(&mut db, 0..BLOCKS, 1, b"fifth");
        nudge();
        assert_eq!(counts(), before, "{what}: filed so or dropped in core");
        whole(&want, "past a settle in core");
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store of `keys` keys in partitions of a few thousand, all in the
/// partitions, whose gate is the test's to set.
fn store(name: &str, keys: u32) -> (PathBuf, Db, BTreeMap<Vec<u8>, Vec<u8>>) {
    let d = std::env::temp_dir().join(format!(
        "supdb-next-handle-settles-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    let o = Options {
        partition_bytes: Some(256 << 10),
        l0_trigger: 100,
        upkeep: Upkeep::Inline,
        commit_forms: false,
        memory_budget: Some(8 << 30),
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, o).unwrap();
    let mut model = BTreeMap::new();
    for k in 0..keys {
        db.put(&key(k), &[b'0'; 100]);
        model.insert(key(k), vec![b'0'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.shared.await_owed_landing();
    assert!(db.levels().0 >= 4, "premise: partitions apart");
    (d, db, model)
}

/// A handle's first walk of a partition files the keys created since its
/// snapshot by the heads out of core, reading no record for them, and at
/// their exact places in core. Either way it answers what was written.
#[test]
fn a_handles_first_walk_of_a_partition_reads_no_record_for_a_created_key() {
    const KEYS: u32 = 20_000;
    for gate in [zselect::GATE_CENSUS, zselect::GATE_RAW] {
        let (d, mut db, mut model) = store(&format!("walk-{gate}"), KEYS);
        db.shared.zgate.store(gate);
        let h = db.reader().unwrap();
        // The snapshot, and a table of the first partition alone.
        assert_eq!(h.scan(b"", 10, |_, _| ()).unwrap(), 10);
        let mut created = 0;
        for k in (KEYS / 2..KEYS).step_by(37) {
            let new = [key(k), b"-new".to_vec()].concat();
            db.put(&new, b"created");
            model.insert(new, b"created".to_vec());
            created += 1;
        }
        db.commit().unwrap();
        // Settled at a scan of the first partition, which no table of theirs
        // takes; then the walk of theirs.
        assert_eq!(h.scan(b"", 10, |_, _| ()).unwrap(), 10);
        let before = h.fs().lazy_cuts.get()[0];
        let mut got = Vec::new();
        h.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .unwrap();
        let filed = h.fs().lazy_cuts.get()[0] - before;
        assert!(got.iter().map(|(k, v)| (k, v)).eq(&model), "gate {gate}");
        match gate == zselect::GATE_CENSUS {
            // But the few whose heads tie a sample's.
            true => assert!(filed > created * 9 / 10, "{filed} of {created}"),
            false => assert_eq!(filed, 0, "in core"),
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A handle's settle whose resolves wait for the device takes the bound of
/// one out of core though the gate says in core, and one whose resolves do not
/// keeps every place exact.
#[test]
fn a_handles_settle_that_faults_is_one_out_of_core() {
    const KEYS: u32 = 32_000;
    for each in [0, HANDLE_FAULTS_MOST / 4] {
        let (d, mut db, mut model) = store(&format!("faults-{each}"), KEYS);
        db.shared.zgate.store(zselect::GATE_RAW);
        let h = db.reader().unwrap();
        assert_eq!(h.scan(b"", 10, |_, _| ()).unwrap(), 10);
        for k in (5..KEYS).step_by(20) {
            db.put(&key(k), b"written");
            model.insert(key(k), b"written".to_vec());
        }
        db.commit().unwrap();
        FAULTS.with(|f| f.set((each, 0)));
        assert_eq!(h.scan(b"", 10, |_, _| ()).unwrap(), 10);
        FAULTS.with(|f| f.set((0, 0)));
        let filed = h.fs().lazy_cuts.get()[0];
        let written = u64::from(KEYS / 20);
        match each {
            0 => assert_eq!(filed, 0, "a settle that faults not"),
            // All from the fifth look on, but the few whose heads tie.
            _ => assert!(
                (written * 6 / 10..=written - (5 * 64 - 1)).contains(&filed),
                "{filed} of {written}"
            ),
        }
        let mut got = Vec::new();
        h.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .unwrap();
        assert!(got.iter().map(|(k, v)| (k, v)).eq(&model), "each {each}");
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
