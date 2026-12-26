use super::*;
use crate::blob::SparseBlob;
use crate::bytes::Bytes;
use std::os::fd::AsRawFd;

/// A store's one segment of values inline, values in blocks and one in a
/// block past what keeps a checksum a chunk (`block::chunk_crcs`), settled:
/// the directory and the segment's name.
fn a_segment(tag: &str) -> (PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("supdb-next-copied-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        one_file: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for k in 0..300u32 {
        for v in values(k) {
            db.append(&k.to_be_bytes(), &v);
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let name = {
        let _op = db.op();
        db.segs()[0].name.clone()
    };
    db.close().unwrap();
    (dir, name)
}

/// The values of `a_segment`'s key `k`.
fn values(k: u32) -> impl Iterator<Item = Vec<u8>> {
    let len = match k {
        // One value of its key.
        150 => 100_000,
        _ if k.is_multiple_of(7) => 700,
        _ => 20,
    };
    (0..=k % 3).map(move |v| vec![(k + v) as u8; len])
}

/// `a_segment` with no checksums of its blocks, and what its writer says of
/// them.
fn a_segment_unsummed(tag: &str) -> (PathBuf, String, u32) {
    let dir = std::env::temp_dir().join(format!("supdb-next-copied-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut opts = Options::default();
    opts.segment.checksums = false;
    let name = Db::seg_name(7, 7);
    let tmp = dir.join("seal-00000007.tmp");
    let mut w = PieceWriter::create(&tmp, &Db::segment_opts(&opts), 0, opts.inline_bytes).unwrap();
    let said = Default::default();
    w.sum_blocks(&said);
    for k in 0..300u32 {
        w.begin(&k.to_be_bytes()).unwrap();
        for v in values(k) {
            w.value(&v);
        }
        w.end_with(false).unwrap();
    }
    let (_, ord) = w.finish_unsynced().unwrap();
    write_ord(&dir, &name, &ord).unwrap();
    std::fs::rename(&tmp, dir.join(&name)).unwrap();
    (dir, name, *said.get().unwrap())
}

type Pairs = Vec<(Vec<u8>, Vec<u8>)>;

/// Every value by a scan and then by point reads, or the first failure.
fn whole<B: Bytes>(b: &Blob<B>) -> std::result::Result<Pairs, crate::Error> {
    let mut out = Pairs::new();
    b.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
        out.push((k.to_vec(), v.to_vec()))
    })?;
    for k in 0..300u32 {
        let k = k.to_be_bytes();
        b.read_all(&k, |v: &[u8]| out.push((k.to_vec(), v.to_vec())))?;
    }
    Ok(out)
}

/// The keys and their counts by the reader that fetches what it reads, and
/// the same of `want`'s scan.
fn sparse(bytes: Vec<u8>, want: &Pairs) {
    let b = SparseBlob::open(crate::bytes::VecBytes(bytes)).unwrap();
    let mut got = Vec::new();
    b.dictionary_counts(b"", None, |k, n| {
        got.push((k.to_vec(), n as usize));
        true
    })
    .unwrap();
    let count = |k: &Vec<u8>| want.iter().filter(|(w, _)| w == k).count() / 2;
    assert_eq!(got.len(), 300);
    for (k, n) in got {
        assert_eq!(n, count(&k), "{k:?}");
    }
}

fn open(dir: &Path, name: &str) -> Result<Seg> {
    Seg::open_copied(Home::at(dir), name, false, false, true, None, None)
}

/// Whether a mapping of a file of `dir` lies at `at`.
#[cfg(not(supdb_emulated))]
fn lies_in(at: *const u8, dir: &Path) -> bool {
    let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    maps.lines().any(|l| {
        // The line a mapping begins with; those of its counts have no range.
        let Some((from, to)) = l.split(' ').next().unwrap().split_once('-') else {
            return false;
        };
        let n = |s| usize::from_str_radix(s, 16).unwrap();
        (n(from)..n(to)).contains(&(at as usize)) && l.contains(dir.to_str().unwrap())
    })
}

/// A segment lent from memory, its file put in that memory's place, and the
/// two other readers over the same file answer alike, before the file is
/// there and after; a borrow taken before reads the same bytes after; and an
/// ask to drop its pages leaves the copy's.
#[test]
fn a_copy_reads_as_its_file_before_and_after_the_file_takes_its_place() {
    let (dir, name) = a_segment("alike");
    let bytes = std::fs::read(dir.join(&name)).unwrap();
    let copying = Blob::open(crate::bytes::VecBytes(bytes.clone())).unwrap();
    let want = whole(&copying).unwrap();
    assert!(copying.blocks() > 0, "premise: values in blocks");
    sparse(bytes.clone(), &want);
    let seg = open(&dir, &name).unwrap();
    assert!(seg.copied(), "premise");
    assert!(!seg.ord_rebuilt);
    let src = seg.blob.source();
    let lent = src.slice_at(0, bytes.len()).unwrap();
    let seek = || {
        seg.ord
            .seek(&100u32.to_be_bytes(), |i| seg.blob.0.key_at(i))
    };
    #[cfg(not(supdb_emulated))]
    assert!(!lies_in(lent.as_ptr(), &dir), "memory of no file");
    // Neither reaches the only bytes there are.
    src.advise_dontneed();
    src.advise_dontneed_range(0, bytes.len());
    seg.ord.advise_dontneed();
    assert_eq!(lent, bytes);
    assert_eq!(seek(), 100);
    assert_eq!(whole(&seg.blob.0).unwrap(), want);
    sparse(lent.to_vec(), &want);
    seg.file_back();
    assert!(!seg.copied());
    #[cfg(not(supdb_emulated))]
    assert!(lies_in(lent.as_ptr(), &dir), "the file, where the copy was");
    for _ in 0..2 {
        assert_eq!(lent, bytes);
        assert_eq!(whole(&seg.blob.0).unwrap(), want);
        assert_eq!(seek(), 100);
        sparse(lent.to_vec(), &want);
        src.advise_dontneed();
        // Again is nothing.
        seg.file_back();
    }
    drop(seg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The advice a segment is given while it is lent from memory is its
/// file's, and stands once the file is in the memory's place.
#[cfg(not(supdb_emulated))]
#[test]
fn the_advice_given_over_a_copy_is_the_files() {
    let (dir, name) = a_segment("advice");
    let random = |at: *const u8| {
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut inside = false;
        for l in smaps.lines() {
            if let Some((from, to)) = l.split(' ').next().unwrap().split_once('-') {
                let n = |s| usize::from_str_radix(s, 16).unwrap();
                inside = (n(from)..n(to)).contains(&(at as usize));
            } else if inside && l.starts_with("VmFlags:") {
                return l.split(' ').any(|f| f == "rr");
            }
        }
        panic!("no mapping there");
    };
    for back in [false, true] {
        let seg = open(&dir, &name).unwrap();
        let at = seg.blob.source().slice_at(0, 1).unwrap().as_ptr();
        seg.blob.advise_random();
        if back {
            seg.blob.advise_normal();
        }
        seg.file_back();
        assert_eq!(random(at), !back);
        seg.blob.advise_normal();
        assert!(!random(at));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file whose pages did not all reach the read back -- each four
/// kilobytes of it zeroed in turn, and a byte changed at a stride over the
/// whole -- is not lent from memory, or is with every read right: the copy
/// is held to the file's checksums, blocks and all, before anything is
/// published from it.
#[test]
fn a_copy_that_is_not_what_was_written_is_not_lent() {
    let (dir, name) = a_segment("damaged");
    damaged(dir, name, None);
}

/// The same of a file that keeps no checksums of its blocks, held to its
/// writer's; with none of those it is not lent at all.
#[test]
fn a_copy_without_checksums_of_its_blocks_is_held_to_the_writers() {
    let (dir, name, sum) = a_segment_unsummed("damaged-unsummed");
    let lent = |sum| Seg::map_copied(&dir, &name, false, sum).is_some();
    assert!(lent(Some(sum)) && !lent(None) && !lent(Some(sum ^ 1)));
    damaged(dir.clone(), name.clone(), Some(sum));
}

fn damaged(dir: PathBuf, name: String, sum: Option<u32>) {
    let path = dir.join(&name);
    let good = std::fs::read(&path).unwrap();
    let want = whole(&Blob::open(crate::bytes::VecBytes(good.clone())).unwrap()).unwrap();
    let mut refused = [0, 0];
    let pages = (0..good.len()).step_by(4096).map(|a| (0, a, 4096));
    let bytes = (0..good.len()).step_by(331).map(|a| (1, a, 1));
    for (kind, at, len) in pages.chain(bytes) {
        let mut bad = good.clone();
        let end = (at + len).min(bad.len());
        for b in &mut bad[at..end] {
            *b = if kind == 0 { 0 } else { !*b };
        }
        std::fs::write(&path, &bad).unwrap();
        match Seg::map_copied(&dir, &name, true, sum) {
            None => refused[kind] += 1,
            Some(b) => assert_eq!(whole(&b).unwrap(), want, "{len} at {at}"),
        }
    }
    // The block table's count gone, which nothing sums: its length says. Any
    // other count moves the rows its entries are held to.
    let table = crate::flatindex::BLK_MAGIC.to_ne_bytes();
    let mut at = (0..good.len() - 16).filter(|&a| good[a..a + 4] == table);
    let count = at.next().unwrap() + 8;
    assert!(
        at.next().is_none() && good[count + 1..count + 8] == [0; 7],
        "premise"
    );
    let mut bad = good.clone();
    bad[count] = 0;
    std::fs::write(&path, &bad).unwrap();
    assert!(
        Seg::map_copied(&dir, &name, true, sum).is_none(),
        "no blocks"
    );
    let n = good.len();
    assert!(refused[0] == n.div_ceil(4096), "pages: {refused:?} of {n}");
    assert!(refused[1] > 0);
    // The index beside it, whose own checksum is every byte's.
    std::fs::write(&path, &good).unwrap();
    let ord = dir.join(Db::ord_name_for(&name).unwrap());
    let mut bad = std::fs::read(&ord).unwrap();
    let mid = bad.len() / 2;
    bad[mid] ^= 1;
    std::fs::write(&ord, &bad).unwrap();
    let seg = Seg::open_copied(Home::at(&dir), &name, false, false, true, None, sum).unwrap();
    assert!(
        seg.ord_rebuilt && !seg.copied(),
        "one of the two is no copy"
    );
    seg.file_back();
    assert_eq!(whole(&seg.blob.0).unwrap(), want);
    drop(seg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A copy of a file of some huge pages lies as far past a boundary of one as
/// the kernel lays the file's own mapping, on one, before the file takes its
/// place and after: over an address of its own the file was read through
/// one entry of the TLB a page for the store's life.
#[cfg(not(supdb_emulated))]
#[test]
fn a_copy_lies_where_the_files_huge_pages_do() {
    let dir = std::env::temp_dir().join(format!("supdb-next-copied-huge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for len in [5_000_123, 2 << 20, 300_000] {
        let path = dir.join("par-0.sup");
        let bytes: Vec<u8> = (0..len).map(|i: usize| ((i * 31) >> 3) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let fresh = MmapBytes::open_store(&path).unwrap();
        let past = |m: &MmapBytes| m.slice_at(0, 1).unwrap().as_ptr() as usize % (2 << 20);
        let copy = MmapBytes::open_store_copied(&path).unwrap();
        for when in ["copied", "the file back"] {
            assert!(copy.copied() == (when == "copied"));
            assert_eq!(copy.len(), len as u64);
            assert!(copy.slice_at(0, len).unwrap() == bytes, "{when}");
            assert!(copy.slice_at(1, len).is_none(), "{when}");
            if len >= 2 << 20 {
                assert_eq!((past(&fresh), past(&copy)), (0, 0), "{len}: {when}");
            }
            copy.file_back();
        }
        // An ask ahead reaches the file's own pages, not as many from where
        // the reservation begins.
        let file = std::fs::File::open(&path).unwrap();
        file.sync_all().unwrap();
        copy.advise_dontneed();
        fresh.advise_dontneed();
        drop(fresh);
        // SAFETY: an advice on a descriptor this test owns.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        let (off, tail) = (len as u64 / 2, len - len / 2);
        let share = || copy.resident_share(off, tail).unwrap();
        if share() == 0.0 {
            assert_eq!(copy.advise_willneed(off, usize::MAX), tail);
            crate::bytes::wait_for_with(|| share() == 1.0, || format!("{len}: {}", share()));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A move of the file's mapping that the kernel refuses leaves every byte
/// where it was read: over the copy, where the range stands, and over the
/// file mapped again, where the kernel had taken it down. The second in a
/// process of its own: another test's thread could be given the range while
/// nothing is mapped there, and the process would end as it is written to.
/// Not under emulation, where a test starts no process of its own binary.
#[test]
fn a_refused_move_leaves_the_bytes_where_they_were() {
    const ALONE: &str = "SUPDB_TEST_REFUSED_ALONE";
    if std::env::var_os(ALONE).is_some() {
        return a_refused_move(true);
    }
    a_refused_move(false);
    if cfg!(supdb_emulated) {
        return;
    }
    let name = "db::copied::a_refused_move_leaves_the_bytes_where_they_were";
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1", "--nocapture"])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && text.contains("1 passed"),
        "in a process of its own: {}: {text}",
        out.status
    );
}

fn a_refused_move(hole: bool) {
    let (dir, name) = a_segment(if hole { "hole" } else { "refused" });
    let seg = open(&dir, &name).unwrap();
    let want = whole(&seg.blob.0).unwrap();
    let at = seg.blob.source().slice_at(0, 1).unwrap().as_ptr() as usize;
    crate::bytes::MOVE_REFUSED.set(Some(hole));
    seg.blob.source().file_back();
    assert_eq!(crate::bytes::MOVE_REFUSED.take(), None, "premise");
    assert_eq!(seg.blob.source().copied(), !hole);
    assert_eq!(
        seg.blob.source().slice_at(0, 1).unwrap().as_ptr() as usize,
        at
    );
    assert_eq!(whole(&seg.blob.0).unwrap(), want);
    // The next answer puts it back where the copy stood on.
    seg.file_back();
    assert!(!seg.copied() && !seg.blob.source().copied());
    #[cfg(not(supdb_emulated))]
    assert!(lies_in(at as *const u8, &dir));
    assert_eq!(whole(&seg.blob.0).unwrap(), want);
    drop(seg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The sync of a seal's names, on its own thread or, where the system
/// refuses one, on the segment work's: a failure told to it is told by the
/// kernel to nobody after, so whoever syncs the directory behind it through
/// the same description is given it too, and so is the seal, which writes no
/// slot. One told to another's sync ahead of it is the seal's as well.
#[test]
fn a_names_syncs_failure_is_told_to_all_it_concerns() {
    for refused in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-copied-names-{refused}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            publish_in_background: false,
            run_spare: true,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let shared = db.shared.clone();
        let _op = db.op();
        let MaintHome::Here(m) = &mut db.maint else {
            panic!("premise: the segment work is here");
        };
        *shared.run_spare() = RunSpare::Wanted(1 << 20);
        for fails in [false, true] {
            shared
                .fail_seal_dir_sync
                .store(fails, AtomicOrdering::Release);
            if refused {
                shared
                    .refuse_threads
                    .fetch_or(REFUSE_NAMES, AtomicOrdering::AcqRel);
            }
            m.names_begin().unwrap();
            let names = m.names.as_ref().expect("begun");
            assert_eq!(names.thread.is_none(), refused, "{fails}");
            assert_eq!(m.dir_sync().is_err(), fails, "refused {refused}");
            assert_eq!(m.names_end().is_err(), fails, "refused {refused}");
            // The next run's file made ahead of it is ready behind it.
            assert!(matches!(*shared.run_spare(), RunSpare::Ready(_)));
            m.names_end().expect("none begun, and nothing to say");
            m.dir_sync().expect("told once, and asked anew");
        }
        m.dir_unheard = Some(err("told to a promotion's sync"));
        let e = m.names_begin().expect_err("the seal's as well");
        assert!(e.to_string().contains("a promotion's"), "{e}");
        assert!(m.names.is_none(), "and none is begun");
        drop(_op);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The read that asks for a landing's segments from memory wakes the segment
/// work, which would else find the ask at the end of its poll.
#[test]
fn an_ask_for_a_copy_wakes_the_segment_work() {
    let dir = std::env::temp_dir().join(format!("supdb-next-copied-wakes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        publish_in_background: false,
        ..Options::default()
    };
    let db = Db::create(&dir, opts).unwrap();
    // This thread stands for the segment work's, which this store has none
    // of: the wake is its park's one way out ahead of the time.
    db.shared.maint_thread.set(std::thread::current()).unwrap();
    let r = db.reader().unwrap();
    let ask = &db.shared.read_asks;
    set_copy_ask(ask, COPY_OPEN);
    let woken = || {
        let at = std::time::Instant::now();
        std::thread::park_timeout(std::time::Duration::from_secs(20));
        at.elapsed() < std::time::Duration::from_secs(10)
    };
    // A wake left from before this test is spent.
    std::thread::current().unpark();
    std::thread::park();
    while ask.load(AtomicOrdering::Acquire) & COPY_BITS == COPY_OPEN {
        r.ask_copy();
    }
    assert!(woken(), "asked, and nobody woken");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A landing's copy is charged to its table as a copy and not as the table's
/// own bytes, and to the store's copies, and given back whole: a reading of the
/// room that took it for the table's would leave the next one less.
#[test]
fn a_landings_copy_is_counted_as_a_copy_until_it_goes() {
    let table = std::sync::Arc::new(blocks::Charge::new(&Default::default()));
    let room = std::sync::Arc::new(Room::default());
    let read = || {
        let copies = room.copies.load(AtomicOrdering::Relaxed);
        (table.bytes(), table.copy_held(), copies)
    };
    table.add(100);
    let copy = LandingCopy::new(&table, Some(&room), 7000);
    assert_eq!(read(), (7100, 7000, 7000));
    // No seal's: the next one's share is not taken from it.
    assert_eq!(room.copies_n.load(AtomicOrdering::Relaxed), 0);
    assert_eq!(room.copy_share.load(AtomicOrdering::Relaxed), 0);
    drop(copy);
    assert_eq!(read(), (100, 0, 0));
}

/// The ask for a copy shares its byte with what the options have the reads
/// ask: each of its turns leaves theirs as it found it.
#[test]
fn an_ask_for_a_copy_leaves_the_options_asks() {
    let dir = std::env::temp_dir().join(format!("supdb-next-copied-byte-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        publish_in_background: false,
        adaptive_shape: true,
        ..Options::default()
    };
    let db = Db::create(&dir, opts).unwrap();
    let r = db.reader().unwrap();
    let byte = || db.shared.read_asks.load(AtomicOrdering::Acquire);
    assert_eq!(byte(), MERGE_ASKS_SHAPE, "the premise: an option's ask");
    set_copy_ask(&db.shared.read_asks, COPY_OPEN);
    assert_eq!(byte(), MERGE_ASKS_SHAPE | COPY_OPEN);
    for _ in 0..COPY_ASKS {
        r.count_unshaped();
    }
    assert_eq!(byte(), MERGE_ASKS_SHAPE | COPY_ASKED, "asked by the reads");
    set_copy_ask(&db.shared.read_asks, COPY_SHUT);
    assert_eq!(byte(), MERGE_ASKS_SHAPE);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
