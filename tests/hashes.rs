//! Keys chosen against the hashes.
//!
//! Both of the store's hashed structures probe linearly with no bound: the
//! live table's index and a segment's key index. Before their hashes were
//! keyed, anyone could compute a key's slot, so keys chosen to share one
//! laid a single run that every insert and every read of them walked whole.
//! Two such sets are built here, each against the hash as it was, and held
//! to the steps past a key's own slot that random keys of the same shape
//! take, through a load, a flush and a read (`flatindex::slot_steps`).
//!
//! The counts are the process's, so this binary holds one test.

use std::path::PathBuf;
use supdb::flatindex::{key_hash, slot_steps, SlotSteps};
use supdb::{Db, Options};

mod common;
use common::vf;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-hashes-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// splitmix64, for keys no hash was chosen against.
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The live table's hash of a sixteen-byte key before it was keyed: the
/// fold of its two words, each moved by a constant.
fn fold_before(k: &[u8]) -> u64 {
    let a = u64::from_le_bytes(k[..8].try_into().unwrap());
    let b = u64::from_le_bytes(k[8..].try_into().unwrap());
    let m = u128::from(a ^ 0x9E37_79B9_7F4A_7C15) * u128::from(b ^ 0xD6E8_FEB8_6659_FD93);
    ((m as u64) ^ ((m >> 64) as u64)) | 1
}

/// `n` sixteen-byte keys whose first word is the fold's first constant, so
/// that the fold multiplied by zero and every one hashed to 1.
fn fold_chosen(n: u64) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| {
            let mut k = 0x9E37_79B9_7F4A_7C15u64.to_le_bytes().to_vec();
            k.extend_from_slice(&mix(i).to_le_bytes());
            k
        })
        .collect()
}

/// `n` twelve-byte keys whose FNV-1a words share their low sixteen bits,
/// zero, the bits a segment's index of up to 2^15 keys took its slot
/// from: a prefix of ten bytes, then the byte that leaves bits 8 to 15 of
/// the state zero, then the byte that clears the rest, since a multiply by
/// FNV's odd prime takes zero bits mod 2^16 and nothing else there.
fn fnv_chosen(n: usize) -> Vec<Vec<u8>> {
    const P: u64 = 0x1000_0000_01b3;
    let mut out = Vec::with_capacity(n);
    let mut i = 0u64;
    while out.len() < n {
        i += 1;
        let prefix = &mix(i).to_le_bytes()[..];
        let mut k = prefix.to_vec();
        k.extend_from_slice(&(i as u16).to_le_bytes());
        let h10 = key_hash(&k);
        for b11 in 0..=255u8 {
            let h11 = (h10 ^ u64::from(b11)).wrapping_mul(P);
            if h11 & 0xff00 == 0 {
                let mut c = k.clone();
                c.push(b11);
                c.push((h11 & 0xff) as u8);
                out.push(c);
                break;
            }
        }
    }
    out
}

fn random(n: usize, len: usize, salt: u64) -> Vec<Vec<u8>> {
    (0..n as u64)
        .map(|i| {
            (0..len.div_ceil(8) as u64)
                .flat_map(|w| mix(salt ^ (i << 8) ^ w).to_le_bytes())
                .take(len)
                .collect()
        })
        .collect()
}

fn minus(a: SlotSteps, b: SlotSteps) -> SlotSteps {
    SlotSteps {
        fill: a.fill - b.fill,
        lookup: a.lookup - b.lookup,
        live: a.live - b.live,
    }
}

