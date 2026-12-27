use super::*;

/// A stream laid into a paged file in writes of every size, from every
/// place, reads back as the stream, and each write's end and each
/// place's offset in the stream are the ones the walk maps between
/// (`wal_stream_at`, `wal_file_end`), for both lengths of a file's
/// own header; and every page the writes begin holds a header that
/// checks out as that page's, of that file, naming what the write
/// named, and as no other page's or file's.
#[test]
fn a_stream_laid_in_pages_reads_back_and_maps_both_ways() {
    let mut seed = 0x51u64;
    for head in [WAL_MAGIC.len(), WAL_SEALED_LEN] {
        // Writes that end at a page's end, page 0's and the pages
        // after it, and one that begins the next page.
        let room0 = WAL_PAGE as usize - head - WAL_PAGE_HEAD;
        let to_ends = [room0, 4_080, 4_080, 1];
        let mut ends_seen = 0;
        for sizes in [
            &[1usize][..],
            &[7, 4_000, 81, 1],
            &[4_080],
            &[9_000, 3],
            &[13; 700],
            &to_ends,
            &[room0 + 4_080 * 2],
        ] {
            let mut file = vec![0xEEu8; head];
            file.extend_from_slice(&wal_page_header(9, 0, 1));
            let mut stream = vec![0xEEu8; head];
            let mut at = file.len() as u64;
            for (i, &n) in sizes.iter().enumerate() {
                let bytes: Vec<u8> = (0..n)
                    .map(|_| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        (seed >> 56) as u8
                    })
                    .collect();
                assert_eq!(
                    wal_stream_at(at),
                    stream.len() as u64,
                    "head {head}, write {i}"
                );
                let mut out = Vec::new();
                let (end, _) = wal_lay(&mut out, at, &bytes, 9, 2 + i as u64);
                file.extend_from_slice(&out);
                stream.extend_from_slice(&bytes);
                assert_eq!(end, file.len() as u64);
                assert_eq!(wal_file_end(stream.len() as u64, head as u64), end);
                ends_seen += u64::from(end % WAL_PAGE == 0 && end > WAL_PAGE);
                at = end;
            }
            assert_eq!(
                wal_unlay(&file, head),
                stream,
                "head {head}, sizes {sizes:?}"
            );
            let pages = file.len().div_ceil(WAL_PAGE as usize) as u64;
            for k in 1..pages {
                let h = &file[(k * WAL_PAGE) as usize..];
                assert!(
                    wal_page_durable(h, 9, k).is_some(),
                    "page {k} has its header"
                );
                assert_eq!(wal_page_durable(h, 9, k + 1), None);
                assert_eq!(wal_page_durable(h, 10, k), None);
            }
            assert_eq!(wal_page_durable(&file[head..], 9, 0), Some(1));
            assert_eq!(wal_page_durable(&[0u8; WAL_PAGE_HEAD], 0, 0), None);
        }
        assert!(
            ends_seen >= 3,
            "head {head}: writes ended at a later page's end {ends_seen} times"
        );
    }
}

/// What a walk of a log applied, and what it answered.
type Frames = (std::result::Result<(u64, u64, bool), String>, Applied);

/// Records applied, in their order: each one's kind, sequence number and
/// lengths, and the bytes of their keys and values, one after another.
#[derive(Debug, Default, PartialEq)]
struct Applied {
    records: Vec<(u8, u64, usize, usize)>,
    bytes: Vec<u8>,
}

/// Into `got`, whose room it takes: a log is walked thousands of times.
fn frames_of(buf: &[u8], paged: bool, id: u64, mut got: Applied) -> Frames {
    got.records.clear();
    got.bytes.clear();
    let r = Wal::replay_frames(
        buf,
        paged,
        id,
        0,
        0,
        true,
        &Default::default(),
        |k, q, key, v| {
            got.records.push((k, q, key.len(), v.len()));
            got.bytes.extend_from_slice(key);
            got.bytes.extend_from_slice(v);
        },
        |a, _| Ok(a),
    );
    (r.map_err(|e| e.to_string()), got)
}

/// The walk of a paged file's stream, copied out whole (`wal_unlay`),
/// its length answered in the file's bytes.
fn frames_as_stream(stream: &[u8], head: usize, id: u64, got: Applied) -> Frames {
    let (r, got) = frames_of(stream, false, id, got);
    (
        r.map(|(next, valid, ended)| (next, wal_file_end(valid, head as u64), ended)),
        got,
    )
}

