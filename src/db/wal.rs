//! The write-ahead log: its files, its frames and their replay.

use super::*;
use crate::bytes::Bytes;

/// A note of the superblock page: its kind, its number, and the CRC of
/// the two.
pub(super) fn head_note(magic: u64, n: u64) -> [u8; RUN_NOTE_BYTES] {
    let mut b = [0u8; RUN_NOTE_BYTES];
    b[..8].copy_from_slice(&magic.to_le_bytes());
    b[8..16].copy_from_slice(&n.to_le_bytes());
    let c = crc32(&b[..16]) as u64;
    b[16..24].copy_from_slice(&c.to_le_bytes());
    b
}

/// A seeded run's note: its kind, its start, its seed, and the CRC of the
/// three (`RUN_NOTE_SEEDED`).
pub(super) fn seeded_note(chained: bool, start: u64, seed: u64) -> [u8; RUN_NOTE_BYTES] {
    let magic = if chained {
        RUN_NOTE_SEEDED_CHAINED
    } else {
        RUN_NOTE_SEEDED
    };
    let mut b = [0u8; RUN_NOTE_BYTES];
    b[..8].copy_from_slice(&magic.to_le_bytes());
    b[8..16].copy_from_slice(&start.to_le_bytes());
    b[16..24].copy_from_slice(&seed.to_le_bytes());
    let c = crc32(&b[..24]) as u64;
    b[24..32].copy_from_slice(&c.to_le_bytes());
    b
}

/// A seeded run's note out of the first bytes of a file: its start,
/// whether it began chained, and its seed; none for any other note, or
/// one whose CRC does not hold.
pub(super) fn seeded_note_of(head: &[u8]) -> Option<(u64, bool, u64)> {
    seeded_note_at(head, RUN_NOTE_OFF).or_else(|| seeded_note_at(head, RUN_NOTE_COPY))
}

/// A seeded run's note at `at` in the first bytes of a file.
pub(super) fn seeded_note_at(head: &[u8], at: usize) -> Option<(u64, bool, u64)> {
    let n = head.get(at..at + RUN_NOTE_BYTES)?;
    let w = |i: usize| u64::from_le_bytes(n[i * 8..i * 8 + 8].try_into().expect("eight"));
    let chained = match w(0) {
        RUN_NOTE_SEEDED => false,
        RUN_NOTE_SEEDED_CHAINED => true,
        _ => return None,
    };
    (w(3) == crc32(&n[..24]) as u64).then(|| (w(1), chained, w(2)))
}

/// The word a seeded run's every marker's CRC is xored with: its seed's
/// CRC. Xored at the marker and not taken as the batch's starting CRC, so
/// the batch's CRC is built from zero as before, which `crc32_combine`
/// passes through, where a seeded start had it shift the CRC past every
/// part's length: 1.8 instructions a key of the ordered load (`cost`).
pub(super) fn seed_crc(seed: u64) -> u32 {
    crc32(&seed.to_le_bytes())
}

/// A seed for a run: a word no writer of a value can know, from the
/// clock's nanoseconds, the run's start and where this process's stack
/// and code were placed (ASLR), mixed twice by SplitMix64. Not a
/// cryptographic draw, which the seed does not need: it is to make a
/// value's bytes that look like a marker read as no marker of the run's.
/// The process's random hash keys were the draw first, and their SipHash
/// was 130 instructions a run of the ordered load (`cost`).
pub(super) fn draw_run_seed(start: u64) -> u64 {
    fn mix(mut z: u64) -> u64 {
        z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    let here = 0u8;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let place = (&here as *const u8 as u64)
        ^ (draw_run_seed as fn(u64) -> u64 as usize as u64).rotate_left(32);
    mix(mix(nanos ^ start.rotate_left(17)) ^ place)
}

/// The kind and number of the note in the first bytes of a file; none for
/// a file too short to hold one, without one, or whose note's CRC does not
/// hold.
pub(super) fn head_note_of(head: &[u8]) -> Option<(u64, u64)> {
    let n = head.get(RUN_NOTE_OFF..RUN_NOTE_OFF + 24)?;
    let w = |i: usize| u64::from_le_bytes(n[i * 8..i * 8 + 8].try_into().expect("eight"));
    (w(2) == crc32(&n[..16]) as u64).then(|| (w(0), w(1)))
}

pub(super) fn run_note(start: u64, chained: bool, seed: Option<u64>) -> [u8; RUN_NOTE_BYTES] {
    if let Some(seed) = seed {
        return seeded_note(chained, start, seed);
    }
    let magic = if chained {
        RUN_NOTE_CHAINED
    } else {
        RUN_NOTE_MAGIC
    };
    head_note(magic, start)
}

/// The start a run's note names and whether it says the run began with
/// everything before it synced, out of the first bytes of its file; none
/// for a file too short to hold a note, without one, or whose note's CRC
/// does not hold.
pub(super) fn run_note_start(head: &[u8]) -> Option<(u64, bool)> {
    if let Some((start, chained, _)) = seeded_note_of(head) {
        return Some((start, chained));
    }
    let (magic, start) = head_note_of(head)?;
    let chained = magic == RUN_NOTE_CHAINED;
    (chained || magic == RUN_NOTE_MAGIC).then_some((start, chained))
}

/// The sequence a merge's output says it covers, out of the first bytes of
/// its file; none for a file that is no merge's output (`MERGE_NOTE_MAGIC`).
pub(super) fn merge_note_end(head: &[u8]) -> Option<u64> {
    let (magic, end) = head_note_of(head)?;
    (magic == MERGE_NOTE_MAGIC).then_some(end)
}

pub(super) struct Wal {
    pub(super) file: vault::File,
    pub(super) path: PathBuf,
    /// The file's id, which its page headers are checked as of.
    pub(super) id: u64,
    /// Whether the file is laid in pages (`WAL_PAGED`).
    pub(super) paged: bool,
    /// The sequence below which every commit is on the device, as this
    /// process knows it: what a page begun now names. Moved by a sync of
    /// the log that returned, which `Db::sync_wal` issues only once every
    /// file before this one is synced too, to what the file was handed
    /// (`handed`); and set by the open to what it knows durable.
    pub(super) durable: u64,
    /// The sequence after the last commit handed to the file.
    pub(super) handed: u64,
    /// The bytes of a write laid around its page headers.
    #[cfg(feature = "cipher")]
    pub(super) laid: Vec<u8>,
    /// The page headers this file has laid, a count.
    pub(super) pages: u64,
    /// The page the file's end is in and what its header names on the
    /// file (`Wal::ride`).
    pub(super) named: (u64, u64),
    /// The bytes of that page on the file, from its header to the file's
    /// end -- a page's, or page 0's after the file's own header -- for a
    /// write that names more there to write from the page's start
    /// (`Wal::ride`); nothing where the end is a page's start.
    pub(super) tail: Vec<u8>,
    /// The headers of the pages a write of the plain log begins, written
    /// beside its frames (`Wal::put_out`).
    pub(super) heads: Vec<[u8; WAL_PAGE_HEAD]>,
    /// Under a cipher, the most plaintext one log record seals
    /// (`write_sealed`): what its 32-bit length names, less a test's.
    #[cfg(feature = "cipher")]
    pub(super) record_max: usize,
    /// Sequence of the next record to be written.
    pub(super) seq: u64,
    /// The frames the file does not hold: the batch being staged, from
    /// `batch_at`, behind the committed batches a holding log keeps
    /// (`SyncPolicy::Explicit`), of which a policy that writes every
    /// commit has none.
    pub(super) pending: Vec<u8>,
    /// Where the batch being staged begins in `pending`: the end of the
    /// committed batches held before it, and zero under a policy that
    /// writes every commit.
    pub(super) batch_at: usize,
    /// Where the held batches begin in `pending`: the bytes before it are
    /// batches dropped as covered and left where they lay
    /// (`drop_covered`), dead until the buffer next empties. Zero under a
    /// policy that writes every commit.
    pub(super) held_from: usize,
    /// The most of `pending` ever written into: what of its reservation
    /// the process has touched (`Db::memory_census`).
    pub(super) touched: usize,
    /// The held batches, oldest first: the sequence number after each
    /// one's commit frame, and where the batch ends in `pending`. One a
    /// manifest on the device covers is dropped unwritten
    /// (`drop_covered`).
    pub(super) marks: std::collections::VecDeque<(u64, usize)>,
    /// The bytes of committed batches the log holds before it writes
    /// them out (`Options::wal_hold_bytes`); none under a policy that
    /// writes every commit.
    pub(super) hold: Option<usize>,
    /// Whether the log builds no frames (`Options::held_frames` off): a
    /// record and a commit take their sequence numbers and write nothing.
    pub(super) frameless: bool,
    /// The records of the batch being staged with no frames, under
    /// `frameless`: the sequence numbers taken since the last commit,
    /// which a batch that is dropped gives back (`unstage`).
    pub(super) unframed_staged: u64,
    /// What this file's held batches came to: the bytes dropped unwritten
    /// as covered, the bytes written out by a spill, and the spills
    /// (`Db::wal_held`).
    pub(super) held_dropped: u64,
    pub(super) held_spilled: u64,
    pub(super) spills: u64,
    /// Bytes handed to the file so far, and how many of them were behind a
    /// barrier at the last `sync`. The difference is exactly what a power
    /// loss may take, and `Db::wal_durable` reports it so a crash
    /// experiment can take it.
    pub(super) written: u64,
    pub(super) synced: u64,
    /// Mixed from the file's id and xored into every frame's CRC, so a
    /// frame left in a recycled file by its previous life -- written under
    /// another id -- fails its check and replay stops at the true tail.
    pub(super) seed: u32,
    /// Whether the header says the file before this one was left with
    /// frames no sync had covered when this one began (`WAL_LOOSE`), or a
    /// run of ordered ingest before its first frame with records none had
    /// (`WAL_LOOSE_RUN`), so a gap at that boundary reads as the log's
    /// end; rewritten chained by the first sync by policy, which syncs
    /// those first (`chain`).
    pub(super) loose: bool,
    /// Whether the header is `WAL_LOOSE_RUN`, so a second run closing
    /// loose before the file's first frame rewrites nothing.
    pub(super) after_run: bool,
    /// How far into the file its synced pages have been looked at for the
    /// drop from the page cache (`drop_synced`), a stride's boundary
    /// (`WAL_DROP_BYTES`).
    pub(super) looked: u64,
    /// The file's header length: `WAL_MAGIC`'s, or under a cipher that and
    /// the file's wrapped key.
    pub(super) head: u64,
    /// Under a cipher (`Encryption::Cipher`), the file's: each `write` is one
    /// record sealed under it, a commit's batch whole, where a plain log
    /// takes the frames as they are. Replay unseals the records into the
    /// frames a plain log holds and walks those.
    pub(super) enc: Option<vault::LogCipher>,
    /// The record being sealed.
    #[cfg(feature = "cipher")]
    pub(super) sealed: Vec<u8>,
    /// A test's (`Db::fail_next_wal_write`): the next `write` hands the
    /// file the first this-many bytes of what it writes and then fails, as
    /// a write the device refused part way, or at zero whole, would; under
    /// a cipher, `SEAL_FAILS` fails the record's seal before anything is
    /// written (`Db::fail_next_wal_seal`).
    pub(super) fail_next: Option<usize>,
    /// A test's (`Db::fail_next_wal_cut`): the next cut of a failed
    /// write's bytes back off the file fails.
    pub(super) fail_cut: bool,
    /// A test's (`Db::fail_wal_record`): under a cipher, the record of
    /// the next sealed write at this place among its records fails to be
    /// written, the ones before it on the file.
    #[cfg(feature = "cipher")]
    pub(super) fail_record: Option<usize>,
    /// A failed write's bytes are on the file past `written` and could not
    /// be cut back off it (`put_back`): a write after them would land
    /// behind them, so the writer keeps the error (`Db::lost`).
    pub(super) stray: bool,
    /// A pre-written or recycled file's length (`Options::recycle_wal`),
    /// zero for one that grows by its appends; and whether a write into it
    /// is padded to its last page's end.
    pub(super) extent: u64,
    pub(super) pads: bool,
    /// How far past a write's end the file is pre-written at once, and
    /// the length the pre-write stops at (`Options::wal_ahead_bytes`);
    /// zero for none.
    pub(super) ahead: u64,
    /// What the run of small writes in progress has written: only a run
    /// of small writes pre-writes, once it has written `ahead` itself.
    pub(super) ahead_run: u64,
    pub(super) cap: u64,
    /// The pre-writes this file made, and the time the writer spent on
    /// them: writing the zeros inline, or waiting at a join beside.
    pub(super) ahead_writes: u64,
    pub(super) ahead_wait_ns: u64,
}

/// The pre-write ahead of the log's tail and the length it stops at, where
/// the store recycles its WAL, pre-writes it as the commits reach it and
/// syncs every commit (`Options::wal_ahead_bytes`); none otherwise. The
/// stop is a pre-write's reach past the rotation's size, since the commit
/// that crosses it writes its batch before the log rotates.
pub(super) fn wal_ahead(opts: &Options) -> Option<(u64, u64)> {
    if !opts.recycle_wal() || opts.wal_ahead_bytes == 0 || !matches!(opts.sync, SyncPolicy::Always)
    {
        return None;
    }
    // No further than the rotation's own size: a store that rotates at a
    // quarter of a mebibyte has no use for a mebibyte of zeros past it.
    let ahead = (opts.wal_ahead_bytes as u64)
        .min(opts.seal_bytes as u64)
        .max(zselect::PAGE);
    Some((ahead, opts.seal_bytes as u64 + ahead))
}

/// The WAL's frames a sync has covered dropped from the page cache this
/// many bytes at a time (`Wal::drop_synced`), where the store is short of
/// room for them (`Reader::log_crowds`). A synced page is clean, so the drop
/// costs no write, and under a bound the log's pages are page cache the
/// store's reads cannot use. A drop costs about 0.13 ms a megabyte of log,
/// and an open after the process was killed reads what was dropped back from
/// the device.
pub(super) const WAL_DROP_BYTES: u64 = 1 << 20;

/// The most a holding log reserves for its buffer at once, whatever its
/// cap (`Wal::set_hold`), and the room past the cap for the batch that
/// crosses it; a buffer past either grows as any vector does.
pub(super) const HOLD_RESERVE_MAX: usize = 256 << 20;
pub(super) const HOLD_ROOM: usize = 1 << 20;

/// The most a holding log moves to close the gap its dropped batches left
/// (`Wal::drop_covered`): with fewer bytes than this still held behind
/// them, the held bytes go to the buffer's head and the next commits
/// reuse pages already touched; with more, the dropped bytes stay where
/// they lay, dead, until the buffer empties. Moved whatever their size,
/// the bytes still held were megabytes on the writer's path at a seal's
/// landing.
pub(super) const HOLD_COMPACT: usize = 64 << 10;

/// How much of its committed frames the log holds in the process, where
/// the policy is to hold them (`SyncPolicy::Explicit`,
/// `Options::wal_hold_bytes`); none under a policy that writes every
/// commit.
pub(super) fn wal_hold(opts: &Options) -> Option<(usize, bool)> {
    matches!(opts.sync, SyncPolicy::Explicit).then_some((opts.wal_hold_bytes, opts.held_frames))
}

/// The largest commit that pre-writes, and that counts toward a run
/// (`Wal::put_out`). Six mebibytes of commits of one
/// size, appended against pre-written a megabyte at a step
/// (`bench/examples/walsync.rs`), read the pre-written log ahead up to
/// forty kilobytes a commit in two sittings, 1.1-1.8x, level at
/// forty-eight in one of them, behind from fifty-six in both, and at
/// 0.6-0.85x of the appended log from eighty up; a write mix's commit of
/// a hundred writes is seventeen kilobytes and a load's of a thousand a
/// hundred and thirty.
pub(super) const WAL_AHEAD_COMMIT: u64 = 32 << 10;

/// The WAL file starts with eight bytes, this name and a kind byte, so a
/// file from before frames carried a kind byte, before CRCs were seeded by
/// file id, or before the CRC moved from the frame to the batch, is refused
/// by name rather than replayed as something else. The kind says what a
/// gap in the sequence at the file's start means. `WAL_CHAINED`: every
/// frame of the file before it was behind a barrier when this one began,
/// or there was no file before it, so a gap there is a record lost and the
/// open refuses. `WAL_LOOSE`: the file before it still held frames no sync
/// had covered when this one began, frames a power loss can take while
/// keeping this file's, so a gap there is where the log ends. A rotation
/// writes the kind the policy left it, and the first sync by policy after
/// a loose rotation syncs the file left loose and rewrites the kind as
/// chained, since a gap there is damage again from then on
/// (`Db::sync_wal`). Every file from before the kind byte could say
/// otherwise reads as chained, which is what its rotation did.
///
/// `WAL_LOOSE_RUN`: a run of ordered ingest closed before this file's
/// first frame with records no sync had covered. A run takes sequence
/// numbers as frames do and keeps its records in a file of its own
/// (`Db::commit_direct`), so the frames after it begin past a gap that
/// only the run's file fills, and a power loss can take that file's end,
/// or the whole of it, while keeping these frames. A gap at this file's
/// start that no run fills is where the log ends, whether or not a file
/// stands before it: the file before may have retired behind a seal that
/// covered its frames while the run after them was still unsynced. The
/// first sync by policy syncs the runs left so and chains the header, as
/// it does a loose file's.
pub(super) const WAL_HEAD: &[u8; 7] = b"SUPDBWL";
/// The name of a log under a cipher, with the kind byte after it as after
/// the plain name, then in the clear the id of the file the header was
/// written for, and the file's key wrapped as of that id and that kind: a
/// log of either sort is refused by name where the other is expected.
pub(super) const WAL_HEAD_SEALED: &[u8; 7] = b"SUPDBWF";
/// v0.1.0's name of a log under a cipher, whose header holds no link and a
/// wrap of that release's form: read where one stands, and written only
/// where such a file is chained (`Wal::chain`).
pub(super) const WAL_HEAD_SEALED_V2: &[u8; 7] = b"SUPDBWE";
/// Where a sealed header's id lies; after it, in this layout's header, the
/// file's link to the history before it (`vault::Link`), and then the
/// wrapped key.
pub(super) const WAL_SEALED_ID: usize = WAL_MAGIC.len();
pub(super) const WAL_SEALED_LINK: usize = WAL_SEALED_ID + 8;
pub(super) const WAL_SEALED_LEN: usize = WAL_SEALED_LINK + vault::TAG_LEN + vault::WRAPPED;
/// v0.1.0's sealed header: the id and then a wrap of that release's form.
pub(super) const WAL_SEALED_LEN_V2: usize = WAL_SEALED_ID + 8 + vault::WRAPPED_V2;

/// The length of the sealed header of the file whose cipher is `enc`:
/// of this layout where the file has a link, and v0.1.0's where not.
#[cfg(feature = "cipher")]
pub(super) fn wal_sealed_len(enc: &vault::LogCipher) -> usize {
    if enc.link().is_some() {
        WAL_SEALED_LEN
    } else {
        WAL_SEALED_LEN_V2
    }
}
pub(super) const WAL_CHAINED: u8 = 4;
pub(super) const WAL_LOOSE: u8 = 5;
pub(super) const WAL_LOOSE_RUN: u8 = 6;
/// The header of a file begun on a chained boundary.
pub(super) const WAL_MAGIC: &[u8; 8] = b"SUPDBWL\x04";

pub(super) fn wal_header(kind: u8) -> [u8; 8] {
    let mut h = [0u8; 8];
    h[..WAL_HEAD.len()].copy_from_slice(WAL_HEAD);
    h[WAL_HEAD.len()] = kind;
    h
}

/// The kind byte's bit for a file laid in pages (`WAL_PAGE`): every page
/// begins with a header that says how far the log was durable when the
/// page was begun (`wal_page_header`), and the frames, or under a cipher
/// the sealed records, are laid around the headers as one stream.
pub(super) const WAL_PAGED: u8 = 0x10;
/// A log file's page, and the header at its first byte -- in page 0, past
/// the file's own header.
pub(super) const WAL_PAGE: u64 = 4096;
pub(super) const WAL_PAGE_HEAD: usize = 16;
pub(super) const WAL_PAGE_MAGIC: [u8; 4] = *b"SUPG";

/// The header of page `page` of the log file of id `id`: its magic, the
/// sequence `durable` below which every commit was on the device when it
/// was laid out, and a CRC over the two, the file's id and the page's
/// index, seeded by the file's seed, so that a page of another file, of
/// another life of this one or of another place in it does not check out.
pub(super) fn wal_page_header(id: u64, page: u64, durable: u64) -> [u8; WAL_PAGE_HEAD] {
    let mut h = [0u8; WAL_PAGE_HEAD];
    h[..4].copy_from_slice(&WAL_PAGE_MAGIC);
    h[4..12].copy_from_slice(&durable.to_le_bytes());
    let c = wal_page_check(&h[..12], id, page);
    h[12..].copy_from_slice(&c.to_le_bytes());
    h
}

pub(super) fn wal_page_check(head: &[u8], id: u64, page: u64) -> u32 {
    let mut b = [0u8; 28];
    b[..12].copy_from_slice(head);
    b[12..20].copy_from_slice(&id.to_le_bytes());
    b[20..].copy_from_slice(&page.to_le_bytes());
    crc32(&b) ^ wal_seed(id)
}

/// The sequence a page header names, where it is the header of page `page`
/// of the file of id `id`; none for any other bytes.
pub(super) fn wal_page_durable(h: &[u8], id: u64, page: u64) -> Option<u64> {
    let h = h.get(..WAL_PAGE_HEAD)?;
    let c = u32::from_le_bytes(h[12..].try_into().unwrap());
    (h[..4] == WAL_PAGE_MAGIC && wal_page_check(&h[..12], id, page) == c)
        .then(|| u64::from_le_bytes(h[4..12].try_into().unwrap()))
}

/// Of a paged log file's bytes, `file`, whose own header is `head` bytes
/// long, the greatest sequence a page header that checks out names: the
/// headers of pages 1 on wherever the file's first sector is, and page 0's
/// where its header says the file is paged.
pub(super) fn wal_pages_durable(file: &[u8], id: u64, head: Option<usize>) -> u64 {
    let first = head
        .and_then(|h| file.get(h..))
        .and_then(|b| wal_page_durable(b, id, 0));
    wal_pages_named(file, id, 1..u64::MAX).max(first.unwrap_or(0))
}

/// `wal_pages_durable` of the pages `pages`, those of them the file has,
/// whose headers stand at their first byte: every page but the first.
pub(super) fn wal_pages_named(file: &[u8], id: u64, pages: std::ops::Range<u64>) -> u64 {
    let mut most = 0;
    for page in pages {
        let Some(b) = file.get((page * WAL_PAGE) as usize..) else {
            break;
        };
        if let Some(d) = wal_page_durable(b, id, page) {
            most = most.max(d);
        }
    }
    most
}

/// A paged file's offset `f`, where the stream's bytes stand, as an offset
/// of the stream: the file's offset less the page headers before it. The
/// stream begins where an unpaged file's frames do, past the file's header.
#[cfg(any(feature = "cipher", test))]
pub(super) fn wal_stream_at(f: u64) -> u64 {
    let (k, o) = (f / WAL_PAGE, f % WAL_PAGE);
    f - WAL_PAGE_HEAD as u64 * (k + u64::from(o != 0))
}

/// The file's offset of the end of a stream's first `s` bytes in a paged
/// file whose own header is `head` long: `wal_stream_at`'s inverse, an end
/// at a page's end being that page's end and not the next page's stream.
#[cfg(any(feature = "cipher", test))]
pub(super) fn wal_file_end(s: u64, head: u64) -> u64 {
    let room = WAL_PAGE - WAL_PAGE_HEAD as u64;
    if s <= head {
        return head + WAL_PAGE_HEAD as u64;
    }
    if s <= room {
        return s + WAL_PAGE_HEAD as u64;
    }
    let past = s - room;
    let (k, r) = ((past - 1) / room + 1, (past - 1) % room + 1);
    k * WAL_PAGE + WAL_PAGE_HEAD as u64 + r
}

/// Where the page holding the paged file's offset `at` begins as a write
/// from its start writes it: its header, which in page 0 follows the
/// file's own header of `head` bytes, page 0's among them.
pub(super) fn wal_page_from(at: u64, head: u64) -> u64 {
    if at < WAL_PAGE {
        head - WAL_PAGE_HEAD as u64
    } else {
        at / WAL_PAGE * WAL_PAGE
    }
}

/// The page of a paged file's end kept in `tail` (`Wal::tail`) after a
/// write of `bytes` at `at` to `end` landed, the file's own header `head`
/// bytes long: `bytes` what the write handed the file from `at`, the page
/// it rode from before them not among them, and `header` written at its
/// page's start where it rode (`Wal::ride`). The sealed log's; the plain
/// log's write keeps its own (`Wal::put_out`).
#[cfg(feature = "cipher")]
#[inline]
pub(super) fn wal_keep_tail(
    tail: &mut Vec<u8>,
    head: u64,
    at: u64,
    end: u64,
    bytes: &[u8],
    header: Option<[u8; WAL_PAGE_HEAD]>,
) {
    let from = wal_page_from(end, head);
    if end.is_multiple_of(WAL_PAGE) {
        tail.clear();
    } else if from >= at {
        tail.clear();
        tail.extend_from_slice(&bytes[(from - at) as usize..(end - at) as usize]);
    } else {
        tail.extend_from_slice(&bytes[..(end - at) as usize]);
        if let Some(h) = header {
            tail[..WAL_PAGE_HEAD].copy_from_slice(&h);
        }
    }
}

/// The slices a write of the log hands the file on the stack
/// (`Wal::put_out`): the page it rides from, two; a page's header and the
/// stretch behind it, two a page; the pad's zeros.
pub(super) const WAL_SLICES: usize = 8;

/// The slices of a write of the log (`Wal::put_out`), as the positioned
/// write takes them, held on the stack up to `WAL_SLICES` and in a vector
/// past them, and the bytes they hold.
pub(super) struct WalSlices<'a> {
    pub(super) held: [std::io::IoSlice<'a>; WAL_SLICES],
    pub(super) more: Vec<std::io::IoSlice<'a>>,
    pub(super) n: usize,
    pub(super) bytes: usize,
}

impl<'a> WalSlices<'a> {
    #[inline]
    pub(super) fn new() -> WalSlices<'a> {
        WalSlices {
            held: [std::io::IoSlice::new(&[]); WAL_SLICES],
            more: Vec::new(),
            n: 0,
            bytes: 0,
        }
    }

    #[inline]
    pub(super) fn push(&mut self, part: &'a [u8]) {
        let part = std::io::IoSlice::new(part);
        self.bytes += part.len();
        if self.n < WAL_SLICES {
            self.held[self.n] = part;
        } else {
            if self.n == WAL_SLICES {
                self.more.extend_from_slice(&self.held);
            }
            self.more.push(part);
        }
        self.n += 1;
    }

    #[inline]
    pub(super) fn slices(&mut self) -> &mut [std::io::IoSlice<'a>] {
        if self.n <= WAL_SLICES {
            &mut self.held[..self.n]
        } else {
            &mut self.more
        }
    }
}

