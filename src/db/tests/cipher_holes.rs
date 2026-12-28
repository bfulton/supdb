use super::*;

fn opts() -> Options {
    Options {
        encryption: Encryption::Cipher(vault::tests::cipher(9)),
        sync: SyncPolicy::EveryN(u32::MAX),
        direct_ingest: false,
        // Sixteen records of one size, a delete ahead of each value.
        direct_puts: false,
        ..Options::default()
    }
}

fn key(c: usize) -> Vec<u8> {
    format!("key-{c:04}").into_bytes()
}

fn val(c: usize) -> Vec<u8> {
    vec![c as u8; 40 + c % 7]
}

/// Every commit below `n` held once, with its value, and none past it.
fn holds(db: &Db, n: usize) -> std::result::Result<(), String> {
    for c in 0..n + 4 {
        let mut got = Vec::new();
        db.read_all(&key(c), |v| got.push(v.to_vec())).unwrap();
        let want = if c < n { vec![val(c)] } else { Vec::new() };
        if got != want {
            return Err(format!(
                "commit {c}: {} values held, {} wanted",
                got.len(),
                want.len()
            ));
        }
    }
    Ok(())
}

/// A store under a cipher whose live log holds `n` commits a record
/// each, the first `covered` behind the manifest: its directory, the
/// live log's path, and each record's place in the file.
fn store(name: &str, covered: usize, n: usize) -> (PathBuf, PathBuf, Vec<(usize, usize)>) {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, opts()).unwrap();
    let mut records = Vec::new();
    for c in 0..n {
        if c == covered {
            db.seal().unwrap();
            db.settle().unwrap();
        }
        let at = db.wal_durable().2 as usize;
        db.put(&key(c), &val(c));
        db.commit().unwrap();
        records.push((at, db.wal_durable().2 as usize));
    }
    let log = db.wal_durable().0;
    drop(db);
    assert!(
        log.file_name().unwrap().to_string_lossy() == "wal-00000000",
        "the premise: the live log is the first, the log not rotated under a cipher"
    );
    (dir, log, records)
}

/// The first record, past the fourth, with the three before it and the
/// three after it whole in a page and one record a commit: where a hole
/// is made and the records the looks past it find stand.
fn hole_at(bytes: &[u8], records: &[(usize, usize)], covered: usize) -> usize {
    let page = WAL_PAGE as usize;
    let one_page = |&(s, e): &(usize, usize)| {
        s % page >= WAL_PAGE_HEAD
            && s / page == (e - 1) / page
            && u32::from_le_bytes(bytes[s..s + 4].try_into().unwrap()) as usize + 4 + 12 + 16
                == e - s
    };
    (4..covered - 4)
        .find(|&i| records[i - 1..=i + 3].iter().all(one_page))
        .expect("the premise: records whole in a page about one the manifest covers")
}

fn count(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at + 12..at + 16].try_into().unwrap())
}

/// A record of a sealed log made a hole: a length past the file's end,
/// so that the open's look past it searches by nonce, a nonce no open
/// drew, and a count whose next is `next`.
fn make_hole(bytes: &mut [u8], at: usize, next: u32) {
    bytes[at..at + 4].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
    bytes[at + 4..at + 12].copy_from_slice(&[0xa5; 8]);
    bytes[at + 12..at + 16].copy_from_slice(&next.wrapping_sub(1).to_le_bytes());
}

/// A record a dead history left behind a hole in a log file that is no
/// longer the live one, read by an open whose floor has come up to it.
/// The first life fills `wal-00000000`, rotates, and is cut with
/// nothing synced: the power cut drops one record's write in the first
/// file and keeps the one after it, and takes the second file's records.
/// The next life's walk of the first file ends at the hole -- the
/// record behind it follows one that did not open -- and it begins the
/// second file again after the record before the hole, commits the dropped
/// commits' keys anew, and seals once, so the floor stands at the dead
/// record's first sequence. The slot says where in the second file what it
/// covers ends, and the opens after read nothing before that place: the
/// store holds the second life's writes.
#[test]
fn a_dead_record_behind_a_hole_in_a_file_before_the_live_one_is_not_taken() {
    dead_record_behind_a_hole("dead-tail", 1, false);
}

/// The same, where the power cut tore the second file's header too: a
/// header that names no link, which the second life begins again.
#[test]
fn a_dead_record_behind_a_hole_before_a_torn_header_is_not_taken() {
    dead_record_behind_a_hole("dead-torn", 1, true);
}

/// The same, where the first life rotated twice, and the cut tore the
/// second file's header and left the third's: the second life goes on in
/// the third file, and the second's header is torn at every open after.
#[test]
fn a_dead_record_behind_a_hole_before_a_torn_header_and_a_later_file_is_not_taken() {
    dead_record_behind_a_hole("dead-torn-later", 2, true);
}