/// The walk of a paged file where it lies (`Wal::replay_frames`,
/// `Laid`) is the walk of its stream copied out whole (`wal_unlay`):
/// the same records applied in the same order and the same answer,
/// over logs of batches from one record to pages of them, with the
/// empty key, the empty value and deletes, frames that cross a page's
/// end in their bodies and in their headers, and batches whose commit
/// ends a page, each log whole, cut at every length of its last pages
/// and at lengths across it, and with a bit of it changed. And the
/// walk of a whole log copies the headers and the bodies that cross a
/// page's end, and no other.
#[test]
fn a_paged_log_walked_where_it_lies_is_its_stream_walked() {
    let id = 7u64;
    let seed = wal_seed(id);
    let head = WAL_MAGIC.len();
    let room = WAL_PAGE as usize - WAL_PAGE_HEAD;
    let mut rng = 0x9e37_79b9u64;
    let mut draw = |n: u64| {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (rng >> 33) % n
    };
    // Each log: its batches' record counts, the most a value holds,
    // and whether each batch's last record is sized so that its commit
    // frame ends at a page's end.
    let shapes: [(&[usize], u64, bool); 7] = [
        (&[1], 4, false),
        (&[1, 1, 1, 2, 1], 40, false),
        (&[3, 40, 1, 7, 300, 2], 120, false),
        (&[2, 5, 1, 3], 9_000, false),
        (&[600, 600, 1], 30, false),
        (&[20; 120], 60, false),
        (&[3, 1, 4, 2], 50, true),
    ];
    let (mut applied, mut cuts, mut damaged, mut refused) = (0usize, 0usize, 0usize, 0usize);
    // Frames whose body crosses a page's end, whose header does, and
    // that end at one.
    let (mut crossing, mut heads_crossing, mut at_ends) = (0usize, 0usize, 0usize);
    let mut commits_at_ends = 0usize;
    // What the walk of a whole log copies: a header that crosses a
    // page's end, and a body that does.
    let mut to_gather;
    for (batches, value_most, to_end) in shapes {
        let mut stream = wal_header(WAL_MAGIC[7] | WAL_PAGED).to_vec();
        let mut seq = 0u64;
        to_gather = 0usize;
        let mut frame = |stream: &Vec<u8>, a: usize| {
            let b = stream.len();
            crossing += usize::from(a / room != (b - 1) / room);
            heads_crossing += usize::from(a / room != (a + FRAME_HEADER - 1) / room);
            at_ends += usize::from(b.is_multiple_of(room));
            to_gather += usize::from(a / room != (a + FRAME_HEADER - 1) / room)
                + usize::from((a + FRAME_HEADER) / room != (b - 1) / room);
        };
        for &records in batches {
            let at = stream.len();
            for r in 0..records {
                let key: Vec<u8> = match draw(8) {
                    0 => Vec::new(),
                    1 => vec![0xff; 1 + draw(40) as usize],
                    _ => (0..1 + draw(200)).map(|_| draw(256) as u8).collect(),
                };
                let value: Vec<u8> = (0..draw(value_most + 1)).map(|_| draw(256) as u8).collect();
                let a = stream.len();
                if to_end && r + 1 == records {
                    // A put of a four-byte key, its value as long as
                    // leaves the commit frame behind it ending the page.
                    let put = FRAME_HEADER + 8 + 1 + 1 + 4;
                    let commit = FRAME_HEADER + WAL_COMMIT_BODY;
                    let v = (room - (a + put + commit) % room) % room;
                    wal_record(&mut stream, seq, WAL_PUT, b"last", &vec![0x5a; v]);
                } else if draw(5) == 0 {
                    wal_record(&mut stream, seq, WAL_DEL, &key, &[]);
                } else {
                    wal_record(&mut stream, seq, WAL_PUT, &key, &value);
                }
                frame(&stream, a);
                seq += 1;
            }
            let a = stream.len();
            wal_frame(&mut stream, at, seq, seed, WAL_COMMIT, &[], &[]);
            frame(&stream, a);
            commits_at_ends += usize::from(stream.len().is_multiple_of(room));
            seq += 1;
        }
        let mut file = stream[..head].to_vec();
        file.extend_from_slice(&wal_page_header(id, 0, 0));
        let mut laid = Vec::new();
        let at = file.len() as u64;
        wal_lay(&mut laid, at, &stream[head..], id, seq);
        file.extend_from_slice(&laid);
        assert_eq!(
            wal_unlay(&file, head),
            stream,
            "premise: the file is the stream's"
        );

        GATHERED.with(|g| g.set(0));
        let whole = frames_of(&file, true, id, Applied::default());
        assert_eq!(
            GATHERED.with(|g| g.get()),
            to_gather,
            "the walk copied what crosses a page's end and nothing else, batches {batches:?}"
        );
        assert_eq!(
            whole,
            frames_as_stream(&stream, head, id, Applied::default()),
            "the whole log, batches {batches:?}"
        );
        assert_eq!(
            whole.0,
            Ok((seq, file.len() as u64, false)),
            "premise: every batch applies"
        );
        applied += whole.1.records.len();

        // Cut: every length of the last two pages, and lengths across
        // the rest.
        let last = file.len().saturating_sub(2 * WAL_PAGE as usize);
        let step = if file.len() > 100_000 { 331 } else { 97 };
        let (mut lies, mut out) = (Applied::default(), Applied::default());
        for cut in (0..last).step_by(step).chain(last..file.len()) {
            let f = &file[..cut];
            let stream = wal_unlay(f, head);
            let at = Laid {
                buf: f,
                paged: true,
            };
            assert_eq!(
                at.left(head + WAL_PAGE_HEAD),
                stream.len().saturating_sub(head),
                "cut at {cut}: the stream left behind the headers"
            );
            if cut < head {
                continue;
            }
            let got = frames_of(f, true, id, lies);
            let want = frames_as_stream(&stream, head, id, out);
            assert_eq!(
                got,
                want,
                "cut at {cut} of {}, batches {batches:?}",
                file.len()
            );
            (lies, out) = (got.1, want.1);
            cuts += 1;
        }
        // A bit changed: in a frame, a length, a page header.
        for _ in 0..400 {
            let at = head + draw((file.len() - head) as u64) as usize;
            let bit = 1 << draw(8);
            file[at] ^= bit;
            let got = frames_of(&file, true, id, lies);
            let want = frames_as_stream(&wal_unlay(&file, head), head, id, out);
            assert_eq!(
                got,
                want,
                "a bit of byte {at} of {} changed, batches {batches:?}",
                file.len()
            );
            damaged += usize::from(got != whole);
            refused += usize::from(got.0.is_err());
            file[at] ^= bit;
            (lies, out) = (got.1, want.1);
        }
    }
    assert!(
        crossing > 100 && heads_crossing > 0 && at_ends > 0 && commits_at_ends >= 4,
        "premise: {crossing} frames cross a page's end, {heads_crossing} in their \
             headers, {at_ends} end at one, {commits_at_ends} of them commits"
    );
    assert!(
        applied > 1_500 && cuts > 8_000 && damaged > 1_000,
        "premise: {applied} records applied, {cuts} cuts, {damaged} changes that moved \
             the walk ({refused} refused)"
    );
}

/// A plain log's header is read as far as the file goes, zeroes standing for
/// what a cut took; a device that refuses the read is an error, and not a
/// file cut short, which an open begins again over the commits it holds.
#[test]
fn a_log_header_the_device_refuses_is_an_error_and_a_short_one_is_not() {
    struct Refuses;
    impl std::io::Read for Refuses {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        }
    }
    let head = wal_header(WAL_LOOSE);
    for written in [8, 3, 0u64, 4096] {
        let n = written.min(8) as usize;
        let mut file = &head[..n];
        let got = wal_plain_head(&mut file, written).unwrap();
        assert_eq!((&got[..n], &got[n..]), (&head[..n], &[0; 8][n..]));
    }
    for written in [1, 8, 4096] {
        let e = wal_plain_head(&mut Refuses, written).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EIO), "{written} bytes");
    }
}