/// Zeros a write of the log pads its last page with (`Wal::put_out`), at
/// most a page's less a byte.
pub(super) static WAL_ZEROS: [u8; zselect::PAGE as usize] = [0; zselect::PAGE as usize];

/// `bytes` of the stream laid into `out` at the paged file's offset `at`:
/// a page header before the first byte of each page they begin, naming
/// `durable`. The file's offset where they end, and the headers laid.
#[cfg(any(feature = "cipher", test))]
pub(super) fn wal_lay(
    out: &mut Vec<u8>,
    at: u64,
    bytes: &[u8],
    id: u64,
    durable: u64,
) -> (u64, u64) {
    let mut f = at;
    let mut i = 0;
    let mut laid = 0;
    while i < bytes.len() {
        if f.is_multiple_of(WAL_PAGE) {
            out.extend_from_slice(&wal_page_header(id, f / WAL_PAGE, durable));
            f += WAL_PAGE_HEAD as u64;
            laid += 1;
        }
        let n = (bytes.len() - i).min((WAL_PAGE - f % WAL_PAGE) as usize);
        out.extend_from_slice(&bytes[i..i + n]);
        i += n;
        f += n as u64;
    }
    (f, laid)
}

/// A paged file's bytes as its stream, copied out: its own header, then
/// every byte that is no page header. What the walks of a paged file where
/// it lies are held to (`Wal::replay_frames`, `vault::LogStream`), and
/// what they were before.
#[cfg(test)]
pub(super) fn wal_unlay(file: &[u8], head: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(file.len());
    out.extend_from_slice(&file[..head.min(file.len())]);
    let mut f = head + WAL_PAGE_HEAD;
    while f < file.len() {
        let page_end = ((f as u64 / WAL_PAGE + 1) * WAL_PAGE) as usize;
        let e = page_end.min(file.len());
        out.extend_from_slice(&file[f..e]);
        f = e + WAL_PAGE_HEAD;
    }
    out
}

#[cfg(test)]
thread_local! {
    /// The headers and bodies `Laid::gather` copied on this thread, which
    /// a test of the walk holds to the frames that cross a page's end.
    pub(super) static GATHERED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A log's frames where they lie (`Wal::replay_frames`): a plain stream,
/// or, `paged`, a paged file's own bytes, its stream in stretches between
/// page headers. A place in it is an offset of `buf` at which the stream
/// stands, never inside a page header.
#[derive(Clone, Copy)]
pub(super) struct Laid<'a> {
    pub(super) buf: &'a [u8],
    pub(super) paged: bool,
}

impl Laid<'_> {
    /// Where the stretch of stream that holds the place `q` ends: its
    /// page's end or the file's, and a plain stream's end.
    #[inline]
    pub(super) fn stretch(&self, q: usize) -> usize {
        if self.paged {
            (((q as u64 / WAL_PAGE + 1) * WAL_PAGE) as usize).min(self.buf.len())
        } else {
            self.buf.len()
        }
    }

    /// The place of the stream's next byte after a read that ended at `e`:
    /// past the next page's header where `e` is a page's end.
    #[inline]
    pub(super) fn past(&self, e: usize) -> usize {
        if self.paged && (e as u64).is_multiple_of(WAL_PAGE) {
            e + WAL_PAGE_HEAD
        } else {
            e
        }
    }

    /// The CRC of the stream from the place `q` to the place `to`: the
    /// whole pages of a paged file four at a time, each page's own CRC by
    /// one of four chains that wait on none of the others
    /// (`block::crc32_x4`), put together after (`block::crc32_combine`),
    /// and what is left of it a stretch at a time.
    #[inline]
    pub(super) fn crc(&self, mut q: usize, to: usize) -> u32 {
        const PAGE: usize = WAL_PAGE as usize;
        const ROOM: usize = PAGE - WAL_PAGE_HEAD;
        let mut have = 0u32;
        while q < to {
            if self.paged && q % PAGE == WAL_PAGE_HEAD && to - q >= 4 * PAGE - WAL_PAGE_HEAD {
                let page = |i: usize| &self.buf[q + i * PAGE..][..ROOM];
                for c in block::crc32_x4([page(0), page(1), page(2), page(3)]) {
                    have = block::crc32_combine(have, c, ROOM as u64);
                }
                q += 4 * PAGE;
                continue;
            }
            let e = self.stretch(q).min(to);
            have = block::crc32_resume(have, &self.buf[q..e]);
            q = if e < to { self.past(e) } else { e };
        }
        have
    }

    /// The stream's bytes from the place `q` to the file's end.
    #[cold]
    pub(super) fn left(&self, q: usize) -> usize {
        let len = self.buf.len();
        if q >= len {
            return 0;
        }
        let page = WAL_PAGE as usize;
        let (pq, pl) = (q / page, len / page);
        if !self.paged || pq == pl {
            return len - q;
        }
        ((pq + 1) * page - q)
            + (pl - pq - 1) * (page - WAL_PAGE_HEAD)
            + (len % page).saturating_sub(WAL_PAGE_HEAD)
    }

    /// `n` bytes of the stream from the place `q`, across the page headers
    /// among them, appended to `out`: answers where the last one ends, or
    /// none where the file ends first.
    #[cold]
    pub(super) fn gather(&self, mut q: usize, mut n: usize, out: &mut Vec<u8>) -> Option<usize> {
        loop {
            if q >= self.buf.len() {
                return None;
            }
            let e = self.stretch(q);
            let take = n.min(e - q);
            out.extend_from_slice(&self.buf[q..q + take]);
            n -= take;
            if n == 0 {
                #[cfg(test)]
                GATHERED.with(|g| g.set(g.get() + 1));
                return Some(q + take);
            }
            if !self.paged {
                return None;
            }
            q = e + WAL_PAGE_HEAD;
        }
    }

    /// Where the stream's `n` bytes from the place `q` end; none where the
    /// file ends first. By the pages between the two and not page by page:
    /// a look for a first batch (`LogFrames::behind`) asks it of every
    /// length a value's bytes happen to name.
    pub(super) fn skip(&self, q: usize, n: usize) -> Option<usize> {
        const PAGE: usize = WAL_PAGE as usize;
        const ROOM: usize = PAGE - WAL_PAGE_HEAD;
        let here = PAGE - q % PAGE;
        let end = if !self.paged || n <= here {
            q.checked_add(n)?
        } else {
            let past = n - here - 1;
            (q / PAGE + 1 + past / ROOM) * PAGE + WAL_PAGE_HEAD + past % ROOM + 1
        };
        (q < self.buf.len() && end <= self.buf.len()).then_some(end)
    }

    /// The stream's bytes from the place `q` that fill `out`; none where the
    /// file ends first.
    fn read(&self, mut q: usize, mut out: &mut [u8]) -> Option<()> {
        while !out.is_empty() {
            let e = self.stretch(q);
            if q >= e {
                return None;
            }
            let (now, then) = out.split_at_mut(out.len().min(e - q));
            now.copy_from_slice(&self.buf[q..q + now.len()]);
            q = self.past(q + now.len());
            out = then;
        }
        Some(())
    }

    /// The header of the frame at `p`, which the stretch that ends at `e`
    /// does not hold with a byte of its body behind it, and where it ends;
    /// none where the stream ends first.
    #[cold]
    fn header(&self, p: usize, e: usize) -> Option<([u8; FRAME_HEADER], usize)> {
        if p + FRAME_HEADER == e {
            return Some((self.buf[p..e].try_into().unwrap(), e));
        }
        let mut h = Vec::with_capacity(FRAME_HEADER);
        let e = self.gather(p, FRAME_HEADER, &mut h)?;
        Some((h[..].try_into().unwrap(), e))
    }

    /// The frame at `p`, whatever it holds and whatever holds it to
    /// anything: none where no frame lies whole there.
    fn frame(&self, p: usize) -> Option<Framed> {
        let e = self.stretch(p);
        let (h, e) = if p + FRAME_HEADER < e {
            (
                self.buf[p..p + FRAME_HEADER].try_into().unwrap(),
                p + FRAME_HEADER,
            )
        } else {
            self.header(p, e)?
        };
        let len = u32::from_le_bytes(h[..4].try_into().unwrap()) as usize;
        let body = self.past(e);
        if len < 9 || self.left(body) < len {
            return None;
        }
        let mut nine = [0; 9];
        self.read(body, &mut nine)?;
        Some(Framed {
            len,
            crc: u32::from_le_bytes(h[4..].try_into().unwrap()),
            seq: u64::from_le_bytes(nine[..8].try_into().unwrap()),
            kind: nine[8],
            body,
            end: self.skip(body, len)?,
        })
    }

    /// The numbers of the record frames from the place `q` to the place
    /// `to`, over which a commit frame verified.
    #[cold]
    fn numbers(&self, mut q: usize, to: usize) -> Vec<u64> {
        let mut all = Vec::new();
        while let Some(f) = (q < to).then(|| self.frame(q)).flatten() {
            if matches!(f.kind, WAL_PUT | WAL_DEL) {
                all.push(f.seq);
            }
            q = self.past(f.end);
        }
        all
    }
}

/// A frame as `Laid::frame` reads one.
struct Framed {
    /// The length of its body.
    len: usize,
    crc: u32,
    seq: u64,
    kind: u8,
    /// Where its body begins, and where it ends.
    body: usize,
    end: usize,
}

/// The numbers of the frames of a batch that verified: its records' and,
/// last, its commit frame's.
enum Numbers {
    /// Each one past the one before it, from the first to the last, as a
    /// writer numbers them.
    Rising(u64, u64),
    /// As they stand, for a batch numbered any other way.
    Listed(Vec<u64>, u64),
}

impl Numbers {
    /// The first of them at `from` or past it.
    fn applied(&self, from: u64) -> Option<u64> {
        match self {
            &Numbers::Rising(first, last) => (last >= from).then(|| first.max(from)),
            Numbers::Listed(records, last) => {
                let mut all = records.iter().chain(std::iter::once(last));
                all.find(|&&s| s >= from).copied()
            }
        }
    }

    /// The first of a record at `floor` or past it and below `from`.
    fn between(&self, floor: u64, from: u64) -> Option<u64> {
        match self {
            &Numbers::Rising(first, last) => Some(first.max(floor)).filter(|&s| s < last.min(from)),
            Numbers::Listed(records, _) => {
                records.iter().find(|&&s| s < from && s >= floor).copied()
            }
        }
    }

    /// The number after the last of them, where those at `from` or past it
    /// go on from `next` one after another, and `next` where there are none;
    /// no answer where one is missing, or where they end at the last number
    /// there is, which no writer comes to and the bytes of a value can name.
    fn follow(&self, mut next: u64, from: u64) -> Option<u64> {
        match self {
            &Numbers::Rising(first, last) => {
                if last < from {
                    return Some(next);
                }
                last.checked_add(1).filter(|_| first.max(from) == next)
            }
            Numbers::Listed(records, last) => {
                let all = records.iter().chain(std::iter::once(last));
                for &s in all.filter(|&&s| s >= from) {
                    if s != next {
                        return None;
                    }
                    next = next.checked_add(1)?;
                }
                Some(next)
            }
        }
    }
}

/// A log file's frames, and what a walk holds them to
/// (`Wal::replay_frames`): the same for every batch of the file, wherever
/// in it a walk begins.
#[derive(Clone, Copy)]
pub(super) struct LogFrames<'a> {
    pub(super) laid: Laid<'a>,
    pub(super) id: u64,
    /// Whether the header says that what came before the file was left
    /// unsynced, and may have been lost: the log then ends before it
    /// (`Wal::replay`).
    loose: bool,
    /// Where the first frame begins: behind the file's header, and in a
    /// paged file behind page 0's.
    start: usize,
    /// The sequence the walk applies from, and the one the log it is of
    /// begins at (`Wal::replay`).
    pub(super) from: u64,
    floor: u64,
}

