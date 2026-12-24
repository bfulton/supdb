use super::*;

/// The keys a segment's name leaves room for (`Db::name_fits`): between a
/// partition's two fences; below a piece's high one, with its last key at or
/// above the low one, but for a piece over the last range, a run's, which a
/// writer may have laid whole below its fence; and any under a `seg-` name.
#[test]
fn a_name_takes_the_keys_its_fences_leave_room_for() {
    let hex = |k: &[u8]| k.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let named = |kind: &str, lo: &[u8], hi: &[u8]| {
        format!(
            "{kind}-00000001-0000000000000005-{}-{}.sup",
            hex(lo),
            hex(hi)
        )
    };
    let fits = |n: &str, first: &[u8], last: &[u8]| Db::name_fits(n, first, last);
    for (kind, hi, first, last, want) in [
        ("par", &b"m"[..], &b"d"[..], &b"lz"[..], true),
        ("par", b"m", b"c", b"l", false),
        ("par", b"m", b"d", b"m", false),
        ("par", b"", b"d", b"\xff", true),
        ("par", b"", b"c", b"c", false),
        ("pcs", b"m", b"c", b"d", true),
        ("pcs", b"m", b"a", b"c", false),
        ("pcs", b"m", b"d", b"m", false),
        ("pcs", b"", b"a", b"c", true),
    ] {
        let n = named(kind, b"d", hi);
        assert_eq!(fits(&n, first, last), want, "{n}: {first:?} to {last:?}");
    }
    assert!(fits(&named("par", b"", b"m"), b"", b""));
    assert!(fits("seg-00000001-0000000000000005.sup", b"", b"\xff"));
}
