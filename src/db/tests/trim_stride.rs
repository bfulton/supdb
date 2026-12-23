use super::{trim_due, trim_look};

/// A trim is due once the allocator holds a stride more free than it
/// did after the last one, and not a byte before.
#[test]
fn a_trim_is_due_at_a_stride_over_the_floor() {
    assert_eq!(trim_due(100, 0, 100), (0, true));
    assert_eq!(trim_due(99, 0, 100), (0, false));
    assert_eq!(trim_due(250, 150, 100), (150, true));
    assert_eq!(trim_due(249, 150, 100), (150, false));
}

/// A floor above what the allocator holds now is lowered to it, so a
/// cache that has grown into the free memory is waited on for a stride
/// more than it holds, and not than it held.
#[test]
fn the_floor_falls_with_the_free_bytes() {
    assert_eq!(trim_due(40, 150, 100), (40, false));
    assert_eq!(trim_due(139, 40, 100), (40, false));
    assert_eq!(trim_due(140, 40, 100), (40, true));
}

/// A stride nothing reaches never trims, and a floor at the top of the
/// range does not wrap into one that does.
#[test]
fn a_stride_out_of_reach_never_trims() {
    assert_eq!(trim_due(10, 0, usize::MAX), (0, false));
    assert_eq!(
        trim_due(usize::MAX - 1, usize::MAX - 1, 10),
        (usize::MAX - 1, false)
    );
}

/// What is freed while a trim runs is not counted as given back: the next
/// look is due by it. A free count a trim lowers is the floor as it reads
/// after, and a look that is not due trims nothing.
#[test]
fn what_is_freed_while_a_trim_runs_counts_toward_the_next() {
    let free = std::cell::Cell::new(100);
    let look = |floor, during: usize| {
        trim_look(floor, 100, || Some(free.get()), || free.set(during)).unwrap()
    };
    let (floor, trimmed) = look(0, 220);
    assert_eq!((floor, trimmed), (100, true), "120 freed beside the trim");
    let (floor, trimmed) = look(floor, 60);
    assert_eq!((floor, trimmed), (60, true), "due by them");
    assert_eq!(look(floor, 0), (60, false));
    assert_eq!(free.get(), 60, "not due, not trimmed");
    assert_eq!(trim_look(0, 0, || None, || panic!("trimmed")), None);
}