impl<'a> LogFrames<'a> {
    /// The frames of the log file of id `id` whose bytes are `buf`, by its
    /// header; none where a power loss tore that.
    pub(super) fn of(
        buf: &'a [u8],
        paged: bool,
        id: u64,
        from: u64,
        floor: u64,
        first: bool,
    ) -> Result<Option<LogFrames<'a>>> {
        // A file shorter than the header but a prefix of it is a header a
        // power loss tore before its first barrier -- a WAL with nothing in
        // it, not a foreign one. The caller truncates it and the header is
        // rewritten.
        if buf.len() < WAL_MAGIC.len() {
            if WAL_HEAD.starts_with(&buf[..buf.len().min(WAL_HEAD.len())]) {
                return Ok(None);
            }
            return Err(err("not a supdb WAL: the header is missing or not a log's"));
        }
        let Some(kind) = wal_kind(&buf[..WAL_MAGIC.len()]) else {
            return Err(wal_kind_unread(id, &buf[..WAL_MAGIC.len()]));
        };
        Ok(Some(LogFrames {
            laid: Laid { buf, paged },
            id,
            loose: (kind == WAL_LOOSE && !first) || kind == WAL_LOOSE_RUN,
            start: WAL_MAGIC.len() + if paged { WAL_PAGE_HEAD } else { 0 },
            from,
            floor,
        }))
    }

    /// The same frames in `buf`, another mapping of the file.
    pub(super) fn over<'b>(&self, buf: &'b [u8]) -> LogFrames<'b> {
        let &LogFrames {
            laid: Laid { paged, .. },
            id,
            loose,
            start,
            from,
            floor,
        } = self;
        LogFrames {
            laid: Laid { buf, paged },
            id,
            loose,
            start,
            from,
            floor,
        }
    }

    /// Where a walk of the whole file begins.
    pub(super) fn begin(&self) -> Stand {
        Stand {
            end: self.start,
            next: self.from,
        }
    }

    /// The pages the file's frames reach over, as near as a look at a few of
    /// their headers says: the last whose header is this file's, by halving,
    /// where the room a writer keeps ahead of its end, or a last life's
    /// pages, stand past it. None where the file has no pages.
    pub(super) fn pages(&self) -> usize {
        let Laid { buf, paged } = self.laid;
        if !paged {
            return 0;
        }
        let named = |k: usize| {
            buf.get(k * WAL_PAGE as usize..)
                .and_then(|h| wal_page_durable(h, self.id, k as u64))
                .is_some()
        };
        let (mut held, mut past) = (0, buf.len().div_ceil(WAL_PAGE as usize));
        while past - held > 1 {
            let k = held + (past - held) / 2;
            if named(k) {
                held = k;
            } else {
                past = k;
            }
        }
        held + 1
    }

    /// Where a walk stands behind the first commit frame that begins at the
    /// place `at` or past it, and before `stop`: found with nothing known of
    /// what comes before, by trying each place for frames that follow one
    /// another, one number after another, up to a commit frame whose own
    /// checksum holds. A value can hold bytes that read so, and the frame
    /// found need not be the first: whoever walks on from here holds it to
    /// where the walk of what comes before arrives.
    pub(super) fn behind(&self, at: usize, stop: usize) -> Option<Stand> {
        let seed = wal_seed(self.id);
        let end = stop.min(self.laid.buf.len());
        let mut p = self.laid.past(at);
        // The places tried before the look is given up, a small share of
        // the stretch's bytes, so that a look that finds nothing is less
        // work than the walk it is to share out. The first frame is no
        // further than the record is long that `at` falls in: a stretch
        // that begins in a value longer than this is walked by whoever
        // walks what comes before it.
        for _ in 0..(end.saturating_sub(at) / 32).max(WAL_PAGE as usize) {
            if p >= end {
                break;
            }
            let (mut q, mut want, mut links) = (p, None, 0);
            while let Some(f) = (q < end).then(|| self.laid.frame(q)).flatten() {
                if want.is_some_and(|w| w != f.seq) {
                    break;
                }
                match f.kind {
                    WAL_COMMIT if f.len == WAL_COMMIT_BODY => {
                        let mut body = [0; WAL_COMMIT_BODY];
                        let whole = self.laid.read(f.body, &mut body).is_some();
                        let own = whole && crc32(&body) ^ seed == f.crc;
                        let Some(next) = f.seq.checked_add(1).filter(|_| own) else {
                            break;
                        };
                        // Over batches the walk is not to apply it comes
                        // by with the number it began with.
                        let next = next.max(self.from);
                        return Some(Stand { end: f.end, next });
                    }
                    WAL_PUT | WAL_DEL if f.crc == 0 => {}
                    _ => break,
                }
                want = Some(f.seq.wrapping_add(1));
                links += 1;
                q = self.laid.past(f.end);
            }
            // Frames that followed one another and then did not are not gone
            // through again from the next byte on.
            p = if links > 1 { q } else { self.laid.past(p + 1) };
        }
        None
    }
}

/// Where a walk of a log stands between two batches: where the last whole
/// one ends in the file, and the sequence that comes next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Stand {
    pub(super) end: usize,
    pub(super) next: u64,
}

/// What a walk of a log's frames came to (`Wal::replay_frames`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Reached {
    pub(super) next: u64,
    pub(super) end: usize,
    /// Whether the log ended at the file's start (`Wal::replay`).
    pub(super) ended: bool,
    /// Where the commit frame lies that the walk was asked to stop behind;
    /// none where the log ended before one.
    pub(super) stopped: Option<usize>,
}

impl Reached {
    fn to(end: usize, next: u64, stopped: Option<usize>) -> Reached {
        Reached {
            next,
            end,
            ended: false,
            stopped,
        }
    }

    fn ended(start: usize, next: u64) -> Reached {
        Reached {
            next,
            end: start,
            ended: true,
            stopped: None,
        }
    }
}

/// How the frame of a record lies that a walk of a log hands over.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lies {
    /// One run of the file's bytes, from here on.
    InFile(usize),
    /// In the file, its header at one page's end and its body whole in the
    /// next, from here on.
    Parted(usize),
    /// Gathered in the spill (`Keeper::spill`), from here on.
    InSpill(usize),
}

/// Where a walk of a log has a record: its frame, and where its key and its
/// value begin and its value ends, in the file's bytes or in the spill.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub(super) frame: Lies,
    pub(super) key: usize,
    pub(super) value: usize,
    pub(super) end: usize,
}

impl Place {
    fn gathered(&self) -> bool {
        matches!(self.frame, Lies::InSpill(_))
    }
}

/// What takes the records a walk of a log comes to (`Wal::replay_frames`).
///
/// The walk hands each over as it reads it, when the checksum its batch
/// stands or falls by is still to come, and says at the batch's commit frame
/// whether they are the log's. So what they are kept in can be written in
/// the one pass, or wait for that word, as the keeper likes.
pub(super) trait Keeper {
    /// Where the walk gathers the frames that do not lie whole in a page,
    /// one behind another as a log without pages holds them.
    fn spill(&mut self) -> &mut Vec<u8>;

    /// The next record of the batch being read, of kind `kind` and sequence
    /// `seq`, at `at` in the file's bytes, `buf`, or in the spill.
    fn record(&mut self, kind: u8, seq: u64, at: Place, buf: &[u8]);

    /// The records since the last batch are the log's.
    fn batch(&mut self, buf: &[u8]);

    /// The walk is over, and the records since the last batch are nobody's.
    fn lost(&mut self, buf: &[u8]);
}

/// The records of a replay, each handed on once its batch is whole.
struct Laying<F> {
    /// The batch being read: kind, sequence, and where its key and value
    /// lie, so nothing is copied but a frame that crosses a page's end.
    batch: Vec<(u8, u64, bool, usize, usize, usize)>,
    spill: Vec<u8>,
    apply: F,
}

impl<F: FnMut(u8, u64, &[u8], &[u8])> Laying<F> {
    fn new(apply: F) -> Laying<F> {
        Laying {
            batch: Vec::new(),
            spill: Vec::new(),
            apply,
        }
    }
}

impl<F: FnMut(u8, u64, &[u8], &[u8])> Keeper for Laying<F> {
    fn spill(&mut self) -> &mut Vec<u8> {
        &mut self.spill
    }

    #[inline(always)]
    fn record(&mut self, kind: u8, seq: u64, at: Place, _: &[u8]) {
        self.batch
            .push((kind, seq, at.gathered(), at.key, at.value, at.end));
    }

    #[inline(always)]
    fn batch(&mut self, buf: &[u8]) {
        for &(k, s, g, ks, ke, ve) in &self.batch {
            let src: &[u8] = if g { &self.spill } else { buf };
            (self.apply)(k, s, &src[ks..ke], &src[ke..ve]);
        }
        self.batch.clear();
        self.spill.clear();
    }

    fn lost(&mut self, _: &[u8]) {}
}

/// The kind byte of a header, the paged bit taken off, or none for bytes
/// that are not a WAL's header.
pub(super) fn wal_kind(header: &[u8]) -> Option<u8> {
    wal_kind_named(WAL_HEAD, header).map(|k| k & !WAL_PAGED)
}

/// The refusal of a log file whose header this release does not read: one
/// that names a log, of a kind no release this one knows writes -- an
/// older format's or a newer release's, which an error says either way,
/// so that a store a newer release left is not told its log is old --
/// and any other bytes, which are not a log's.
#[cold]
pub(super) fn wal_kind_unread(id: u64, header: &[u8]) -> std::io::Error {
    if header.len() >= WAL_MAGIC.len()
        && (header.starts_with(WAL_HEAD)
            || header.starts_with(WAL_HEAD_SEALED)
            || header.starts_with(WAL_HEAD_SEALED_V2))
    {
        return std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "wal-{id:08}'s header is of kind {}, which this release does not read: a log \
                 of an older format or a newer release's; nothing was removed",
                header[WAL_HEAD.len()]
            ),
        );
    }
    err("not a supdb WAL: the header is missing or not a log's")
}

/// Whether a header's kind says the file is paged.
pub(super) fn wal_paged(header: &[u8]) -> bool {
    header
        .get(WAL_HEAD.len())
        .is_some_and(|k| k & WAL_PAGED != 0)
}

/// `wal_kind` for a log of the name `head`: the plain one's, or a sealed
/// one's, as the byte stands, the paged bit with it.
pub(super) fn wal_kind_named(head: &[u8; 7], header: &[u8]) -> Option<u8> {
    if header.len() < WAL_MAGIC.len() || &header[..WAL_HEAD.len()] != head {
        return None;
    }
    match header[WAL_HEAD.len()] {
        k if matches!(k & !WAL_PAGED, WAL_CHAINED | WAL_LOOSE | WAL_LOOSE_RUN) => Some(k),
        _ => None,
    }
}

/// The least a power cut loses of a file at once: a sector, of 512 bytes
/// on every block device; a filesystem's block is a whole number of them.
pub(super) const WAL_LOST_SECTOR: usize = 512;

/// Whether a log file's bytes begin with a sector of zeroes, or are zeroes
/// all through where shorter: the first page of a file no fdatasync ever
/// covered, lost by a power cut that kept the file's size -- a store just
/// created, a file a rotation began, a log under a direct run whose own
/// file was synced at every commit -- which is a log with nothing in it.
/// No write puts zeroes there, plain or sealed, and an fdatasync covers
/// the header with the frames, so no frame behind such a sector was ever
/// acknowledged. A zero header over a first sector that holds anything
/// else is not a lost page, and stays refused as a header that is not a
/// log's. A file `Options::recycle_wal` writes through to its length
/// before its first use was synced with its header, so a crash leaves it
/// whole there, and so does a recycled file's header, rewritten in place
/// over one an earlier life synced; a file the open itself begins is not
/// written through, and reads by this rule as any fresh file does.
/// Whether a log file of id `id` whose first sector is zeroes holds a commit
/// frame that verifies anywhere behind it (`wal_head_lost`): a power cut
/// that kept a page of frames no sync covered leaves one, and so does
/// damage to a synced first sector over frames that were acknowledged, and
/// the file cannot say which, since the policy that wrote it was the last
/// life's. Every offset is tried, the sector having taken the first
/// frame's length with it; a commit frame's CRC is seeded by the file's id
/// (`wal_seed`), so another file's frames do not verify here.
pub(super) fn wal_commit_behind(buf: &[u8], id: u64) -> bool {
    let seed = wal_seed(id);
    let from = WAL_MAGIC.len();
    if buf.len() < from + FRAME_HEADER + 13 {
        return false;
    }
    (from..=buf.len() - FRAME_HEADER - 13).any(|p| {
        u32::from_le_bytes(buf[p..p + 4].try_into().unwrap()) == 13 && {
            let body = &buf[p + FRAME_HEADER..p + FRAME_HEADER + 13];
            body[8] == WAL_COMMIT
                && crc32(body) ^ seed == u32::from_le_bytes(buf[p + 4..p + 8].try_into().unwrap())
        }
    })
}

/// The log files of `ids` in `dir` that `wal_commit_behind` finds a commit
/// behind a lost first sector in, each copied to `wal-<id>.aside` and
/// synced before the replay cuts it, so that a sector the device damaged
/// over acknowledged frames leaves them for someone to read. The open goes
/// on as it would without the copy: a power cut leaves the same bytes, and
/// a store it left must open. A copy, not a link, since the cut truncates
/// the inode. The count copied. A store under a cipher keeps no such copy:
/// a name the vault does not class is held in memory and lost at the close.
pub(super) fn wal_set_aside(dir: &Path, ids: &[u64]) -> Result<u64> {
    if vault::under(dir).is_some() {
        return Ok(0);
    }
    let mut n = 0;
    for &id in ids {
        let path = Db::wal_path(dir, id);
        // The sector first, and the megabytes behind it only where it is
        // lost: every open passes here, and read whole at each the logs a
        // killed store left took a seventh of its open's time.
        let Ok(mut f) = vault::open(&path) else {
            continue;
        };
        let mut bytes = Vec::with_capacity(WAL_LOST_SECTOR);
        let sector = (&mut f)
            .take(WAL_LOST_SECTOR as u64)
            .read_to_end(&mut bytes);
        if sector.is_err()
            || bytes.is_empty()
            || !wal_head_lost(&bytes)
            || f.read_to_end(&mut bytes).is_err()
            || !wal_commit_behind(&bytes, id)
        {
            continue;
        }
        let aside = dir.join(format!("wal-{id:08}.aside"));
        let mut f = vault::create(&aside)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        n += 1;
    }
    if n > 0 {
        vault::sync_dir(dir)?;
    }
    Ok(n)
}

pub(super) fn wal_head_lost(buf: &[u8]) -> bool {
    buf[..buf.len().min(WAL_LOST_SECTOR)]
        .iter()
        .all(|&b| b == 0)
}

/// The per-file CRC seed. Any mix that separates neighbouring ids will do;
/// this is splitmix64's finalizer.
pub(super) fn wal_seed(id: u64) -> u32 {
    let mut z = id.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)) as u32
}
/// What a sealed log's header holds (`Wal::sealed`), `C` the file's
/// cipher.
#[cfg(feature = "cipher")]
pub(super) enum Sealed<C> {
    /// A header a power loss tore before its first barrier: a log with
    /// nothing in it.
    Torn,
    /// The file's cipher and its kind.
    Open(C, u8),
    /// The header of another file of the store's, which an open reads as
    /// a log with nothing in it.
    Another,
}

#[cfg(feature = "cipher")]
pub(super) fn not_this_log() -> std::io::Error {
    err("not this store's log: the header is not a sealed log's, or was changed")
}

/// Frame kinds. A batch is the frames between commit frames, and replay
/// applies a batch only once its commit frame has been read intact.
pub(super) const WAL_PUT: u8 = 0;
/// The empty file a store leaves where it kept a directory failure it could
/// not guard (`Db::guard_names`): the next open guards every log file and
/// run temp name it lists, syncs the directory and removes it. Not under
/// a cipher, where a name the vault does not class is held in memory.
pub(super) const DIR_LOST_MARK: &str = "dir-lost";

/// `Db::fail_guard`'s values, a test's: the guard's link fails, or the
/// directory's fsync after the guards.
pub(super) const GUARD_FAIL_LINK: u8 = 1;
pub(super) const GUARD_FAIL_SYNC: u8 = 2;
/// `Db::fail_guard`'s seams: a name the guards are for is taken away
/// before its link, retired by the store as a landing retires it
/// (`Shared::note_retired`), or removed by someone else.
pub(super) const GUARD_RETIRED: u8 = 3;
pub(super) const GUARD_REMOVED: u8 = 4;

/// `Db::fail_log_sync`'s bits, a test's: which sync of the log fails next,
/// and whether a test watches the live file's (`Db::watch_log_sync`).
pub(super) const FAIL_SYNC_LIVE: u8 = 1;
pub(super) const FAIL_SYNC_LOOSE: u8 = 2;
pub(super) const FAIL_SYNC_DIR: u8 = 4;
pub(super) const WATCH_SYNC_LIVE: u8 = 8;

/// The most plaintext one sealed log record holds: its length's word.
#[cfg(feature = "cipher")]
pub(super) const RECORD_MAX: usize = u32::MAX as usize;

/// What the store answers once it has kept a failure it cannot take back
/// (`Db::lost`): what failed, `what`, and the failure `e`, of its kind and
/// with it as the source, after words that say what the store does about
/// it. Not itself marked a failed sync: it is the keeping's answer.
pub(super) fn kept_answer(what: &str, e: &std::io::Error) -> std::io::Error {
    crate::error::marked(
        crate::ErrorKind::Kept,
        vault::unmarked(vault::reworded(e, format!("{KEPT_PREFIX}: {what}: {e}"))),
    )
}

/// The words every kept failure's answer begins with (`kept_answer`).
pub(super) const KEPT_PREFIX: &str =
    "the store refuses every commit, sync, flush and settle until it is reopened";

/// What failed, as a kept failure names it: the log's sync or a write of
/// it that could not be put back (`Db::keep_lost`); a seal's step
/// (`Maint::stop_seals`); a manifest slot's write or fdatasync; any other
/// sync or barrier, which `vault` marks (`vault::SyncFailed`); and the
/// segment work's thread, gone (`Db::go_away`).
pub(super) const KEPT_LOG: &str =
    "the log may not hold what the store acknowledged after a device error";
pub(super) const KEPT_SEAL: &str = "a seal failed to make its segments durable";
pub(super) const KEPT_SLOT: &str = "a manifest slot failed to be written and synced";
pub(super) const KEPT_SYNC: &str = "a sync of the store's files failed";
pub(super) const KEPT_GONE: &str = "the store's segment work has stopped";

/// A kept answer again, for the next call (`Db::lost`): `io::Error` is
/// not `Clone`.
pub(super) fn kept_copy(e: &std::io::Error) -> std::io::Error {
    crate::error::marked(crate::ErrorKind::Kept, vault::copied(e))
}

pub(super) const WAL_DEL: u8 = 1;
pub(super) const WAL_COMMIT: u8 = 2;

/// `Wal::fail_next`'s value for a test's failed seal under a cipher.
#[cfg(feature = "cipher")]
pub(super) const SEAL_FAILS: usize = usize::MAX;

/// One frame appended to `pending` (`Wal::frame` says the layout), under
/// sequence number `seq` and the log's CRC seed, in the batch that begins
/// at `batch_at`: the commit frame's builder, and the definition a record
/// frame written in one reservation is held to (`wal_record`).
pub(super) fn wal_frame(
    pending: &mut Vec<u8>,
    batch_at: usize,
    seq: u64,
    seed: u32,
    kind: u8,
    key: &[u8],
    value: &[u8],
) {
    // From `batch_at`, `pending` holds exactly this batch's record frames:
    // the whole of it where `write` empties it at every commit, and what
    // follows the committed batches where the log holds them
    // (`SyncPolicy::Explicit`).
    let batch_crc = if kind == WAL_COMMIT {
        crc32(&pending[batch_at..]) ^ seed
    } else {
        0
    };
    let body_at = pending.len() + FRAME_HEADER;
    pending.extend_from_slice(&[0u8; FRAME_HEADER]);
    pending.extend_from_slice(&seq.to_le_bytes());
    pending.push(kind);
    if kind == WAL_COMMIT {
        pending.extend_from_slice(&batch_crc.to_le_bytes());
    } else {
        put_uvarint(pending, key.len() as u64);
        pending.extend_from_slice(key);
        if kind == WAL_PUT {
            pending.extend_from_slice(value);
        }
    }
    let body_len = (pending.len() - body_at) as u32;
    let crc = if kind == WAL_COMMIT {
        crc32(&pending[body_at..]) ^ seed
    } else {
        0
    };
    pending[body_at - 8..body_at - 4].copy_from_slice(&body_len.to_le_bytes());
    pending[body_at - 4..body_at].copy_from_slice(&crc.to_le_bytes());
}

