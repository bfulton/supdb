use super::*;

const KIB: usize = 1 << 10;

/// The indexes a store with `stated` memory owes, over a pool of its own, the
/// tables out of reach of the room's top.
fn owed(dir: &Path, stated: Option<u64>) -> (OrdsOwed, TablePool) {
    let opts = Options {
        memory_budget: stated,
        ords_behind: true,
        publish_in_background: true,
        ..Options::default()
    };
    let own: std::sync::Arc<StoreBytes> = Default::default();
    let room = std::sync::Arc::new(Room::default());
    room.reach.store(1000, AtomicOrdering::Relaxed);
    let pool: TablePool = (None, Some(own.tables.clone()), Some(room), own);
    (OrdsOwed::new(&opts, dir, &pool), pool)
}

fn ords(pool: &TablePool) -> usize {
    pool.3.ords.load(AtomicOrdering::Relaxed)
}

fn owe(o: &OrdsOwed, dir: &Path, id: u64, bytes: usize) -> Option<MmapBytes> {
    let ords = Some(o);
    Home { dir, ords }.owe(&Db::seg_name(id, id), &vec![7; bytes])
}

/// Indexes are kept in memory up to the most a store keeps, one that takes
/// the place of an older one of its segment beside the others only, and each
/// counted for as long as anybody reads it, written or not.
#[test]
fn indexes_are_owed_up_to_the_most_a_store_keeps() {
    let dir = std::env::temp_dir();
    let (o, pool) = owed(&dir, None);
    let most = 16 << 20;
    let a = owe(&o, &dir, 1, most - 8 * KIB).expect("room");
    assert!(owe(&o, &dir, 2, 8 * KIB + 1).is_none(), "one byte past");
    let b = owe(&o, &dir, 2, 8 * KIB).expect("to the byte");
    assert_eq!((o.len(), ords(&pool)), (2, most));
    // One let go, a step of its write refused, stands in memory, to be
    // found there and not to be written.
    let ord = Db::ord_name_for(&Db::seg_name(1, 1)).unwrap();
    o.let_go(&ord);
    assert_eq!((o.len(), ords(&pool)), (1, most));
    assert!(o.of(&ord).is_some(), "whoever opens its segment again");
    assert!(owe(&o, &dir, 3, 1).is_none(), "and is of the most");
    drop(a);
    assert_eq!(ords(&pool), most, "the store's own");
    assert_eq!(o.forget(&ord), 0, "its segment gone, and nothing was due");
    assert_eq!(ords(&pool), 8 * KIB);
    // Two for want of room and the one let go.
    assert_eq!(o.refused.load(AtomicOrdering::Relaxed), 3);
    // In its own place, beside nothing.
    let c = owe(&o, &dir, 2, most).expect("the older one is not beside it");
    assert_eq!((o.len(), ords(&pool)), (1, most + 8 * KIB));
    drop(b);
    // Refused, the segment has none owed, which would be written over what
    // the caller writes.
    assert!(owe(&o, &dir, 2, most + 1).is_none());
    assert_eq!((o.len(), ords(&pool)), (0, most), "read still");
    drop(c);
    assert_eq!(ords(&pool), 0);
}

/// A merge that failed lets go the indexes of what it wrote and no other.
#[test]
fn a_failed_merge_lets_its_own_indexes_go() {
    let dir = std::env::temp_dir();
    let (o, pool) = owed(&dir, None);
    for id in 1..=3 {
        assert!(owe(&o, &dir, id, KIB).is_some());
    }
    assert_eq!((o.forget_ids(&[1, 3, 4]), o.len()), (2, 1));
    assert_eq!(ords(&pool), KIB);
    let left = Db::ord_name_for(&Db::seg_name(2, 2)).unwrap();
    assert!(o.of(&left).is_some());
}

/// With the tables within reach of the top their room last gave one, an
/// index is written at its landing.
#[test]
fn an_index_is_not_owed_where_the_tables_are_near_their_room() {
    let dir = std::env::temp_dir();
    let (o, pool) = owed(&dir, None);
    pool.3.tables.store(1000, AtomicOrdering::Relaxed);
    assert!(owe(&o, &dir, 1, KIB).is_none());
    pool.3.tables.store(999, AtomicOrdering::Relaxed);
    assert!(owe(&o, &dir, 1, KIB).is_some());
}

/// Of a memory stated an index takes half of what nobody has, and no more.
#[test]
fn an_index_is_owed_in_half_of_what_a_stated_memory_has_left() {
    let dir = std::env::temp_dir();
    // A twentieth is the budget's margin.
    let (o, pool) = owed(&dir, Some(20 * KIB as u64));
    pool.3.memos.store(3 * KIB as u64, AtomicOrdering::Relaxed);
    assert!(owe(&o, &dir, 1, 8 * KIB + 1).is_none(), "of 16 KiB");
    let a = owe(&o, &dir, 1, 8 * KIB).expect("half of 16 KiB");
    assert!(owe(&o, &dir, 2, 4 * KIB + 1).is_none(), "of 8 KiB");
    assert!(owe(&o, &dir, 2, 4 * KIB).is_some());
    drop(a);
}