/// The first sync over a log file begun loose writes its header again as
/// chained, and the header of its first page keeps the commits it named:
/// those synced before the file began, which it alone says where no run
/// closed before it.
#[test]
fn a_loose_file_chained_names_the_commits_it_named() {
    let dir = crate::scratch::path("chain-named");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(
        &dir,
        Options {
            sync: SyncPolicy::EveryN(u32::MAX),
            direct_ingest: false,
            one_file: false,
            ..Options::default()
        },
    )
    .unwrap();
    for (k, sync) in [(b"a", true), (b"b", false)] {
        db.put(k, b"v");
        db.commit().unwrap();
        if sync {
            db.sync().unwrap();
        }
    }
    db.rotate_wal().unwrap();
    let (path, id) = (db.wal_durable().0, db.wal_id);
    let kind = || std::fs::read(&path).unwrap()[WAL_MAGIC.len() - 1];
    let named = Wal::durable_named(&path, id).unwrap();
    assert_eq!((kind(), named > 0), (WAL_LOOSE | WAL_PAGED, true));
    db.sync().unwrap();
    assert_eq!(kind(), WAL_CHAINED | WAL_PAGED, "the premise: chained");
    assert_eq!(Wal::durable_named(&path, id).unwrap(), named);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A spare taken as the next log file has its new header before it has the
/// log's name: where the rename fails, or a process dies before it, the
/// last life's header stands under no log file's name.
#[test]
fn a_recycled_file_is_headed_before_it_is_named() {
    let dir = crate::scratch::path("walhead");
    let _ = std::fs::remove_dir_all(&dir);
    let (spare, path) = (dir.join("spare-00000001"), dir.join("wal-00000007"));
    // A directory under the log's name: the rename onto it fails.
    std::fs::create_dir_all(&path).unwrap();
    let link = || [0; 16];
    drop(Wal::create(&spare, 1, WAL_CHAINED, 0, link()).unwrap());
    let kind = |p: &Path| wal_kind(&std::fs::read(p).unwrap());
    assert_eq!(kind(&spare), Some(WAL_CHAINED), "premise: the last life's");
    let e = Wal::recycle(&spare, &path, 7, WAL_LOOSE, 0, link()).err();
    assert!(e.is_some(), "premise: the rename failed");
    assert_eq!(kind(&spare), Some(WAL_LOOSE), "headed before it was named");
    std::fs::remove_dir(&path).unwrap();
    let wal = Wal::recycle(&spare, &path, 7, WAL_LOOSE, 0, link()).unwrap();
    assert!(wal.loose && !spare.exists());
    assert_eq!(kind(&path), Some(WAL_LOOSE));
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file begun while an older one is still loose says so, though the one
/// closed for it held nothing a sync had not covered: a power cut that
/// takes the older file's tail leaves a gap before the new one.
#[test]
fn a_file_begun_past_an_older_loose_one_is_loose() {
    let dir = crate::scratch::path("loose-past-empty");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        direct_ingest: false,
        ..Default::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    db.rotate_wal().unwrap();
    assert!(!db.log_unsynced() && db.loose_wals.len() == 1, "premise");
    db.rotate_wal().unwrap();
    assert!(db.wal.loose, "the third file, the first unsynced");
    db.sync().unwrap();
    assert!(!db.wal.loose, "the sync covered every file before it");
    db.rotate_wal().unwrap();
    assert!(!db.wal.loose, "and nothing is loose after it");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A buffered store that seals nothing by itself, for the tests of what a
/// rotation leaves loose.
fn loose_store(name: &str, opts: Options) -> (PathBuf, Db) {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        one_file: false,
        ..opts
    };
    let db = Db::create(&dir, opts).unwrap();
    (dir, db)
}

/// A log file left loose is owed its sync until a landing retires it: a
/// rotation while its name cannot be looked up, the store's directory
/// away for a moment, forgets nothing, and the sync after makes the file
/// durable before it answers.
#[test]
fn a_loose_file_whose_name_cannot_be_looked_up_is_still_synced() {
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let (dir, mut db) = loose_store("loose-lookup", opts);
    let away = dir.with_extension("away");
    let _ = std::fs::remove_dir_all(&away);
    db.put(b"k", b"v");
    db.commit().unwrap();
    let first = db.wal_durable().0;
    db.rotate_wal().unwrap();
    assert_eq!(db.loose_wals.len(), 1, "premise: left loose");
    // Another file's note, so that the rotation goes over what it holds.
    db.shared.note_retired(&dir.join("direct-00000009.tmp"));
    std::fs::rename(&dir, &away).unwrap();
    let refused = db.rotate_wal();
    std::fs::rename(&away, &dir).unwrap();
    refused.expect_err("premise: no file is made in a directory that is away");
    db.trace_wal_syncs(true);
    db.sync().unwrap();
    let synced = db.wal_syncs_traced();
    assert!(
        synced
            .iter()
            .any(|(p, len)| p.file_name() == first.file_name() && len.is_some()),
        "{synced:?}"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file or a run left loose that a landing has retired since is
/// owed nothing: the next sync makes no sync of it, though the writer
/// holds a description of it still.
#[test]
fn a_sync_makes_none_of_a_loose_file_or_run_a_landing_retired() {
    for run in [false, true] {
        let opts = Options {
            direct_ingest: run,
            ..Options::default()
        };
        let (dir, mut db) = loose_store(&format!("loose-landed-{run}"), opts);
        db.append(b"k", b"v");
        db.commit().unwrap();
        if !run {
            db.rotate_wal().unwrap();
        }
        db.hold_seal_landing(true);
        db.seal().unwrap();
        let loose = (db.loose_wals.len(), db.loose_runs.len());
        db.hold_seal_landing(false);
        assert_eq!(loose, (usize::from(!run), usize::from(run)), "premise");
        db.settle().unwrap();
        let before = db.seal_waits().loose_synced;
        db.sync().unwrap();
        assert_eq!(db.seal_waits().loose_synced, before, "run {run}");
        assert!(db.loose_wals.is_empty());
        assert!(db.loose_runs.is_empty());
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A file begun while a run is still loose says so, though the log closed
/// for it holds nothing: a power cut that takes the run's end leaves a gap
/// before the new file.
#[test]
fn a_file_begun_past_a_loose_run_says_so() {
    let (dir, mut db) = loose_store("loose-past-run", Options::default());
    db.hold_seal_landing(true);
    db.append(b"k", b"v");
    db.commit().unwrap();
    db.seal().unwrap();
    let premise = (db.log_unsynced(), db.loose_runs.len(), db.loose_wals.len());
    let rotated = db.rotate_wal();
    let said = (db.wal.loose, db.wal.after_run);
    db.hold_seal_landing(false);
    assert_eq!(premise, (false, 1, 0), "premise: the run alone is loose");
    rotated.unwrap();
    assert_eq!(said, (true, true));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first sync over a log file begun loose, and a run that closes loose
/// before a file's first frame, write the file's header through the handle
/// the log holds: neither looks the file up by its name, so neither asks
/// for a descriptor.
#[test]
fn a_header_is_written_again_with_no_file_opened() {
    for run in [false, true] {
        let opts = Options {
            direct_ingest: run,
            ..Options::default()
        };
        let (dir, mut db) = loose_store(&format!("head-handle-{run}"), opts);
        db.append(b"k", b"v");
        db.commit().unwrap();
        if !run {
            db.rotate_wal().unwrap();
        }
        let path = db.wal_durable().0;
        let away = path.with_extension("away");
        std::fs::rename(&path, &away).unwrap();
        let kind = || std::fs::read(&away).unwrap()[WAL_MAGIC.len() - 1];
        db.hold_seal_landing(true);
        let sealed = if run { db.seal() } else { Ok(()) };
        let said = kind();
        db.hold_seal_landing(false);
        sealed.unwrap();
        let loose = if run { WAL_LOOSE_RUN } else { WAL_LOOSE };
        assert_eq!(said, loose | WAL_PAGED, "run {run}");
        db.sync().unwrap();
        assert_eq!(kind(), WAL_CHAINED | WAL_PAGED, "run {run}");
        std::fs::rename(&away, &path).unwrap();
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The log files closed unsynced hold no more than so many descriptors: past
/// them the log stays on the file it has, with every commit answered, and
/// goes on to the next once a landing has retired some.
#[test]
fn the_log_files_left_loose_hold_a_bounded_number_of_descriptors() {
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let (dir, mut db) = loose_store("loose-bound", opts);
    // Each file asked as one that has reached its size.
    let put = |db: &mut Db| {
        db.put(b"k", b"v");
        db.commit().unwrap();
        let (id, written) = (db.wal_id, db.wal.written);
        db.wal.written = db.opts.seal_bytes as u64;
        db.rotate_wal_by_size();
        if db.wal_id == id {
            db.wal.written = written;
        }
    };
    for _ in 0..Db::LOOSE_HELD + 3 {
        put(&mut db);
    }
    assert_eq!(db.loose_wals.len(), Db::LOOSE_HELD);
    let rotated = db.seal_waits().wal_rotations;
    db.seal().unwrap();
    db.settle().unwrap();
    put(&mut db);
    assert_eq!(db.seal_waits().wal_rotations, rotated + 1);
    assert_eq!(db.loose_wals.len(), 1, "the retired ones let go");
    // And short of the bound, by the rotation itself.
    db.seal().unwrap();
    db.settle().unwrap();
    put(&mut db);
    assert_eq!(db.loose_wals.len(), 1, "again, at a rotation");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run whose landing has retired it before the writer notes it loose is
/// durable: it is listed nowhere, and nothing is kept as lost.
#[test]
fn a_run_retired_before_it_is_noted_loose_is_owed_nothing() {
    let (dir, mut db) = loose_store("loose-landed-first", Options::default());
    db.append(b"k", b"v");
    db.commit().unwrap();
    let h = db.reader().unwrap();
    db.hold_loose_note(true);
    let lifter = std::thread::spawn(move || {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let noted = || !h.shared.retired_names.lock().unwrap().is_empty();
        while !noted() && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        let landed = noted();
        h.hold_loose_note(false);
        landed
    });
    let sealed = db.seal();
    assert!(lifter.join().unwrap(), "premise: retired before the note");
    sealed.unwrap();
    assert!(db.loose_runs.is_empty());
    db.sync().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A flush that returned leaves no handle on a log file its landing
/// retired, whose blocks the filesystem could not free for it.
#[test]
fn a_flush_lets_go_of_the_log_files_left_loose() {
    let opts = Options {
        direct_ingest: false,
        ..Options::default()
    };
    let (dir, mut db) = loose_store("loose-flush", opts);
    // A partition first: the flush that makes the store's first syncs the
    // log itself.
    db.put(b"a", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    for _ in 0..3 {
        db.put(b"k", b"v");
        db.commit().unwrap();
        db.rotate_wal().unwrap();
    }
    assert_eq!(db.loose_wals.len(), 3, "premise");
    db.flush().unwrap();
    assert!(db.loose_wals.is_empty());
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An open of v0.1.0's sealed log cuts the frames it holds back to their
/// last whole batch (`wal_whole_end`), a pass of checksums over every one
/// of them, only where a record may stand past where the log's records
/// stopped: none over a log that ends where its records do, as a
/// killed store's does, and one over a log with a record changed
/// behind others.
#[test]
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn an_open_under_a_cipher_cuts_its_frames_only_where_a_record_may_stand_past() {
    let dir = crate::scratch::path("walcut");
    let opts = || Options {
        encryption: Encryption::Cipher(vault::tests::cipher(3)),
        direct_ingest: false,
        ..Options::default()
    };
    // The store's files as they stand after a synced commit, which is
    // what a kill then would leave: a store under a cipher stays this
    // process's past `Db::crash`, so the killed store is a copy.
    let copy = |tag: &str| {
        let to = dir.with_extension(tag);
        let _ = std::fs::remove_dir_all(&to);
        std::fs::create_dir_all(&to).unwrap();
        for e in std::fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_file() {
                std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
            }
        }
        to
    };
    let _ = std::fs::remove_dir_all(&dir);
    vault::OLD_FORM.with(|o| o.set(true));
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..60u32 {
        db.put(format!("key-{i:04}").as_bytes(), &[i as u8; 300]);
        db.commit().unwrap();
    }
    let (_, _, written) = db.wal_durable();
    assert!(
        written > 3 * WAL_PAGE,
        "premise: a log past three pages: {written}"
    );
    let whole = copy("whole");
    let changed = copy("changed");
    drop(db);

    WHOLE_ENDS.with(|n| n.set(0));
    let db = Db::open(&whole, opts()).unwrap();
    assert_eq!(
        WHOLE_ENDS.with(|n| n.get()),
        0,
        "a log that ends where its records do, cut for nothing"
    );
    let mut held = 0;
    for i in 0..60u32 {
        held += db
            .read_all(format!("key-{i:04}").as_bytes(), |_| {})
            .unwrap();
    }
    assert_eq!(held, 60, "premise: every commit replayed");
    drop(db);

    // A byte of a record in the middle of the log: records stand past
    // it, and the open looks for them, whatever it then answers.
    let log = std::fs::read_dir(&changed)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with("wal-") && !n.contains('.')
        })
        .max_by_key(|p| std::fs::metadata(p).unwrap().len())
        .expect("premise: a log file in the copy");
    let mut bytes = std::fs::read(&log).unwrap();
    assert!(
        bytes.len() as u64 > 3 * WAL_PAGE,
        "premise: the log on the device past three pages: {}",
        bytes.len()
    );
    // Half way through what was written, and inside a page's records
    // and not its header.
    let mut at = (written / 2) as usize;
    if at % (WAL_PAGE as usize) < WAL_PAGE_HEAD {
        at += WAL_PAGE_HEAD;
    }
    assert!(
        (at as u64) < written - WAL_PAGE && bytes.len() as u64 >= written,
        "premise: the changed byte with a page of the log past it: {at} of {written} \
             written, {} in the file",
        bytes.len()
    );
    bytes[at] ^= 1;
    std::fs::write(&log, &bytes).unwrap();
    WHOLE_ENDS.with(|n| n.set(0));
    let opened = Db::open(&changed, opts());
    if std::env::var_os("SUPDB_TEST_SAY").is_some() {
        eprintln!(
            "walcut: {at} of {written} changed, {} cuts, the open answered {:?}",
            WHOLE_ENDS.with(|n| n.get()),
            opened.as_ref().map(|_| ()).map_err(|e| e.to_string())
        );
    }
    assert!(
        WHOLE_ENDS.with(|n| n.get()) >= 1,
        "a log with a record changed behind others, not cut before the look past it: \
             the open answered {:?}",
        opened.as_ref().map(|_| ()).map_err(|e| e.to_string())
    );
    drop(opened);
    vault::OLD_FORM.with(|o| o.set(false));
    for d in [&dir, &whole, &changed] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A record frame written in one reservation (`wal_record`) is the
/// frame `wal_frame` grows, byte for byte, for a put and for a delete,
/// over keys whose length's uvarint is one byte, two and three, the
/// empty key and the empty value, appended after frames already in
/// the buffer and under any sequence number.
#[test]
fn a_record_written_in_one_reservation_is_the_frame_grown() {
    let key_lens = [0usize, 1, 16, 127, 128, 129, 300, 16_383, 16_384, 20_000];
    let val_lens = [0usize, 1, 100, 4_096];
    let (mut grown, mut once) = (Vec::new(), Vec::new());
    let mut seq = 0xfedc_ba98_7654_3210u64;
    for &kl in &key_lens {
        let key: Vec<u8> = (0..kl).map(|i| (i * 7 + kl) as u8).collect();
        for &vl in &val_lens {
            let value: Vec<u8> = (0..vl).map(|i| (i * 13 + vl) as u8).collect();
            wal_frame(&mut grown, 0, seq, 0x5eed, WAL_PUT, &key, &value);
            wal_record(&mut once, seq, WAL_PUT, &key, &value);
            seq = seq.wrapping_add(1);
            assert_eq!(
                grown, once,
                "a put of a {kl}-byte key and a {vl}-byte value"
            );
        }
        wal_frame(&mut grown, 0, seq, 0x5eed, WAL_DEL, &key, &[]);
        wal_record(&mut once, seq, WAL_DEL, &key, &[]);
        seq = seq.wrapping_add(1);
        assert_eq!(grown, once, "a delete of a {kl}-byte key");
    }
    assert!(grown.len() > 100_000, "the frames compared were written");
}

fn held_log(name: &str) -> (PathBuf, Wal) {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wal-00000007");
    let mut w = Wal::create(&path, 7, WAL_CHAINED, 0, [0; vault::TAG_LEN]).unwrap();
    w.set_hold(16 << 20, true);
    (path, w)
}

/// What a replay of `path` applies from `from`, as `key=value` and
/// `-key` for a delete, or the open's refusal.
fn replayed(path: &Path, from: u64) -> Result<Vec<String>> {
    let mut got = Vec::new();
    let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    Wal::replay(
        path,
        7,
        from,
        from,
        true,
        None,
        None,
        &mut None,
        &Default::default(),
        |kind, _, k, v| {
            got.push(match kind {
                WAL_PUT => format!("{}={}", s(k), s(v)),
                _ => format!("-{}", s(k)),
            })
        },
        |next, _| Ok(next),
    )?;
    Ok(got)
}

/// The end of a log file as an open looks at it before it gives the file's
/// pages back (`LogSyncs::owes`), a commit that ends at every place about a
/// page's end: one of the slot's sequence or above is owed a sync and one
/// below it none, across a page's header too; and a commit with a changed
/// byte, or one of another file's, shows neither.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_log_files_end_shows_whether_the_slot_covers_its_last_commit() {
    let dir = crate::scratch::path("wal-ends-owed");
    let _ = std::fs::remove_dir_all(&dir);
    Db::create(&dir, Options::default())
        .unwrap()
        .close()
        .unwrap();
    let mut slot = manifest_read_all(&dir).unwrap().0.remove(0);
    let path = dir.join("wal-00000007");
    let mut ends = std::collections::BTreeSet::new();
    for n in 3_990..4_120 {
        let _ = std::fs::remove_file(&path);
        let mut w = Wal::create(&path, 7, WAL_CHAINED, 0, [0; vault::TAG_LEN]).unwrap();
        w.append(b"k", &vec![7u8; n]);
        w.mark_commit();
        w.write().unwrap();
        drop(w);
        let mut owes = |id, covered| {
            slot.covered = covered;
            LogSyncs::owes(id, &vault::open(&path).unwrap(), &slot, false)
        };
        // The put took sequence 0 and its commit 1.
        for (covered, owed) in [(0, true), (1, true), (2, false), (9, false)] {
            let what = format!("a value of {n} bytes, covered to {covered}");
            assert_eq!(owes(7, covered), Some(owed), "{what}");
        }
        assert_eq!(owes(8, 0), None, "a value of {n} bytes, of another file");
        let mut bytes = std::fs::read(&path).unwrap();
        ends.insert(bytes.len() as u64 % WAL_PAGE);
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(owes(7, 0), None, "a value of {n} bytes, a byte changed");
    }
    // A commit's frame crosses into the page where it ends less than its own
    // length past the page's header.
    let head = WAL_PAGE_HEAD as u64;
    let crossed =
        (head + 1..head + (FRAME_HEADER + WAL_COMMIT_BODY) as u64 + 9).all(|e| ends.contains(&e));
    assert!(crossed && ends.contains(&0), "premise: {ends:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same of a sealed log, whose records' sequences are under the cipher:
/// what stands past the slot's place in the file it names, or in a file after
/// that, is owed a sync, and a file that ends at the place or before it, or
/// is before the place's file, is owed none. A place is where a record ends,
/// in the stream's own count, a page's header or no.
#[cfg(all(target_os = "linux", feature = "cipher", not(supdb_emulated)))]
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
            slot.place = place.map(|(id, at)| vault::Place {
                id,
                own: Some([1; vault::TAG_LEN]),
                at,
                tag: [2; vault::TAG_LEN],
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

/// The syncs an open begins beside its slots' are of each log file but those
/// shown to be owed none, the oldest first; and none are begun where no file
/// is shown to be owed one, or none holds a page.
#[test]
fn an_open_begins_the_sync_of_no_file_shown_to_be_owed_none() {
    let dir = crate::scratch::path("wal-syncs-begun");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // As a directory's listing may give them, and a name that is no log's.
    let files = |len: usize| -> Vec<(String, vault::File)> {
        let made = |name: &str| {
            std::fs::write(dir.join(name), vec![1u8; len]).unwrap();
            (name.to_string(), vault::open(dir.join(name)).unwrap())
        };
        [
            "wal-00000004",
            "seg-00000003",
            "wal-00000002",
            "wal-00000003",
            "wal-00000001",
        ]
        .map(made)
        .into()
    };
    let page = WAL_PAGE as usize;
    let begun = |len: usize, owed: &[(u64, Option<bool>)]| -> Vec<(u64, u64)> {
        LogSyncs::begin(&dir, &files(len), owed).answers().unwrap()
    };
    let len = page as u64;
    let none = Some(false);
    let owed = [(1, none), (2, None), (3, Some(true)), (4, Some(true))];
    assert_eq!(begun(page, &owed), [(2, len), (3, len), (4, len)]);
    assert_eq!(begun(page - 1, &owed), [], "no file holds a page");
    let unclear = [(1, none), (2, None), (3, none), (4, None)];
    assert_eq!(begun(page, &unclear), [], "none is shown to be owed one");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file whose header names a log of a kind this release does not
/// read -- a newer release's, here, which any kind past this release's
/// could be -- is refused as unsupported in words that allow the newer
/// release, where they told a store's owner the log was from an older
/// format; and a file whose header is no log's is refused as not a log.
/// Each kind after the ones this release writes, paged or not.
#[test]
fn a_log_of_a_kind_this_release_does_not_read_is_refused_as_maybe_a_newer_releases() {
    let dir = crate::scratch::path("wal-unread");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wal-00000007");
    let mut refused = 0;
    for kind in (0u8..=255).filter(|k| wal_kind_named(WAL_HEAD, &wal_header(*k)).is_none()) {
        let mut bytes = wal_header(kind).to_vec();
        bytes.extend_from_slice(&[0u8; 64]);
        std::fs::write(&path, &bytes).unwrap();
        let e = replayed(&path, 0).expect_err("a log of a kind this release does not read");
        assert_eq!(
            e.kind(),
            std::io::ErrorKind::Unsupported,
            "kind {kind}: {e}"
        );
        assert!(
            e.to_string().contains(&format!("header is of kind {kind}"))
                && e.to_string()
                    .contains("an older format or a newer release's"),
            "kind {kind}: in words: {e}"
        );
        refused += 1;
    }
    assert_eq!(
        refused,
        256 - 6,
        "every kind but the three and their paged three"
    );
    // Nor one of a kind it does read without the bit that says the file is
    // laid in pages, which every log file has: read as a plain stream, it
    // held nothing and was cut to its header.
    let whole = log_of(&path, &[&[(WAL_PUT, b"a", b"v")]]);
    assert_eq!(replayed(&path, 0).unwrap(), ["a=v"], "the premise");
    for kind in [WAL_CHAINED, WAL_LOOSE, WAL_LOOSE_RUN] {
        let mut bytes = whole.clone();
        bytes[WAL_HEAD.len()] = kind;
        std::fs::write(&path, &bytes).unwrap();
        let e = replayed(&path, 0).expect_err("a log said to be in no pages");
        assert!(
            e.to_string().contains(&format!("header is of kind {kind}")),
            "kind {kind}: in words: {e}"
        );
    }
    std::fs::write(&path, b"NOTALOG!and more bytes behind it").unwrap();
    let e = replayed(&path, 0).expect_err("bytes that are no log's");
    assert!(e.to_string().contains("not a supdb WAL"), "in words: {e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A frame as a test lays it: kind, key and value.
type Frame<'a> = (u8, &'a [u8], &'a [u8]);

/// A log file of id 7 at `path` holding `batches`, each its frames as
/// `(kind, key, value)` and its commit frame, numbered from zero, in the
/// file's first page.
fn log_of(path: &Path, batches: &[&[Frame]]) -> Vec<u8> {
    let seed = wal_seed(7);
    let mut buf = wal_header(WAL_CHAINED | WAL_PAGED).to_vec();
    buf.extend_from_slice(&wal_page_header(7, 0, 0));
    let mut seq = 0;
    for b in batches {
        let at = buf.len();
        for &(kind, k, v) in b.iter() {
            wal_frame(&mut buf, at, seq, seed, kind, k, v);
            seq += 1;
        }
        wal_frame(&mut buf, at, seq, seed, WAL_COMMIT, &[], &[]);
        seq += 1;
    }
    std::fs::write(path, &buf).unwrap();
    buf
}

/// A frame of a kind this release does not read is walked past by its
/// length and judged by its batch: in a batch whose commit frame and CRC
/// verify it is a newer release's frame, refused as one, in words,
/// wherever the batch stands -- read
/// as the log's end, the batch and every acknowledged one behind it
/// were dropped with nothing said. In a batch that does not verify it
/// is the log's end, as any byte there is.
#[test]
fn a_frame_of_a_kind_this_release_does_not_read_is_judged_by_its_batch() {
    let dir = crate::scratch::path("wal-kind");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wal-00000007");
    let put = |k: &'static [u8]| (WAL_PUT, k, b"v".as_slice());
    let newer: Frame = (7, b"n", b"");
    let (a, b, e) = ([put(b"a")], [put(b"b")], [put(b"e")]);
    for last in [false, true] {
        let middle = [put(b"c"), newer, put(b"d")];
        let mut batches: Vec<&[Frame]> = vec![&a, &b, &middle];
        if !last {
            batches.push(&e);
        }
        log_of(&path, &batches);
        match replayed(&path, 0) {
            Ok(got) => panic!("last={last}: a newer release's frame read as {got:?}"),
            Err(e) => {
                assert_eq!(
                    e.kind(),
                    std::io::ErrorKind::Unsupported,
                    "last={last}: {e}"
                );
                assert!(
                    e.to_string()
                        .contains("holds a frame of kind 7 that this release does not read"),
                    "last={last}: in words: {e}"
                );
            }
        }
    }
    // The same frame in a batch that does not verify: the log's end.
    let middle = [put(b"c"), newer, put(b"d")];
    let mut buf = log_of(&path, &[&a, &middle, &e]);
    // The newer frame's key: behind the header, the first batch (a
    // put's frame of twenty bytes and its commit frame) and the put
    // before it in its own batch, past its length, CRC word, sequence,
    // kind and key length.
    let key = WAL_MAGIC.len() + WAL_PAGE_HEAD + (20 + FRAME_HEADER + WAL_COMMIT_BODY) + 20 + 18;
    assert_eq!(buf[key], b'n', "premise: the newer frame's key");
    buf[key] ^= 1;
    std::fs::write(&path, &buf).unwrap();
    assert_eq!(
        replayed(&path, 0).unwrap(),
        ["a=v"],
        "read to the batch before"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log that holds its commits (`SyncPolicy::Explicit`) writes none of
/// them until it spills, each batch under a CRC of its own frames and
/// no other batch's; a batch dropped as covered is in the file never,
/// and the batches after it are, behind a gap a replay from the
/// covered sequence reads past and a replay from below it refuses; and
/// a batch still being staged when the held ones spill stays staged,
/// to commit behind them.
#[test]
fn a_holding_log_writes_what_it_was_not_told_was_covered() {
    let (path, mut w) = held_log("wal-hold");
    // The file's header and page 0's (`Wal::head`).
    let header = w.head;
    let mut ends = Vec::new();
    for (k, v) in [("a", "1"), ("b", "2"), ("c", "3")] {
        w.delete(k.as_bytes());
        w.append(k.as_bytes(), v.as_bytes());
        w.mark_commit();
        w.write().unwrap();
        ends.push(w.seq);
    }
    assert_eq!(w.marks.len(), 3, "a mark a batch");
    assert!(!w.staged() && w.batch_at == w.pending.len());
    assert!(w.frames_unsynced(), "held frames are frames no sync covers");
    assert!(!w.holds_no_frame());
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        header,
        "a held batch reached the file"
    );
    assert!(replayed(&path, 0).unwrap().is_empty());

    // Nothing is covered below the first batch's end.
    assert_eq!(w.drop_covered(ends[0] - 1), 0);
    assert_eq!(w.marks.len(), 3);
    // The first batch covered: dropped, the two after it kept.
    let held = w.batch_at;
    let cut = w.drop_covered(ends[0]);
    assert!(cut > 0 && w.batch_at == held - cut && w.pending.len() == held - cut);
    assert_eq!(w.marks.len(), 2);
    assert_eq!(
        w.marks.back().unwrap().1,
        w.batch_at,
        "the marks moved with the bytes"
    );
    assert_eq!((w.held_dropped, w.held_spilled), (cut as u64, 0));

    // A batch being staged as the held ones spill.
    w.append(b"d", b"4");
    assert!(w.staged());
    w.spill().unwrap();
    assert_eq!((w.batch_at, w.marks.len(), w.spills), (0, 0, 1));
    assert!(w.staged(), "the staged batch went with the spill");
    assert_eq!(w.held_spilled, (held - cut) as u64);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), w.written);
    assert_eq!(
        replayed(&path, ends[0]).unwrap(),
        ["-b", "b=2", "-c", "c=3"],
        "the batches behind the dropped one, each under its own CRC"
    );
    // The staged batch commits behind them, held, and a sync writes it.
    w.mark_commit();
    w.write().unwrap();
    assert_eq!(w.marks.len(), 1);
    assert_eq!(
        replayed(&path, ends[0]).unwrap().len(),
        4,
        "held, not written"
    );
    // Written, then synced, as a sync of the store's makes it
    // (`Db::sync_wal`).
    w.spill().unwrap();
    w.sync().unwrap();
    assert!(!w.frames_unsynced());
    assert_eq!(
        replayed(&path, ends[0]).unwrap(),
        ["-b", "b=2", "-c", "c=3", "d=4"]
    );
    // From the covered sequence on, as above; from inside what was
    // dropped, the gap is a record lost.
    assert_eq!(replayed(&path, ends[1]).unwrap(), ["-c", "c=3", "d=4"]);
    assert!(
        replayed(&path, 0).is_err(),
        "a replay from below the dropped batch read past the gap"
    );
    drop(w);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// The word a log's last page holds of what a slot covers
/// (`Wal::name_covered`), its write failed part way: the frames stand, the
/// log is not marked as one a failed write is left on, and the header is
/// laid whole again by the next call or by the next write into the page,
/// whichever comes, the last naming what was durable before.
#[test]
fn a_word_of_what_is_covered_that_fails_is_laid_again() {
    let commit = |w: &mut Wal, k: &str| {
        w.append(k.as_bytes(), b"v");
        w.mark_commit();
        w.write().unwrap();
        w.spill().unwrap();
    };
    for again in [true, false] {
        let (path, mut w) = held_log(&format!("wal-word-{again}"));
        let named = |w: &Wal| wal_pages_durable(&std::fs::read(&w.path).unwrap(), 7, Some(HEAD));
        const HEAD: usize = WAL_MAGIC.len();
        // The first commit synced and the ones after it not, so that a later
        // one's write finds the page naming what it would name.
        commit(&mut w, "a");
        w.sync().unwrap();
        commit(&mut w, "b");
        assert!(w.ride().is_none(), "premise: the next write lays no header");
        let (before, covered) = (named(&w), w.seq + 5);
        assert!(before > 0, "premise: the page names the first commit");
        w.fail_next = Some(5);
        assert!(w.name_covered(covered).is_err());
        assert_eq!(named(&w), 0, "premise: the header was part written");
        assert!(!w.stray && w.durable < covered);
        assert_eq!(replayed(&path, 0).unwrap(), ["a=v", "b=v"]);
        if again {
            w.name_covered(covered).unwrap();
            assert_eq!((named(&w), w.durable), (covered, covered));
        }
        commit(&mut w, "c");
        assert!(named(&w) >= if again { covered } else { before });
        assert_eq!(replayed(&path, 0).unwrap(), ["a=v", "b=v", "c=v"]);
        // A slot that covers less than the page names takes nothing back,
        // and what a sync covered since is the next write's to name.
        w.sync().unwrap();
        let (says, synced) = (named(&w), w.durable);
        assert!(says > 1, "premise");
        assert!(again || synced > says, "premise: the sync covered more");
        w.name_covered(1).unwrap();
        assert_eq!((named(&w), w.durable), (says, synced));
        drop(w);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

/// An open syncs what it replayed, which the log's file was handed by a
/// process before, and names it: the next write's page says so, and a loss
/// of any of it is then refused and not read as the log's end.
#[test]
fn an_open_knows_durable_what_it_replayed() {
    let d = crate::scratch::path("wal-replayed");
    let _ = std::fs::remove_dir_all(&d);
    let opts = || Options {
        sync: SyncPolicy::EveryN(1000),
        direct_ingest: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    for k in [b"c", b"b", b"a"] {
        db.put(k, b"v");
        db.commit().unwrap();
    }
    db.crash();
    let mut db = Db::open(&d, opts()).unwrap();
    assert!(db.wal.seq > 0, "premise: it replayed the commits");
    assert_eq!(db.wal.durable, db.wal.seq);
    db.sync().unwrap();
    assert_eq!(db.wal.durable, db.wal.seq);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A holding log spills once it holds more than its cap, at the commit
/// that crosses it and with that commit's batch; and what it holds as
/// it is dropped goes to its file, where a log left as a crash leaves
/// it takes what it held with it.
#[test]
fn a_holding_log_spills_at_its_cap_and_at_its_drop() {
    let (path, mut w) = held_log("wal-cap");
    let header = WAL_MAGIC.len() as u64;
    w.set_hold(64, true);
    w.append(b"a", b"1");
    w.mark_commit();
    w.write().unwrap();
    assert!(
        w.batch_at > 0 && w.batch_at <= 64,
        "one small batch is under the cap"
    );
    assert_eq!(w.spills, 0);
    w.append(b"b", &[b'2'; 64]);
    w.mark_commit();
    w.write().unwrap();
    assert_eq!(
        (w.spills, w.batch_at),
        (1, 0),
        "the commit that crossed the cap"
    );
    assert_eq!(replayed(&path, 0).unwrap().len(), 2);
    assert!(w.written > header && w.synced == 0, "a spill syncs nothing");
    // Held at the drop: written. Held at a crash: gone.
    w.append(b"c", b"3");
    w.mark_commit();
    w.write().unwrap();
    assert_eq!(replayed(&path, 0).unwrap().len(), 2);
    let seq = w.seq;
    drop(w);
    assert_eq!(
        replayed(&path, 0).unwrap().len(),
        3,
        "the drop wrote what was held"
    );
    let mut w = Wal::open_append(&path, None, 7, seq, 0, None, 0).unwrap();
    w.set_hold(16 << 20, true);
    w.append(b"d", b"4");
    w.mark_commit();
    w.write().unwrap();
    std::mem::forget(w);
    assert_eq!(
        replayed(&path, 0).unwrap().len(),
        3,
        "a crashed log wrote what it held"
    );
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A drop that leaves no more held behind it than it dropped moves
/// what is held to the buffer's head, whatever its size, so the commits after it write over
/// pages the dropped batches touched; one that leaves more holds it
/// where it lay. The marks, the batch and the
/// counts follow the move, the spill writes exactly the held batches,
/// and a replay reads them, the buffer never reallocated.
#[test]
fn a_holding_log_moves_what_it_holds_behind_a_larger_drop() {
    let (path, mut w) = held_log("wal-reuse");
    let header = WAL_MAGIC.len() as u64;
    let at = w.pending.as_ptr();
    // Each batch more than the rule before moved.
    let big = vec![b'v'; HOLD_COMPACT];
    let mut ends = Vec::new();
    for k in [b"a", b"b", b"c"] {
        w.append(k, &big);
        w.mark_commit();
        w.write().unwrap();
        ends.push((w.seq, w.batch_at));
    }
    let (held, len) = (w.batch_at, w.pending.len());
    let (one, two) = (ends[0].1, ends[1].1);
    // One batch dropped, two behind it: they stay.
    assert_eq!(w.drop_covered(ends[0].0), one);
    assert_eq!(
        (w.held_from, w.batch_at, w.pending.len()),
        (one, held, len),
        "more held behind the drop than it dropped: left where it lay"
    );
    // Two dropped, one behind: the one goes to the head.
    assert_eq!(w.drop_covered(ends[1].0), two - one);
    assert_eq!(
        (w.held_from, w.batch_at, w.pending.len()),
        (0, held - two, len - two),
        "no more held behind the drop than it dropped: moved"
    );
    assert_eq!(
        w.marks.iter().map(|m| m.1).collect::<Vec<_>>(),
        vec![held - two],
        "the held batch's mark moved with it"
    );
    assert_eq!(w.held_dropped, two as u64, "the drops counted once");
    assert!(w.frames_unsynced() && !w.holds_no_frame());
    // A batch staged behind it, and the spill: the third batch alone
    // reaches the file, from the head.
    w.append(b"d", &big);
    let staged = w.pending.len() - (len - two);
    w.spill().unwrap();
    // In the log's stream: the file's header, then the frames, laid
    // around the page headers in the file (`wal_stream_at`).
    assert_eq!(
        wal_stream_at(std::fs::metadata(&path).unwrap().len()),
        header + (held - two) as u64,
        "a spill wrote the held batch and nothing dropped"
    );
    assert!(w.staged() && w.pending.len() == staged);
    assert_eq!(replayed(&path, ends[1].0).unwrap().len(), 1);
    assert_eq!(w.pending.as_ptr(), at, "the buffer never reallocated");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A run release v0.1.0 wrote, whose note carries no seed, closed and its
/// piece linked, killed before the landing took its temp name away, and the
/// note unread since: the open places it by the piece's name, and the walk
/// ahead of it as the open does, so that frames of the log chained behind
/// the run follow it.
#[test]
fn a_run_with_no_seed_and_no_note_is_placed_by_its_piece_before_chained_frames() {
    let d = crate::scratch::path("unseeded");
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        sync: SyncPolicy::Always,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_durable(true);
    for b in 1..4u32 {
        for j in 0..200 {
            db.append(format!("k{:06}", b * 1_000 + j).as_bytes(), b"ordered");
        }
        db.commit().unwrap();
    }
    db.put(b"a", b"behind the run");
    db.commit().unwrap();
    let begins = |p: &str| {
        std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .find(|n| n.starts_with(p) && std::fs::metadata(d.join(n)).unwrap().len() > 0)
    };
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while begins("seg-00000000-")
        .or(begins("pcs-00000000-"))
        .is_none()
    {
        assert!(std::time::Instant::now() < end, "the run's piece links");
        std::thread::yield_now();
    }
    db.crash();
    let run = d.join(begins("direct-").expect("premise: the run's temp name stands"));
    let mut bytes = std::fs::read(&run).unwrap();
    let (_, _, seed) = seeded_note_of(&bytes).expect("premise: a seeded note");
    let marks: Vec<usize> = (RunWalk::BASE..bytes.len() - DIRECT_MARK_LEN)
        .filter(|&q| bytes[q..q + 4] == [0; 4] && bytes[q + 4..q + 8] == DIRECT_MARK_NAMED)
        .collect();
    assert_eq!(marks.len(), 3, "premise: a marker a commit");
    for q in marks {
        let crc = u32::from_le_bytes(bytes[q + 8..q + 12].try_into().unwrap()) ^ seed_crc(seed);
        bytes[q + 8..q + 12].copy_from_slice(&crc.to_le_bytes());
    }
    for at in [RUN_NOTE_OFF, RUN_SYNCED_OFF, RUN_NOTE_COPY] {
        bytes[at..at + RUN_NOTE_BYTES].fill(0);
    }
    std::fs::write(&run, &bytes).unwrap();
    let db = Db::open(&d, opts).unwrap();
    let mut n = 0;
    db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| n += 1)
        .unwrap();
    assert_eq!(n, 601, "every commit of the run, and the one behind it");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