/// A record frame of `Wal::frame`'s layout appended to `pending`, byte for
/// byte what `frame` makes of the same record under sequence number `seq`:
/// `value` is a put's and empty for a delete. One reservation and the bytes
/// written where they go, where `frame` grew the buffer seven times a
/// record and patched its head: 195 instructions a put's two frames, of
/// 1,213 (callgrind, `bench/examples/point_ops.rs`).
#[inline]
pub(super) fn wal_record(pending: &mut Vec<u8>, seq: u64, kind: u8, key: &[u8], value: &[u8]) {
    debug_assert!(kind == WAL_PUT || (kind == WAL_DEL && value.is_empty()));
    let klen = key.len();
    // The key length's uvarint, as `put_uvarint` writes it.
    let mut var = [0u8; 10];
    let mut vn = 0;
    let mut v = klen as u64;
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            var[vn] = b;
            vn += 1;
            break;
        }
        var[vn] = b | 0x80;
        vn += 1;
    }
    let body = 8 + 1 + vn + klen + value.len();
    let total = FRAME_HEADER + body;
    pending.reserve(total);
    let at = pending.len();
    // SAFETY: `total` bytes past the length are reserved above, and every
    // one of them is written below before the length covers it; the
    // sources are slices that cannot overlap the vector's spare capacity.
    unsafe {
        let p = pending.as_mut_ptr().add(at);
        std::ptr::copy_nonoverlapping((body as u32).to_le_bytes().as_ptr(), p, 4);
        // A record frame's CRC word is zero: the batch's is the commit
        // frame's.
        std::ptr::write_bytes(p.add(4), 0, 4);
        std::ptr::copy_nonoverlapping(seq.to_le_bytes().as_ptr(), p.add(8), 8);
        p.add(16).write(kind);
        let mut q = p.add(17);
        std::ptr::copy_nonoverlapping(var.as_ptr(), q, vn);
        q = q.add(vn);
        std::ptr::copy_nonoverlapping(key.as_ptr(), q, klen);
        q = q.add(klen);
        std::ptr::copy_nonoverlapping(value.as_ptr(), q, value.len());
        pending.set_len(at + total);
    }
}

/// What the log holds in the process goes to its file first
/// (`SyncPolicy::Explicit`), unsynced: a store dropped without its close
/// is left as a process that ended is under the policies that write every
/// commit, its commits in the file and none of them promised. A store
/// left as a crash leaves it is not dropped (`Db::crash`), and takes what
/// it held with it. A log whose failed write could not be cut back
/// (`stray`) writes nothing more: its file ends in bytes of that write,
/// and the held batches written after them would stand as a second copy
/// of what they begin, which a replay reads as a record lost.
impl Drop for Wal {
    fn drop(&mut self) {
        if self.stray {
            return;
        }
        let _ = self.spill();
    }
}

/// A log file an open found, mapped: what its replay walks, and what the
/// notes made of the walk read their records from after it (`FoundLog`).
///
/// The bytes stand under the mapping as long as it does. The file is of the
/// store whose lock this open holds. A replay's own view is dropped before
/// anything in this process writes the file, and while a found table keeps
/// one the store may still cut the file's torn tail, which is past every
/// byte the table reads, and unlink it, which leaves the mapping its pages:
/// the store begins a log of its own behind a file read so and writes
/// nothing in it.
pub(super) struct LogMap(MmapBytes);

impl LogMap {
    /// The log file at `path`; none where there is no such file, or nothing
    /// in it.
    pub(super) fn open(path: &Path) -> Result<Option<LogMap>> {
        let file = match vault::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if file.len()? == 0 {
            return Ok(None);
        }
        // Read through a mapping and not into a buffer. The frames are
        // parsed where they lie and a record's key and value are copied
        // once, into the memtable, or not at all; read whole into a buffer
        // first, a log of forty megabytes was forty megabytes of fresh
        // pages, the kernel's copy into them and their unmapping, a quarter
        // of the open of a killed store of three hundred thousand keys.
        let map = file.map()?;
        map.advise_sequential();
        Ok(Some(LogMap(map)))
    }

    /// The file's bytes.
    #[inline]
    pub(super) fn bytes(&self) -> &[u8] {
        self.0
            .slice_at(0, self.0.len() as usize)
            .expect("a mapped file lends all of itself")
    }

    /// The walk is done, and what reads the file from here on goes by key:
    /// a page read again after the kernel took it brings no run of pages
    /// behind it.
    pub(super) fn read_by_key(&self) {
        self.0.advise_random();
    }
}

impl Wal {
    pub(super) fn create(
        path: &Path,
        id: u64,
        kind: u8,
        durable: u64,
        link: vault::Link,
    ) -> Result<Wal> {
        let mut file = vault::create(path)?;
        let (enc, head) = Wal::begin(path, id, kind, durable, link)?;
        file.write_all(&head)?;
        Ok(Wal {
            #[cfg(feature = "cipher")]
            record_max: RECORD_MAX,
            file,
            path: path.to_path_buf(),
            id,
            paged: true,
            durable,
            handed: durable,
            #[cfg(feature = "cipher")]
            laid: Vec::new(),
            pages: 0,
            named: (0, durable),
            tail: head[head.len() - WAL_PAGE_HEAD..].to_vec(),
            seq: 0,
            pending: Vec::new(),
            batch_at: 0,
            held_from: 0,
            touched: 0,
            marks: std::collections::VecDeque::new(),
            hold: None,
            frameless: false,
            unframed_staged: 0,
            held_dropped: 0,
            held_spilled: 0,
            spills: 0,
            written: head.len() as u64,
            synced: 0,
            seed: wal_seed(id),
            loose: kind != WAL_CHAINED,
            after_run: kind == WAL_LOOSE_RUN,
            looked: 0,
            head: head.len() as u64,
            enc,
            #[cfg(feature = "cipher")]
            sealed: Vec::new(),
            fail_next: None,
            fail_cut: false,
            #[cfg(feature = "cipher")]
            fail_record: None,
            heads: Vec::new(),
            stray: false,
            extent: 0,
            pads: false,
            ahead: 0,
            ahead_run: 0,
            cap: 0,
            ahead_writes: 0,
            ahead_wait_ns: 0,
        })
    }

    /// The header a file begun now takes, and under a cipher the file's
    /// own: the plain header, or the sealed name, the kind, the file's id,
    /// and a key drawn for this file and wrapped under the store's.
    ///
    /// The file is paged, and its header is followed by page 0's, naming
    /// `durable`.
    pub(super) fn begin(
        path: &Path,
        id: u64,
        kind: u8,
        durable: u64,
        link: vault::Link,
    ) -> Result<(Option<vault::LogCipher>, Vec<u8>)> {
        let page = wal_page_header(id, 0, durable);
        let Some(v) = path.parent().and_then(vault::under) else {
            let mut head = wal_header(kind | WAL_PAGED).to_vec();
            head.extend_from_slice(&page);
            return Ok((None, head));
        };
        #[cfg(not(feature = "cipher"))]
        {
            let _ = link;
            match v {}
        }
        #[cfg(feature = "cipher")]
        return {
            let (enc, wrapped) =
                v.log_begin(id, kind | WAL_PAGED, WAL_CHAINED | WAL_PAGED, link)?;
            let mut head = Vec::with_capacity(WAL_SEALED_LEN + WAL_PAGE_HEAD);
            head.extend_from_slice(WAL_HEAD_SEALED);
            head.push(kind | WAL_PAGED);
            head.extend_from_slice(&id.to_le_bytes());
            head.extend_from_slice(&link);
            head.extend_from_slice(wrapped.bytes());
            head.extend_from_slice(&page);
            Ok((Some(enc), head))
        };
    }

    /// What the sealed log of id `id` whose whole bytes, or whose header,
    /// `buf` is holds, for a store under a cipher, which reads no other
    /// sort: a header a power loss tore before its first barrier, the
    /// file's key and its kind, or a header written for another file (the
    /// last life's header a crash at a rotation leaves under the next
    /// life's name, `recycle`). An error for anything else: bytes that are
    /// not a sealed log's, and a header that does not open as what it says.
    ///
    /// The header says the id it was written for, and its key is wrapped
    /// as of that id and the header's kind, so a byte changed anywhere in
    /// it is a header that does not open, and is refused: read as the kind
    /// it says, a gap at the file's start would mean what it does not, and
    /// read as nobody's, the file's acknowledged commits would be dropped.
    /// A header of another id is another file's only where it opens as
    /// that file's: the store wrote it, for a file it retired.
    #[cfg(feature = "cipher")]
    pub(super) fn sealed(
        v: &vault::Vault,
        id: u64,
        buf: &[u8],
    ) -> Result<Sealed<vault::LogCipher>> {
        // Which layout the name says: this one's, with a link, or
        // v0.1.0's.
        let old = buf.len() >= WAL_HEAD.len() && buf[..WAL_HEAD.len()] == WAL_HEAD_SEALED_V2[..];
        let (name, len) = if old {
            (WAL_HEAD_SEALED_V2, WAL_SEALED_LEN_V2)
        } else {
            (WAL_HEAD_SEALED, WAL_SEALED_LEN)
        };
        if buf.len() < len {
            let n = buf.len().min(name.len());
            if buf[..n] == name[..n] {
                return Ok(Sealed::Torn);
            }
            return Err(not_this_log());
        }
        let kind = wal_kind_named(name, buf).ok_or_else(not_this_log)?;
        let of = u64::from_le_bytes(buf[WAL_SEALED_ID..WAL_SEALED_ID + 8].try_into().unwrap());
        let (link, wrapped) = if old {
            (None, &buf[WAL_SEALED_ID + 8..len])
        } else {
            let link: vault::Link = buf[WAL_SEALED_LINK..WAL_SEALED_LINK + vault::TAG_LEN]
                .try_into()
                .unwrap();
            (Some(link), &buf[WAL_SEALED_LINK + vault::TAG_LEN..len])
        };
        // A file of v0.1.0's form the store began after it was first opened
        // by this release cannot be: every file begun since is of this
        // layout (`vault::Vault::log_bound`), and one of the old form there
        // is a file of another history, which holds no link to be checked.
        if old && of >= v.log_bound() {
            return Err(err(&format!(
                "refused: wal-{id:08} is a log file of v0.1.0's form, and this store has \
                 written only this release's form from wal-{:08} on: a file of another \
                 history of the store; nothing was removed",
                v.log_bound()
            )));
        }
        match v.log_resume(of, kind, WAL_CHAINED | (kind & WAL_PAGED), link, wrapped)? {
            Some(enc) if of == id => Ok(Sealed::Open(enc, kind)),
            Some(_) => Ok(Sealed::Another),
            None => Err(err(
                "a sealed log whose header does not open under the store's key as what it \
                 says: the header was changed; nothing was removed",
            )),
        }
    }

    /// Write zeros out to `bytes` so the blocks behind the coming appends
    /// are allocated and written before any commit needs them, then put
    /// the cursor back behind the header. Zeros read as a frame of length
    /// zero, which replay refuses, so a crash before the first commit
    /// leaves an empty WAL and not a strange one.
    ///
    /// In page-sized writes, and that is load-bearing: the page cache
    /// sizes a folio by the write that creates it, and a byte dirtied in
    /// a 1 MB folio writes back the whole megabyte. Pre-written in 1 MB
    /// pieces, every later 100 KB commit cost 11x its bytes at the device;
    /// in 4 KB pieces, 1.04x.
    ///
    /// Where `pads`, the pages past the header's are dropped from the page
    /// cache once the file is synced, and every write into the file is
    /// padded to its last page's end (`Wal::write`), so that no write lands
    /// in part on a page the cache does not hold; otherwise the whole file
    /// stays resident.
    ///
    /// Under a cipher the zeros follow the sealed header, and read as a
    /// record of no bytes whose tag is zeroes, which the tag refuses
    /// (`vault::LogCipher::open_records`).
    pub(super) fn prefill(&mut self, bytes: u64) -> Result<()> {
        let zeros = vec![0u8; 4096];
        let mut at = self.written;
        while at < bytes {
            let n = zeros.len().min((bytes - at) as usize);
            self.file.write_all_at(&zeros[..n], at)?;
            at += n as u64;
        }
        self.file.sync_all()?;
        self.file.seek(SeekFrom::Start(self.written))?;
        self.extent = bytes.max(self.written);
        self.pads = true;
        if self.extent > zselect::PAGE {
            self.file
                .drop_range(zselect::PAGE, self.extent - zselect::PAGE);
        }
        Ok(())
    }

