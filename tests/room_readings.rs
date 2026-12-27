//! What the stores a process leaves at rest cost it in readings of the
//! platform's memory. In a binary of its own: the count is the process's.
#![cfg(all(target_os = "linux", feature = "cipher"))]

use std::path::PathBuf;
use std::time::{Duration, Instant};
use supdb::{Db, Encryption, Options, StoreCipher};

mod common;
use common::Gcm;

/// The stores of a process whose caches follow its memory are read for
/// together: one reading of the platform for all that are due, five a second
/// however many the stores, while each cache looks for itself as often.
#[test]
fn stores_at_rest_share_the_readings_of_the_platforms_memory() {
    let mut stores: Vec<(PathBuf, Db)> = Vec::new();
    for n in [4, 16] {
        while stores.len() < n {
            let dir = common::scratch_name(&format!("room-readings-{}", stores.len()));
            let cipher = StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new);
            let o = Options {
                encryption: Encryption::Cipher(cipher),
                ..common::machine_options()
            };
            let mut db = Db::create(&dir, o).unwrap();
            db.put(b"k", b"v");
            db.commit().unwrap();
            stores.push((dir, db));
        }
        let looks = |db: &Db| db.cipher_counts().unwrap().cache;
        let before: Vec<_> = stores.iter().map(|(_, db)| looks(db)).collect();
        let since = Instant::now();
        // Each cache's own looks, told apart from the readings.
        for ((_, db), b) in stores.iter().zip(&before) {
            common::wait_for("five looks at the room", || looks(db).rooms >= b.rooms + 5);
        }
        let read = looks(&stores[0].1).platform_rooms - before[0].platform_rooms;
        let spans = since.elapsed().as_nanos() / Duration::from_millis(200).as_nanos();
        // One is under way or just taken as the wait begins.
        assert!(
            u128::from(read) <= spans + 2,
            "{n} stores: {read} readings in {spans} fifths of a second"
        );
        assert!(
            read >= 3,
            "{n} stores: the looks were of no reading: {read}"
        );
    }
    for (dir, db) in stores {
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
