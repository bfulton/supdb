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

/// A key held against a name's fences where they stand answers as one held
/// against their bytes does, over every pair of keys and fences here, and
/// over names whose fences spell no bytes or that end early.
#[test]
fn a_key_is_held_to_a_names_fences_as_to_their_bytes() {
    use std::cmp::Ordering;
    // A digit at a time, the compare after: nothing of the engine's.
    let bytes = |s: &str| -> Option<Vec<u8>> {
        let digits: Option<Vec<u32>> = s.chars().map(|c| c.to_digit(16)).collect();
        let digits = digits.filter(|d| d.len() % 2 == 0)?;
        Some(digits.chunks(2).map(|d| (d[0] * 16 + d[1]) as u8).collect())
    };
    let takes = |name: &str, key: &[u8]| -> bool {
        let Some(rest) = name.strip_suffix(".sup") else {
            return true;
        };
        let f: Vec<&str> = rest.split('-').collect();
        if !matches!(f[0], "par" | "pcs") || f.len() != 5 {
            return true;
        }
        let Some(lo) = bytes(f[3]) else {
            return true;
        };
        let above = f[0] == "pcs" || key >= &lo[..];
        above && (f[4].is_empty() || bytes(f[4]).is_none_or(|hi| key < &hi[..]))
    };
    let reached = |name: &str, last: &[u8]| -> bool {
        let f: Vec<&str> = name.split('-').collect();
        !matches!(f[0], "par" | "pcs")
            || f.get(3)
                .and_then(|lo| bytes(lo))
                .is_none_or(|lo| last >= &lo[..])
    };
    let long = vec![b'k'; 120];
    let mut longer = long.clone();
    longer.push(0);
    let keys: [&[u8]; 14] = [
        b"",
        b"\0",
        b"\0\0",
        b"a",
        b"a\0",
        b"ab",
        b"b",
        b"\x7f",
        b"\x80",
        b"\xff",
        b"\xff\0",
        b"\xff\xff",
        &long,
        &longer,
    ];
    let hex = |k: &[u8]| k.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut fences: Vec<String> = keys.iter().map(|k| hex(k)).collect();
    fences.extend(keys.iter().map(|k| hex(k).to_uppercase()));
    // An odd count, a digit that is none at either place and behind bytes
    // that settle the order, a sign, and letters of two bytes, one across a
    // pair's edge.
    for bad in [
        "6", "616", "6g", "g6", "61zz", "ff6g", "+5", "é", "6é6", "61 1",
    ] {
        fences.push(bad.into());
    }
    let mut names: Vec<String> = Vec::new();
    for lo in &fences {
        for hi in &fences {
            for kind in ["par", "pcs", "seg", "ord"] {
                names.push(format!("{kind}-00000001-0000000000000005-{lo}-{hi}.sup"));
            }
        }
        names.push(format!("par-00000001-0000000000000005-{lo}.sup"));
        names.push(format!("par-00000001-0000000000000005-{lo}--.sup"));
        names.push(format!("pcs-00000001-0000000000000005-{lo}"));
    }
    // The longest name a filesystem takes, cut there and a digit before.
    let whole = format!("par-00000001-0000000000000005-{}-{}", hex(&long), hex(b"m"));
    for n in [254, 255] {
        names.push(whole[..n].into());
        names.push(format!("{}.sup", &whole[..n - 4]));
    }
    names.extend(["", "par-", "pcs-.sup", "par-1-2.sup"].map(String::from));
    let mut said = [0u32; 4];
    for name in &names {
        for key in keys {
            let (t, r) = (takes(name, key), reached(name, key));
            assert_eq!(Db::name_takes(name, key), t, "{name} takes {key:?}");
            assert_eq!(Db::name_reached(name, key), r, "{name} reached {key:?}");
            said[usize::from(t)] += 1;
            said[2 + usize::from(r)] += 1;
        }
    }
    assert!(
        said.iter().all(|&n| n > 500),
        "an answer hardly given: {said:?}"
    );
    for s in &fences {
        assert_eq!(unhex(s), bytes(s), "{s}");
        for key in keys {
            let want = bytes(s).map(|b| -> Ordering { key.cmp(&b[..]) });
            assert_eq!(cmp_hex(key, s), want, "{key:?} against {s}");
        }
    }
}