    /// Take a retired file as the new WAL: rename it into place and write a
    /// fresh header over its old one. Everything after the header is the
    /// previous life's frames, written under another id, and is overwritten
    /// as this life appends; replay stops at the first frame whose CRC does
    /// not verify under this id. Another id, since a spare is a file this
    /// life rotated into, or the live one its open cut: a file the open
    /// found before the live one can hold, past its walk's end, a lost
    /// life's frames under an id this life gives out again, and is never
    /// a spare (`RetiringWal::found`).
    ///
    /// Under a cipher the header is the file's own key, drawn for this
    /// life and wrapped (`begin`). What follows it is the last life's
    /// records under the last life's key, or zeroes, and the first of
    /// either fails its tag, which is where a sealed log ends. The name
    /// is the journal's and the header's bytes are the page cache's, so a
    /// crash can leave the log's name on the last life's header, whole: a
    /// key wrapped for another file, which an open reads as a log with
    /// nothing in it (`replay`), as a plain log's old header reads.
    ///
    /// A spare of an unpaged kind is cut to nothing first: in its bytes a
    /// caller's value can stand where a page header does, and hold one
    /// that checks out for this file, which a paged file's writer never
    /// lets a frame's byte do.
    pub(super) fn recycle(
        spare: &Path,
        path: &Path,
        id: u64,
        kind: u8,
        durable: u64,
        link: vault::Link,
    ) -> Result<Wal> {
        {
            // Read through an open of its own: `open_write` opens for
            // writing alone, where a read fails, and every spare read so
            // was taken for unpaged and cut, so that no recycled file was
            // pre-written any more. And with no read ahead: the spare's
            // head is out of the page cache by now, dropped behind its
            // syncs, and for these eight bytes the kernel's default read
            // four pages from the device at every rotation, where the
            // header's write below, alone, had read the one it lands in.
            let mut h = [0u8; 8];
            let paged = vault::open(spare)
                .and_then(|mut f| {
                    f.read_none_ahead();
                    f.read_exact(&mut h)
                })
                .is_ok()
                && wal_paged(&h);
            if !paged {
                vault::open_write(spare)?.set_len(0)?;
            }
        }
        if let (Some(enc), head) = Wal::begin(path, id, kind, durable, link)? {
            let mut file = vault::open_write(spare)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&head)?;
            vault::rename(spare, path)?;
            return Ok(Wal {
                #[cfg(feature = "cipher")]
                record_max: RECORD_MAX,
                file,
                path: path.to_path_buf(),
                id,
                paged: true,
                durable,
                handed: durable,
                #[cfg(feature = "cipher")]
                laid: Vec::new(),
                pages: 0,
                named: (0, durable),
                tail: head[head.len() - WAL_PAGE_HEAD..].to_vec(),
                seq: 0,
                pending: Vec::new(),
                batch_at: 0,
                held_from: 0,
                touched: 0,
                marks: std::collections::VecDeque::new(),
                hold: None,
                frameless: false,
                unframed_staged: 0,
                held_dropped: 0,
                held_spilled: 0,
                spills: 0,
                written: head.len() as u64,
                synced: 0,
                seed: wal_seed(id),
                loose: kind != WAL_CHAINED,
                after_run: kind == WAL_LOOSE_RUN,
                looked: 0,
                head: head.len() as u64,
                enc: Some(enc),
                #[cfg(feature = "cipher")]
                sealed: Vec::new(),
                fail_next: None,
                fail_cut: false,
                #[cfg(feature = "cipher")]
                fail_record: None,
                heads: Vec::new(),
                stray: false,
                extent: 0,
                pads: false,
                ahead: 0,
                ahead_run: 0,
                cap: 0,
                ahead_writes: 0,
                ahead_wait_ns: 0,
            });
        }
        vault::rename(spare, path)?;
        let mut file = vault::open_write(path)?;
        let (_, head) = Wal::begin(path, id, kind, durable, link)?;
        let extent = file.len()?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&head)?;
        let wal = Wal {
            #[cfg(feature = "cipher")]
            record_max: RECORD_MAX,
            file,
            path: path.to_path_buf(),
            id,
            paged: true,
            durable,
            handed: durable,
            #[cfg(feature = "cipher")]
            laid: Vec::new(),
            pages: 0,
            named: (0, durable),
            tail: head[head.len() - WAL_PAGE_HEAD..].to_vec(),
            seq: 0,
            pending: Vec::new(),
            batch_at: 0,
            held_from: 0,
            touched: 0,
            marks: std::collections::VecDeque::new(),
            hold: None,
            frameless: false,
            unframed_staged: 0,
            held_dropped: 0,
            held_spilled: 0,
            spills: 0,
            written: head.len() as u64,
            synced: 0,
            seed: wal_seed(id),
            loose: kind != WAL_CHAINED,
            after_run: kind == WAL_LOOSE_RUN,
            looked: 0,
            extent,
            pads: true,
            ahead: 0,
            ahead_run: 0,
            cap: 0,
            ahead_writes: 0,
            ahead_wait_ns: 0,
            head: head.len() as u64,
            enc: None,
            #[cfg(feature = "cipher")]
            sealed: Vec::new(),
            fail_next: None,
            fail_cut: false,
            #[cfg(feature = "cipher")]
            fail_record: None,
            heads: Vec::new(),
            stray: false,
        };
        Ok(wal)
    }

    /// Pre-write the file `ahead` past a write's end, up to `cap`
    /// (`Options::wal_ahead_bytes`), padding writes: at a small write that
    /// does not fit what is pre-written once its run of small writes has
    /// written `ahead` (`Wal::put_out`).
    pub(super) fn set_ahead(&mut self, ahead: u64, cap: u64) {
        self.ahead = ahead;
        self.cap = cap;
        self.pads = true;
        self.extent = self.extent.max(self.written);
    }

    /// Zeros from what is pre-written, or from the page after `end` where
    /// the write about to land runs past it, out to `to`, in page-sized
    /// writes as `prefill` writes them, at their offset and with the
    /// cursor left where it was. Unsynced: the commit's fdatasync flushes
    /// them with its frames, and pays the one journal commit the file's
    /// growth needs there.
    pub(super) fn extend_to(&mut self, end: u64, to: u64) -> Result<()> {
        let page_end = (end + zselect::PAGE - 1) & !(zselect::PAGE - 1);
        let mut at = self.extent.max(page_end);
        let zeros = [0u8; 4096];
        while at < to {
            let n = (zeros.len() as u64).min(to - at) as usize;
            self.file.write_all_at(&zeros[..n], at)?;
            at += n as u64;
        }
        self.extent = self.extent.max(to);
        Ok(())
    }

    /// Reopen a WAL for appending at `seq`, after replay has truncated it to
    /// its last commit frame. A file that does not exist yet, or that
    /// replay read as a lost header and cut to nothing, gets a header of
    /// `kind` so the next replay finds one.
    ///
    /// `settled` says that what the file holds needs no sync: replay
    /// applied none of its frames, every one of them covered by the
    /// manifest's sequence, or the open synced it, at its torn tail's cut
    /// or as the policy has an open sync what it replayed
    /// (`SyncPolicy::Always`). Otherwise its frames are unsynced, whatever
    /// replay read: after a process kill an open reads them out of the
    /// page cache, where a power cut can still take them, and the first
    /// sync by policy is what makes them durable.
    pub(super) fn open_append(
        path: &Path,
        id: u64,
        seq: u64,
        kind: u8,
        settled: bool,
        durable: u64,
        after: Option<vault::Link>,
    ) -> Result<Wal> {
        // Positioned and not opened to append, so that a pad's seek back
        // to the tail and a pre-write past it land where they are put
        // (`Options::wal_ahead_bytes`), and a failed write's bytes cut back
        // off the file are written over where the cut put the cursor
        // (`Wal::put_back`): an append-mode write goes to the file's end
        // whatever the cursor says.
        let mut file = vault::open_append(path)?;
        let mut written = file.len()?;
        // The file replay accepted, if it is sealed: its key from its header,
        // and the records from here under nonces this open draws. One that
        // holds no record and whose link is not the history the walk ends
        // at -- its header over nothing, after a power loss took the
        // unsynced tail of the file before it -- is begun again after that
        // history, so that what this open writes in it is held to the
        // history it follows (`Wal::replay_view`).
        #[cfg(not(feature = "cipher"))]
        let sealed = None;
        #[cfg(feature = "cipher")]
        let mut sealed = None;
        #[cfg(feature = "cipher")]
        if let (true, Some(v)) = (written > 0, path.parent().and_then(vault::under)) {
            let mut h = [0u8; WAL_SEALED_LEN];
            let h = &mut h[..(written as usize).min(WAL_SEALED_LEN)];
            file.seek(SeekFrom::Start(0))?;
            file.read_exact(h)?;
            let (e, kind) = match Wal::sealed(&v, id, h)? {
                Sealed::Open(e, kind) => (e, kind),
                Sealed::Torn => return Err(err("a sealed log's header is cut short")),
                Sealed::Another => return Err(not_this_log()),
            };
            let paged = kind & WAL_PAGED != 0;
            let head = wal_sealed_len(&e) as u64 + if paged { WAL_PAGE_HEAD as u64 } else { 0 };
            let bare = written <= head;
            if bare && matches!((after, e.link()), (Some(w), Some(l)) if l != w) {
                file.set_len(0)?;
                file.seek(SeekFrom::Start(0))?;
                written = 0;
            } else {
                sealed = Some((e, kind, head));
            }
        }
        let loose;
        let after_run;
        let mut head = WAL_MAGIC.len() as u64;
        let mut enc = None;
        let paged;
        if written == 0 {
            let (e, h) = Wal::begin(path, id, kind, durable, after.unwrap_or_default())?;
            file.write_all(&h)?;
            written = h.len() as u64;
            head = written;
            enc = e;
            loose = kind != WAL_CHAINED;
            after_run = kind == WAL_LOOSE_RUN;
            paged = true;
        } else if let Some((e, kind, h)) = sealed {
            let kind: u8 = kind;
            paged = kind & WAL_PAGED != 0;
            let kind = kind & !WAL_PAGED;
            loose = kind != WAL_CHAINED;
            after_run = kind == WAL_LOOSE_RUN;
            head = h;
            enc = Some(e);
            // Appended after the last record the open's walk kept, whose
            // tag the next file's link is; a file with no record follows
            // what its own link says, which is that history where it was
            // not begun again above.
            if let (Some(t), Some(e)) = (after, enc.as_mut()) {
                e.resume_after(t);
            }
        } else {
            // The kind replay accepted, kept so a sync by policy knows
            // whether the header is to be rewritten chained.
            let mut h = [0u8; 8];
            file.seek(SeekFrom::Start(0))?;
            file.read_exact(&mut h)?;
            loose = matches!(wal_kind(&h), Some(WAL_LOOSE | WAL_LOOSE_RUN));
            after_run = wal_kind(&h) == Some(WAL_LOOSE_RUN);
            paged = wal_paged(&h);
            if paged {
                head += WAL_PAGE_HEAD as u64;
            }
        }
        // Positioned at the end whichever branch read the header.
        file.seek(SeekFrom::Start(written))?;
        // The page the end is in, read once, for the write that next names
        // more in its header (`Wal::ride`); what that header names now is
        // not known, so the first write names it again.
        let mut tail = Vec::new();
        if paged && !written.is_multiple_of(WAL_PAGE) {
            let from = wal_page_from(written, head);
            tail.resize((written - from) as usize, 0);
            file.read_exact_at(&mut tail, from)?;
        }
        let synced = if written == head || !settled {
            0
        } else {
            written
        };
        Ok(Wal {
            #[cfg(feature = "cipher")]
            record_max: RECORD_MAX,
            file,
            path: path.to_path_buf(),
            id,
            paged,
            durable,
            handed: durable,
            #[cfg(feature = "cipher")]
            laid: Vec::new(),
            pages: 0,
            named: (u64::MAX, 0),
            tail,
            seq,
            pending: Vec::new(),
            batch_at: 0,
            held_from: 0,
            touched: 0,
            marks: std::collections::VecDeque::new(),
            hold: None,
            frameless: false,
            unframed_staged: 0,
            held_dropped: 0,
            held_spilled: 0,
            spills: 0,
            written,
            synced,
            seed: wal_seed(id),
            loose,
            after_run,
            looked: 0,
            head,
            enc,
            #[cfg(feature = "cipher")]
            sealed: Vec::new(),
            fail_next: None,
            fail_cut: false,
            #[cfg(feature = "cipher")]
            fail_record: None,
            heads: Vec::new(),
            stray: false,
            extent: 0,
            pads: false,
            ahead: 0,
            ahead_run: 0,
            cap: 0,
            ahead_writes: 0,
            ahead_wait_ns: 0,
        })
    }

    /// One frame: `len u32 | crc u32 | seq u64 | kind u8 | payload`, where a
    /// put's payload is `klen uvarint | key | value`, a delete's is the key
    /// alone and a commit's is the batch CRC. `len` covers everything after
    /// `crc`.
    ///
    /// The CRC is per batch, not per frame. A record frame's `crc`
    /// word is zero; the commit frame carries, as its payload, the CRC of
    /// every byte of the batch's record frames, and its own `crc` word
    /// covers its body as before. Replay applies a batch only at a commit
    /// frame whose both CRCs verify, so a damaged byte anywhere in a batch
    /// loses that batch and the ones after it -- exactly what a CRC per
    /// frame bought, at one CRC setup and finish per batch instead of per
    /// record: 92 of the 677 instructions a record cost.
    pub(super) fn frame(&mut self, kind: u8, key: &[u8], value: &[u8]) {
        wal_frame(
            &mut self.pending,
            self.batch_at,
            self.seq,
            self.seed,
            kind,
            key,
            value,
        );
        self.seq += 1;
    }

    /// A record frame appended to `pending` (`wal_record`).
    #[inline]
    pub(super) fn record(&mut self, kind: u8, key: &[u8], value: &[u8]) {
        if self.frameless {
            self.seq += 1;
            self.unframed_staged += 1;
            return;
        }
        wal_record(&mut self.pending, self.seq, kind, key, value);
        self.seq += 1;
    }

    pub(super) fn append(&mut self, key: &[u8], value: &[u8]) {
        self.record(WAL_PUT, key, value);
    }

    pub(super) fn delete(&mut self, key: &[u8]) {
        self.record(WAL_DEL, key, &[]);
    }

    /// Close the batch: a commit frame after its records, so replay applies
    /// them all or none of them. Nothing staged, nothing to close.
    pub(super) fn mark_commit(&mut self) {
        if self.frameless {
            // The commit's number, as its frame would have taken it.
            if self.unframed_staged != 0 {
                self.seq += 1;
                self.unframed_staged = 0;
            }
            return;
        }
        if self.staged() {
            self.frame(WAL_COMMIT, &[], &[]);
        }
    }

    /// Whether a batch is being staged: frames no commit frame has closed
    /// and given to the log.
    pub(super) fn staged(&self) -> bool {
        self.pending.len() > self.batch_at || self.unframed_staged != 0
    }

    /// The log made to hold its committed batches in the process, `cap`
    /// bytes of them at most (`SyncPolicy::Explicit`,
    /// `Options::wal_hold_bytes`), in a buffer reserved whole here: the
    /// reservation is address space until it is written into, and a
    /// buffer left to grow copied everything it held each time it
    /// doubled, fourteen megabytes inside one mix of the suite's, whose
    /// commits ran a third longer for it than with the log written.
    pub(super) fn set_hold(&mut self, cap: usize, frames: bool) {
        self.hold = Some(cap);
        self.frameless = !frames;
        if frames {
            self.pending.reserve(cap.min(HOLD_RESERVE_MAX) + HOLD_ROOM);
        }
    }

    /// The batch `mark_commit` closed, given to the log: written to the
    /// file, or kept where the log holds its commits
    /// (`SyncPolicy::Explicit`), its end noted so that a batch a manifest
    /// on the device comes to cover is dropped unwritten (`drop_covered`),
    /// and the held batches written out once they pass the cap (`spill`).
    ///
    /// A spill at the cap that fails leaves the batches held before this
    /// one held, as a failed spill leaves them, and this one's commit frame
    /// taken back as `put_back` takes it under the other policies: the
    /// commit answers the error, its batch is in no mark a drop or a spill
    /// would write, and the writer drops its frames with the batch
    /// (`unstage`).
    pub(super) fn write(&mut self) -> Result<()> {
        let Some(cap) = self.hold else {
            return self.put_out(0);
        };
        let before = self.batch_at;
        let took = self.staged();
        if took {
            // Under a cipher, a store whose read met a changed byte holds
            // no commit, as it seals none (`LogCipher::seal_into`): the
            // commit answers the failure, and its batch is the writer's to
            // drop.
            if let Some(enc) = &self.enc {
                if let Err(e) = enc.refused() {
                    self.unframe_commit();
                    return Err(e);
                }
            }
            self.batch_at = self.pending.len();
            self.touched = self.touched.max(self.batch_at);
            self.marks.push_back((self.seq, self.batch_at));
        }
        // The cap is of the buffer, the dropped batches left in it among
        // them: what the process holds for its log.
        if self.batch_at > cap {
            if let Err(e) = self.spill() {
                if took {
                    self.marks.pop_back();
                    self.batch_at = before;
                    self.unframe_commit();
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// The commit frame `mark_commit` closed the pending batch with, taken
    /// back off it, and its sequence number with it: the batch staged
    /// again, for the next commit's frame to close with its own.
    pub(super) fn unframe_commit(&mut self) {
        // Every write follows a `mark_commit`, so what is pending ends in
        // the commit frame: header, sequence, kind and the batch's CRC.
        const COMMIT_FRAME: usize = FRAME_HEADER + 8 + 1 + 4;
        let at = self.pending.len() - COMMIT_FRAME;
        debug_assert_eq!(self.pending[at + FRAME_HEADER + 8], WAL_COMMIT);
        self.pending.truncate(at);
        self.seq -= 1;
    }

    /// The batch being staged taken back: its record frames off what is
    /// pending and the sequence numbers they took given back, so the next
    /// record staged takes the number the first of them had, and the log
    /// is as the last commit left it. What a commit that fails and a
    /// rollback do (`Db::drop_staged`); a failed write has taken its
    /// commit frame back already (`put_back`, `write`). A log with no
    /// frames gives back the numbers its records took by their count
    /// (`unframed_staged`), having no frame to read the first of them
    /// from: a run of ordered ingest begins at the log's next number and,
    /// with nothing owed a sync, says everything before it was synced
    /// (`RUN_NOTE_CHAINED`), so a number no record holds would stand
    /// before the run as a gap, which the open refuses as a record lost.
    #[cold]
    #[inline(never)]
    pub(super) fn unstage(&mut self) {
        self.seq -= std::mem::take(&mut self.unframed_staged);
        if self.pending.len() > self.batch_at {
            // A record frame is its length, a zero word and its sequence
            // number (`wal_record`): the first one staged holds the
            // number the batch began at.
            let at = self.batch_at + FRAME_HEADER;
            debug_assert_ne!(self.pending[at + 8], WAL_COMMIT);
            self.seq = u64::from_le_bytes(
                self.pending[at..at + 8]
                    .try_into()
                    .expect("a frame's sequence number"),
            );
            self.pending.truncate(self.batch_at);
        }
    }

    /// The batches the log holds written to its file, unsynced, in the
    /// order they committed and as one write: at a sync, which syncs them
    /// (`sync`); at a rotation, since a batch's CRC is seeded by the file
    /// it committed under and the file after it would refuse it
    /// (`Db::rotate_wal_as`); at the cap; and where the store is dropped.
    /// A batch still being staged stays staged. Nothing where nothing is
    /// held, which is every call under a policy that writes each commit.
    /// A write that fails leaves every batch held, as it was.
    pub(super) fn spill(&mut self) -> Result<()> {
        if self.batch_at == self.held_from {
            return Ok(());
        }
        let staged = self.staged().then(|| self.pending.split_off(self.batch_at));
        let bytes = (self.batch_at - self.held_from) as u64;
        let out = self.put_out(self.held_from);
        if out.is_ok() {
            self.batch_at = 0;
            self.held_from = 0;
            self.marks.clear();
            self.held_spilled += bytes;
            self.spills += 1;
        }
        if let Some(s) = staged {
            self.pending.extend_from_slice(&s);
        }
        out
    }

    /// The held batches whose every record a manifest on the device
    /// covers -- those that end at or before `covered` -- dropped, never
    /// written: their records are in segments that manifest names, and no
    /// open replays a frame below what its manifest covers. The file is
    /// left with a gap where they would have stood, below the sequence
    /// every open from here on starts at, where a replay checks no
    /// continuity (`Wal::replay`).
    ///
    /// `covered` is a sequence a manifest that is on the device covers,
    /// and never one a landing has only published (`Shared::log_covered`):
    /// dropped behind a manifest a crash can take back, the frames are a
    /// gap above where the open replays from, which it reads as a record
    /// lost, and the store does not open. Answers the bytes dropped.
    pub(super) fn drop_covered(&mut self, covered: u64) -> usize {
        let mut cut = 0;
        while let Some(&(end_seq, end)) = self.marks.front() {
            if end_seq > covered {
                break;
            }
            cut = end;
            self.marks.pop_front();
        }
        if cut == 0 {
            return 0;
        }
        let dropped = cut - self.held_from;
        self.held_from = cut;
        self.held_dropped += dropped as u64;
        // What is left behind the dropped batches goes to the buffer's
        // head where it is little, or no more than the gap, and the
        // commits to come write over
        // pages already touched; where it is much, it stays, and the
        // dropped bytes with it (`HOLD_COMPACT`).
        let behind = self.pending.len() - cut;
        if behind <= HOLD_COMPACT || behind <= cut {
            self.pending.drain(..cut);
            for m in &mut self.marks {
                m.1 -= cut;
            }
            self.batch_at -= cut;
            self.held_from = 0;
        }
        dropped
    }

    /// `pending` from `from` written to the file and the buffer emptied:
    /// the batch a commit closed, the whole buffer, under a policy that
    /// writes each commit, or the batches a holding log spills, past the
    /// dropped ones it left at the buffer's head (`spill`).
    pub(super) fn put_out(&mut self, from: usize) -> Result<()> {
        if self.pending.len() == from {
            self.pending.clear();
            return Ok(());
        }
        // Whatever fails below fails before `written` moves, and is put
        // back (`put_back`): the reach written, the frames written.
        #[cfg(feature = "cipher")]
        if self.enc.is_some() {
            return self.write_sealed(from);
        }
        // The headers of the pages the write begins (`WAL_PAGED`), kept in
        // `heads`, and the end the write reaches: the stream's bytes laid
        // around them on the file, none in a file of the kind before the
        // pages.
        let bytes = (self.pending.len() - from) as u64;
        self.heads.clear();
        let end = if self.paged {
            let (mut f, mut left) = (self.written, bytes);
            while left > 0 {
                if f.is_multiple_of(WAL_PAGE) {
                    self.heads
                        .push(wal_page_header(self.id, f / WAL_PAGE, self.durable));
                    f += WAL_PAGE_HEAD as u64;
                }
                let n = left.min(WAL_PAGE - f % WAL_PAGE);
                left -= n;
                f += n;
            }
            f
        } else {
            self.written + bytes
        };
        let pages = self.heads.len() as u64;
        let grow = if self.ahead == 0 {
            false
        } else if (self.pending.len() - from) as u64 > WAL_AHEAD_COMMIT {
            // A large write appends, pre-writes nothing and ends the run.
            self.ahead_run = 0;
            false
        } else {
            // A small write counts toward its run, and one that grows the
            // file, and so pays the journal commit either way, pre-writes
            // a reach once the run has written one itself: what it writes
            // to the file, its page headers among it.
            self.ahead_run += end - self.written;
            end > self.extent && self.ahead_run >= self.ahead
        };
        if grow && self.extent < self.cap {
            let to = ((end + self.ahead).min(self.cap) + zselect::PAGE - 1) & !(zselect::PAGE - 1);
            let t = std::time::Instant::now();
            if let Err(e) = self.extend_to(end, to) {
                return Err(self.put_back(e));
            }
            self.ahead_writes += 1;
            self.ahead_wait_ns += t.elapsed().as_nanos() as u64;
        }
        // Inside a pre-written or recycled file, the write runs to its last
        // page's end in zeros, so that page is written whole and never read
        // back first; the next write starts at the true tail and overwrites
        // the zeros, which a replay reads as the log's end.
        let pad = if self.pads && end < self.extent {
            let page_end = (end + zselect::PAGE - 1) & !(zselect::PAGE - 1);
            (page_end.min(self.extent) - end) as usize
        } else {
            0
        };
        let ride = self.ride();
        // The write as slices, one shape whatever its length: the page it
        // rides from where it rides (`Wal::ride`), then each page's header
        // where it begins one and the stretch of `pending` behind it, then
        // the pad's zeros. On the stack for a write across a page or two,
        // a vector past them.
        let mut slices = WalSlices::new();
        let mut put = |part| slices.push(part);
        if let Some((_, h)) = &ride {
            put(h);
            put(&self.tail[WAL_PAGE_HEAD..]);
        }
        {
            let (mut f, mut i, mut k) = (self.written, from, 0);
            while i < self.pending.len() {
                if self.paged && f.is_multiple_of(WAL_PAGE) {
                    put(&self.heads[k]);
                    k += 1;
                    f += WAL_PAGE_HEAD as u64;
                }
                let m = if self.paged {
                    (self.pending.len() - i).min((WAL_PAGE - f % WAL_PAGE) as usize)
                } else {
                    self.pending.len() - i
                };
                put(&self.pending[i..i + m]);
                i += m;
                f += m as u64;
            }
        }
        put(&WAL_ZEROS[..pad]);
        // Where the slices begin, and how many of their bytes are the page
        // the write rides from, before the file's end.
        let (at, before) = match &ride {
            None => (self.written, 0),
            Some((at, _)) => (*at, self.tail.len()),
        };
        if self.fail_next.is_some() {
            let all: Vec<u8> = slices
                .slices()
                .iter()
                .flat_map(|s| s.iter().copied())
                .collect();
            let e = self.fail_injected(at, &all, before);
            return Err(self.put_back(e));
        }
        // The log is a file of the directory's own, whatever the store
        // keeps in its data file (`onefile::takes`): written with no look
        // at its kind, at the offset the log counts.
        let plain = self.file.plain();
        let left = slices.bytes;
        let r = pwritev_slices(
            at,
            slices.slices(),
            left,
            |iov: &[std::io::IoSlice<'_>], at: u64| plain.pwritev(iov, at),
        );
        if let Err(e) = r {
            return Err(self.put_back(e));
        }
        if self.paged {
            // The page of the end kept: begun by this write, its header and
            // the pending bytes behind it, which follow every header the
            // write laid; or the page the write began in, grown by the
            // pending bytes, its header the one the write rode with.
            let header = ride.map(|(_, h)| h);
            if end.is_multiple_of(WAL_PAGE) {
                self.tail.clear();
            } else if let Some(last) = self.heads.last().filter(|_| {
                self.written.is_multiple_of(WAL_PAGE) || end / WAL_PAGE != self.written / WAL_PAGE
            }) {
                let page = end / WAL_PAGE * WAL_PAGE;
                let i = from + (page + WAL_PAGE_HEAD as u64 - self.written) as usize
                    - WAL_PAGE_HEAD * self.heads.len();
                self.tail.clear();
                self.tail.extend_from_slice(last);
                self.tail.extend_from_slice(&self.pending[i..]);
            } else {
                self.tail.extend_from_slice(&self.pending[from..]);
                if let Some(h) = header {
                    self.tail[..WAL_PAGE_HEAD].copy_from_slice(&h);
                }
            }
            self.named = (end / WAL_PAGE, self.durable);
        }
        self.written = end;
        self.pages += pages;
        self.handed = self.handed_end();
        self.pending.clear();
        Ok(())
    }

    /// A write the device refused, put back as it was before it: the
    /// batch's commit frame taken off what is pending, and the sequence
    /// number it took given back, so that what is pending is the batch's
    /// record frames again, which the commit that failed drops with its
    /// batch (`unstage`, `Db::drop_staged`); and whatever reached the file
    /// cut back off it, the cursor at `written`, so the next write lands
    /// where this one should have, with no gap in the sequence.
    /// A log that holds its committed batches (`SyncPolicy::Explicit`)
    /// writes them at a spill, a sync or its drop, every one committed:
    /// they stay held as they were, nothing taken off them, and the cut
    /// alone puts the file back, so that the next spill writes them where
    /// this one should have and not behind what it left on the file.
    /// A file that cannot be cut back is marked (`stray`), for the writer
    /// to keep the error.
    #[cold]
    #[inline(never)]
    pub(super) fn put_back(&mut self, e: std::io::Error) -> std::io::Error {
        if self.hold.is_none() {
            self.unframe_commit();
        }
        let cut = if std::mem::take(&mut self.fail_cut) {
            Err(std::io::Error::other("injected: the log's cut back failed"))
        } else {
            self.file
                .set_len(self.written)
                .and_then(|()| self.file.seek(SeekFrom::Start(self.written)).map(|_| ()))
        };
        // A cut below a pre-written file's end leaves it no longer
        // pre-written there (`Options::wal_ahead_bytes`): the next write
        // grows it again.
        if cut.is_ok() {
            self.extent = self.extent.min(self.written);
        }
        if let Err(c) = cut {
            self.stray = true;
            return vault::reworded(
                &e,
                format!("{e}; and the log could not be cut back after it: {c}"),
            );
        }
        e
    }

    /// A test's (`Db::fail_next_wal_write`): the first `fail_next` bytes
    /// of what this write would hand the file past its end handed to it,
    /// and then an error, which is what a short write and a failed one
    /// leave: the prefix on the file.
    #[cold]
    #[inline(never)]
    pub(super) fn fail_injected(&mut self, at: u64, bytes: &[u8], before: usize) -> std::io::Error {
        let after = self.fail_next.take().unwrap_or(0);
        // The write's `bytes` at `at`, of which the first `before` are the
        // page it rides from (`Wal::ride`): counted from the file's end,
        // that page's rewrite written whole, as a short write that reached
        // past the end leaves it.
        if let Err(e) = self
            .file
            .write_all_at(&bytes[..before.saturating_add(after).min(bytes.len())], at)
        {
            return e;
        }
        std::io::Error::other("injected: the log's write failed")
    }

    /// A test's (`Db::fail_next_wal_sync`): the bytes no sync has covered
    /// made what a device that failed their writeback holds -- zeros in a
    /// fresh file -- through a handle of its own, as `chain` writes, since
    /// this one may be in append mode.
    #[cold]
    #[inline(never)]
    pub(super) fn lose_unsynced(&mut self) -> Result<()> {
        let from = self.synced.max(self.head);
        if self.written > from {
            let mut f = vault::open_write(&self.path)?;
            f.seek(SeekFrom::Start(from))?;
            f.write_all(&vec![0u8; (self.written - from) as usize])?;
        }
        Ok(())
    }

    /// `put_out` under a cipher (`Encryption::Cipher`): one record for
    /// what is pending from `from`, which is whole batches -- a policy
    /// that writes every commit writes each batch its `mark_commit`
    /// closed, a holding log the batches it held with the one being
    /// staged split off (`spill`) -- so a record that fails its check
    /// takes whole commits with it and no part of one. Neither pre-written nor padded: a
    /// sealed log's end is the first record that fails its tag.
    ///
    /// A record names its length in 32 bits, and a write past what one
    /// holds (`record_max`) is sealed as several, one after another: a
    /// replay reads the records' plaintexts as one stream of frames, so a
    /// batch across two is applied where its commit frame is read whole and
    /// is lost whole where a record of it fails, as a batch is. Sealed as
    /// one, such a write was refused at its seal, put back, and refused
    /// again at every commit after it, every one of which closed it.
    #[cfg(feature = "cipher")]
    #[cold]
    #[inline(never)]
    pub(super) fn write_sealed(&mut self, from: usize) -> Result<()> {
        // The tag of the last record the file holds, which a seal moves
        // before its record's write (`LogCipher::seal_into`): put back
        // with the bytes where the write fails.
        let Some(last) = self.enc.as_ref().map(|e| e.next_link()) else {
            return Err(err("a sealed write of a log in the clear"));
        };
        let mut at = from;
        let mut written = self.written;
        let mut pages = 0;
        let mut r = Ok(());
        let mut kept = false;
        let mut record = 0usize;
        // Of a batch larger than a record, the bytes still to seal.
        let mut big_left = 0usize;
        while r.is_ok() && at < self.pending.len() {
            let n = if big_left > 0 {
                big_left.min(self.record_max)
            } else {
                match wal_whole_batches(&self.pending, at, self.record_max) {
                    (fit, _) if fit > at => fit - at,
                    (_, first) => {
                        big_left = first - at;
                        self.record_max
                    }
                }
            };
            big_left = big_left.saturating_sub(n);
            let enc = self.enc.as_mut().expect("a sealed log");
            // The seal's seam asked apart from the write's, so a seal
            // that fails reaches the check below as a real one would.
            // A record is sealed at its place in the stream, which in a
            // paged file is its place in the file less the page headers
            // before it, and laid around the headers after.
            let place = if self.paged {
                wal_stream_at(written)
            } else {
                written
            };
            r = if self.fail_next == Some(SEAL_FAILS) {
                self.fail_next = None;
                Err(std::io::Error::other(
                    "injected: the log record's seal failed",
                ))
            } else {
                enc.seal_into(place, &self.pending[at..at + n], &mut self.sealed)
            };
            self.laid.clear();
            let end = if self.paged {
                let (end, laid) =
                    wal_lay(&mut self.laid, written, &self.sealed, self.id, self.durable);
                pages += laid;
                end
            } else {
                self.laid.extend_from_slice(&self.sealed);
                written + self.sealed.len() as u64
            };
            if r.is_ok() && self.fail_record == Some(record) {
                self.fail_record = None;
                r = Err(std::io::Error::other(
                    "injected: a log record's write failed",
                ));
            }
            record += 1;
            if r.is_ok() {
                // The first record names more in its page's header where
                // the header names less (`Wal::ride`); a record after it
                // begins where the one before it ended, the header named.
                let ride = if written == self.written {
                    self.ride()
                } else {
                    None
                };
                r = if self.fail_next.is_some() {
                    let (at, all, before) = match &ride {
                        None => (written, self.laid.clone(), 0),
                        Some((at, h)) => (
                            *at,
                            [&h[..], &self.tail[WAL_PAGE_HEAD..], &self.laid].concat(),
                            self.tail.len(),
                        ),
                    };
                    Err(self.fail_injected(at, &all, before))
                } else {
                    match &ride {
                        None => self.file.write_all_at(&self.laid, written),
                        Some((at, h)) => pwritev_at(
                            &self.file,
                            *at,
                            &[h, &self.tail[WAL_PAGE_HEAD..], &self.laid],
                        ),
                    }
                };
                if r.is_ok() {
                    if self.paged {
                        wal_keep_tail(
                            &mut self.tail,
                            self.head,
                            written,
                            end,
                            &self.laid,
                            ride.map(|(_, h)| h),
                        );
                        self.named = (end / WAL_PAGE, self.durable);
                    }
                    kept = true;
                }
            }
            written = end;
            at += n;
        }
        if let Err(e) = r {
            let e = self.put_back(e);
            // The records sealed are no part of the file once it is cut
            // back, and the next file is linked to the last that is: left
            // at a record the cut took, a rotation with no write between
            // began a file the open after refused as another history's. A
            // file that could not be cut back holds them still, and
            // nothing more is written to it (`stray`).
            if !self.stray {
                if let Some(enc) = self.enc.as_mut() {
                    enc.resume_after(last);
                }
            }
            // A record kept the page of its own end, past where the file
            // is cut back to: the page read again from the file.
            if kept && !self.stray {
                if let Err(c) = self.load_tail() {
                    self.stray = true;
                    return Err(vault::reworded(
                        &e,
                        format!("{e}; and the log's last page could not be read after it: {c}"),
                    ));
                }
            }
            return Err(e);
        }
        self.written = written;
        self.pages += pages;
        self.handed = self.handed_end();
        self.pending.clear();
        Ok(())
    }

    /// The file synced, its held batches written first by the caller
    /// (`Db::sync_wal`, which spills them and answers a failed write apart
    /// from a failed sync): a sync acknowledges every commit before it,
    /// wherever the commit left its frames.
    pub(super) fn sync(&mut self) -> Result<()> {
        debug_assert_eq!(
            self.batch_at, self.held_from,
            "a log synced with batches held and not written"
        );
        self.file.plain().sync_data_at(&self.path, self.written)?;
        self.synced = self.written;
        // What a page begun from here names: every commit handed to this
        // file is on the device, and its only caller syncs every file
        // before this one first (`Db::sync_wal`).
        self.durable = self.durable.max(self.handed);
        Ok(())
    }

    /// Where a write at the file's end is to name more in the header of
    /// the page it begins in than the header names: every commit before it
    /// that a sync covered (`release/findings/wal-pages.md` at `1c46db23`,
    /// the header raised at each append). The write then begins at the page's start,
    /// the offset returned, with the header returned, the page's bytes on
    /// the file after it (`tail`) and its own: one write, whose bytes
    /// before the file's end are the ones there but the header's. A power
    /// cut leaves the header's sector with the old header, naming less, the
    /// new one, or bytes of neither, which fail their check; each names no
    /// commit no sync covered. A write at a page's start lays that page's
    /// header itself.
    #[inline]
    pub(super) fn ride(&self) -> Option<(u64, [u8; WAL_PAGE_HEAD])> {
        let at = self.written;
        if !self.paged || at.is_multiple_of(WAL_PAGE) || self.named == (at / WAL_PAGE, self.durable)
        {
            return None;
        }
        let from = wal_page_from(at, self.head);
        debug_assert_eq!(
            self.tail.len() as u64,
            at - from,
            "the page kept is the file's"
        );
        Some((from, wal_page_header(self.id, at / WAL_PAGE, self.durable)))
    }

    /// The page of the file's end read from the file, after a failed write
    /// cut it back past what `keep_tail` kept; what its header names not
    /// known, so the next write names it again.
    #[cfg(feature = "cipher")]
    #[cold]
    #[inline(never)]
    pub(super) fn load_tail(&mut self) -> Result<()> {
        self.tail.clear();
        self.named = (u64::MAX, 0);
        if self.paged && !self.written.is_multiple_of(WAL_PAGE) {
            let from = wal_page_from(self.written, self.head);
            self.tail.resize((self.written - from) as usize, 0);
            vault::open(&self.path)?.read_exact_at(&mut self.tail, from)?;
        }
        Ok(())
    }

    /// The sequence after the last commit `put_out` hands the file: the
    /// last held batch's where the log holds them -- a spill writes them
    /// all, the batch being staged split off -- and otherwise the
    /// sequence after the commit just closed, the whole of `pending`.
    pub(super) fn handed_end(&self) -> u64 {
        match (self.hold, self.marks.back()) {
            (Some(_), Some(&(end, _))) => end,
            _ => self.seq,
        }
    }

    /// The pages of the frames a sync has covered dropped from the page
    /// cache, looked at each time a stride of them has gathered
    /// (`WAL_DROP_BYTES`): where `crowds` then says that they stand in the
    /// way, everything from the file's start is, with what was left there
    /// while they did not, up to the stride that holds the tail. The tail's
    /// page takes the next append, and a partial page the cache no longer
    /// holds is read from the device before the write lands in it.
    ///
    /// The range a drop takes ends on a stride's boundary, as it begins on
    /// one. Ended at the synced length's page, two synced pages a megabyte
    /// into the log stayed cached for its life, dropped by both drops
    /// either side of them (`the_wal_drops_its_synced_frames_from_the_
    /// page_cache`, laid in pages); ended on a stride, none did. The reading
    /// is that the page cache held a write across them in one folio, which
    /// a drop that ends or begins inside it leaves whole, and a folio is
    /// aligned to its own size; the folios were not counted.
    pub(super) fn drop_synced(&mut self, crowds: impl FnOnce() -> bool) {
        let floor = self.synced & !(WAL_DROP_BYTES - 1);
        if floor >= self.looked.saturating_add(WAL_DROP_BYTES) {
            self.looked = floor;
            if crowds() {
                self.file.drop_range(0, floor);
            }
        }
    }

    /// Whether the file holds frames no sync has covered. `written`
    /// starts at the header's length and `synced` at zero, so the two
    /// differ from the file's birth until its first sync: read as
    /// "unsynced", that made every drain of a store whose log never
    /// syncs -- a buffered store's direct runs, a durable store's, whose
    /// records sync in the run's own file -- wait for its slot's
    /// fdatasync, 0.4 to 0.9 ms on the drain for frames the log did
    /// not hold. The header needs no sync of its own: an open takes a
    /// file short of it, or torn inside it, as a log with nothing in it.
    ///
    /// A batch the log holds in the process (`SyncPolicy::Explicit`) is a
    /// frame of this file's that no sync has covered, and that nothing
    /// has written either: everything that asks whether the log is behind
    /// a sync -- a run's note, a rotation's header, a drain's wait for
    /// its slot -- is asking about it too.
    pub(super) fn frames_unsynced(&self) -> bool {
        self.batch_at > self.held_from || self.written > self.synced.max(self.head)
    }

    /// The header rewritten chained once no file before this one is
    /// loose: through a handle of its own, since this one may be in append
    /// mode, where a write lands at the end whatever the offset. The byte
    /// reaches the device with the file's next sync, which is what follows
    /// it (`Db::sync_wal`).
    ///
    /// `trace` is a test's (`Db::trace_wal_syncs`), told of the rewrite.
    ///
    /// Under a cipher the key is wrapped as of the kind, and the header is
    /// written whole from the kind on, in one write inside its first
    /// sector: a power loss before the sync leaves the loose header or the
    /// chained one, each opening as itself (`Wal::sealed`).
    /// The link of the log file begun after this one (`vault::Link`):
    /// zeroes for a store in the clear, whose files hold none.
    pub(super) fn next_link(&self) -> vault::Link {
        self.enc
            .as_ref()
            .map_or([0; vault::TAG_LEN], |e| e.next_link())
    }

    pub(super) fn chain(&mut self, trace: &mut Option<Vec<(PathBuf, Option<u64>)>>) -> Result<()> {
        if !self.loose {
            return Ok(());
        }
        let mut head = [0u8; WAL_SEALED_LEN - WAL_HEAD.len()];
        head[0] = WAL_CHAINED | if self.paged { WAL_PAGED } else { 0 };
        let n = match &self.enc {
            None => 1,
            Some(enc) => {
                head[1..9].copy_from_slice(&enc.id().to_le_bytes());
                let mut at = 9;
                if let Some(link) = enc.link() {
                    head[at..at + link.len()].copy_from_slice(&link);
                    at += link.len();
                }
                let w = enc.chained();
                head[at..at + w.len()].copy_from_slice(w);
                at + w.len()
            }
        };
        let mut f = vault::open_write(&self.path)?;
        f.seek(SeekFrom::Start(WAL_HEAD.len() as u64))?;
        f.write_all(&head[..n])?;
        self.loose = false;
        self.after_run = false;
        if let Some(t) = trace {
            t.push((vault::real(&self.path), None));
        }
        Ok(())
    }

    /// Whether the file holds no frame: its header and nothing after it.
    pub(super) fn holds_no_frame(&self) -> bool {
        // What a holding log dropped and left in its buffer is no frame
        // of the file's (`held_from`).
        self.written <= self.head && self.pending.len() == self.held_from
    }

    /// The header of a file that holds no frame yet rewritten to say a run
    /// of ordered ingest closed before its first frame with records no
    /// sync had covered (`WAL_LOOSE_RUN`): the frames to come begin past
    /// the run's sequence numbers, and a replay that finds the run short
    /// of them ends the log at this file's start. Through a handle of its
    /// own, as `chain` rewrites it; it reaches the device no later than
    /// the first frame's sync, and a header that never does is a file with
    /// no frame the device holds either.
    ///
    /// Never under a cipher: there every ordered run is logged, and a run
    /// whose commits are the log's frames is never loose
    /// (`Db::close_run`). A sealed header's key is wrapped as of its kind,
    /// and this one byte would make it another's.
    pub(super) fn mark_loose_run(&mut self) -> Result<()> {
        debug_assert!(self.holds_no_frame(), "a header marked ahead of its frames");
        debug_assert!(self.enc.is_none(), "a sealed log marked for a run");
        if self.after_run {
            return Ok(());
        }
        let mut f = vault::open_write(&self.path)?;
        f.seek(SeekFrom::Start(WAL_HEAD.len() as u64))?;
        f.write_all(&[WAL_LOOSE_RUN | if self.paged { WAL_PAGED } else { 0 }])?;
        self.loose = true;
        self.after_run = true;
        Ok(())
    }

    /// Replay committed batches: `apply(kind, seq, key, value)` for every record
    /// of every batch whose commit frame was read intact, in order. Frames
    /// after the last commit frame are a batch that never committed -- torn,
    /// or written and never synced -- and are not applied.
    ///
    /// Returns the next sequence number and the length of the file up to and
    /// including the last commit frame. The caller truncates the live WAL to
    /// that length before appending, because a partial batch left in place
    /// would sit in front of the next batch's commit frame and be adopted by
    /// it on the following replay.
    ///
    /// `first` says whether this file heads the chain the open replays.
    /// The third answer is whether the log ended at this file's start: a
    /// gap between the file before and this one's first record to apply,
    /// where this one's header says that file was left loose
    /// (`WAL_LOOSE`) and it is still in the chain. Nothing of such a file
    /// is applied, and the caller applies nothing after it. Where the
    /// file before was synced when this one began, or where this file
    /// heads the chain -- its predecessor retired behind a manifest that
    /// covered every record in it -- a gap is a record lost, and the
    /// open refuses as it always did.
    ///
    /// A run of ordered ingest takes sequence numbers and writes no frame
    /// (`Db::commit_direct`), so the batch after one begins past a gap.
    /// `fill(next, upto)` is asked at such a gap for what the open knows
    /// to hold the numbers from `next` on, short of `upto`, the batch's
    /// first: it answers the number it reached, `next` itself for none.
    /// A gap it closes is no gap. One it leaves open is the log's end at
    /// a loose boundary -- where the header says a run was left unsynced
    /// before this file's first frame (`WAL_LOOSE_RUN`), whether or not
    /// this file heads the chain -- and a record lost anywhere else. The
    /// sequence answered with an end is the one the fill reached: what a
    /// short run did hold is before the end.
    ///
    /// `floor` is where the log the open replays begins, the sequence the
    /// slot taken covers up to: a record this file holds at or above it and
    /// below `from` is one the files before it already held, and no log
    /// the store wrote holds a sequence twice past the slot. Under a cipher
    /// the open names its floor, since there the case is a file put back
    /// from another history of the store, whose records open under the
    /// store's keys (`Wal::overlap`); in the clear it is `from`, and checks
    /// nothing.
    ///
    /// Under a cipher, a file whose header is a sealed log's with a key
    /// that is not this file's is the last life's header under the next
    /// life's name, the state a crash at a rotation leaves where the log's
    /// files are written again in place (`recycle`), and a log with
    /// nothing in it. It is read so whatever `Options::recycle_wal` says
    /// at this open, since the policy that wrote the directory was the
    /// last open's: a store that recycled and is opened recycling nothing
    /// meets the state its recycling left.
    ///
    /// `log` is the file at `path` as `LogMap::open` maps it, whose caller
    /// says how long the mapping stands: a table read where the records lie
    /// keeps it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn replay(
        log: Option<&LogMap>,
        path: &Path,
        id: u64,
        from: u64,
        floor: u64,
        first: bool,
        named: Option<&mut u64>,
        link: &mut Option<vault::Link>,
        apply: impl FnMut(u8, u64, &[u8], &[u8]),
        fill: impl FnMut(u64, u64) -> Result<u64>,
    ) -> Result<(u64, u64, bool)> {
        vault::note("replay", path);
        let Some(log) = log else {
            return Ok((from, 0, false));
        };
        let buf = log.bytes();
        let walked = Wal::replay_view(path, buf, id, from, floor, first, link, apply, fill)?;
        // What the file's page headers name, for the caller that holds
        // them to where the history ends: read through this view and
        // behind the walk, which has been over every page the log's
        // frames reach. Read ahead of the walk they were 12 to 18 ms of
        // an open that replays 40 MB, a sixth of it, through this view or
        // one of their own, and behind it a third of a millisecond.
        if let Some(n) = named {
            *n = (*n).max(Wal::named_in(buf, id));
        }
        Ok(walked)
    }

    /// `replay` over the file's bytes as the open's view holds them, `buf`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn replay_view(
        path: &Path,
        buf: &[u8],
        id: u64,
        from: u64,
        floor: u64,
        first: bool,
        link: &mut Option<vault::Link>,
        apply: impl FnMut(u8, u64, &[u8], &[u8]),
        fill: impl FnMut(u64, u64) -> Result<u64>,
    ) -> Result<(u64, u64, bool)> {
        // What the file must follow, and from here what follows it. A file
        // that holds no history -- its header lost or torn, or a last
        // life's -- leaves it as it found it: the file the writer begins
        // after it follows what came before it.
        let follows = link.take();
        if wal_head_lost(buf) {
            *link = follows;
            return Ok((from, 0, false));
        }
        let Some(v) = path.parent().and_then(vault::under) else {
            // A paged file walked where it lies, around its page headers,
            // and the length answered in the file's own bytes either way.
            let paged = buf.len() >= WAL_MAGIC.len() && wal_paged(buf);
            return Wal::replay_bytes(buf, paged, id, from, floor, first, apply, fill);
        };
        #[cfg(not(feature = "cipher"))]
        match v {}
        #[cfg(feature = "cipher")]
        return {
            // Under a cipher: the records unsealed, one after another to the
            // first that fails its check, into the frames a plain log holds
            // behind a plain header of the file's kind; those walked as a plain
            // log's are; and the length answered in the file's own bytes, the
            // end of the last record the walk kept all of.
            let (enc, kind) = match Wal::sealed(&v, id, buf)? {
                Sealed::Open(enc, kind) => (enc, kind),
                Sealed::Torn | Sealed::Another => {
                    *link = follows;
                    return Ok((from, 0, false));
                }
            };
            let head = wal_sealed_len(&enc);
            // A paged file's records read where they lie, around its page
            // headers (`vault::LogStream`), into the frames they open to.
            let paged = kind & WAL_PAGED != 0;
            let buf = if paged {
                vault::LogStream::laid(buf, head, WAL_PAGE as usize, WAL_PAGE_HEAD)
            } else {
                vault::LogStream::whole(buf)
            };
            let file_end = |s: u64| {
                if paged {
                    wal_file_end(s, head as u64)
                } else {
                    s
                }
            };
            // The log's plaintext, in memory of its own that a core file does
            // not take and that is freed whole where the replay is done
            // (`pager::PlainBuf`); room for all of it from the start, since no
            // record opens to more than it is sealed as.
            let mut frames = pager::PlainBuf::with(&wal_header(kind), WAL_MAGIC.len() + buf.len());
            let mut opened = enc.open_records(&buf, head, &mut frames);
            // A record that fails its tag where the first record of this
            // file's behind it that begins a batch begins it at `from` or
            // below: what failed held only sequences below that one's, which
            // this file does not apply -- the slot covers them, or they are an
            // overlap, which the walk refuses wherever it meets one it can
            // read (`Wal::overlap`) -- so nothing is lost by it and the walk
            // goes on from that record, as if the ones between were not
            // there. A record that begins no batch is the rest of a write
            // sealed as several (`Wal::write_sealed`), whose first bytes are
            // no frame's, and is passed over: what it held is below too. A
            // record that opens is this file's, at its place, under its key,
            // so no caller's bytes can stand for one. The look's work is held
            // to what a log's own tail asks, and stops there.
            let seed = wal_seed(id);
            let mut budget = WalBudget::of(buf.len());
            let mut after = None;
            loop {
                // A log that ends where its records do holds nothing past them
                // to take, and nothing is cut for it: the cut reads every frame
                // the walk holds, a pass of checksums over the whole log that an
                // open after a kill paid for a look that found nothing, 14
                // million instructions of an open of 391 million.
                if !opened.room_past(&buf) {
                    break;
                }
                // What the records walked hold cut back to their last whole
                // batch first: where the record that failed was a piece of a
                // write sealed as several, the pieces before it left that
                // write's head in `frames`, and a record taken behind it would
                // be read as its rest, the walk ending at the cut. Every
                // sequence the cut batch holds is below the first the taken
                // record holds, which is covered, so nothing the open applies
                // goes with it.
                let (whole, held) = wal_whole_end(&frames, seed);
                frames.truncate(whole);
                opened.ends.retain(|&(plain_end, _)| plain_end <= whole);
                // The next file's writer began it after the record it names
                // (`link`): where that is the record right before the failed
                // one -- or, before any record, this file's own link, which
                // a file of no record hands on -- the writer went on from
                // here, and what stands past the failed record is of no
                // history the log goes on in: a dead life's records, a power
                // cut having dropped the write before them and kept theirs,
                // which a later open whose floor has come up to them would
                // take. The look takes nothing, and the file's walk ends
                // where it stands. A record the history did write past a
                // hole -- a torn rewrite of what was synced -- stands before
                // the next file's begin, which names it or one after it. A
                // next file that is not there, whose header is torn or is
                // another file's, names nothing, and the look goes on.
                let here = opened.link_here(&buf, enc.link());
                if here.is_some()
                    && *after.get_or_insert_with(|| Wal::link_after(&v, path, id)) == here
                {
                    #[cfg(test)]
                    LINK_ENDED.with(|n| n.set(n.get() + 1));
                    break;
                }
                // The record taken past the failed one begins a batch above
                // every sequence the records before it hold: a sealed file's
                // records rise with their place, each life appending from
                // where its open's walk ended, so the records between that
                // the look passes over are below the one it takes, and below
                // `from` with it. One at or below what the walk holds is of
                // another history than the records before it, and the open
                // is refused rather than go on from it.
                let mut behind = None;
                let taken = enc.open_past(
                    &buf,
                    &mut opened,
                    &mut |n| budget.spend(n),
                    &mut frames,
                    |plain| match wal_take_past(plain, seed, held, from) {
                        Ok(take) => take,
                        Err(s) => {
                            behind = Some(s);
                            Some(false)
                        }
                    },
                );
                if let Some(s) = behind {
                    return Err(Wal::not_rising(id, s, held.unwrap_or(0)));
                }
                match taken {
                    Ok(true) => {
                        v.looked_past();
                        continue;
                    }
                    Ok(false) => break,
                    Err(_) if budget.spent() => break,
                    Err(e) => return Err(e),
                }
            }
            let (next, valid, ended) =
                Wal::replay_bytes(&frames, false, id, from, floor, first, apply, fill)?;
            // The file's link held to the history it is walked after, where
            // the walk goes on past it: a file of another history of the store
            // -- put back from a copy taken before a cut, or written after one
            // -- whose records open under its key as readily as the history's
            // own, and whose sequences may line up with the files around it,
            // does not splice its commits into this one. A file the log ended
            // at applies nothing, and is not held to it: the loose tail before
            // it a power loss took is the reason its link differs. Nor is a
            // file that applies nothing past where the walk stands: a header
            // over no record, after a power loss took the unsynced tail of the
            // file before it, which a rotation under a policy that held its
            // frames left. Such a file says nothing of the state, and an open
            // that goes on in it begins it again after the history it follows
            // (`Wal::open_append`).
            let mismatched = matches!((follows, enc.link()), (Some(w), Some(h)) if w != h);
            if mismatched && next != from && !ended {
                return Err(err(&format!(
                    "refused: wal-{id:08} was not written after the history the log holds \
                     before it: a log file of another history of the store; nothing was removed"
                )));
            }
            // What follows the file is the last record the walk kept, which
            // the open cuts the file back to and the writer appends after: the
            // tag the writer sealed last, in a file a later one was begun
            // after.
            let kept = opened
                .ends
                .iter()
                .rev()
                .find(|&&(plain_end, _)| plain_end as u64 <= valid)
                .map(|&(_, end)| end);
            *link = kept
                .map(|end| buf.tag_before(end as usize))
                .or(if mismatched { follows } else { enc.link() });
            let valid = kept.unwrap_or(head as u64);
            Ok((next, file_end(valid), ended))
        };
    }

    /// What log file `id` must follow, by the slot the open took, as a
    /// walk of the log comes to it after `prev`, the file walked before
    /// it. The file the slot hands on to follows what the slot says; any
    /// other follows the file before it, which `link` holds already. A file
    /// the slot covers is held to nothing by this: its records are all
    /// below what the slot covers, it applies none, and a file that applies
    /// none is not held to its link (`replay_view`). Past the file the slot
    /// hands on to, a gap in the ids is a file of the history gone, and the
    /// open is refused, naming it.
    pub(super) fn link_from_slot<L>(
        slot: Option<(u64, L)>,
        prev: Option<u64>,
        id: u64,
        link: &mut Option<L>,
    ) -> std::io::Result<()> {
        let Some((l, p)) = slot else {
            return Ok(());
        };
        if id == l {
            *link = Some(p);
        } else if id > l {
            let after = prev.filter(|&b| b >= l).map_or(l, |b| b + 1);
            if after != id {
                return Err(err(&format!(
                    "refused: wal-{after:08} is missing from the log, which goes on at \
                     wal-{id:08} past the file the manifest slot hands on to, wal-{l:08}: \
                     a file of the history is gone; nothing was removed"
                )));
            }
        }
        Ok(())
    }

    /// A store whose history ends at `at`, behind the mark the caller
    /// holds, refused: taken back to an earlier copy of itself, or its log
    /// cut at a record's end, past commits a sync had made durable and the
    /// caller was told were. Nothing in the directory says a newer one
    /// existed; the mark does.
    pub(super) fn behind_mark(at: u64, mark: Option<u64>) -> Result<()> {
        match mark {
            Some(seq) if at < seq => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "refused: the store's history ends at sequence {at}, and the mark the \
                     caller holds says every commit below {seq} was durable: the store was \
                     taken back, or its log cut; nothing was removed"
                ),
            )),
            _ => Ok(()),
        }
    }

    /// The log files `ids`, which an open replays frames of, made durable
    /// by a sync of each that this open issues and one of the directory
    /// that names them: read back is not synced, and an open returns only
    /// once what it replayed is durable. `done` holds the files this open
    /// has synced so, which are passed over; `synced` is the open's
    /// record of its syncs (`Db::open_synced_files`), and `traced` the
    /// same by each file's id with its length, for a test's trace
    /// (`Db::trace_wal_syncs`). A sync that fails fails the open, in
    /// words that name the file. The directory's left out where not
    /// `named`: the open's own to make, once it has begun the file its
    /// frames go to and one sync covers both names.
    pub(super) fn sync_replayed(
        dir: &Path,
        ids: &[u64],
        named: bool,
        done: &mut Vec<u64>,
        synced: &mut Vec<String>,
        traced: &mut Vec<(u64, u64)>,
    ) -> Result<()> {
        let mut any = false;
        for &id in ids {
            if done.contains(&id) {
                continue;
            }
            let path = Db::wal_path(dir, id);
            vault::open(&path)
                .and_then(|f| f.sync_data_at(&path))
                .map_err(|e| {
                    vault::reworded(
                        &e,
                        format!(
                            "the open could not make durable wal-{id:08}, whose commits it \
                             read back: {e}"
                        ),
                    )
                })?;
            done.push(id);
            synced.push(format!("wal-{id:08}"));
            traced.push((id, vault::len(&path)?));
            any = true;
        }
        if any && named {
            Wal::name_replayed(dir, synced)?;
        }
        Ok(())
    }

    /// The directory synced for the names of the log files an open read
    /// back (`sync_replayed`).
    pub(super) fn name_replayed(dir: &Path, synced: &mut Vec<String>) -> Result<()> {
        vault::sync_dir(dir).map_err(|e| {
            vault::reworded(
                &e,
                format!(
                    "the open could not make durable the directory that names the log it \
                     read back: {e}"
                ),
            )
        })?;
        synced.push(".".into());
        Ok(())
    }

    /// The greatest sequence a page header of the log file of id `id`
    /// names (`wal_page_header`): zero for a file that is not there, and
    /// for an unpaged one, in whose bytes a caller's value can stand where
    /// a header would. A file whose first sector is lost is read for the
    /// headers of its pages past the first, the sector having taken the
    /// kind with it.
    pub(super) fn durable_named(path: &Path, id: u64) -> Result<u64> {
        Ok(LogMap::open(path)?.map_or(0, |log| Wal::named_in(log.bytes(), id)))
    }

    /// `durable_named` of a log file's bytes, `buf`.
    pub(super) fn named_in(buf: &[u8], id: u64) -> u64 {
        if wal_head_lost(buf) {
            return wal_pages_durable(buf, id, None);
        }
        let head = if buf.starts_with(WAL_HEAD_SEALED) {
            WAL_SEALED_LEN
        } else if buf.starts_with(WAL_HEAD_SEALED_V2) {
            WAL_SEALED_LEN_V2
        } else {
            WAL_MAGIC.len()
        };
        if buf.len() < WAL_MAGIC.len() || !wal_paged(buf) {
            return 0;
        }
        wal_pages_durable(buf, id, Some(head))
    }

    /// The open's refusal where a page header names a commit past where
    /// the log's history ends: a commit a sync had put on the device is
    /// not there.
    #[cold]
    pub(super) fn named_past(named: u64, reached: u64) -> std::io::Error {
        err(&format!(
            "refused: the log's history ends at sequence {reached}, and a page of the log \
             says every commit below sequence {named} was on the device when it was written: \
             a durable commit is missing; nothing was removed"
        ))
    }

    /// The open's refusal where the record a walk of a sealed log took
    /// past a failed one begins a batch at sequence `s`, at or below `held`,
    /// the greatest the records before the failed one hold: the file's
    /// records do not rise with their place.
    #[cfg(feature = "cipher")]
    #[cold]
    pub(super) fn not_rising(id: u64, s: u64, held: u64) -> std::io::Error {
        err(&format!(
            "refused: wal-{id:08} holds past a record that failed its check a batch from \
             sequence {s}, at or below sequence {held}, which the records before it hold: \
             the log holds two histories of the store; nothing was removed"
        ))
    }

    /// The link of the log file after `id` in `path`'s directory, the
    /// record of `id` its writer began it after (`Wal::open_append`): none
    /// where the file is not there, or its header is torn, of the old
    /// layout, or another file's. Read only where a walk of `id` looks past
    /// a record that failed its check.
    #[cfg(feature = "cipher")]
    #[cold]
    pub(super) fn link_after(v: &vault::Vault, path: &Path, id: u64) -> Option<vault::Link> {
        let file = vault::open(Db::wal_path(path.parent()?, id + 1)).ok()?;
        let mut head = vec![0; WAL_SEALED_LEN];
        file.read_exact_at(&mut head, 0).ok()?;
        match Wal::sealed(v, id + 1, &head) {
            Ok(Sealed::Open(enc, _)) => enc.link(),
            _ => None,
        }
    }

    /// What a replay meets in a record it skips as below `from` and at or
    /// above `floor`: a sequence the files before this one already took,
    /// past what the slot covers, held again.
    #[cold]
    pub(super) fn overlap(s: u64, from: u64) -> std::io::Error {
        err(&format!(
            "refused: a log file holds a record of sequence {s}, which the files before it in \
             the log already hold, past what the manifest slot covers, up to {from}: the log \
             holds two histories of the store; nothing was removed"
        ))
    }

    /// `replay` over a log's frames in `buf`: a plain log's stream, or,
    /// `paged`, a paged file as it stands (`LogFrames`), from the first to the
    /// last. The length answered is in `buf`'s own bytes.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn replay_bytes(
        buf: &[u8],
        paged: bool,
        id: u64,
        from: u64,
        floor: u64,
        first: bool,
        apply: impl FnMut(u8, u64, &[u8], &[u8]),
        fill: impl FnMut(u64, u64) -> Result<u64>,
    ) -> Result<(u64, u64, bool)> {
        let Some(f) = LogFrames::of(buf, paged, id, from, floor, first)? else {
            return Ok((from, 0, false));
        };
        let to = Wal::replay_frames(&f, f.begin(), usize::MAX, &mut Laying::new(apply), fill)?;
        Ok((to.next, to.end as u64, to.ended))
    }

    /// The batches of the log `f` from where a walk stands, `at`, to the
    /// log's end, or to the first commit frame that begins at the place
    /// `stop` or past it: each record handed to `keep` as the walk comes to
    /// it, and each batch once its commit frame has checked. A frame that
    /// lies whole in a page is read there; one that crosses a page's end,
    /// one in thirty-four of the suite's records, is gathered beside the
    /// file; and a batch's checksum is taken a stretch at a time, four
    /// whole pages side by side where it holds them (`Laid::crc`).
    ///
    /// A paged file was first walked as a copy of its stream
    /// (`wal_unlay`), a second log the size of the log, and an open paid a
    /// fresh page's fault for every page of it: 10,100 faults and 23 to 27
    /// ms of an open that replays 40 MB, a third of what that open took
    /// before the pages.
    ///
    /// Out of line: in a build without the `cipher` feature its one other
    /// caller, the sealed log's walk, is gone, and the walk was inlined
    /// into `replay`, where the count by function holds it apart (`cost`,
    /// the `merge` probe).
    #[inline(never)]
    pub(super) fn replay_frames(
        f: &LogFrames<'_>,
        at: Stand,
        stop: usize,
        keep: &mut impl Keeper,
        mut fill: impl FnMut(u64, u64) -> Result<u64>,
    ) -> Result<Reached> {
        let &LogFrames {
            laid,
            id,
            loose,
            start,
            from,
            floor,
        } = f;
        let buf = laid.buf;
        let seed = wal_seed(id);
        let mut p = laid.past(at.end);
        // The file to the end of the stretch `p` stands in, taken again
        // only as the walk crosses that end: asked at every frame, the end
        // and the step past a header were twenty instructions a record,
        // and a frame read out of the whole file, by offsets the compiler
        // could not hold to its length, six more in checks of its bounds.
        let mut page: &[u8] = &buf[..laid.stretch(p)];
        let mut next_seq = at.next;
        let mut committed_seq = at.next;
        let mut valid_len = at.end;
        let mut batch_start = p;
        // The records of the batch being read: how many, the first one's
        // number, and whether each is numbered one past the one before it,
        // as a writer numbers them.
        let (mut records, mut first, mut even) = (0u64, 0u64, true);
        // A frame of the batch this release does not read, by its kind.
        let mut odd: Option<u8> = None;
        loop {
            // The frame's header where it lies whole, or gathered across a
            // page's end; the walk ends where the stream holds no header.
            let (len, crc, body_at) = if p + FRAME_HEADER < page.len() {
                (
                    u32::from_le_bytes(page[p..p + 4].try_into().unwrap()) as usize,
                    u32::from_le_bytes(page[p + 4..p + 8].try_into().unwrap()),
                    p + FRAME_HEADER,
                )
            } else {
                // The header ends its stretch or crosses it: the body
                // begins in the next.
                let Some((h, e)) = laid.header(p, page.len()) else {
                    break;
                };
                let body_at = laid.past(e);
                page = &buf[..laid.stretch(body_at)];
                (
                    u32::from_le_bytes(h[..4].try_into().unwrap()) as usize,
                    u32::from_le_bytes(h[4..].try_into().unwrap()),
                    body_at,
                )
            };
            if len < 9 {
                break;
            }
            // The body where it lies whole, or gathered behind its header:
            // `body_at` in `buf` or in the spill, and `end` where it ends in
            // `buf`.
            let (gathered, body_at, end) = match body_at.checked_add(len) {
                Some(e) if e <= page.len() => (false, body_at, e),
                _ => {
                    if laid.left(body_at) < len {
                        break;
                    }
                    let spill = keep.spill();
                    // Memory the allocator will not give is an error of the
                    // open's, as a table's own is.
                    spill.try_reserve(FRAME_HEADER + len)?;
                    spill.extend_from_slice(&(len as u32).to_le_bytes());
                    spill.extend_from_slice(&crc.to_le_bytes());
                    let at = spill.len();
                    let Some(e) = laid.gather(body_at, len, spill) else {
                        break;
                    };
                    (true, at, e)
                }
            };
            let body: &[u8] = if gathered {
                &keep.spill()[body_at..]
            } else {
                &page[body_at..end]
            };
            let seq = u64::from_le_bytes(body[..8].try_into().unwrap());
            let kind = body[8];
            match kind {
                WAL_COMMIT if body.len() == WAL_COMMIT_BODY => {
                    // The commit frame's own CRC, then the batch's. Either
                    // failing means the batch never made it whole, and the
                    // walk ends here -- what a torn tail always meant.
                    if crc32(body) ^ seed != crc {
                        break;
                    }
                    let want = u32::from_le_bytes(body[9..13].try_into().unwrap());
                    if gathered {
                        keep.spill().truncate(body_at - FRAME_HEADER);
                    }
                    // The batch's stream from its first frame to this one.
                    if laid.crc(batch_start, p) ^ seed != want {
                        break;
                    }
                    // A batch that verifies over a frame this release cannot
                    // read is a newer release's: refused as one, since read
                    // without it the batch would drop what it holds.
                    if let Some(k) = odd {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            format!(
                                "wal-{id:08} holds a frame of kind {k} that this release \
                                 does not read, in a batch that verifies at sequence {seq}: \
                                 a newer release's log"
                            ),
                        ));
                    }
                    // Intact. Now the sequence has to be continuous, which is
                    // a statement about durability rather than damage: a gap
                    // in a verified batch is a record the writer lost, and
                    // that is an error, not a torn tail -- except at the
                    // first record this file would apply, under a loose
                    // boundary, where it is the tail the file before lost
                    // and the log ends before this file.
                    let numbers = if records == 0 {
                        Numbers::Rising(seq, seq)
                    } else if even && first.checked_add(records) == Some(seq) {
                        Numbers::Rising(first, seq)
                    } else {
                        Numbers::Listed(laid.numbers(batch_start, p), seq)
                    };
                    if let Some(f) = numbers.applied(from).filter(|&f| f > next_seq) {
                        // A run's numbers, if anything holds them.
                        next_seq = fill(next_seq, f)?;
                        if f != next_seq && loose && committed_seq == from {
                            keep.lost(buf);
                            return Ok(Reached::ended(start, next_seq));
                        }
                    }
                    // A record below `from` at or above `floor`, which the
                    // files before this one already hold (`Wal::overlap`):
                    // asked only where the two differ -- under a cipher,
                    // where the open names a floor below the file's start.
                    // In the clear `floor` is `from`.
                    if floor < from {
                        if let Some(s) = numbers.between(floor, from) {
                            return Err(Wal::overlap(s, from));
                        }
                    }
                    let Some(next) = numbers.follow(next_seq, from) else {
                        return Err(err("wal sequence gap: a durable record is missing"));
                    };
                    next_seq = next;
                    keep.batch(buf);
                    (records, even, odd) = (0, true, None);
                    committed_seq = next_seq;
                    // An end at a page's end is that page's end.
                    valid_len = end;
                    batch_start = laid.past(end);
                    if p >= stop {
                        return Ok(Reached::to(valid_len, committed_seq, Some(p)));
                    }
                }
                WAL_PUT | WAL_DEL => {
                    if records == 0 {
                        first = seq;
                    }
                    even &= seq == first.wrapping_add(records);
                    records += 1;
                    // A record frame is checked by its batch, so anything
                    // malformed here is judged by the batch's commit frame:
                    // a batch that verifies over it holds a frame this
                    // release cannot read. Its `crc` word is zero by
                    // construction, and its key no longer than a store holds
                    // (`MAX_KEY_LEN`). Each test is its own early answer:
                    // written as one chain of options the parse cost seven
                    // instructions a record more.
                    let mut q = 9usize;
                    let klen = match get_uvarint(body, &mut q) {
                        Some(klen) if crc == 0 && klen <= MAX_KEY_LEN as u64 => {
                            let klen = klen as usize;
                            let kend = q + klen;
                            let fits =
                                kend <= body.len() && (kind == WAL_PUT || kend == body.len());
                            fits.then_some(klen)
                        }
                        _ => None,
                    };
                    match klen {
                        Some(klen) if seq >= from => {
                            let r = Place {
                                frame: match gathered {
                                    true => Lies::InSpill(body_at - FRAME_HEADER),
                                    false if body_at == p + FRAME_HEADER => Lies::InFile(p),
                                    false => Lies::Parted(body_at),
                                },
                                key: body_at + q,
                                value: body_at + q + klen,
                                end: body_at + len,
                            };
                            keep.record(kind, seq, r, buf);
                        }
                        // Below what this file is to apply, and not kept.
                        Some(_) if gathered => keep.spill().truncate(body_at - FRAME_HEADER),
                        Some(_) => {}
                        None => odd = odd.or(Some(kind)),
                    }
                }
                // A frame of a kind this release does not read: walked past
                // by its length and judged by its batch, as above.
                _ => odd = odd.or(Some(kind)),
            }
            p = end;
            if p >= page.len() {
                // The frame ended its stretch, or past it: the next is
                // behind a page's header, in a stretch of its own.
                p = laid.past(end);
                page = &buf[..laid.stretch(p)];
            }
        }
        // The records handed over since the last commit never committed:
        // lost whole.
        keep.lost(buf);
        Ok(Reached::to(valid_len, committed_seq, None))
    }
}

