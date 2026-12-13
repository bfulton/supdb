//! `Options::idle_sleep` off (scripts/cost.sh, through the suite's
//! `SUPDB_IDLE_SLEEP=off`), in a binary of its own: the count of sleeps is
//! the process's. With it off a store at rest never sleeps -- neither the
//! segment work's loop nor the upkeep thread -- where with it on both do
//! (`tests/db.rs`, `an_idle_store_sleeps_until_woken`, which runs with the
//! default).

mod common;

use common::kv;
use supdb::Db;

#[test]
fn with_the_switch_set_a_store_at_rest_never_sleeps() {
    let d = std::env::temp_dir().join(format!("supdb-next-idle-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let opts = supdb::Options {
        idle_sleep: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..20_000u32 {
        db.put(&i.to_be_bytes(), b"value");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let h = db.reader().unwrap();
    let mut n = 0u64;
    h.scan(&0u32.to_be_bytes(), 100, kv(&mut |_, _| n += 1))
        .unwrap();
    assert_eq!(n, 100);
    // A stretch of wall with nothing done is the quantity: unset, the loop
    // sleeps within two quiet looks a second apart and the upkeep thread a
    // second past its last pass.
    std::thread::sleep(std::time::Duration::from_millis(3500));
    let c = h.idle_counts();
    assert_eq!(
        (c.sleeps, c.clock_sleeps, c.upkeep_sleeps),
        (0, 0, 0),
        "a store's threads slept under the switch: {c:?}"
    );
    assert_eq!(supdb::db::idle_process_sleeps(), 0);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
