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
    let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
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
/// record behind it is above its floor -- and it begins the second file
/// again after the record before the hole, commits the dropped
/// commits' keys anew, and seals once, so the floor stands at the dead
/// record's first sequence. The open after reads the second file's link
/// for what its writer followed: the record before the hole, so the
/// record behind it is of no history the log goes on in, and the look
/// takes nothing. Twice, and the store holds the second life's writes.
#[test]
fn a_dead_record_behind_a_hole_in_a_file_before_the_live_one_is_not_taken() {
    dead_record_behind_a_hole("dead-tail", false);
}

/// The same, where the power cut tore the second file's header too: a
/// header that names no link, which the second life finds torn, begins
/// again after the record before the hole before it commits -- before
/// any seal of its moves the floor up to the dead record -- so the open
/// after reads the link the rule asks for.
#[test]
fn a_dead_record_behind_a_hole_before_a_torn_header_is_not_taken() {
    dead_record_behind_a_hole("dead-torn", true);
}

/// `a_dead_record_behind_a_hole_in_a_file_before_the_live_one_is_not_taken`,
/// the second file's header `torn` by the cut or standing.
fn dead_record_behind_a_hole(name: &str, torn: bool) {
    let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let o = || Options {
        seal_bytes: 1 << 11,
        upkeep: Upkeep::Inline,
        ..opts()
    };
    let val2 = |c: usize| vec![0xd0 ^ c as u8; 30 + c % 5];
    // The first life: thirteen records in the first file, three in the
    // second, each a commit, none synced.
    let mut db = Db::create(&dir, o()).unwrap();
    let mut records = Vec::new();
    for c in 0..16 {
        let (p0, _, at) = db.wal_durable();
        db.put(&key(c), &val(c));
        db.commit().unwrap();
        let (p1, _, end) = db.wal_durable();
        records.push((p0 == p1).then_some((at as usize, end as usize)));
    }
    drop(db);
    let first = Db::wal_path(&dir, 0);
    let second = Db::wal_path(&dir, 1);
    assert!(
        records[..13].iter().all(Option::is_some) && records[13].is_none(),
        "the premise: thirteen records in the first file, the log rotated at the fourteenth"
    );
    let rec = |c: usize| records[c].unwrap();
    // The power cut: the eighth record's write dropped, the ninth's
    // kept, and the second file's records gone.
    let mut bytes = std::fs::read(&first).unwrap();
    let next = count(&bytes, rec(9).0);
    make_hole(&mut bytes, rec(8).0, next);
    std::fs::write(&first, &bytes).unwrap();
    let mut tail = std::fs::read(&second).unwrap();
    let head = WAL_SEALED_LEN;
    tail[head..].fill(0);
    if torn {
        tail.truncate(head / 2);
    }
    std::fs::write(&second, &tail).unwrap();

    // The second life: its walk ends at the hole, and it commits the
    // dropped keys anew, sealing once past the eighth. The second file's
    // link names the first file's last record, behind the hole, and
    // ends no look.
    LINK_ENDED.with(|n| n.set(0));
    let mut db = Db::open(&dir, o()).unwrap();
    assert_eq!(
        LINK_ENDED.with(|n| n.get()),
        0,
        "the premise: a link that names a record behind the hole ends no look"
    );
    assert_eq!(
        db.cipher_counts().unwrap().looked_past,
        0,
        "the premise: the record behind the hole is above the second life's floor"
    );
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
    // first file's retirement was made durable: the first file stands
    // under its name, as the cut left it. Retired, it was removed and
    // kept as no spare, the open having found it before the live file
    // (`RetiringWal::found`).
    let spare = dir.join("spare-00000000");
    assert!(
        !first.exists() && !spare.exists(),
        "the premise: the seal retired the first file, and kept no spare of it"
    );
    std::fs::write(&first, &bytes).unwrap();

    // The opens after.
    for open in 0..2 {
        LINK_ENDED.with(|n| n.set(0));
        let db = Db::open(&dir, o()).unwrap_or_else(|e| panic!("open {open}: {e}"));
        assert_eq!(
            LINK_ENDED.with(|n| n.get()),
            1,
            "open {open}: the second file's link ended the first file's walk at the hole"
        );
        assert_eq!(
            db.cipher_counts().unwrap().looked_past,
            0,
            "open {open}: no take"
        );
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
    // The premise: the open as it is cuts the tail, looks past the
    // hole, and holds every commit.
    let db = Db::open(&dir, opts()).unwrap();
    assert_eq!(
        db.cipher_counts().unwrap().looked_past,
        1,
        "the premise: the look"
    );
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

/// The store a writer from before the look's one scan left, reopened
/// under it. The hole's nonce names, by its count alone, a record three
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

    // The old life: the look as a writer from before the one scan made
    // it, then commits appended behind the hole and synced.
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
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file of v0.1.0's form, which holds no link, standing where the
/// slot names a link: the file the slot hands on to is of this layout, so
/// one of the old form in its place is another history's, whatever bound
/// the marker says, and applies nothing. So is one after a file that holds
/// a link; after one that holds none it is the history's own.
#[test]
fn a_log_of_the_old_form_where_the_slot_names_a_link_is_refused() {
    let dir = std::env::temp_dir().join(format!("supdb-next-old-link-{}", std::process::id()));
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
    let walk = |id: u64, from: u64, link: &mut Option<After>| {
        let mut applied = 0;
        let r = Wal::replay_view(
            &held.dir().join(format!("wal-{id:08}")),
            &old(id, from),
            id,
            from,
            from,
            false,
            link,
            &Default::default(),
            |_, _, _, _| applied += 1,
            |next, _| Ok(next),
        );
        (r.map(|(next, _, _)| next), applied)
    };
    // After a file of this layout, by the walk of one.
    let path = held.dir().join("wal-00000003");
    let mut w = Wal::open_append(&path, 3, 10, WAL_CHAINED, false, 0, None).unwrap();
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
        &mut link,
        &Default::default(),
        |_, _, _, _| applied += 1,
        |next, _| Ok(next),
    )
    .unwrap();
    assert_eq!(applied, 1);
    assert!(link.is_some_and(|l| l.linked), "a file that holds a link");
    let e = walk(4, next, &mut link).0.unwrap_err();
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
        };
        let mut w = Wal::open_append(&path, 6, 10, WAL_CHAINED, false, 0, Some(after)).unwrap();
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
        &mut link,
        &Default::default(),
        |_, _, _, _| panic!("no record is there"),
        |next, _| Ok(next),
    )
    .unwrap();
    assert!(link.is_none(), "held to a file with no record");
    // As the slot leaves it for the file it hands on to.
    let mut link = None;
    Wal::link_from_slot(Some((4, [7; vault::TAG_LEN])), None, 4, &mut link).unwrap();
    let e = walk(4, 10, &mut link).0.unwrap_err();
    assert!(
        e.to_string().contains("was not written after the history"),
        "{e}"
    );
    // A store of v0.1.0's: a slot that names none, and one file after
    // another.
    let mut link = None;
    let (next, applied) = walk(4, 10, &mut link);
    assert_eq!((next.unwrap() > 10, applied), (true, 1));
    let after = link.expect("the walk ends at a record");
    assert!(!after.linked);
    let (next, applied) = walk(5, 12, &mut link);
    assert_eq!((next.unwrap() > 12, applied), (true, 1));
    // And after a file that holds a link.
    let mut link = Some(After {
        linked: true,
        ..after
    });
    walk(5, 12, &mut link).0.unwrap_err();
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sealed log file with no record, walked with nothing before it, hands on
/// its own link: the file begun after it is held to the history the file
/// itself followed, and not to none.
#[test]
fn a_sealed_log_with_no_record_walked_first_hands_on_its_own_link() {
    let dir = std::env::temp_dir().join(format!("supdb-next-own-link-{}", std::process::id()));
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
        &mut link,
        &Default::default(),
        |_, _, _, _| applied += 1,
        |next, _| Ok(next),
    )
    .unwrap();
    assert_eq!(applied, 0, "premise: no record");
    let link = link.expect("the file's own link").link;
    assert_ne!(link, [0; 16], "premise: a file after another");
    let head = std::fs::read(dir.join(db.wal.path.file_name().unwrap())).unwrap();
    assert_eq!(head[WAL_SEALED_LINK..][..link.len()], link);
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