/// Of the frames `pending` holds from `at`, which begin a batch, where the
/// whole batches that fit in `room` bytes from `at` end, `at` for none;
/// and where the first batch ends. A sealed write fills a record with
/// whole batches while they fit (`Wal::write_sealed`), so a record that
/// fails its tag takes no batch with it that a record before it holds,
/// and one too large for a record begins records of its own.
#[cfg(feature = "cipher")]
pub(super) fn wal_whole_batches(pending: &[u8], at: usize, room: usize) -> (usize, usize) {
    if pending.len() - at <= room {
        return (pending.len(), pending.len());
    }
    let (mut fit, mut first) = (at, None);
    let mut q = at;
    while pending.len() - q >= FRAME_HEADER + 9 {
        let len = u32::from_le_bytes(pending[q..q + 4].try_into().unwrap()) as usize;
        let end = q + FRAME_HEADER + len;
        if len == WAL_COMMIT_BODY && pending[q + FRAME_HEADER + 8] == WAL_COMMIT {
            first.get_or_insert(end);
            if end - at > room {
                break;
            }
            fit = end;
        }
        q = end;
    }
    (fit, first.unwrap_or(pending.len()))
}

#[cfg(test)]
thread_local! {
    /// A test's: this thread's opens leave the live log's tail past where
    /// its walk ended and append behind it -- 1 under the check that it
    /// does not, 2 with that check passed over.
    pub(super) static KEEP_TAIL: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The looks past a failed record on this thread that the next log
    /// file's link ended (`Wal::link_after`): what a test of a dead record
    /// behind a hole counts.
    pub(super) static LINK_ENDED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The cuts `wal_whole_end` made on this thread, each a pass of
    /// checksums over every frame handed it: what a test of the sealed
    /// log's open counts.
    pub(super) static WHOLE_ENDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where the last whole batch of a log's frames, `plain` (behind a plain
/// header, as `replay_frames` reads them), ends under `seed`: past the last
/// commit frame whose own CRC and whose batch's verify, read along the
/// frames' lengths from the header to the first that does not; and that
/// commit frame's sequence, the greatest the whole batches hold.
#[cfg(feature = "cipher")]
pub(super) fn wal_whole_end(plain: &[u8], seed: u32) -> (usize, Option<u64>) {
    #[cfg(test)]
    WHOLE_ENDS.with(|n| n.set(n.get() + 1));
    let (mut q, mut start) = (WAL_MAGIC.len(), WAL_MAGIC.len());
    let mut whole = q.min(plain.len());
    let mut last = None;
    while plain.len().saturating_sub(q) >= FRAME_HEADER {
        let len = u32::from_le_bytes(plain[q..q + 4].try_into().unwrap()) as usize;
        let Some(end) = (q + FRAME_HEADER).checked_add(len) else {
            break;
        };
        if end > plain.len() || len < 9 {
            break;
        }
        if len == WAL_COMMIT_BODY && plain[q + FRAME_HEADER + 8] == WAL_COMMIT {
            let Some(seq) = wal_commit_at(plain, q, seed) else {
                break;
            };
            let want = u32::from_le_bytes(plain[q + FRAME_HEADER + 9..end].try_into().unwrap());
            if crc32(&plain[start..q]) ^ seed != want {
                break;
            }
            whole = end;
            start = end;
            last = Some(seq);
        }
        q = end;
    }
    (whole, last)
}

/// The sequence of the commit frame at `q` in `buf` where it is one whose
/// own CRC verifies under `seed`.
#[cfg(feature = "cipher")]
pub(super) fn wal_commit_at(buf: &[u8], q: usize, seed: u32) -> Option<u64> {
    let body = buf.get(q + FRAME_HEADER..q + FRAME_HEADER + WAL_COMMIT_BODY)?;
    let len = u32::from_le_bytes(buf[q..q + 4].try_into().unwrap()) as usize;
    let crc = u32::from_le_bytes(buf[q + 4..q + 8].try_into().unwrap());
    (len == WAL_COMMIT_BODY && body[8] == WAL_COMMIT && crc32(body) ^ seed == crc)
        .then(|| u64::from_le_bytes(body[..8].try_into().unwrap()))
}

/// Where a sealed record's frames, `plain`, begin with a whole batch under
/// `seed` -- its frames' lengths walk to a commit frame whose own CRC and
/// whose batch's verify -- the sequence of its first frame: the least the
/// record holds, a file's sequences rising. None for a record that begins
/// no batch, whose first bytes may be no frame's.
#[cfg(feature = "cipher")]
pub(super) fn wal_batch_first(plain: &[u8], seed: u32) -> Option<u64> {
    let mut q = 0;
    while plain.len() - q >= FRAME_HEADER {
        let len = u32::from_le_bytes(plain[q..q + 4].try_into().unwrap()) as usize;
        let end = (q + FRAME_HEADER).checked_add(len)?;
        if end > plain.len() || len < 9 {
            return None;
        }
        if len == WAL_COMMIT_BODY && plain[q + FRAME_HEADER + 8] == WAL_COMMIT {
            wal_commit_at(plain, q, seed)?;
            let want = u32::from_le_bytes(plain[q + FRAME_HEADER + 9..end].try_into().unwrap());
            if crc32(&plain[..q]) ^ seed != want {
                return None;
            }
            let s = plain.get(FRAME_HEADER..FRAME_HEADER + 8)?;
            return Some(u64::from_le_bytes(s.try_into().unwrap()));
        }
        q = end;
    }
    None
}

/// What the walk of a sealed log makes of a record its look past a failed
/// one found, whose frames are `plain` (`LogCipher::open_past`): a record
/// that begins no batch passed over (`None`), one whose batch begins at
/// `from` or below taken, one above it refused -- the log ends at the
/// failed record -- and one whose batch begins at or below `held`, the
/// greatest sequence the records before the failed one hold, answered
/// (`Err`) with its first sequence: the records of a sealed file rise with
/// their place, and one that does not is of another history.
#[cfg(feature = "cipher")]
pub(super) fn wal_take_past(
    plain: &[u8],
    seed: u32,
    held: Option<u64>,
    from: u64,
) -> std::result::Result<Option<bool>, u64> {
    let Some(s) = wal_batch_first(plain, seed) else {
        return Ok(None);
    };
    if held.is_some_and(|h| s <= h) {
        return Err(s);
    }
    Ok(Some(s <= from))
}

/// The work a look past a sealed log's failed record may spend: bytes
/// decrypted, a few times the file's length. An honest file spends about
/// none, and a file made so that every offset leads to a long trial would
/// otherwise cost the square of its length (`vault::LogCipher::open_past`).
/// Spent, it ends the look, and the walk ends where it stands.
#[cfg(feature = "cipher")]
pub(crate) struct WalBudget {
    pub(super) left: u64,
    pub(super) spent: bool,
}

#[cfg(feature = "cipher")]
impl WalBudget {
    #[cfg(feature = "cipher")]
    pub(super) fn of(len: usize) -> WalBudget {
        WalBudget {
            left: 4 * len as u64 + (1 << 20),
            spent: false,
        }
    }

    /// Whether a spend was refused.
    #[cfg(feature = "cipher")]
    pub(super) fn spent(&self) -> bool {
        self.spent
    }

    /// `n` more bytes spent, or, once the budget is, an error that ends
    /// the look (`spent`).
    #[cfg(feature = "cipher")]
    pub(crate) fn spend(&mut self, n: usize) -> Result<()> {
        match self.left.checked_sub(n as u64) {
            Some(left) if !self.spent => {
                self.left = left;
                Ok(())
            }
            _ => {
                self.spent = true;
                Err(err("the look past the log's failed record spent its work"))
            }
        }
    }
}

/// The length of a commit frame's body: sequence, kind and the batch's CRC.
pub(super) const WAL_COMMIT_BODY: usize = 8 + 1 + 4;

/// A partition's fence, encoded into its segment's name.
///
/// A boundary between two partitions is one value, shared by the two: a
/// prefix of the first key above it that sorts above the last key below
/// it. Where sixteen bytes of that key do, the fence is those sixteen
/// bytes, and the router compares it as one word (`fence_word`); where the
/// two keys agree for sixteen bytes or more, it is the key's shortest
/// prefix that sorts above the key before it, one byte past what the two
/// share (`fence_above`), and a state that holds such a fence is searched
/// by its fences' bytes (`State::part_of`), as a state with a fence past
/// a word always was. A fence may
/// only be *widened*, never narrowed: a wide fence costs an unnecessary
/// probe while a narrow one loses a key.
pub(super) const FENCE_MAX: usize = 16;

/// How many bytes of `k` make the fence that opens at it, above `prev`:
/// one past what the two share, and `FENCE_MAX` at least where `k` has
/// them. Nothing where `k` is not above `prev`. A fence is a prefix of a
/// key, so it is as long as a key can be (`MAX_KEY_LEN`) at the most, and
/// a manifest writes it under that length (`manifest_names_v4`).
#[inline]
pub(super) fn fence_len_above(prev: &[u8], k: &[u8]) -> Option<usize> {
    let lcp = prev.iter().zip(k).take_while(|(a, b)| a == b).count();
    if lcp == k.len() || prev.get(lcp).is_some_and(|&p| p > k[lcp]) {
        return None;
    }
    Some((lcp + 1).max(k.len().min(FENCE_MAX)))
}

/// The fence that opens at `k` above `prev` (`fence_len_above`): a prefix
/// of `k`, so at or below it, that sorts above `prev`.
pub(super) fn fence_above<'a>(prev: &[u8], k: &'a [u8]) -> Option<&'a [u8]> {
    fence_len_above(prev, k).map(|n| &k[..n])
}