/// The steps a load of `keys`, a flush of them into a segment and a read of
/// each take, by phase: the load's, the flush's and the read's.
///
/// What answers the reads is decided before the first of them. A settle
/// waits for the seal and not for the partition's form file, which the
/// segment work builds after it where the compact form is forced (the
/// stride group's switch, `common::options`), and a read the form file
/// answers walks no key index. Left to land when it would, the form file
/// landed before the reads, among them or after them, and the reads of one
/// set walked the index where the other's did not. So the form file is
/// waited for inside the flush's phase (`Db::zpages_settle`, which does
/// nothing where no form is forced), and the reads are held to one
/// answerer: the form file for every one of them under the switch, and for
/// none without it.
fn steps_of(name: &str, keys: &[Vec<u8>]) -> [SlotSteps; 3] {
    let d = scratch(name);
    let mut db = Db::create(
        &d,
        Options {
            ..common::options()
        },
    )
    .unwrap();
    let t0 = slot_steps();
    for (i, k) in keys.iter().enumerate() {
        db.put(k, b"v");
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    // Every key read from the live table too, so the load's count has its
    // reads beside its puts.
    for k in keys {
        assert_eq!(db.count(k).unwrap(), 1);
    }
    let t1 = slot_steps();
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    let t2 = slot_steps();
    let form_before = db.reader().unwrap().zpage_counts().reads;
    for k in keys {
        let mut got = 0;
        db.read_all(
            k,
            vf(&mut |v| {
                assert_eq!(v, b"v");
                got += 1;
            }),
        )
        .unwrap();
        assert_eq!(got, 1, "every key found in the segment");
    }
    let t3 = slot_steps();
    let form = db.reader().unwrap().zpage_counts().reads - form_before;
    let all = keys.len() as u64;
    let want = if common::stride_switch() { all } else { 0 };
    assert_eq!(
        form, want,
        "{name}: the reads a form file answered, of {all}"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    [minus(t1, t0), minus(t2, t1), minus(t3, t2)]
}

/// The chosen keys' steps beside the random keys', phase by phase: within
/// half again of them and a few per thousand keys, where a run of the
/// chosen keys is a step per key already in it, n^2/2 over a load.
fn held(what: &str, chosen: [SlotSteps; 3], random: [SlotSteps; 3], n: usize) {
    let slack = (n / 100) as u64;
    for (phase, (c, r)) in ["load", "flush", "read"]
        .iter()
        .zip(chosen.iter().zip(&random))
    {
        for (walk, c, r) in [
            ("fill", c.fill, r.fill),
            ("lookup", c.lookup, r.lookup),
            ("live", c.live, r.live),
        ] {
            eprintln!("{what} {phase} {walk}: chosen {c} random {r}");
            assert!(
                c <= r + r / 2 + slack,
                "{what}: the {phase}'s {walk} walk took {c} steps over the chosen keys, \
                 {r} over random ones"
            );
        }
    }
}

#[test]
fn keys_chosen_against_the_hashes_walk_as_random_keys_do() {
    if !cfg!(debug_assertions) {
        // The steps are counted where debug assertions are on alone.
        return;
    }
    const N: usize = 20_000;

    // The premise: each set collides under the hash as it was.
    let fold = fold_chosen(N as u64);
    assert!(
        fold.iter().all(|k| fold_before(k) == 1),
        "the fold hashed every chosen key to 1"
    );
    let fnv = fnv_chosen(N);
    assert!(
        fnv.iter().all(|k| key_hash(k) & 0xffff == 0),
        "FNV-1a's low sixteen bits are zero for every chosen key"
    );

    // And the counts move: random keys take steps in every walk, so a
    // walk that never counted would read as no walk at all. The read's
    // walk is the key index's, which a read walks where no form file
    // answers it (`steps_of`).
    let r16 = steps_of("random16", &random(N, 16, 1));
    assert!(r16[0].live > 0 && r16[1].fill > 0, "{r16:?}");
    assert_eq!(r16[2].lookup > 0, !common::stride_switch(), "{r16:?}");
    held("live table", steps_of("fold", &fold), r16, N);

    let r12 = steps_of("random12", &random(N, 12, 2));
    held("segment index", steps_of("fnv", &fnv), r12, N);
}
