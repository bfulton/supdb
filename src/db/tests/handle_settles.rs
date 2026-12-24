//! What a handle's scan does with the writes of the whole store it settles
//! before its walk (`HANDLE_EXACT_MOST`).

use super::*;
use std::collections::BTreeMap;

fn key(k: u32) -> Vec<u8> {
    // Of several lengths, so that no head alone says a key is the one asked.
    let mut key = format!("key-{k:06}").into_bytes();
    key.resize(10 + k as usize % 5, b'x');
    key
}

/// A handle's scan files a write into a block it holds no form of by the
/// heads alone, reading no record for it. Of the writes over forms it
/// resolves so many out of core and drops the form under each past them; a
/// settle of fewer drops none, and no settle does in core. The handle answers
/// what was written each time.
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
        // A write into each of the blocks named, at a rank of its own in each.
        let mut round = |db: &mut Db, blocks: std::ops::Range<u32>, v: &[u8]| {
            for b in blocks {
                let k = key(b * 64 + 1 + b * 7 % 62);
                db.put(&k, v);
                model.insert(k, v.to_vec());
            }
            db.commit().unwrap();
            model.clone()
        };
        round(&mut db, 0..BLOCKS, b"first");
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
        let want = round(&mut db, 0..BLOCKS, b"second");
        nudge();
        let (filed, dropped) = counts();
        assert_eq!(dropped, 0, "{what}: a form dropped of few");
        // But the few whose heads tie a sample's.
        assert!(filed > u64::from(BLOCKS) * 9 / 10, "{what}: {filed}");
        whole(&want, "past the blocks with no form");

        // A form of every block, and fewer writes than the bound.
        let want = round(&mut db, 0..100, b"third");
        nudge();
        assert_eq!(counts(), (filed, 0), "{what}: fewer than the bound");
        whole(&want, "past a settle under the bound");

        // And more.
        let want = round(&mut db, 0..BLOCKS, b"fourth");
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

        // And as many once the store is in core.
        db.shared.zgate.store(RAW);
        let before = counts().1;
        let want = round(&mut db, 0..BLOCKS, b"fifth");
        nudge();
        assert_eq!(counts().1, before, "{what}: dropped in core");
        whole(&want, "past a settle in core");
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
