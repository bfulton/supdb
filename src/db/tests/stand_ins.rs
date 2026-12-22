use super::stands_in;

/// The stand-ins count beside a form at least half there: at half and
/// past it, and not a part short of half, by whatever the two are
/// counted in; and beside nothing of nothing, a store with no
/// partition to cover, where there is nothing to stand in.
#[test]
fn the_stand_ins_count_from_half_the_form() {
    assert!(stands_in(1, 2) && stands_in(50, 100) && stands_in(51, 100));
    assert!(!stands_in(49, 100) && !stands_in(1, 3) && !stands_in(0, 1));
    assert!(stands_in(100, 100) && stands_in(0, 0));
    assert!(stands_in(u64::MAX, u64::MAX) && !stands_in(u64::MAX / 2, u64::MAX));
}
