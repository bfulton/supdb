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

/// What an open reads before it removes a segment (`Db::may_hold`): what was
/// written after it, or is it under another name, over a range that meets
/// its own.
#[test]
fn a_segment_may_hold_what_an_older_one_over_its_keys_held() {
    let h = |k: &str| k.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let name = |kind: &str, id: u64, lo: &str, hi: &str| {
        format!("{kind}-{id:08}-{:016}-{}-{}.sup", 9, h(lo), h(hi))
    };
    let par = |id, lo: &str, hi: &str| name("par", id, lo, hi);
    let seg = |id: u64| format!("seg-{id:08}-{:016}.sup", 9);
    for (live, old, may, what) in [
        (par(7, "c", "f"), par(4, "c", "f"), true, "an output"),
        (
            par(4, "c", "f"),
            par(7, "c", "f"),
            false,
            "written before it",
        ),
        (par(7, "f", "m"), par(4, "c", "f"), false, "past its end"),
        (
            par(7, "a", "c"),
            par(4, "c", "f"),
            false,
            "ends where it begins",
        ),
        (
            par(7, "a", "c0"),
            par(4, "c", "f"),
            true,
            "over its first key",
        ),
        (
            par(7, "a", ""),
            par(4, "c", "f"),
            true,
            "a join, no fence above",
        ),
        (
            par(7, "", "c"),
            par(4, "", "b"),
            true,
            "no fence below either",
        ),
        (par(7, "x", ""), par(4, "c", ""), true, "both open above"),
        (par(4, "c", "f"), seg(4), true, "a promotion's names"),
        (par(7, "c", "f"), seg(4), true, "a piece without fences"),
        (
            par(7, "a", "c"),
            name("pcs", 4, "c", "f"),
            true,
            "a piece below its fence",
        ),
        (
            par(7, "m", "z"),
            name("pcs", 4, "c", "f"),
            false,
            "past a piece's end",
        ),
    ] {
        assert_eq!(Db::may_hold(&live, &old), may, "{what}: {live} of {old}");
    }
}

