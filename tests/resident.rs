//! What the form heap gives back of a store's freed forms, read from the
//! kernel.
//!
//! A test binary of its own because the heap is the process's: every
//! store's forms are slots of it, and any thread's form taken from a page
//! already resident moves the counts this test reads.

use supdb::{Db, Options};

mod common;
use common::kv;

/// A store with a scan cache over sealed partitions and unsealed keys
/// among them, every block read once, so that each holds a form.
fn store_with_forms(name: &str, keys: u32) -> (Db, std::path::PathBuf) {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let opts = Options {
        seal_bytes: 64 << 20,
        partition_bytes: Some(16 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        scan_cache_bytes: 1 << 30,
        forms_trim_bytes: 0,
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:07}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), &[1u8; 40]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for k in (0..keys).step_by(3) {
        db.append(&key(k), &[2u8; 40]);
    }
    db.commit().unwrap();
    let mut n = 0usize;
    db.scan(&key(0), usize::MAX, kv(&mut |_, _| n += 1))
        .unwrap();
    assert_eq!(n, (keys + keys.div_ceil(3)) as usize, "{name}: every value");
    (db, d)
}

/// A store's freed forms go back to the system: they are the heap's dirty
/// pages, their chunks kept mapped, resident and counted as resident
/// beyond use, until a purge gives back every page no live buffer holds
/// -- the chunks none of whose granules is handed out unmapped, the
/// kernel's count of the rest (`mincore`) fallen to the pages live
/// buffers hold, the dirty count to the free granules sharing those
/// pages, and the resident count beyond use by most of what the kernel
/// let go. Once the last store closes nothing of the heap is left, mapped
/// or resident.
#[test]
fn a_purge_gives_the_kernel_back_the_pages_of_a_closed_stores_forms() {
    let (keep, keep_dir) = store_with_forms("heap-keep", 2_000);
    let (big, big_dir) = store_with_forms("heap-big", 200_000);
    let built = Db::form_heap();
    assert!(
        built.live >= 4 << 20,
        "the forms are slots of the heap: {built:?}"
    );
    drop(big);
    let freed = Db::form_heap();
    // The premise: the closed store's forms left their chunks mapped, the
    // pages no live slot holds dirty, which the kernel holds, for the next
    // forms; nothing is unmapped while a store is open.
    assert!(
        freed.mapped == built.mapped && freed.chunks_unmapped == built.chunks_unmapped,
        "a closed store's chunks stay mapped for the purge: {built:?} -> {freed:?}"
    );
    assert!(
        freed.dirty >= 2 << 20 && freed.resident > freed.held,
        "a closed store's forms leave dirty pages, resident: {freed:?}"
    );
    let beyond = Db::resident_beyond_use();
    let gave = Db::trim_now();
    let purged = Db::form_heap();
    // Every dirty granule but those of pages a free run shares with a
    // buffer handed out, which stay resident and counted dirty: under a
    // page a chunk with a live granule.
    assert_eq!(
        gave + purged.dirty,
        freed.dirty,
        "the purge gives every dirty granule it does not leave: {freed:?} -> {purged:?}"
    );
    assert!(
        purged.dirty <= (purged.mapped / (1 << 20)) * 4096 * 64
            && purged.dirty * 100 <= freed.dirty,
        "what a purge leaves dirty is the edges of free runs: {purged:?}"
    );
    assert!(
        purged.resident <= purged.held && purged.held <= freed.held,
        "the kernel holds the pages live slots hold and no other: {freed:?} -> {purged:?}"
    );
    assert!(
        purged.mapped * 4 <= freed.mapped && purged.chunks_unmapped > freed.chunks_unmapped,
        "the purge unmaps the chunks with no live slot: {freed:?} -> {purged:?}"
    );
    let fell = freed.resident - purged.resident;
    assert!(
        fell + freed.held >= freed.resident,
        "the kernel's count fell by the dirty pages it held: {freed:?} -> {purged:?}"
    );
    if let (Some(b), Some(a)) = (beyond, Db::resident_beyond_use()) {
        assert!(
            b.saturating_sub(a) >= fell / 2,
            "the resident count beyond use fell by what the purge gave: {b} -> {a}, {fell}"
        );
    }
    drop(keep);
    let closed = Db::form_heap();
    assert_eq!(
        (closed.mapped, closed.resident, closed.live),
        (0, 0, 0),
        "no store open, nothing of the heap left: {closed:?}"
    );
    let _ = std::fs::remove_dir_all(&keep_dir);
    let _ = std::fs::remove_dir_all(&big_dir);
}