/// `a_dead_record_behind_a_hole_in_a_file_before_the_live_one_is_not_taken`,
/// the first life's log rotated `rotations` times, and the second file's
/// header `torn` by the cut or standing.
fn dead_record_behind_a_hole(name: &str, rotations: usize, torn: bool) {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let o = || Options {
        seal_bytes: 1 << 11,
        upkeep: Upkeep::Inline,
        ..opts()
    };
    let val2 = |c: usize| vec![0xd0 ^ c as u8; 30 + c % 5];
    // The first life, no part of it synced: the store as its creation left
    // it, each log file as it last stood, and where in the first file each
    // commit's record lies.
    let mut db = Db::create(&dir, o()).unwrap();
    let files = |logs: bool| {
        let mut all = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file() && p.file_name().unwrap() != "LOCK")
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("wal-") == logs)
            .collect::<Vec<_>>();
        all.sort();
        all.into_iter()
            .map(|p| (p.clone(), std::fs::read(&p).unwrap()))
            .collect::<Vec<_>>()
    };
    let created = files(false);
    let mut logs = std::collections::BTreeMap::new();
    let mut records = Vec::new();
    let mut c = 0;
    while logs.len() <= rotations {
        assert!(c < 60, "the premise: {rotations} rotations in {c} commits");
        let at = db.wal_durable().2 as usize;
        db.put(&key(c), &val(c));
        db.commit().unwrap();
        let (p, _, end) = db.wal_durable();
        if p == Db::wal_path(&dir, 0) {
            records.push((at, end as usize));
        }
        logs.extend(files(true));
        c += 1;
    }
    drop(db);
    assert_eq!(
        records.len(),
        13,
        "the premise: the log rotated at the fourteenth commit"
    );
    // The power cut: the eighth record's write dropped, the ninth's
    // kept, and the later files' records gone.
    let first = Db::wal_path(&dir, 0);
    let bytes = logs.get_mut(&first).unwrap();
    let next = count(bytes, records[9].0);
    make_hole(bytes, records[8].0, next);
    let bytes = bytes.clone();
    for i in 1..=rotations {
        let tail = logs.get_mut(&Db::wal_path(&dir, i as u64)).unwrap();
        tail[WAL_SEALED_LEN..].fill(0);
        if torn && i == 1 {
            tail.truncate(WAL_SEALED_LEN / 2);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (p, b) in created.iter().chain(&logs.into_iter().collect::<Vec<_>>()) {
        std::fs::write(p, b).unwrap();
    }

    // The second life: its walk ends at the hole, and it commits the
    // dropped keys anew, sealing once past the eighth.
    let mut db = Db::open(&dir, o()).unwrap();
    holds(&db, 8).unwrap();
    for c in 8..12 {
        db.put(&key(c), &val2(c));
        db.commit().unwrap();
        if c == 8 {
            db.seal().unwrap();
            db.settle().unwrap();
        }
    }
    db.sync().unwrap();
    drop(db);
    // The power cut after the seal's manifest slot and before the
    // retirement of the files before the live one was made durable: they
    // stand under their names, as the cut left them. Retired, they were
    // removed and kept as no spare, the open having found them before the
    // live file (`RetiringWal::found`).
    assert!(
        !first.exists() && !dir.join("spare-00000000").exists(),
        "the premise: the seal retired the first file, and kept no spare of it"
    );
    std::fs::write(&first, &bytes).unwrap();
    if rotations > 1 {
        std::fs::write(Db::wal_path(&dir, 1), &WAL_HEAD_SEALED[..]).unwrap();
    }

    // The opens after.
    for open in 0..2 {
        let db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("open {open}: {e}"));
        for c in 0..14 {
            let mut got = Vec::new();
            db.read_all(&key(c), |v| got.push(v.to_vec())).unwrap();
            let want = match c {
                0..8 => vec![val(c)],
                8..12 => vec![val2(c)],
                _ => Vec::new(),
            };
            assert_eq!(got, want, "open {open}: commit {c}");
        }
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A hole of three records in what the slot covers, whose nonces share
/// nothing with the records behind it, and commits past the slot synced
/// behind it: the open reads the log from the place the slot says and holds
/// them all, as does the one after it, over the commits this one made.
/// Under a log that writes each commit, and under one that holds them
/// (`Options::wal_hold_bytes`), whose table is frozen over batches not
/// written yet and whose spill ends a record where the table does.
#[test]
fn a_hole_of_more_than_one_covered_record_leaves_the_commits_behind_it() {
    for (name, hold) in [("wide-hole", 0), ("wide-hole-held", 1 << 20)] {
        let o = || Options {
            sync: SyncPolicy::Explicit,
            wal_hold_bytes: hold,
            seal_rotates_wal: false,
            ..opts()
        };
        let (covered, n) = (14, 18);
        let dir = crate::scratch::path(name);
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Db::create(&dir, o()).unwrap();
        for c in 0..n {
            if c == covered {
                db.hold_seal_durable(true);
                db.seal().unwrap();
                let v = vault::under(&db.dir).unwrap();
                let said = |s| v.place_for(s).map(|p| p.exact);
                let at = db.wal.seq;
                assert_eq!(said(at), Some(hold == 0), "{name}: commits held behind it");
                db.sync().unwrap();
                assert_eq!(said(at), Some(true), "{name}: said again once written");
            }
            db.put(&key(c), &val(c));
            db.commit().unwrap();
            if hold == 0 || c % 2 == 1 && c < 10 {
                db.sync().unwrap();
            }
        }
        db.sync().unwrap();
        db.hold_seal_durable(false);
        db.settle().unwrap();
        let (log, _, end) = db.wal_durable();
        drop(db);
        assert_eq!(log, Db::wal_path(&dir, 0), "the premise: one log file");
        // The records, by their lengths from the header on, all in the
        // first page.
        let mut bytes = std::fs::read(&log).unwrap();
        let mut at = WAL_SEALED_LEN + WAL_PAGE_HEAD;
        let mut records = Vec::new();
        while (at as u64) < end {
            let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            records.push(at);
            at += 4 + 12 + len + 16;
        }
        assert!(
            at as u64 == end && end < WAL_PAGE && records.len() >= 7,
            "the premise: records in one page, {records:?} to {end}"
        );
        bytes[records[1]..records[4]].fill(0);
        std::fs::write(&log, &bytes).unwrap();
        for open in 0..3 {
            let mut db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("{name}, open {open}: {e}"));
            holds(&db, n + open).unwrap_or_else(|e| panic!("{name}, open {open}: {e}"));
            db.put(&key(n + open), &val(n + open));
            db.commit().unwrap();
            db.sync().unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A log file whose last record a power cut tore, all of it covered, with
/// the next file begun after that record and holding commits past the slot:
/// the next file follows the place the slot says and not what the torn file
/// still ends at, and the open holds every commit. Where the slot was
/// written with the torn file closed, and where it was written while that
/// file was live, so that the slot names it as the oldest the store needs;
/// and there with the file synced and its header gone, which takes nothing
/// the slot does not cover, since the next file goes on from the place.
#[test]
fn a_covered_log_files_torn_last_record_leaves_the_next_files_commits() {
    for (live, headless) in [(false, false), (true, false), (true, true)] {
        let dir = crate::scratch::path(&format!("torn-last-{live}-{headless}"));
        let _ = std::fs::remove_dir_all(&dir);
        let o = || Options {
            seal_rotates_wal: !live,
            recycle_wal: false,
            sync: if headless {
                SyncPolicy::Always
            } else {
                SyncPolicy::EveryN(u32::MAX)
            },
            ..opts()
        };
        let mut db = Db::create(&dir, o()).unwrap();
        for c in 0..8 {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
        }
        let (first, _, end) = db.wal_durable();
        let (mut bytes, end) = (std::fs::read(&first).unwrap(), end as usize);
        db.flush().unwrap();
        db.settle().unwrap();
        if live {
            assert_eq!(db.wal_durable().0, first, "the premise: the file is live");
            db.rotate_wal().unwrap();
        }
        for c in 8..12 {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
        }
        db.sync().unwrap();
        assert!(
            db.wal_durable().0 != first && first.exists() == live,
            "{live}: the premise: a slot covers the first file, and the log goes on in the next"
        );
        drop(db);
        if headless {
            bytes[..WAL_LOST_SECTOR].fill(0);
        } else {
            bytes[end - 1] ^= 1;
        }
        std::fs::write(&first, &bytes).unwrap();
        for open in 0..2 {
            let db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("{live}, open {open}: {e}"));
            holds(&db, 12).unwrap_or_else(|e| panic!("{live}, open {open}: {e}"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A live log file no sync covered, cut by a power loss at any length short
/// of the place the slot says: the slot covers all it held, and the open
/// goes on -- in the file at the place where its headers are whole, and in
/// one begun again where they are not -- so that the commits made there are
/// read at the next open.
#[test]
fn a_log_cut_short_of_the_slots_place_goes_on_past_it() {
    let dir = crate::scratch::path("cut-short");
    let _ = std::fs::remove_dir_all(&dir);
    let o = || Options {
        seal_rotates_wal: false,
        sync: SyncPolicy::EveryN(u32::MAX),
        ..opts()
    };
    let mut db = Db::create(&dir, o()).unwrap();
    for c in 0..8 {
        db.put(&key(c), &val(c));
        db.commit().unwrap();
    }
    db.seal().unwrap();
    db.settle().unwrap();
    let (log, _, end) = db.wal_durable();
    let place = vault::under(&db.dir).unwrap().place_for(u64::MAX).unwrap();
    drop(db);
    let heads = WAL_SEALED_LEN + WAL_PAGE_HEAD;
    let whole = std::fs::read(&log).unwrap();
    assert!(
        !place.synced && place.at as usize > heads && whole.len() == end as usize,
        "the premise: the place is behind records of a file nothing synced"
    );
    let held: Vec<_> = vault::names(&dir)
        .unwrap()
        .into_iter()
        .map(|n| (dir.join(&n), std::fs::read(dir.join(&n)).unwrap()))
        .collect();
    let (sealed, end) = (WAL_SEALED_LEN, whole.len());
    for cut in [
        0,
        1,
        sealed - 1,
        sealed,
        sealed + 1,
        heads - 1,
        heads,
        heads + 1,
        end - 1,
        end,
    ] {
        for n in vault::names(&dir).unwrap() {
            std::fs::remove_file(dir.join(n)).unwrap();
        }
        for (path, bytes) in &held {
            std::fs::write(path, bytes).unwrap();
        }
        std::fs::write(&log, &whole[..cut]).unwrap();
        for more in 8..11 {
            let mut db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("cut {cut}, {more}: {e}"));
            holds(&db, more).unwrap_or_else(|e| panic!("cut {cut}, {more}: {e}"));
            db.put(&key(more), &val(more));
            db.commit().unwrap();
            db.sync().unwrap();
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A place as a slot says it.
type LogPlace = vault::Place;

/// The end of a sealed log file as an open looks at it before it gives the
/// file's pages back (`LogSyncs::owes`), its records' sequences under the
/// cipher: what stands past the slot's place in the file it names, or in a
/// file after that, is owed a sync, and a file that ends at the place or
/// before it, or is before the place's file, is owed none. A place is where a
/// record ends, in the stream's own count, a page's header or no.
#[cfg(not(supdb_emulated))]
#[test]
fn a_sealed_log_files_end_shows_whether_it_is_past_the_slots_place() {
    let dir = crate::scratch::path("wal-ends-sealed");
    let _ = std::fs::remove_dir_all(&dir);
    Db::create(&dir, Options::default())
        .unwrap()
        .close()
        .unwrap();
    let mut slot = manifest_read_all(&dir).unwrap().0.remove(0);
    let path = dir.join("wal-00000007");
    let room = WAL_PAGE - WAL_PAGE_HEAD as u64;
    for stream in [room + 1, room + 700, 2 * room, 2 * room + 1, 3 * room - 1] {
        let len = wal_file_end(stream, 0);
        let mut bytes = vec![0x5au8; len as usize];
        for page in 0..len.div_ceil(WAL_PAGE) {
            let at = (page * WAL_PAGE) as usize;
            bytes[at..at + WAL_PAGE_HEAD].copy_from_slice(&wal_page_header(7, page, 0));
        }
        std::fs::write(&path, &bytes).unwrap();
        let mut owes = |id, place: Option<(u64, u64)>, covered| {
            slot.covered = covered;
            slot.place = place.map(|(id, at)| LogPlace {
                id,
                own: None,
                at,
                tag: Default::default(),
                exact: true,
                synced: true,
            });
            LogSyncs::owes(id, &vault::open(&path).unwrap(), &slot, true)
        };
        for (at, owed) in [(1, true), (stream - 1, true), (stream, false)] {
            let what = format!("a stream of {stream}, the place at {at}");
            assert_eq!(owes(7, Some((7, at)), 9), Some(owed), "{what}");
        }
        assert_eq!(owes(7, Some((6, 1)), 9), Some(true), "a file after it");
        assert_eq!(owes(7, Some((8, 1)), 9), Some(false), "a file before it");
        assert_eq!(owes(7, None, 0), Some(true), "no place, nothing covered");
        assert_eq!(owes(7, None, 9), None, "no place, and some covered");
        assert_eq!(owes(9, Some((6, 1)), 9), None, "a page of another file");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every slot of the store at `dir` that says a place sealed again with it
/// as `to` makes it, as only the store's own key can; why the last is no
/// slot, where it is none.
fn places_forged(dir: &Path, to: impl Fn(LogPlace) -> LogPlace) -> Option<String> {
    let held = Db::open(dir, opts()).unwrap();
    let v = vault::under(&held.dir).unwrap();
    let mut forged = Vec::new();
    for path in MANIFEST_SLOTS.map(|name| dir.join(name)) {
        let slot = std::fs::read(&path).unwrap();
        let (manifest, files, place) = v.open_manifest(&slot).unwrap();
        let Some(place) = place else { continue };
        let seq = u64::from_le_bytes(slot[9..17].try_into().unwrap());
        let m = manifest_parse(&manifest).unwrap();
        v.note_place(m.covered, to(place));
        let sealed = v.seal_manifest(seq, &manifest, &files, m.covered, m.needs_log);
        forged.push((path, sealed.unwrap()));
    }
    let (_, last) = forged.last().expect("premise: a slot says a place");
    let refused = manifest_open(&held.dir, last).err().map(|e| e.to_string());
    drop(held);
    for (path, sealed) in forged {
        std::fs::write(path, sealed).unwrap();
    }
    refused
}

/// A slot's place is held to the file it is in, whoever sealed the slot.
/// One no log has -- inside the header, or past where a store's numbers
/// end, its file's id too -- is a damaged slot's, and the open takes the
/// slot before it. One the file ends short of refuses the open where a
/// commit the slot does not cover stands before it. No open answers a store
/// without a commit it holds.
#[test]
fn a_slots_place_that_no_log_has_is_refused() {
    let id = |id, p| LogPlace { id, ..p };
    let at = |at, p| LogPlace { at, ..p };
    let head = WAL_SEALED_LEN as u64;
    type To<'a> = &'a dyn Fn(LogPlace, u64) -> LogPlace;
    let slots: [(&str, To); 7] = [
        ("max", &|p, _| at(u64::MAX, p)),
        ("half", &|p, _| at(u64::MAX / 2, p)),
        ("number", &|p, _| at(NUMBER_END, p)),
        ("zero", &|p, _| at(0, p)),
        ("header", &|p, _| at(head - 1, p)),
        ("id", &|p, _| id(u64::MAX, p)),
        ("numbered", &|p, _| id(NUMBER_END, p)),
    ];
    let short = "before the place the manifest slot says";
    let walks: [(&str, To, &str); 3] = [
        ("under", &|p, _| at(NUMBER_END - 1, p), short),
        ("past", &|p, len| at(len + 1, p), short),
        ("within", &|p, _| at(p.at + 1, p), "of another history"),
    ];
    let slots = slots.map(|(name, to)| (name, to, None));
    let walks = walks.map(|(name, to, says)| (name, to, Some(says)));
    for (name, to, says) in slots.into_iter().chain(walks) {
        let (dir, log, _) = store(&format!("place-forged-{name}"), 4, 12);
        let len = wal_stream_at(std::fs::metadata(&log).unwrap().len());
        let refused = places_forged(&dir, |p| {
            assert!(p.at > head && p.at < len, "premise: {p:?}, {head}, {len}");
            to(p, len)
        });
        let found = std::fs::read(&log).unwrap();
        let opened = Db::open(&dir, opts());
        if let Some(says) = says {
            assert_eq!(refused, None, "{name}: premise: a slot");
            let e = opened.err().expect(name).to_string();
            assert!(e.contains(says), "{name}: {e}");
            assert!(std::fs::read(&log).unwrap() == found, "{name}: the log");
        } else {
            let e = refused.expect(name);
            assert!(e.contains("is none a log has"), "{name}: {e}");
            holds(&opened.unwrap(), 12).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A log short of the place its slot says, and whole as far as it goes: one
/// that ends where the slot's coverage does opens to what is covered, and
/// one that holds a commit more is refused.
#[test]
fn a_log_short_of_its_slots_place_opens_where_all_it_holds_is_covered() {
    for held in [4, 5] {
        let (dir, log, _) = store(&format!("place-short-{held}"), 3, 4);
        let mut db = Db::open(&dir, opts()).unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        let covered = db.next_seq();
        let mut end = db.wal_durable().2;
        if held == 5 {
            // The least a commit takes: its one record's sequence, the first
            // the slot does not cover, and its own frame's.
            db.append(&key(4), &val(4));
            db.commit().unwrap();
            assert_eq!(db.next_seq(), covered + 2, "premise: the least");
            end = db.wal_durable().2;
        }
        assert_eq!(db.wal_durable().0, log, "premise: the same log");
        drop(db);
        let refused = places_forged(&dir, |p| LogPlace { at: end + 1, ..p });
        assert_eq!(refused, None, "premise: a slot");
        let file = std::fs::OpenOptions::new().write(true).open(&log).unwrap();
        file.set_len(end).unwrap();
        let opened = Db::open(&dir, opts());
        if held == 4 {
            holds(&opened.unwrap(), held).unwrap();
        } else {
            let e = opened.err().expect("a commit more").to_string();
            assert!(e.contains("before the place the manifest slot"), "{e}");
            assert_eq!(std::fs::metadata(&log).unwrap().len(), end);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the open makes of each log file by the slot's place: the files
/// before the place's are covered, that one is read from the place, and the
/// ones after it whole, each the next of the one before. Where the ids have
/// a gap the file past it is told the one due, and with no link to tell it
/// by the file is missing. No file is held to anything where the slot says no
/// place.
#[test]
fn a_log_file_is_walked_by_where_the_slots_place_is() {
    let place = |exact: bool| vault::Place {
        id: 4,
        own: Some([7; vault::TAG_LEN]),
        at: 500,
        tag: [8; vault::TAG_LEN],
        exact,
        synced: true,
    };
    for exact in [true, false] {
        let p = place(exact);
        let walk = |prev: Option<u64>, id: u64| {
            let mut link = None;
            let r = Wal::walk_of(Some(p), prev, id, &mut link).map_err(|e| e.to_string());
            let walk = r.map(|w| match w {
                LogWalk::Covered => "covered",
                LogWalk::From(q) => {
                    assert_eq!(q, p);
                    "from"
                }
                LogWalk::Whole => "whole",
            });
            (
                walk,
                link.map(|a| (a.link == p.tag, a.linked, a.short, a.gone)),
            )
        };
        let begun = |gone| Some((true, true, !exact, gone));
        for prev in [None, Some(1), Some(2)] {
            assert_eq!(walk(prev, 3), (Ok("covered"), None));
        }
        for prev in [None, Some(2), Some(3)] {
            assert_eq!(walk(prev, 4), (Ok("from"), begun(None)));
            for id in [5, 6] {
                assert_eq!(walk(prev, id), (Ok("whole"), begun(Some(4))));
            }
        }
        assert_eq!(walk(Some(4), 5), (Ok("whole"), None));
        assert_eq!(walk(Some(7), 8), (Ok("whole"), None));
        let e = walk(Some(4), 6).0.unwrap_err();
        assert!(e.contains("wal-00000005 is missing"), "{e}");
    }
    let mut link = None;
    assert!(matches!(
        Wal::walk_of(None, Some(1), 9, &mut link).unwrap(),
        LogWalk::Whole
    ));
    assert!(link.is_none());
}

/// The log files a slot needs, held to the listing: the file its place is
/// in or any after it, and the oldest it names. With files before the
/// place's alone, the log from the place on is gone, and the file named is
/// the place's, whatever older one the slot still names and finds.
#[test]
fn a_log_that_ends_before_the_slots_place_is_refused_by_the_places_file() {
    let dir = crate::scratch::path("ends-before");
    let place = vault::Place {
        id: 4,
        own: None,
        at: 500,
        tag: [8; vault::TAG_LEN],
        exact: true,
        synced: false,
    };
    let told = |ids: &[u64], needs: u64| {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut listed = Vec::new();
        for id in ids {
            listed.push(format!("wal-{id:08}"));
            std::fs::write(dir.join(listed.last().unwrap()), b"held").unwrap();
        }
        Db::log_refusal(&dir, "manifest", (true, true), needs, Some(place), &listed)
            .map_err(|e| e.to_string())
    };
    for (ids, needs) in [
        (&[4][..], 4),
        (&[3, 4], 3),
        (&[3, 4, 5], 4),
        // The place's own file retired by a later slot.
        (&[5], 5),
        (&[5, 6], 5),
    ] {
        assert_eq!(told(ids, needs), Ok(()), "{ids:?}, {needs}");
    }
    for (ids, needs, gone) in [
        (&[3][..], 3, 4),
        (&[2, 3], 2, 4),
        (&[], 3, 4),
        (&[5], 4, 4),
        (&[6], 5, 5),
    ] {
        let e = told(ids, needs).expect_err("the file is gone");
        assert!(
            e.contains(&format!("needs the log file wal-{gone:08}")),
            "{ids:?}, {needs}: {e}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A slot written with covered batches still held says a place before
/// them; they were written behind it, a file was begun after them, and a
/// power cut took them and kept that file. Nothing the store promised is
/// missing: the log ends at that file, in words of no other history. Where
/// the place is exact nothing covered stands behind it, and where a commit
/// past the slot was applied the file after it follows that one: either
/// way a file begun after some other record is another history's. And a
/// file whose records say no link is read from a place to the first record
/// that does not open, with none behind it looked for.
#[test]
fn a_file_begun_after_a_covered_record_a_cut_took_ends_the_log() {
    let dir = crate::scratch::path("short-on");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let held = vault::Vault::create(&dir, &vault::tests::cipher(9)).unwrap();
    held.vault().unbounded();
    type File = (Vec<u8>, Vec<usize>);
    let path = |id: u64| held.dir().join(format!("wal-{id:08}"));
    // A file of one-put batches at the sequences given, a record each, and
    // where each record ends.
    let file = |id: u64, kind: u8, link: vault::Link, seqs: &[u64]| -> File {
        let (enc, mut file) = Wal::begin(&path(id), id, kind, 0, link).unwrap();
        let mut enc = enc.unwrap();
        let mut ends = Vec::new();
        for &seq in seqs {
            let (mut frames, mut record) = (Vec::new(), Vec::new());
            wal_frame(&mut frames, 0, seq, wal_seed(id), WAL_PUT, b"k", b"v");
            wal_frame(&mut frames, 0, seq + 1, wal_seed(id), WAL_COMMIT, b"", b"");
            enc.seal_into(wal_stream_at(file.len() as u64), &frames, &mut record)
                .unwrap();
            file.extend_from_slice(&record);
            ends.push(file.len());
        }
        (file, ends)
    };
    let tag = |f: &File, i: usize| -> vault::Link {
        f.0[f.1[i] - vault::TAG_LEN..f.1[i]].try_into().unwrap()
    };
    let place = |f: &File, own: Option<vault::Link>, exact: bool| vault::Place {
        id: 4,
        own,
        at: wal_stream_at(f.1[0] as u64),
        tag: tag(f, 0),
        exact,
        synced: false,
    };
    // Two files walked from a slot that covers every sequence below 12:
    // where each walk ended, and the puts applied.
    let walked = |p: vault::Place, first: &[u8], next: Option<&[u8]>| {
        let (mut at, mut link, mut applied) = (12, None, 0);
        let mut ended = false;
        for (id, prev, bytes) in [(4, None, Some(first)), (5, Some(4), next)] {
            let Some(bytes) = bytes else { break };
            let walk = Wal::walk_of(Some(p), prev, id, &mut link).unwrap();
            let (to, _, end) = Wal::replay_view(
                &path(id),
                bytes,
                id,
                at,
                12,
                id == 4,
                walk.place(),
                &mut link,
                &Default::default(),
                |_, _, _, _| applied += 1,
                |next, _| Ok(next),
            )
            .map_err(|e| e.to_string())?;
            (at, ended) = (to, end);
        }
        Ok::<_, String>((at, ended, applied))
    };
    let own = [7; vault::TAG_LEN];
    let a = file(4, WAL_CHAINED, own, &[8, 10, 12]);
    let whole = |p| walked(p, &a.0, Some(&file(5, WAL_LOOSE, tag(&a, 2), &[14]).0));
    assert_eq!(whole(place(&a, Some(own), false)), Ok((16, false, 2)));
    // The covered record of 10 and 11 lost, and the next file begun after it.
    let after = file(5, WAL_LOOSE, tag(&a, 1), &[12]);
    let cut = &a.0[..a.1[0]];
    let p = |exact| place(&a, Some(own), exact);
    assert_eq!(walked(p(false), cut, Some(&after.0)), Ok((12, true, 0)));
    let e = walked(p(true), cut, Some(&after.0)).unwrap_err();
    assert!(e.contains("was not written after the history"), "{e}");
    // The commit of 12 applied, and a next file begun after another record.
    let other = file(5, WAL_LOOSE, tag(&a, 1), &[14]);
    let e = walked(p(false), &a.0, Some(&other.0)).unwrap_err();
    assert!(e.contains("was not written after the history"), "{e}");

    // A file of v0.1.0's form, the covered record damaged.
    vault::OLD_FORM.with(|o| o.set(true));
    let mut old = file(4, WAL_CHAINED, vault::NO_LINK, &[8, 10, 12]);
    vault::OLD_FORM.with(|o| o.set(false));
    let p = place(&old, None, false);
    assert_eq!(walked(p, &old.0, None), Ok((14, false, 1)), "the premise");
    old.0[old.1[0] + 20] ^= 1;
    vault::LOOK_TOOK.with(|t| t.borrow_mut().clear());
    assert_eq!(walked(p, &old.0, None).map(|w| (w.0, w.2)), Ok((12, 0)));
    assert!(vault::LOOK_TOOK.with(|t| t.borrow().is_empty()));
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A hole in the covered part of a live log: an open that goes on in the
/// file keeps the place the slot said, for the slots it writes before it
/// freezes a table of its own; and a batch that overwrote in place is
/// dropped, the live table made again from the log from that place.
#[test]
fn an_open_over_a_covered_hole_makes_its_table_again_from_the_place() {
    let dir = crate::scratch::path("remade");
    let _ = std::fs::remove_dir_all(&dir);
    let o = || Options {
        put_in_place: true,
        sync: SyncPolicy::Explicit,
        wal_hold_bytes: 0,
        scan_block_cache: false,
        upkeep: Upkeep::Inline,
        seal_rotates_wal: false,
        ..opts()
    };
    let mut db = Db::create(&dir, o()).unwrap();
    for c in 0..12 {
        if c == 8 {
            db.seal().unwrap();
            db.settle().unwrap();
        }
        db.put(&key(c), &val(c));
        db.commit().unwrap();
    }
    db.sync().unwrap();
    let place = vault::under(&db.dir).unwrap().place_for(u64::MAX);
    let log = db.wal_durable().0;
    drop(db);
    let mut bytes = std::fs::read(&log).unwrap();
    bytes[WAL_SEALED_LEN + WAL_PAGE_HEAD + 20] ^= 1;
    std::fs::write(&log, &bytes).unwrap();
    let mut db = Db::open(&dir, o()).unwrap();
    let kept = vault::under(&db.dir).unwrap().place_for(u64::MAX);
    assert!(place.is_some());
    assert_eq!(
        kept.map(|p| (p.id, p.at, p.tag)),
        place.map(|p| (p.id, p.at, p.tag))
    );
    db.put(&key(9), &val(9));
    db.commit().unwrap();
    let at = db.puts_in_place();
    db.put(&key(9), &vec![0xee; val(9).len()]);
    assert_eq!(db.puts_in_place(), at + 1, "the premise: written in place");
    db.rollback().unwrap();
    holds(&db, 12).unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run of ordered ingest closed and sealed, with commits after it in the
/// same log file: the slot that covers the run says the place where its
/// records end, so a hole among them costs none of the commits behind.
#[test]
fn a_hole_in_the_records_of_a_covered_run_leaves_the_commits_behind_it() {
    let dir = crate::scratch::path("run-hole");
    let _ = std::fs::remove_dir_all(&dir);
    let o = || Options {
        direct_ingest: true,
        seal_rotates_wal: false,
        ..opts()
    };
    let mut db = Db::create(&dir, o()).unwrap();
    for c in 0..8 {
        db.append(&key(c), &val(c));
        db.commit().unwrap();
    }
    assert!(db.direct.is_some(), "the premise: a run");
    db.seal().unwrap();
    db.settle().unwrap();
    for c in 8..12 {
        db.put(&key(c), &val(c));
        db.commit().unwrap();
    }
    db.sync().unwrap();
    let log = db.wal_durable().0;
    drop(db);
    assert_eq!(log, Db::wal_path(&dir, 0), "the premise: one log file");
    let mut bytes = std::fs::read(&log).unwrap();
    bytes[WAL_SEALED_LEN + WAL_PAGE_HEAD + 20] ^= 1;
    std::fs::write(&log, &bytes).unwrap();
    for open in 0..2 {
        let db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("open {open}: {e}"));
        holds(&db, 12).unwrap_or_else(|e| panic!("open {open}: {e}"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The live log file as another history of the store left it, in place of
/// the one a slot's place is in: its records run past the place, open under
/// the file's key, and the one that ends there is not the one the slot
/// names, so the open refuses the file, the directory as found. One cut
/// short of the place, or torn before it, holds nothing past what the slot
/// covers: the open goes on from the place, over the file made as long as
/// that. One whose header is gone is refused: the open that went on in it had
/// synced what it replayed, and the slot says so.
#[test]
fn a_live_log_file_is_held_to_the_place_the_slot_says() {
    let (dir, log, _) = store("place", 0, 8);
    let read = || {
        let mut all = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .map(|p| (p.clone(), std::fs::read(&p).unwrap()))
            .collect::<Vec<_>>();
        all.sort();
        all
    };
    let lay = |files: &[(PathBuf, Vec<u8>)]| {
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        for (p, b) in files {
            std::fs::write(p, b).unwrap();
        }
    };
    let copy = read();
    // Another history, longer than the store's own.
    let mut db = Db::open(&dir, opts()).unwrap();
    for c in 0..12 {
        db.put(&key(20 + c), &val(c));
        db.commit().unwrap();
    }
    db.sync().unwrap();
    drop(db);
    let theirs = std::fs::read(&log).unwrap();
    // The store's own: four commits more, all of it covered.
    lay(&copy);
    let mut db = Db::open(&dir, opts()).unwrap();
    for c in 8..12 {
        db.put(&key(c), &val(c));
        db.commit().unwrap();
    }
    db.seal().unwrap();
    db.settle().unwrap();
    let end = db.wal_durable().2 as usize;
    drop(db);
    let ours = read();
    let own = std::fs::read(&log).unwrap();
    std::fs::write(&log, &theirs).unwrap();
    let before = read();
    let e = Db::open(&dir, opts())
        .err()
        .expect("another history's file");
    assert!(
        e.to_string()
            .contains("was not written after the history the log holds before it"),
        "{e}"
    );
    let after = read();
    assert!(
        before.iter().all(|f| after.contains(f)),
        "the directory as found"
    );
    let mut torn = own.clone();
    torn[end - 1] ^= 1;
    for (what, file) in [
        ("cut short", own[..end - 1].to_vec()),
        ("cut to its header", own[..WAL_SEALED_LEN].to_vec()),
        ("its last covered record torn", torn),
    ] {
        lay(&ours);
        std::fs::write(&log, &file).unwrap();
        for open in 0..3 {
            let mut db = Db::open(&dir, opts()).unwrap_or_else(|e| panic!("{what}, {open}: {e}"));
            holds(&db, 12 + open).unwrap_or_else(|e| panic!("{what}, {open}: {e}"));
            db.put(&key(12 + open), &val(12 + open));
            db.commit().unwrap();
            db.sync().unwrap();
        }
    }
    lay(&ours);
    std::fs::write(&log, vec![0; own.len()]).unwrap();
    let before = read();
    let e = Db::open(&dir, opts()).err().expect("its header gone");
    assert!(e.to_string().contains("says that file was synced"), "{e}");
    assert!(read() == before, "the directory as found");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A live log file of one page whose first sector is lost, the slot having
/// covered its first commits. Where the slot says a sync had covered the
/// file, a power cut did not take the sector, and the commit behind the
/// slot, whose key went with the header, is said to be missing: refused,
/// the directory as found. Where nothing had synced the file, a power cut
/// takes it, and the open holds what the slot covers; so too where an open
/// went on in the file, all of it covered then, and wrote the slot.
#[test]
fn a_lost_header_of_a_log_file_the_slot_says_was_synced_is_refused() {
    for (synced, resumed) in [(true, false), (false, false), (false, true)] {
        let dir = crate::scratch::path(&format!("lost-header-{synced}-{resumed}"));
        let _ = std::fs::remove_dir_all(&dir);
        let o = || Options {
            sync: if synced {
                SyncPolicy::Always
            } else {
                SyncPolicy::EveryN(u32::MAX)
            },
            seal_rotates_wal: false,
            ..opts()
        };
        let mut db = Db::create(&dir, o()).unwrap();
        for c in 0..8 {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
        }
        db.seal().unwrap();
        db.settle().unwrap();
        let covered = 8 + usize::from(resumed);
        if resumed {
            let log = db.wal_durable().0;
            db.crash();
            db = Db::open(&dir, o()).unwrap();
            assert_eq!(db.wal_durable().0, log, "the premise: gone on in");
            db.put(&key(8), &val(8));
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
        }
        db.put(&key(covered), &val(covered));
        db.commit().unwrap();
        let log = db.wal_durable().0;
        db.crash();
        let mut bytes = std::fs::read(&log).unwrap();
        assert!(
            (WAL_LOST_SECTOR..=WAL_PAGE as usize).contains(&bytes.len()),
            "the premise: a file of one page, {}",
            bytes.len()
        );
        bytes[..WAL_LOST_SECTOR].fill(0);
        std::fs::write(&log, &bytes).unwrap();
        let read = || {
            let mut all = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .map(|p| (p.clone(), std::fs::read(&p).unwrap()))
                .collect::<Vec<_>>();
            all.sort();
            all
        };
        let before = read();
        match Db::open(&dir, o()) {
            Ok(db) => {
                assert!(!synced, "a synced commit lost with nothing said");
                holds(&db, covered).unwrap();
            }
            Err(e) => {
                assert!(synced, "a store a power cut leaves is refused: {e}");
                assert!(e.to_string().contains("says that file was synced"), "{e}");
                assert!(read() == before, "the directory as found");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// An open that replays the live log file syncs it, and says so in every slot
/// written after: the one that makes partitions of the open's segments ahead
/// of the replayed table's seal, which covers no more than the slot the open began from. So
/// too where the open cut a torn tail from the file. The file's first sector
/// lost after that is refused, and not read as an empty log.
#[test]
fn a_slot_written_after_an_open_says_the_open_synced_the_log() {
    for torn in [false, true] {
        let dir = crate::scratch::path(&format!("open-synced-{torn}"));
        let _ = std::fs::remove_dir_all(&dir);
        let o = |merges| Options {
            seal_rotates_wal: false,
            compact: merges,
            l0_trigger: 2,
            ..opts()
        };
        let mut db = Db::create(&dir, o(false)).unwrap();
        for c in 0..3 {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
            if c < 2 {
                db.seal().unwrap();
                db.settle().unwrap();
            }
        }
        let log = db.wal_durable().0;
        // By the store's own path, which says the key a slot is under.
        let said = |db: &Db| manifest_read_all(&db.dir).unwrap().0.remove(0);
        let first = said(&db);
        db.crash();
        let p = first.place.unwrap();
        assert!(p.id == 0 && !p.synced, "the premise: no sync covered it");
        if torn {
            let mut bytes = std::fs::read(&log).unwrap();
            bytes.extend([0xab; 40]);
            std::fs::write(&log, &bytes).unwrap();
        }
        let db = Db::open(&dir, o(true)).unwrap();
        holds(&db, 3).unwrap();
        // Its two segments made partitions, once a scan's look finds them due.
        let mut seen = 0;
        db.scan(b"", usize::MAX, |_, _| seen += 1).unwrap();
        assert_eq!(seen, 3, "the premise");
        let t = std::time::Instant::now();
        while db.levels().1 > 0 {
            assert!(t.elapsed().as_secs() < 60, "the premise: a landing");
            std::thread::yield_now();
        }
        // The landing's slot is written by the time the work stands paused.
        let paused = db.pause_segment_work();
        assert!(paused.is_some(), "the premise: segment work on a thread");
        let slot = said(&db);
        assert!(slot.seq > first.seq, "the premise: the landing's slot");
        drop(paused);
        db.crash();
        assert_eq!(
            slot.covered, first.covered,
            "the premise: it covers no more"
        );
        assert!(
            slot.place.unwrap().synced,
            "torn {torn}: the open synced it"
        );
        let mut bytes = std::fs::read(&log).unwrap();
        assert!(
            (WAL_LOST_SECTOR..=WAL_PAGE as usize).contains(&bytes.len()),
            "the premise: a file of one page"
        );
        bytes[..WAL_LOST_SECTOR].fill(0);
        std::fs::write(&log, &bytes).unwrap();
        let e = Db::open(&dir, o(false))
            .err()
            .expect("a commit the open made durable lost with nothing said");
        assert!(e.to_string().contains("says that file was synced"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The first file walked past the slot's place, begun after a record the
/// walk does not hold. Where a record the slot covers may stand behind the
/// place, and the file before was not all on the device when this one was
/// begun, a power cut took that record and the log ends there, nothing
/// applied and what the walk holds left as it was. Where the place is
/// exact, or the file's header says all before it was on the device, it is
/// another history's file. And where the place's own file is not there, a
/// file begun at the place goes on from it, and any other says that file is
/// missing.
#[test]
fn a_log_file_begun_past_a_lost_covered_record_ends_the_log() {
    let dir = crate::scratch::path("short");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let held = vault::Vault::create(&dir, &vault::tests::cipher(9)).unwrap();
    let path = held.dir().join("wal-00000005");
    let (at_place, lost) = ([7; vault::TAG_LEN], [8; vault::TAG_LEN]);
    let walk = |kind: u8, begun: vault::Link, short: bool, gone: Option<u64>| {
        let (enc, mut file) = Wal::begin(&path, 5, kind, 0, begun).unwrap();
        let (mut frames, mut record) = (Vec::new(), Vec::new());
        wal_frame(&mut frames, 0, 12, wal_seed(5), WAL_PUT, b"k", b"v");
        wal_frame(&mut frames, 0, 13, wal_seed(5), WAL_COMMIT, b"", b"");
        enc.unwrap()
            .seal_into(wal_stream_at(file.len() as u64), &frames, &mut record)
            .unwrap();
        file.extend_from_slice(&record);
        let mut applied = 0;
        let mut link = Some(After {
            link: at_place,
            linked: true,
            short,
            gone,
            covered: None,
        });
        let r = Wal::replay_view(
            &path,
            &file,
            5,
            12,
            12,
            gone.is_some(),
            None,
            &mut link,
            &Default::default(),
            |_, _, _, _| applied += 1,
            |next, _| Ok(next),
        );
        let r = r.map(|(next, _, ended)| (next, ended, link.unwrap().link));
        (r.map_err(|e| e.to_string()), applied)
    };
    for kind in [WAL_LOOSE, WAL_LOOSE_RUN] {
        assert_eq!(walk(kind, lost, true, None), (Ok((12, true, at_place)), 0));
    }
    for (kind, short) in [(WAL_CHAINED, true), (WAL_LOOSE, false)] {
        let e = walk(kind, lost, short, None).0.unwrap_err();
        assert!(e.contains("was not written after the history"), "{e}");
    }
    let (r, applied) = walk(WAL_LOOSE, at_place, true, None);
    let (next, _, after) = r.unwrap();
    assert!(next > 12 && after != at_place && applied == 1, "{next}");
    let (r, applied) = walk(WAL_CHAINED, at_place, false, Some(4));
    assert_eq!((r.unwrap().0 > 12, applied), (true, 1));
    for kind in [WAL_CHAINED, WAL_LOOSE] {
        let (r, applied) = walk(kind, lost, true, Some(4));
        let e = r.unwrap_err();
        assert!(e.contains("refused: wal-00000004 is missing"), "{e}");
        assert_eq!(applied, 0);
    }
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The end a walk says of the records it kept behind the slot's place where
/// the slot covers every one (`After::covered`): in the place's own file and
/// no other of its id, and none where a record is past what the slot covers
/// or no record is kept.
#[test]
fn a_walk_says_the_end_of_the_covered_records_behind_the_place() {
    let dir = crate::scratch::path("covered-end");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let held = vault::Vault::create(&dir, &vault::tests::cipher(9)).unwrap();
    let path = held.dir().join("wal-00000005");
    let begun = [7; vault::TAG_LEN];
    let (enc, mut file) = Wal::begin(&path, 5, WAL_LOOSE, 0, begun).unwrap();
    let head = file.len();
    let (mut frames, mut record) = (Vec::new(), Vec::new());
    wal_frame(&mut frames, 0, 12, wal_seed(5), WAL_PUT, b"k", b"v");
    wal_frame(&mut frames, 0, 13, wal_seed(5), WAL_COMMIT, b"", b"");
    let mut enc = enc.unwrap();
    enc.seal_into(wal_stream_at(head as u64), &frames, &mut record)
        .unwrap();
    file.extend_from_slice(&record);
    let walk = |file: &[u8], from: u64, own: vault::Link| {
        let place = vault::Place {
            id: 5,
            own: Some(own),
            at: wal_stream_at(head as u64),
            tag: begun,
            exact: false,
            synced: false,
        };
        let mut link = None;
        let walk = Wal::walk_of(Some(place), None, 5, &mut link).unwrap();
        let (next, _, _) = Wal::replay_view(
            &path,
            file,
            5,
            from,
            from,
            true,
            walk.place(),
            &mut link,
            &Default::default(),
            |_, _, _, _| {},
            |next, _| Ok(next),
        )
        .unwrap();
        let after = link.unwrap();
        (next, after.covered, after.link == enc.next_link())
    };
    let end = wal_stream_at(file.len() as u64);
    assert_eq!(walk(&file, 14, begun), (14, Some(end), true));
    assert_eq!(walk(&file, 14, [8; vault::TAG_LEN]), (14, None, true));
    assert_eq!(walk(&file, 12, begun), (14, None, true));
    assert_eq!(walk(&file[..head], 14, begun), (14, None, false));
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The take of a record found past a failed one (`wal_take_past`): one
/// whose batch begins above what the records before the failed one
/// hold and at the floor or below is taken, one above the floor
/// refused, one that begins no batch passed over -- and one whose batch
/// begins at or below what the records before hold, which no file whose
/// records rise with their place holds, answered with its sequence: a
/// record laid out of its order, the input no writer makes, handed in.
#[test]
fn a_record_past_a_hole_below_what_the_walk_holds_is_answered() {
    let seed = wal_seed(4);
    let batch = |seq: u64| {
        let mut b = Vec::new();
        wal_frame(&mut b, 0, seq, seed, WAL_PUT, b"k", b"v");
        wal_frame(&mut b, 0, seq + 1, seed, WAL_COMMIT, b"", b"");
        b
    };
    assert_eq!(
        wal_take_past(&batch(20), seed, Some(11), 30),
        Ok(Some(true))
    );
    assert_eq!(wal_take_past(&batch(20), seed, None, 30), Ok(Some(true)));
    assert_eq!(
        wal_take_past(&batch(31), seed, Some(11), 30),
        Ok(Some(false))
    );
    let mut piece = batch(20);
    piece.drain(..FRAME_HEADER);
    assert_eq!(wal_take_past(&piece, seed, Some(11), 30), Ok(None));
    assert_eq!(wal_take_past(&batch(11), seed, Some(11), 30), Err(11));
    assert_eq!(wal_take_past(&batch(5), seed, Some(11), 30), Err(5));
    assert_eq!(
        Wal::not_rising(0, 5, 11).to_string(),
        "refused: wal-00000000 holds past a record that failed its check a batch from \
             sequence 5, at or below sequence 11, which the records before it hold: the log \
             holds two histories of the store; nothing was removed"
    );
}

/// A life that appends behind the end of its walk -- a liar's open,
/// which leaves the live log's tail past where the walk ended
/// (`KEEP_TAIL`) -- is caught where the open begins its append, in the
/// checked profile. With that check passed over, the life's commits,
/// synced, stand behind a tail the walk did not take, and the open
/// after does not hold them: what the check is for.
#[test]
fn a_life_appending_past_its_walks_end_is_caught() {
    let (covered, n) = (14, 18);
    let (dir, log, records) = store("keep-tail", covered, n);
    let mut bytes = std::fs::read(&log).unwrap();
    let i = hole_at(&bytes, &records, covered);
    let near = count(&bytes, records[i + 1].0);
    make_hole(&mut bytes, records[i].0, near);
    bytes.extend_from_slice(&[0x5c; 200]);
    std::fs::write(&log, &bytes).unwrap();
    let held = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (p.clone(), std::fs::read(&p).unwrap())
        })
        .collect::<Vec<_>>();
    let lay = || {
        for (p, b) in &held {
            std::fs::write(p, b).unwrap();
        }
    };
    // The premise: the open as it is cuts the tail and holds every commit,
    // the hole before the place the slot says.
    let db = Db::open(&dir, opts()).unwrap();
    holds(&db, n).unwrap();
    drop(db);
    lay();
    // The liar under the check.
    KEEP_TAIL.with(|k| k.set(1));
    let caught = std::panic::catch_unwind(|| Db::open(&dir, opts()).map(drop));
    KEEP_TAIL.with(|k| k.set(0));
    let words = caught
        .err()
        .and_then(|p| {
            p.downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
        })
        .unwrap_or_default();
    assert!(
        words.contains("the live log appended from where its walk ended"),
        "the check fires: {words:?}"
    );
    // And with it passed over.
    lay();
    let _ = std::fs::remove_file(dir.join("LOCK"));
    KEEP_TAIL.with(|k| k.set(2));
    let mut db = Db::open(&dir, opts()).unwrap();
    KEEP_TAIL.with(|k| k.set(0));
    for c in n..n + 5 {
        db.put(&key(c), &val(c));
        db.commit().unwrap();
    }
    db.sync().unwrap();
    drop(db);
    let after = Db::open(&dir, opts())
        .map_err(|e| e.to_string())
        .and_then(|db| holds(&db, n + 5));
    assert!(
        after.is_err(),
        "without the check, the open after holds the life it missed: {after:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The store v0.1.0 left, whose look past a hole made two scans, reopened
/// under the one scan. The hole's nonce names, by its count alone, a record three
/// past it, and the last record before it names the one right behind
/// it: the old look, the file scanned whole under the hole's nonce
/// first, took the farther, and that life went on from where its walk
/// ended, its commits appended and synced. The open under the one scan
/// takes the nearer -- one the old life's walk passed over -- and the
/// store holds what the old life held and everything it committed
/// since, each once: what the nearer record and the one after it hold
/// is below the sequence the manifest covers, which the replay skips,
/// and below every sequence the old life handed out.
#[test]
fn a_store_an_old_look_appended_behind_a_hole_opens_to_what_it_held() {
    let (covered, n, more) = (14, 18, 5);
    vault::OLD_FORM.with(|o| o.set(true));
    let (dir, log, records) = store("old-look", covered, n);
    let mut bytes = std::fs::read(&log).unwrap();
    let i = hole_at(&bytes, &records, covered);
    let (near, far) = (records[i + 1].0, records[i + 3].0);
    assert!(
        count(&bytes, records[i - 1].0).wrapping_add(2) == count(&bytes, near),
        "the premise: the counts follow one another"
    );
    let far_count = count(&bytes, far);
    make_hole(&mut bytes, records[i].0, far_count);
    std::fs::write(&log, &bytes).unwrap();

    // The old life: the look as v0.1.0 made it, then commits appended behind the hole and synced.
    vault::OLD_LOOK.with(|c| c.set(true));
    vault::LOOK_TOOK.with(|t| t.borrow_mut().clear());
    let mut db = Db::open(&dir, opts()).unwrap();
    vault::OLD_LOOK.with(|c| c.set(false));
    let old_took = vault::LOOK_TOOK.with(|t| t.borrow().clone());
    assert_eq!(
        old_took.len(),
        1,
        "the premise: the old look took one record past the hole"
    );
    holds(&db, n).unwrap();
    for c in n..n + more {
        db.put(&key(c), &val(c));
        db.commit().unwrap();
    }
    db.sync().unwrap();
    drop(db);

    // Under the one scan, twice.
    for open in 0..2 {
        vault::LOOK_TOOK.with(|t| t.borrow_mut().clear());
        let db = Db::open(&dir, opts()).unwrap();
        let took = vault::LOOK_TOOK.with(|t| t.borrow().clone());
        assert!(
            took.len() == 1 && took[0] < old_took[0],
            "open {open}: the look takes one record, nearer than the old look's: {took:?} \
                 against {old_took:?}"
        );
        assert_eq!(
            db.cipher_counts().unwrap().looked_past,
            1,
            "open {open}: the count"
        );
        holds(&db, n + more).unwrap_or_else(|e| panic!("open {open}: {e}"));
        drop(db);
    }
    vault::OLD_FORM.with(|o| o.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file of v0.1.0's form, which holds no link, standing where the
/// slot names a link: the file the slot hands on to is of this layout, so
/// one of the old form in its place is another history's, whatever bound
/// the marker says, and applies nothing. So is one after a file that holds
/// a link; after one that holds none it is the history's own.
#[test]
fn a_log_of_the_old_form_where_the_slot_names_a_link_is_refused() {
    let dir = crate::scratch::path("old-link");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let held = vault::Vault::create(&dir, &vault::tests::cipher(9)).unwrap();
    let v = held.vault();
    v.unbounded();
    let old = |id: u64, seq: u64| {
        let (mut enc, wrapped) = v.log_begin_v2(id, WAL_CHAINED).unwrap();
        let mut file = WAL_HEAD_SEALED_V2.to_vec();
        file.push(WAL_CHAINED);
        file.extend_from_slice(&id.to_le_bytes());
        file.extend_from_slice(wrapped.bytes());
        assert_eq!(file.len(), WAL_SEALED_LEN_V2);
        let (mut frames, mut record) = (Vec::new(), Vec::new());
        wal_frame(&mut frames, 0, seq, wal_seed(id), WAL_PUT, b"k", b"v");
        wal_frame(&mut frames, 0, seq + 1, wal_seed(id), WAL_COMMIT, b"", b"");
        enc.seal_into(file.len() as u64, &frames, &mut record)
            .unwrap();
        file.extend_from_slice(&record);
        file
    };
    let walk = |id: u64, from: u64, place: Option<vault::Place>, link: &mut Option<After>| {
        let mut applied = 0;
        let r = Wal::replay_view(
            &held.dir().join(format!("wal-{id:08}")),
            &old(id, from),
            id,
            from,
            from,
            false,
            place,
            link,
            &Default::default(),
            |_, _, _, _| applied += 1,
            |next, _| Ok(next),
        );
        (r.map(|(next, _, _)| next), applied)
    };
    // After a file of this layout, by the walk of one.
    let path = held.dir().join("wal-00000003");
    let mut w = Wal::open_append(&path, None, 3, 10, 0, None, 0).unwrap();
    w.append(b"k", b"v");
    w.mark_commit();
    w.write().unwrap();
    drop(w);
    let bytes = std::fs::read(v.real_dir().join("wal-00000003")).unwrap();
    let (mut link, mut applied) = (None, 0);
    let (next, _, _) = Wal::replay_view(
        &path,
        &bytes,
        3,
        10,
        10,
        false,
        None,
        &mut link,
        &Default::default(),
        |_, _, _, _| applied += 1,
        |next, _| Ok(next),
    )
    .unwrap();
    assert_eq!(applied, 1);
    assert!(link.is_some_and(|l| l.linked), "a file that holds a link");
    let e = walk(4, next, None, &mut link).0.unwrap_err();
    assert!(
        e.to_string().contains("was not written after the history"),
        "{e}"
    );
    // One of the old form with a header and nothing after it, where a link
    // is due, is begun again to be appended to: what is written in it is
    // walked after the history before it. Where none is due it is gone on in.
    for due in [true, false] {
        let path = held.dir().join("wal-00000006");
        let real = v.real_dir().join("wal-00000006");
        std::fs::write(&real, &old(6, 10)[..WAL_SEALED_LEN_V2]).unwrap();
        let after = After {
            link: [7; vault::TAG_LEN],
            linked: due,
            short: false,
            gone: None,
            covered: None,
        };
        let mut w = Wal::open_append(&path, None, 6, 10, 0, Some(after), 0).unwrap();
        w.append(b"k", b"v");
        w.mark_commit();
        w.write().unwrap();
        drop(w);
        let bytes = std::fs::read(&real).unwrap();
        assert_eq!(bytes.starts_with(WAL_HEAD_SEALED_V2), !due, "due {due}");
        let (mut link, mut applied) = (Some(after), 0);
        Wal::replay_view(
            &path,
            &bytes,
            6,
            10,
            10,
            false,
            None,
            &mut link,
            &Default::default(),
            |_, _, _, _| applied += 1,
            |next, _| Ok(next),
        )
        .unwrap();
        assert_eq!(applied, 1, "due {due}");
        std::fs::remove_file(&real).unwrap();
    }
    // One with no record, whole, where none is due leaves nothing to be
    // followed.
    let mut link = Some(After {
        link: [7; vault::TAG_LEN],
        linked: false,
        short: false,
        gone: None,
        covered: None,
    });
    let bare = &old(5, 10)[..WAL_SEALED_LEN_V2];
    let path = held.dir().join("wal-00000005");
    Wal::replay_view(
        &path,
        bare,
        5,
        10,
        10,
        false,
        None,
        &mut link,
        &Default::default(),
        |_, _, _, _| panic!("no record is there"),
        |next, _| Ok(next),
    )
    .unwrap();
    assert!(link.is_none(), "held to a file with no record");
    // As the slot leaves it for the file it hands on to.
    let place = vault::Place {
        id: 4,
        own: Some([7; vault::TAG_LEN]),
        at: WAL_SEALED_LEN as u64,
        tag: [7; vault::TAG_LEN],
        exact: true,
        synced: true,
    };
    let mut link = None;
    let of = Wal::walk_of(Some(place), None, 4, &mut link).unwrap();
    let e = walk(4, 10, of.place(), &mut link).0.unwrap_err();
    assert!(
        e.to_string().contains("was not written after the history"),
        "{e}"
    );
    // Nor is a file of this release's form begun after another record.
    let new = held.dir().join("wal-00000004");
    let (enc, mut file) = Wal::begin(&new, 4, WAL_CHAINED, 0, [9; vault::TAG_LEN]).unwrap();
    let (mut frames, mut record) = (Vec::new(), Vec::new());
    wal_frame(&mut frames, 0, 10, wal_seed(4), WAL_PUT, b"k", b"v");
    wal_frame(&mut frames, 0, 11, wal_seed(4), WAL_COMMIT, b"", b"");
    enc.unwrap()
        .seal_into(wal_stream_at(file.len() as u64), &frames, &mut record)
        .unwrap();
    file.extend_from_slice(&record);
    let mut link = None;
    let of = Wal::walk_of(Some(place), None, 4, &mut link).unwrap();
    let e = Wal::replay_view(
        &new,
        &file,
        4,
        10,
        10,
        false,
        of.place(),
        &mut link,
        &Default::default(),
        |_, _, _, _| (),
        |next, _| Ok(next),
    )
    .unwrap_err();
    assert!(
        e.to_string().contains("was not written after the history"),
        "{e}"
    );
    // One that holds no record leaves the history it follows as it was, but
    // for its form: every file after one of this release's names a link.
    let (_, bare) = Wal::begin(&new, 4, WAL_CHAINED, 0, [9; vault::TAG_LEN]).unwrap();
    let mut link = Some(After {
        link: [9; vault::TAG_LEN],
        linked: false,
        short: false,
        gone: Some(3),
        covered: None,
    });
    let walked = Wal::replay_view(
        &new,
        &bare,
        4,
        10,
        10,
        false,
        None,
        &mut link,
        &Default::default(),
        |_, _, _, _| (),
        |next, _| Ok(next),
    );
    assert_eq!(walked.unwrap().0, 10);
    let left = link.map(|a| (a.link, a.linked, a.gone));
    assert_eq!(left, Some(([9; vault::TAG_LEN], true, None)));
    // A store of v0.1.0's: a slot that names none, and one file after
    // another.
    let mut link = None;
    let (next, applied) = walk(4, 10, None, &mut link);
    assert_eq!((next.unwrap() > 10, applied), (true, 1));
    let after = link.expect("the walk ends at a record");
    assert!(!after.linked);
    let (next, applied) = walk(5, 12, None, &mut link);
    assert_eq!((next.unwrap() > 12, applied), (true, 1));
    // And after a file that holds a link.
    let mut link = Some(After {
        linked: true,
        ..after
    });
    walk(5, 12, None, &mut link).0.unwrap_err();
    // Or past a file that is gone, whose records none of its own can name.
    let mut link = Some(After {
        gone: Some(4),
        ..after
    });
    let e = walk(5, 12, None, &mut link).0.unwrap_err().to_string();
    assert!(e.contains("wal-00000004 is missing"), "{e}");
    // The file gone being the one the slot's place is in, of the old form as
    // this is, the walk begins here, and the sequences alone say what it
    // follows.
    let mut link = Some(After {
        gone: Some(4),
        ..after
    });
    let mut applied = 0;
    let walked = Wal::replay_view(
        &held.dir().join("wal-00000005"),
        &old(5, 12),
        5,
        12,
        12,
        true,
        None,
        &mut link,
        &Default::default(),
        |_, _, _, _| applied += 1,
        |next, _| Ok(next),
    );
    assert_eq!((walked.unwrap().0, applied), (14, 1));
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sealed log file with no record, walked with nothing before it, hands on
/// its own link: the file begun after it is held to the history the file
/// itself followed, and not to none.
#[test]
fn a_sealed_log_with_no_record_walked_first_hands_on_its_own_link() {
    let dir = crate::scratch::path("own-link");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(
        &dir,
        Options {
            seal_rotates_wal: true,
            recycle_wal: false,
            ..opts()
        },
    )
    .unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    let mut link = None;
    let mut applied = 0;
    Wal::replay(
        &db.wal.path,
        db.wal.id,
        db.wal.seq,
        db.wal.seq,
        true,
        None,
        None,
        &mut link,
        &Default::default(),
        |_, _, _, _| applied += 1,
        |next, _| Ok(next),
    )
    .unwrap();
    assert_eq!(applied, 0, "premise: no record");
    let link = link.expect("the file's own link");
    assert_ne!(link.link, [0; 16], "premise: a file after another");
    let head = std::fs::read(dir.join(db.wal.path.file_name().unwrap())).unwrap();
    assert_eq!(head[WAL_SEALED_LINK..][..link.link.len()], link.link);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `streaming_writes`' test of a run whose commit failed, where the run's
/// file is a memory file and the write that fails is the log's.
#[cfg(feature = "testing")]
#[test]
fn a_failed_commit_of_a_logged_run_gives_up_no_block_of_its_batch() {
    streaming_writes::a_failed_commit_gives_up_no_block(opts(), true);
}

/// The file a slot's place is in gone, with a later file of the log there:
/// refused by the file's name, the log's first among them, whose id is the
/// word a slot that needs no file by its id says.
#[test]
fn a_places_file_gone_beside_a_later_one_is_refused_by_name() {
    for id in [0u64, 3] {
        let d = crate::scratch::path(&format!("place-gone-{id}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let tag = [1; vault::TAG_LEN];
        let place = vault::Place {
            id,
            own: Some(tag),
            at: 0,
            tag,
            exact: true,
            synced: true,
        };
        let ask = |there: &[u64]| {
            let listed: Vec<String> = there
                .iter()
                .map(|&i| {
                    let p = Db::wal_path(&d, i);
                    std::fs::write(&p, b"").unwrap();
                    p.file_name().unwrap().to_str().unwrap().to_owned()
                })
                .collect();
            // A slot that does not say that none had retired: the place alone
            // asks for the file.
            let says = (false, true);
            Db::log_refusal(&d, "manifest", says, id, Some(place), &listed)
        };
        let e = ask(&[id + 1])
            .expect_err("the place's file is gone")
            .to_string();
        assert!(
            e.contains(&format!("needs the log file wal-{id:08}")),
            "{id}: {e}"
        );
        // The control: with the file there, and one behind it, nothing is
        // refused here.
        assert!(ask(&[id, id + 1]).is_ok(), "{id}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The logs of a store under a cipher that hold more than a table replay
/// into several, and each open after a crash behind them finds the log: the
/// slot that covers a table the replay filled says a place in a file that
/// stands, which the seal of that table does not retire.
#[test]
fn a_log_replayed_into_several_tables_is_found_from_each_ones_slot() {
    for (first, n, top, filled, live) in [
        (1, 7, 5, 2, 1),
        (2, 6, 6, 1, 2),
        (2, 6, 5, 2, 1),
        (1, 7, 3, 6, 1),
    ] {
        let of = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(9)),
            ..Options::default()
        };
        table_ends::replayed_into_several(of, "-sealed", (first, n, top), filled, live, |db| {
            db.put(b"a", b"covered");
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
            let v = vault::under(&db.dir).unwrap();
            assert!(v.place_for(u64::MAX).is_some(), "premise: a place is said");
        });
    }
}

/// A table the replay fills that ends in the log file the open began in,
/// whose covered records have a hole: the slot that covers the table says
/// the place the open began from and not the file's head, so that the next
/// open reads from there too and holds every commit.
#[test]
fn a_table_filled_in_the_file_of_the_slots_place_leaves_the_place() {
    let dir = crate::scratch::path("hole-tables");
    let _ = std::fs::remove_dir_all(&dir);
    let o = || Options {
        seal_bytes: 256 << 20,
        // One table until the crash, sealed by nothing.
        memory_budget: Some(table_ends::ROOM),
        ..opts()
    };
    let (covered, bigs) = (14, 4);
    let mut db = Db::create(&dir, o()).unwrap();
    let mut records = Vec::new();
    for c in 0..covered {
        let at = db.wal_durable().2 as usize;
        db.put(&key(c), &val(c));
        db.commit().unwrap();
        records.push((at, db.wal_durable().2 as usize));
    }
    db.seal().unwrap();
    db.settle().unwrap();
    for i in 0..bigs {
        db.put(format!("m{i}").as_bytes(), &vec![i as u8; 3 << 20]);
        db.commit().unwrap();
    }
    db.sync().unwrap();
    let log = db.wal_durable().0;
    assert_eq!(log, Db::wal_path(&dir, 0), "the premise: one log file");
    db.crash();
    let mut bytes = std::fs::read(&log).unwrap();
    let end = records[4].0;
    assert!(end < WAL_PAGE as usize, "the premise: the hole in one page");
    bytes[records[1].0..end].fill(0);
    std::fs::write(&log, &bytes).unwrap();
    table_ends::ARENA_TOP.with(|t| t.set(3));
    for open in 0..3 {
        let mut db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("open {open}: {e}"));
        db.settle().unwrap();
        let sealed = db.shared.seal_counts.joins.load(AtomicOrdering::Relaxed);
        assert_eq!(
            sealed,
            if open == 0 { bigs as u64 - 1 } else { 0 },
            "{open}"
        );
        holds(&db, covered).unwrap_or_else(|e| panic!("open {open}: {e}"));
        for i in 0..bigs {
            let mut got = Vec::new();
            db.read_all(format!("m{i}").as_bytes(), |v| got.push((v.len(), v[0])))
                .unwrap();
            assert_eq!(got, [(3 << 20, i as u8)], "open {open}: m{i}");
        }
        db.crash();
        assert!(log.exists(), "the file the last table is in stands");
    }
    table_ends::ARENA_TOP.with(|t| t.set(ARENA_BLOCKS));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file closed with no record past the slot's place in it, the next
/// begun where it ends: a slot that covers no more retires the file and
/// says the place at the head of the file it needs. The opens after hold
/// every commit. With one file closed there, and with more that hold no
/// record.
#[test]
fn a_file_closed_at_the_slots_place_hands_the_place_to_the_next() {
    for closed in (1..=3).rev() {
        let dir = crate::scratch::path(&format!("place-end-{closed}"));
        let _ = std::fs::remove_dir_all(&dir);
        let n = 40;
        // Nothing merged until the last life asks.
        let still = |seal_bytes| Options {
            seal_bytes,
            l0_trigger: 64,
            promote: false,
            partition_on_flush: false,
            ..opts()
        };
        let mut db = Db::create(&dir, still(1 << 20)).unwrap();
        for c in 0..n {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
            // Segments for the flush below to merge.
            if c % 8 == 7 {
                db.seal().unwrap();
            }
        }
        db.settle().unwrap();
        let slot = |dir: &Path| manifest_read_all(dir).unwrap().0.remove(0);
        let covered = slot(&db.dir).covered;
        assert_eq!(
            covered, db.wal.seq,
            "the premise: the slot covers every record"
        );
        drop(db);
        let mut db = Db::open(&dir, still(64)).unwrap();
        for _ in 0..closed {
            db.commit().unwrap();
        }
        assert_eq!(
            db.wal_id, closed,
            "the premise: each empty commit began a file"
        );
        assert_eq!(db.wal.seq, covered, "the premise: at the same sequence");
        db.crash();
        let last = Options {
            l0_trigger: 2,
            ..opts()
        };
        let db = Db::open(&dir, last).unwrap();
        opened_around_the_slot(db, &dir, still(64), n, (closed, true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The files of `dir`, by name.
fn files_of(dir: &Path) -> std::collections::BTreeMap<std::ffi::OsString, Vec<u8>> {
    let files = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap());
    files
        .filter(|e| e.file_type().unwrap().is_file())
        .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
        .collect()
}

/// `db`'s store, in `dir`, flushed under a slot that covers no more and lets
/// log files go, which says `place`, the head of a file (its id, and whether
/// it is exact); then killed, and opened from what a crash there leaves: the
/// files as they are; with the log files the slot let go gone; with the
/// segments it retired not gone yet; and so, the slot torn, from the one
/// before it. Each open holds `n` commits.
fn opened_around_the_slot(mut db: Db, dir: &Path, o: Options, n: usize, place: (u64, bool)) {
    let slot = |db: &Db| manifest_read_all(&db.dir).unwrap().0.remove(0);
    let (before, was) = (files_of(dir), slot(&db));
    db.flush().unwrap();
    db.settle().unwrap();
    let now = slot(&db);
    assert!(now.seq > was.seq, "the premise: a slot was written");
    assert_eq!(
        (now.covered, now.needs_log),
        (was.covered, place.0),
        "the premise: of no more, and the files before let go"
    );
    holds(&db, n).unwrap();
    db.crash();
    let after = files_of(dir);
    let let_go =
        |name: &std::ffi::OsStr| Db::wal_id_of(Path::new(name)).is_some_and(|id| id < place.0);
    assert!(
        after.keys().any(|name| let_go(name)),
        "the premise: the files let go wait for a seal or an open to retire them"
    );
    for (kept, gone, torn) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, false, true),
    ] {
        for name in files_of(dir).keys() {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        for (name, bytes) in before.iter().filter(|_| kept).chain(&after) {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        for name in after.keys().filter(|name| gone && let_go(name)) {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        if torn {
            std::fs::write(dir.join(MANIFEST_SLOTS[now.slot]), vec![0; 4096]).unwrap();
        }
        let db = Db::open(dir, o.clone())
            .unwrap_or_else(|e| panic!("{place:?}, kept {kept}, gone {gone}, torn {torn}: {e}"));
        holds(&db, n).unwrap();
        db.crash();
    }
    let p = now.place.unwrap();
    assert_eq!(
        (p.id, p.exact),
        place,
        "the slot says the head of the file it needs"
    );
}

/// A table frozen over batches the log held, which a landing covered before
/// anything wrote them: they are dropped, the place noted at the freeze is
/// never said exactly, and the file they never reached retires behind a slot
/// that covers no more. The slot says the place at the head of the file it
/// needs, as little exact, and the opens after hold every commit.
#[test]
fn a_file_whose_held_batches_were_dropped_hands_the_place_to_the_next() {
    let dir = crate::scratch::path("place-held");
    let _ = std::fs::remove_dir_all(&dir);
    let n = 40;
    let o = |l0_trigger| Options {
        sync: SyncPolicy::Explicit,
        seal_rotates_wal: false,
        promote: false,
        partition_on_flush: false,
        l0_trigger,
        ..opts()
    };
    let mut db = Db::create(&dir, o(3)).unwrap();
    for c in 0..n {
        db.put(&key(c), &val(c));
        db.commit().unwrap();
        if c % 20 == 19 {
            db.seal().unwrap();
            db.settle().unwrap();
        }
    }
    let slot = |dir: &Path| manifest_read_all(dir).unwrap().0.remove(0);
    let p = slot(&db.dir).place.unwrap();
    assert_eq!(
        (p.id, p.exact),
        (0, false),
        "the premise: noted over a hold"
    );
    db.rotate_wal().unwrap();
    assert!(db.wal_held_done.0 > 0, "the premise: dropped");
    db.crash();
    let db = Db::open(&dir, o(2)).unwrap();
    opened_around_the_slot(db, &dir, o(64), n, (1, false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Batches the log held at a table's freeze, written by a sync that comes
/// between the slot that covers them and the word that it does: the slot says
/// the place before their record, and the file holds nothing past it that the
/// slot does not cover. An open that finds it so goes on from the record's
/// end. With the file closed behind the record, the slot it writes, which
/// lets the file go, says the head of the file it needs; with the file the
/// live one, that slot says the record's end, there and lost with the tail a
/// power cut takes. The opens after hold every commit.
#[test]
fn a_file_whose_held_batches_the_slot_covers_hands_the_place_to_the_next() {
    for closed in [true, false] {
        let dir = crate::scratch::path(&format!("place-written-{closed}"));
        let _ = std::fs::remove_dir_all(&dir);
        let n = 40;
        let o = |l0_trigger| Options {
            sync: SyncPolicy::Explicit,
            seal_rotates_wal: false,
            promote: false,
            partition_on_flush: false,
            l0_trigger,
            ..opts()
        };
        let mut db = Db::create(&dir, o(3)).unwrap();
        for c in 0..n {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
            if c % 20 == 19 {
                let told = db.shared.log_covered.load(AtomicOrdering::Acquire);
                db.seal().unwrap();
                db.settle().unwrap();
                // As it stood until the slot's sync had returned.
                db.shared.log_covered.store(told, AtomicOrdering::Release);
            }
        }
        let slot = |dir: &Path| manifest_read_all(dir).unwrap().0.remove(0);
        let was = slot(&db.dir);
        let p = was.place.unwrap();
        let before = db.wal.written;
        assert_eq!(
            (p.id, p.exact, p.at),
            (0, false, wal_stream_at(before)),
            "the premise: noted over a hold"
        );
        db.sync().unwrap();
        let end = db.wal.written;
        assert!(end > before, "the premise: written behind the place");
        if closed {
            db.rotate_wal().unwrap();
        }
        assert_eq!(db.wal_held_done.0, 0, "the premise: none dropped");
        db.crash();
        let mut db = Db::open(&dir, o(2)).unwrap();
        if closed {
            opened_around_the_slot(db, &dir, o(64), n, (1, false));
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        db.flush().unwrap();
        db.settle().unwrap();
        let now = slot(&db.dir);
        assert!(now.seq > was.seq, "the premise: a slot was written");
        assert_eq!((now.covered, now.needs_log), (was.covered, 0));
        let q = now.place.unwrap();
        assert_ne!(q.tag, p.tag, "the place is behind another record");
        assert_eq!(
            (q.id, q.own, q.at, q.exact),
            (0, p.own, wal_stream_at(end), false),
            "the slot says the end of what the file holds"
        );
        db.crash();
        let log = Db::wal_path(&dir, 0);
        let mut held = n;
        for cut in [false, true] {
            if cut {
                // What the opens before committed goes with the tail.
                let f = std::fs::OpenOptions::new().write(true).open(&log).unwrap();
                f.set_len(before).unwrap();
                held = n;
            }
            for life in 0..3 {
                let at = format!("cut {cut}, life {life}");
                let mut db = Db::open(&dir, o(64)).unwrap_or_else(|e| panic!("{at}: {e}"));
                holds(&db, held).unwrap_or_else(|e| panic!("{at}: {e}"));
                db.put(&key(held), &val(held));
                db.commit().unwrap();
                db.sync().unwrap();
                held += 1;
                db.crash();
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The head of every log file a slot may come to need is known, as the file's
/// own header says it: of each file the store begins, and after an open of
/// each it found past the slot's place, the live one with them, which is said
/// to be on the device from its first sync on. So is a place a slot noted
/// before the sync of its file, in one a rotation closed loose.
#[test]
fn the_heads_of_the_log_files_are_known_to_the_slots() {
    let dir = crate::scratch::path("heads");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, opts()).unwrap();
    db.put(&key(0), &val(0));
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let covered = db.wal.seq;
    for _ in 0..3 {
        db.rotate_wal().unwrap();
    }
    let of = |db: &Db| vault::under(&db.dir).unwrap();
    let known = |db: &Db, when: &str| {
        let place = of(db).place_for(covered).unwrap();
        assert_eq!((place.id, db.wal_id), (0, 3), "the premise, {when}");
        let heads = (1..=3).map(|id| of(db).place_of_slot(covered, id).unwrap());
        let heads: Vec<_> = heads.map(|p| (p.id, p.at, p.tag, p.own, p.exact)).collect();
        let ids: Vec<_> = heads.iter().map(|h| (h.0, h.4)).collect();
        assert_eq!(ids, [1, 2, 3].map(|id| (id, place.exact)), "{when}");
        heads
    };
    // The live file's first sync by this life says its head on the device.
    let synced = |db: &mut Db, c: usize| {
        let said = |db: &Db| of(db).place_of_slot(covered, db.wal_id).unwrap().synced;
        assert!(!said(db), "no sync covered it");
        if c > 0 {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
        }
        // The place itself, noted before any sync, in a file closed loose:
        // asked first, since a slot that needs a later file lets it go.
        let place = |db: &Db| of(db).place_of_slot(covered, 0).unwrap();
        assert!(c > 0 || !place(db).synced, "no sync covered the place");
        db.sync().unwrap();
        assert!(c > 0 || place(db).synced, "a sync covered the place");
        assert!(said(db), "a sync covered it");
    };
    let begun = known(&db, "begun");
    synced(&mut db, 0);
    db.crash();
    let mut db = Db::open(&dir, opts()).unwrap();
    assert!(known(&db, "found") == begun, "as the files say them");
    synced(&mut db, 1);
    holds(&db, 2).unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file between the slot's place and the live file that a power cut
/// left with nothing in it -- its first sector lost, its header torn, or the
/// header of the file it was made from still in it -- is an empty log to the
/// slots as it is to the replay: the open goes on past it, a slot that comes
/// to need it says the head of the next, and the opens after hold every
/// commit.
#[test]
fn a_log_file_a_power_cut_left_empty_hands_the_place_to_the_next() {
    for left in ["lost", "torn", "another's"] {
        let dir = crate::scratch::path("no-head");
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Db::create(&dir, opts()).unwrap();
        for c in 0..2 {
            db.put(&key(c), &val(c));
            db.commit().unwrap();
            db.seal().unwrap();
        }
        db.settle().unwrap();
        let (covered, first) = (db.wal.seq, db.wal_id);
        for _ in 0..3 {
            db.rotate_wal().unwrap();
        }
        let of = |db: &Db| vault::under(&db.dir).unwrap();
        let from = of(&db).place_for(covered).unwrap();
        assert_eq!(from.id, first, "the premise: the place is before them");
        db.crash();
        let path = |id| Db::wal_path(&dir, id);
        let (file, before) = (path(first + 2), std::fs::read(path(first + 1)).unwrap());
        let now = std::fs::read(&file).unwrap();
        let bytes = match left {
            "lost" => vec![0; now.len()],
            "torn" => now[..5].to_vec(),
            _ => before,
        };
        std::fs::write(&file, bytes).unwrap();
        let last = Options {
            l0_trigger: 2,
            ..opts()
        };
        let mut db = Db::open(&dir, last).unwrap_or_else(|e| panic!("{left}: {e}"));
        assert_eq!(db.wal_id, first + 3, "the premise: not the live one");
        let said = |id| of(&db).place_of_slot(covered, id).unwrap();
        let heads = [1, 2, 3].map(|n| said(first + n));
        assert_eq!(
            heads.each_ref().map(|p| (p.id - first, p.tag == from.tag)),
            [(1, true), (3, true), (3, true)],
            "{left}"
        );
        db.flush().unwrap();
        db.settle().unwrap();
        db.crash();
        for _ in 0..2 {
            let db = Db::open(&dir, opts()).unwrap_or_else(|e| panic!("{left}, after: {e}"));
            holds(&db, 2).unwrap();
            db.crash();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A power cut at a rotation of v0.1.0's: the header of the file to come
/// reached the device in a file that had retired, and the renames that give it
/// its name did not. The file is another's under any marker, the one this
/// release writes at its first open of the store included, whose bound the
/// header's id is at and the file's own is not: each open after a kill reads
/// what was committed. So is one of a rotation of this release's, a header
/// from under the bound in a file named past it. One whose header and name
/// are both past it is refused.
#[test]
fn a_header_of_v0_1_0s_under_a_retired_files_name_opens_each_time() {
    let dir = crate::scratch::path("old-rotation");
    let _ = std::fs::remove_dir_all(&dir);
    let o = || Options {
        seal_rotates_wal: false,
        recycle_wal: false,
        ..opts()
    };
    vault::OLD_FORM.with(|o| o.set(true));
    let mut db = Db::create(&dir, o()).unwrap();
    db.rotate_wal().unwrap();
    for c in 0..5 {
        db.put(&key(c), &val(c));
        db.commit().unwrap();
    }
    db.sync().unwrap();
    let v = vault::under(&db.dir).unwrap();
    let next = Db::wal_path(&db.dir, 2);
    let (_, head) = Wal::begin(&next, 2, WAL_CHAINED, 0, vault::NO_LINK).unwrap();
    let marker = v.old_marker(&vault::tests::cipher(9));
    let first = v.real_dir().join("wal-00000000");
    drop(v);
    db.crash();
    vault::OLD_FORM.with(|o| o.set(false));
    let mut retired = std::fs::read(&first).unwrap_or_default();
    retired.resize(retired.len().max(head.len()), 0);
    retired[..head.len()].copy_from_slice(&head);
    std::fs::write(dir.join(vault::MARKER), &marker).unwrap();
    for life in 0..3 {
        // The kill of the life before came ahead of the file's removal.
        std::fs::write(&first, &retired).unwrap();
        let mut db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("life {life}: {e}"));
        holds(&db, 5 + life).unwrap_or_else(|e| panic!("life {life}: {e}"));
        db.put(&key(5 + life), &val(5 + life));
        db.commit().unwrap();
        db.sync().unwrap();
        db.crash();
    }
    let db = Db::open(&dir, o()).unwrap();
    let v = vault::under(&db.dir).unwrap();
    assert_eq!(v.log_bound(), 2, "premise: the files 0 and 1 were v0.1.0's");
    let said = |of: u64, id: u64| {
        let kind = WAL_CHAINED | WAL_PAGED;
        let mut head = WAL_HEAD_SEALED_V2.to_vec();
        head.push(kind);
        head.extend_from_slice(&of.to_le_bytes());
        head.extend_from_slice(v.log_begin_v2(of, kind).unwrap().1.bytes());
        match Wal::sealed(&v, id, &head) {
            Ok(Sealed::Open(..)) => "its own",
            Ok(Sealed::Another) => "another's",
            Ok(Sealed::Torn) => "torn",
            Err(e) if e.to_string().contains("another history of the store") => "refused",
            Err(e) => panic!("{of} under {id}: {e}"),
        }
    };
    let pairs = [(1, 1), (2, 0), (1, 3), (2, 2), (2, 3), (3, 2)];
    assert_eq!(
        pairs.map(|(of, id)| said(of, id)),
        [
            "its own",
            "another's",
            "another's",
            "refused",
            "refused",
            "refused"
        ]
    );
    drop(v);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An open whose log's plaintext the kernel gives no memory for is refused
/// by an error that says so, whichever of the open's buffers it is, and the
/// open after it holds every commit.
#[test]
fn an_open_refused_the_memory_for_its_logs_plaintext_is_an_error() {
    let (dir, _, _) = store("hole-no-memory", 14, 40);
    let mut refused = 0;
    loop {
        pager::REFUSE_PLAIN.set(refused + 1);
        let got = Db::open(&dir, opts());
        let met = pager::REFUSE_PLAIN.replace(0) == 0;
        match got {
            Err(e) => {
                let said = e.to_string();
                assert!(met, "{said}");
                assert_eq!(e.raw_os_error(), Some(libc::ENOMEM), "{said}");
                assert!(said.contains("memory for a store's plaintext"), "{said}");
                refused += 1;
            }
            Ok(db) => {
                assert!(!met, "an open answered over a buffer it was refused");
                holds(&db, 40).unwrap();
                db.crash();
                break;
            }
        }
    }
    assert!(refused > 0, "the premise: the open maps a buffer");
}