/// A segment whose blocks carry no checksums is not said to read whole
/// (`Db::reads_whole`), and is said not to where its block table answers for
/// less than its records name, or places a block where it is not.
#[test]
fn a_segment_without_block_checksums_is_held_to_its_table() {
    let dir = crate::scratch::path("no-sums");
    let _ = std::fs::remove_dir_all(&dir);
    let mut opts = Options {
        one_file: false,
        ..Options::default()
    };
    opts.segment.checksums = false;
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..100u32 {
        db.put(&i.to_be_bytes(), &[7; 3000]);
    }
    db.flush().unwrap();
    db.close().unwrap();
    let files = std::fs::read_dir(&dir).unwrap();
    let names = files.map(|e| e.unwrap().file_name().into_string().unwrap());
    let segs: Vec<String> = names.filter(|n| n.ends_with(".sup")).collect();
    let [name] = &segs[..] else {
        panic!("premise: one segment: {segs:?}");
    };
    assert!(matches!(Db::reads_whole(&dir, name), Ok(None)));
    let file = std::fs::read(dir.join(name)).unwrap();
    let table = u64::from_le_bytes(file[48..56].try_into().unwrap()) as usize;
    let word = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().unwrap());
    let (entry, last) = (
        table + 16 + 32,
        table + 16 + 32 * (word(table + 8) as usize - 1),
    );
    // The last block, which no other begins behind.
    let moved_to = (word(last) + 1).to_le_bytes();
    let mut none = file.clone();
    none[entry..entry + 32].fill(0);
    let mut moved = file.clone();
    moved[last..last + 8].copy_from_slice(&moved_to);
    for (file, why) in [(none, "past its block"), (moved, "not as it was written")] {
        std::fs::write(dir.join(name), file).unwrap();
        let said = Db::reads_whole(&dir, name).unwrap();
        let said = said.expect("the damage said").unwrap_err().to_string();
        assert!(said.contains(why), "{said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store of one segment, in files, made and closed: its directory, its
/// options and the segment's name.
fn of_one_segment(name: &str) -> (std::path::PathBuf, Options, String) {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        one_file: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    for i in 0..1000u32 {
        // Past what a record holds inline.
        db.put(&i.to_be_bytes(), &[7; 1000]);
    }
    db.flush().unwrap();
    db.close().unwrap();
    let files = std::fs::read_dir(&dir).unwrap();
    let names = files.map(|e| e.unwrap().file_name().into_string().unwrap());
    let mut segs: Vec<String> = names
        .filter(|n| Db::name_id(n).is_some() && n.ends_with(".sup") && !n.starts_with("ord-"))
        .collect();
    assert_eq!(segs.len(), 1, "premise: one segment: {segs:?}");
    (dir, opts, segs.remove(0))
}

/// `path`, a link: a name the directory lists whose every open is an error,
/// as one is past the system's limit of files or over a device's error.
#[cfg(unix)]
fn no_open_of(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    std::os::unix::fs::symlink(path, path).unwrap();
}

/// What the open of such a name answers.
#[cfg(unix)]
const NOT_OPENED: &str = "is a symbolic link";

/// What an open could not read it does not take for a file that says
/// nothing, which it would sweep: a segment no slot names whose first page
/// or whose mapping the system refuses, and one the slot names that might
/// hold its key, are the open's answer. A file too short to be a segment is
/// passed over.
#[cfg(unix)]
#[test]
fn a_segment_the_open_cannot_read_is_its_answer() {
    let (dir, _, seg) = of_one_segment("unnamed-unread");
    let (stray, named) = (Db::seg_name(90, 7), Db::seg_name(1, 3));
    let asked = |sealed: u64, live: &[&String]| {
        let live: Vec<String> = live.iter().map(|n| n.to_string()).collect();
        let on_disk = [live.clone(), vec![stray.clone()]].concat();
        Db::unnamed_refusals(&dir, "manifest", false, sealed, &live, &on_disk, &on_disk)
            .map(|lost| assert_eq!(lost, [""; 0], "none is a run's piece"))
    };
    let refused = |r: std::io::Result<()>, what: &str| {
        let e = r.expect_err(what);
        assert!(e.to_string().contains(NOT_OPENED), "{what}: {e}");
    };
    // Past what the slot covers its first page is read, and within that its
    // last key alone.
    for (sealed, what) in [(5, "the first page"), (100, "the mapping")] {
        no_open_of(&dir.join(&stray));
        refused(asked(sealed, &[]), what);
        std::fs::remove_file(dir.join(&stray)).unwrap();
        std::fs::write(dir.join(&stray), b"cut").unwrap();
        asked(sealed, &[]).expect("a file too short to be a segment");
    }
    std::fs::copy(dir.join(&seg), dir.join(&stray)).unwrap();
    std::fs::copy(dir.join(&seg), dir.join(&named)).unwrap();
    asked(100, &[&named]).expect("its key is held");
    let e = asked(100, &[]).expect_err("nothing holds its key");
    assert!(e.to_string().contains("holds keys nothing"), "{e}");
    no_open_of(&dir.join(&named));
    refused(asked(100, &[&named]), "a segment that may hold the key");
    // The look at a segment's ends answers alike.
    let ends = |n: &str| Db::holds_keys_of(&dir, n, |_, _, _| false);
    assert!(!ends(&seg).unwrap(), "premise: its ends are asked about");
    refused(ends(&named).map(|_| ()), "a segment's ends");
    std::fs::write(dir.join(&stray), b"cut").unwrap();
    assert!(ends(&stray).unwrap(), "no segment has no ends out of place");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file the copy of a damaged log cannot read is the open's answer,
/// which cuts the file behind it, and so is one whose length the cut cannot
/// read; one that is gone is neither.
#[cfg(unix)]
#[test]
fn a_log_the_copy_cannot_read_is_the_opens_answer() {
    let dir = crate::scratch::path("aside-unread");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(wal::wal_set_aside(&dir, &[3]).unwrap(), 0, "no such log");
    assert_eq!(wal::log_len(&Db::wal_path(&dir, 3)).unwrap(), 0);
    no_open_of(&Db::wal_path(&dir, 3));
    wal::log_len(&Db::wal_path(&dir, 3)).expect_err("its length");
    let e = wal::wal_set_aside(&dir, &[3]).expect_err("not opened");
    assert!(e.to_string().contains(NOT_OPENED), "{e}");
    // A directory opens and does not read.
    std::fs::remove_file(Db::wal_path(&dir, 3)).unwrap();
    std::fs::create_dir(Db::wal_path(&dir, 3)).unwrap();
    let e = wal::wal_set_aside(&dir, &[3]).expect_err("not read");
    assert_eq!(crate::error::raw_code(&e), Some(libc::EISDIR), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The asks ahead of a scan over a segment whose keys are out of their
/// order, which a store under `KeyCheck::Never` opens: the key the scan is
/// to end at stands before the one it begins at, and nothing is asked for.
#[test]
fn the_asks_ahead_of_a_scan_over_keys_out_of_order_end() {
    let (dir, opts, seg) = of_one_segment("asks-unordered");
    let path = dir.join(&seg);
    let mut file = std::fs::read(&path).unwrap();
    let blob = Blob::open(crate::SliceBytes(&file)).unwrap();
    let base = blob.z_source_facts().expect("a row").key_off as usize;
    let hdr = crate::flatindex::Header::parse(&file[base..]).unwrap();
    // The key 100 past the scan's first is said to be the segment's first.
    let entry = |rank: usize| base + hdr.dir_off + rank * 4;
    let (first, at) = (entry(0), entry(605));
    file.copy_within(first..first + 4, at);
    std::fs::write(&path, &file).unwrap();
    let db = Db::open(
        &dir,
        Options {
            key_check: crate::KeyCheck::Never,
            ..opts
        },
    )
    .unwrap();
    let op = db.op();
    let from = 505u32.to_be_bytes();
    let ends_at = db.segs()[0].raw().key_at(605).map(<[u8]>::to_vec);
    assert_eq!(
        ends_at.as_deref(),
        Some(&[0; 4][..]),
        "premise: a key before the scan's first"
    );
    assert_eq!(db.prefetch_walk(&from, 100), 0);
    assert!(db.prefetch_walk(&from, 50) > 0, "premise: it asks");
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