/// The first of the fences `words` (`fence_word`) above `key`: the
/// partition whose range holds it, where `words` are the upper fences of
/// every partition but the last, in order (`State::part_of`).
///
/// A fence or a key as the search compares it (`fence_word`) is its first sixteen
/// bytes big-endian in a word, padded with zeros, and how many of them it
/// has. For a fence `h` of sixteen bytes or fewer, `h <= k` exactly where
/// `fence_word(h) <= fence_word(k)`: words that differ differ first at a
/// byte both have, or where the shorter's padding meets a byte of the
/// longer's above zero, which is the longer one sorting after its prefix;
/// words that tie say the shorter is a prefix of the longer's first
/// sixteen bytes and the rest of those are zeros, so the length orders
/// them, and a key past sixteen bytes has the length of a word.
#[inline(always)]
pub(super) fn place_by_words(words: &[(u128, u8)], key: &[u8]) -> usize {
    let k = fence_word(key);
    words.partition_point(|&w| w <= k)
}

/// The partition of `np` that holds `key`: by `words` where they are the
/// upper fences of all but the last (`fence_words_of`), else by `bytes`,
/// the search of the fences' bytes.
#[inline(always)]
pub(super) fn part_by(
    words: Option<&[(u128, u8)]>,
    np: usize,
    key: &[u8],
    bytes: impl FnOnce() -> usize,
) -> usize {
    match words {
        Some(w) if w.len() + 1 == np => place_by_words(w, key),
        _ => bytes(),
    }
}

/// The upper fences `his` of a state's partitions but the last as words
/// (`fence_word`), in order; empty where one is longer than a word or
/// missing, which no store a writer made names, and a name decoded from a
/// file can (`unhex`).
pub(super) fn fence_words_of<'a>(
    his: impl Iterator<Item = Option<&'a [u8]>>,
) -> std::sync::Arc<[(u128, u8)]> {
    let words: Option<Vec<(u128, u8)>> = his
        .map(|h| h.filter(|h| h.len() <= 16).map(fence_word))
        .collect();
    words.unwrap_or_default().into()
}

/// See `place_by_words`.
#[inline(always)]
pub(super) fn fence_word(b: &[u8]) -> (u128, u8) {
    match b.first_chunk::<16>() {
        Some(w) => (u128::from_be_bytes(*w), 16),
        None => {
            let mut w = [0u8; 16];
            w[..b.len()].copy_from_slice(b);
            (u128::from_be_bytes(w), b.len() as u8)
        }
    }
}

/// A segment open for ordered ingest: its writer, the temp file it streams
/// to, its id, and how many of the ordered memtable's entries it holds --
/// the rest are the batch in progress.
pub(super) struct Direct {
    pub(super) w: PieceWriter,
    pub(super) tmp: PathBuf,
    pub(super) id: u64,
    pub(super) committed: usize,
    /// Where the table's record stream is
    /// written to from here: its end at the last commit, marker included.
    pub(super) stream_from: usize,
    /// Under a cipher, how many of the table's entries the log holds
    /// (`Db::log_run`).
    pub(super) logged: usize,
    /// The table's stream payload (`MemTable::stream_payload`) at the last
    /// commit: what the next batch
    /// holds is the count less this.
    pub(super) payload_from: u64,
    /// Whether the file holds commits no sync has covered: every commit
    /// under a policy that did not sync it, until one that does. A run
    /// that closes so is loose (`Db::loose_runs`).
    pub(super) unsynced: bool,
    /// Whether the directory's entry for the temp name is behind a
    /// barrier: the first sync that acknowledges a commit of the run
    /// makes it so (`Db::sync_run`), since a sync of the file does not
    /// promise the entry that names it.
    pub(super) named: bool,
    /// The writer's own description of the file, opened as the file was
    /// made, before any record of the run is on it: what the run's sync by
    /// policy goes through once the run has closed loose (`LooseRun`),
    /// where its seal's thread syncs the file through the run's writer and
    /// may be the first to hear of a failed writeback. `None` for a logged
    /// run, whose file is a memory file and never loose.
    pub(super) watch: Option<vault::Watch>,
}

/// The file made ahead for the next run of ordered ingest
/// (`Options::run_spare`), by the segment id reserved for that run. The
/// writer reserves the id as the run before it begins, so a run's id does
/// not turn on whether its file was ready, and the segment work makes the
/// file: `Wanted` until it has, `Made` once the empty file is under the
/// run's temp name, `Ready` once a sync of the directory stands behind
/// that, and `Failed` where it could not be made. A run begins in a
/// `Ready` file with no barrier of its own; any other it takes as it
/// took none, making the file and its barrier itself. `Off` in a store
/// without the option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunSpare {
    Off,
    Wanted(u64),
    Made(u64),
    Ready(u64),
    Failed(u64),
}

/// A run of ordered ingest that closed with commits no sync had covered,
/// handed to its seal: the temp name its segment keeps until the manifest
/// names it, and a handle of its own on the file -- a description of its
/// own, opened as the run's file was made (`Direct::watch`), so a sync
/// through it reports a failed writeback whatever the seal's handle or the
/// close's presync has seen. Opened at the close, after the run was handed,
/// it was a description that a failure the seal's fsync or the presync had
/// already reported answers `Ok` (`vault::Watch`): a `sync` after a flush
/// whose presync failed acknowledged the run's commits over the pages the
/// failed sync had dropped. The first sync by policy syncs it, before the
/// live log, since what the policy acknowledges then is everything
/// committed so far and this run's records are before it
/// (`Db::sync_wal`), and the directory with it where no barrier has
/// promised the temp name yet (`named`, the run's own at its close); one
/// whose temp name is gone landed durable and needs nothing.
pub(super) struct LooseRun {
    pub(super) tmp: PathBuf,
    pub(super) file: vault::Watch,
    pub(super) named: bool,
    /// A failure the run's own open was told already -- its drain's
    /// presync, made through the same open -- which the sync that covers
    /// the run answers, since that open is told nothing more.
    pub(super) failed: Option<std::io::Error>,
}

/// One partition as `Db::partition_ranges` gives it.
#[cfg(feature = "testing")]
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartitionRange {
    pub lo: Vec<u8>,
    pub hi: Option<Vec<u8>>,
    pub bytes: u64,
    pub keys: usize,
}

/// A half-open key range `[lo, hi)`, `None` above meaning unbounded. The
/// live partitions tile the key space with these, and every merge output
/// is named by one.
pub(super) type Fence = (Vec<u8>, Option<Vec<u8>>);
