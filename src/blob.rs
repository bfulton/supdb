//! A read-only view of a sealed supdb file, over any `Bytes` source.
//!
//! `Blob` reads one segment, from a mapping of its file or from any other
//! source of its bytes: an object a browser fetched, addressed through a
//! synchronous byte source. A store reads its own segments through it, so the
//! code a browser runs is the code the store runs. Over a mapping it lends
//! what it reads; over a source that cannot lend, it copies.
//!
//! `SparseBlob` reads the same file and fetches of its key section only what
//! a read needs. `tests/blob.rs` holds the readers to each other: `Blob`
//! lending, `Blob` copying and `SparseBlob`.
//!
//! ## What it deliberately does not do
//!
//! No writing, no checkpointing, no reader table, no time travel. A sealed
//! day index has one generation and nobody is mutating it; the slot table
//! exists to stop a *writer* reusing space under a reader, and there is no
//! writer. Leaving it out is what keeps the wasm build to a reader.

use crate::block::{self, BlockLoc};
use crate::bytes::{short, Bytes};
use crate::flatindex::{self, FlatIndex, MappedBlocks, Pieces, Sect};
use crate::index::{Ext, Exts};
use std::cell::Cell;
use std::io::{Error, ErrorKind, Result};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

fn corrupt(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidData, format!("supdb: {msg}"))
}

/// Bytes `put_uvarint` spends on `v`. The mirror of `index::put_uvarint`, and
/// the reason `count_fixed` can do its arithmetic without touching a block.
fn varint_len(mut v: u64) -> u64 {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// The record count of a run of fixed-width values, from the extent list
/// alone. `None` when the extents are not consistent with that width.
///
/// Three checks. The first is that the run is a whole number of strides --
/// necessary, and on its own badly insufficient: a fixture of
/// variable-length `k:i` strings produced a run of 17 values whose bytes
/// divided exactly by a stride of 4 and this returned 23. `tests/blob.rs`
/// carries that case.
///
/// The second is `Ext::last`, the offset of the final record in the run:
/// for `n` records of one stride it must be exactly `(n - 1) * stride`. The
/// third is the count the extent states (`Ext::records`), which must be the
/// count the stride gives, so a count answered is always the run's own.
///
/// What is not proved is the width: a run of mixed widths can satisfy all
/// three (3, 5 and 4 bytes asked about as 4), and is then answered with its
/// right count. The caller knows its own schema.
fn fixed_count(exts: &[Ext], stride: u64, width: u64) -> Option<u64> {
    if stride == 0 {
        return None;
    }
    let mut total = 0u64;
    for e in exts {
        // A fixed run says its width outright (format v6): exact when it is
        // the width asked about, and a definite no when it is not.
        if e.is_fixed() {
            if e.fixed_width()? as u64 != width {
                return None;
            }
            total += u64::from(e.records());
            continue;
        }
        let len = e.len as u64;
        if len == 0 || !len.is_multiple_of(stride) {
            return None;
        }
        let n = len / stride;
        if e.last as u64 != (n - 1) * stride || n != u64::from(e.records()) {
            return None;
        }
        total += n;
    }
    Some(total)
}

/// Superblock magic and geometry: `format`'s, the one definition, which
/// compiles on every target.
///
/// This module kept a copy once, from when the constants lived in the write
/// path and the write path did not compile for wasm, and the copy went off:
/// the writer grew two superblock fields, the encoded size went from 120
/// bytes to 136 and the magic to version 2, and this decoder went on slicing
/// 120 -- reading a prefix that no longer reached the checksum, and reporting
/// a perfectly healthy file as "no valid supdb checkpoint". `tests/blob.rs`,
/// which opens a store the writer wrote, failed on six paths at once, which
/// is how it was found, and the copy was then asserted equal to the writer's
/// at compile time on native builds. With the constants in `format`, the
/// copy was the only reason `format`'s own were unread on wasm; the reader
/// names them now, and the assertion left is the superblock's arithmetic.
use crate::format::{MAGIC, MAGIC_FNV, SLOT, SUPER, SUPER_BYTES as SB_BYTES};
const SB_FIELDS: usize = 16;

/// The superblock page's extension: what a write-once segment adds after
/// the two slots so a sparse open can plan itself from the probe alone.
/// Twenty words -- magic, generation, then the absolute offset and length
/// of the fence, the directory, the hash region and the checksum row, a
/// copy of the block table and a copy of the fence when the writer placed
/// them in a head reserve, the fence copy's CRC, the row copy's offset,
/// the directory copy's offset and CRC, the segment's payload, and one
/// spare -- then a copy of the key section's 192-byte header, then the FNV
/// of all of it. Every segment a store writes carries it; a file without
/// it has the page zero there, and the magic says so.
const SX_OFF: usize = 1024;
const SX_MAGIC: u64 = 0x5355_5044_4253_5831;
const SX_WORDS: usize = 20;
/// Bytes of the extension: the words, the header copy, the checksum.
pub const SX_BYTES: usize = SX_WORDS * 8 + flatindex::HEADER_BYTES + 8;

/// A decoded superblock extension. Offsets are absolute.
#[derive(Clone, Copy, Debug)]
pub struct SuperExt {
    /// Where the fence lies, and its length.
    pub fence: (u64, u64),
    /// Where the directory lies, and its length.
    pub dir: (u64, u64),
    /// Where the hash lies, and its length.
    pub hash: (u64, u64),
    /// Where the key section's checksum row lies, and its length.
    pub row: (u64, u64),
    /// The block table, when it lives in the head reserve.
    pub table_copy: Option<(u64, u64)>,
    /// A copy of the fence in the head reserve, with its CRC32C.
    pub fence_copy: Option<(u64, u64, u32)>,
    /// A copy of the checksum row in the head reserve (its length is
    /// `row.1`), so verification needs nothing from the section's end.
    pub row_copy: Option<u64>,
    /// A copy of the directory in the head reserve (length `dir.1`), with
    /// its CRC32C, so a directory-resident open needs nothing from the
    /// section either.
    pub dir_copy: Option<(u64, u32)>,
    /// The key and value bytes the writer took in, counted as a store's
    /// memtable counts them: what the store's seal is sized against, since
    /// the file's own length moves with the record format and the payload
    /// does not. A reader from before the word ignores it and a segment
    /// from before it wrote zero there, which reads as `None`.
    pub payload: Option<u64>,
    /// A copy of the key section's header (`flatindex::Header::parse`).
    pub header: [u8; flatindex::HEADER_BYTES],
}

impl SuperExt {
    /// The head reserve's copies of parts of the key section: where each
    /// lies, its length, and where what it copies does. One of another
    /// length than its part is not used (`SparseBlob::open_with`).
    fn copies(&self) -> impl Iterator<Item = (u64, u64, u64)> {
        [
            self.fence_copy.map(|(o, n, _)| (o, n, self.fence)),
            self.row_copy.map(|o| (o, self.row.1, self.row)),
            self.dir_copy.map(|(o, _)| (o, self.dir.1, self.dir)),
        ]
        .into_iter()
        .flatten()
        .filter(|&(_, len, (_, n))| len == n)
        .map(|(at, len, (off, _))| (at, len, off))
    }
}

fn fnv64(bytes: &[u8]) -> u64 {
    if cfg!(supdb_guided) {
        return block::GUIDED_SUM;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

/// Encode an extension for a segment of generation `generation`.
pub fn encode_super_ext(x: &SuperExt, generation: u64) -> Vec<u8> {
    let (tco, tcl) = x.table_copy.unwrap_or((0, 0));
    let (fco, fcl, fcc) = x.fence_copy.unwrap_or((0, 0, 0));
    let words: [u64; SX_WORDS] = [
        SX_MAGIC,
        generation,
        x.fence.0,
        x.fence.1,
        x.dir.0,
        x.dir.1,
        x.hash.0,
        x.hash.1,
        x.row.0,
        x.row.1,
        tco,
        tcl,
        fco,
        fcl,
        fcc as u64,
        x.row_copy.unwrap_or(0),
        x.dir_copy.map_or(0, |d| d.0),
        x.dir_copy.map_or(0, |d| d.1 as u64),
        x.payload.unwrap_or(0),
        0,
    ];
    let mut out = Vec::with_capacity(SX_BYTES);
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&x.header);
    let h = fnv64(&out);
    out.extend_from_slice(&h.to_le_bytes());
    out
}

/// The extension out of the superblock page, when the page holds one for
/// this generation. `page` is the first `SUPER` bytes of the object; a
/// shorter buffer, a zero page, a wrong generation or a checksum that does
/// not match all read as "none", which is the store's case.
pub fn decode_super_ext(page: &[u8], generation: u64) -> Option<SuperExt> {
    let buf = page.get(SX_OFF..SX_OFF + SX_BYTES)?;
    let w = |i: usize| u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap());
    if w(0) != SX_MAGIC || w(1) != generation {
        return None;
    }
    let body = &buf[..SX_BYTES - 8];
    if fnv64(body) != u64::from_le_bytes(buf[SX_BYTES - 8..].try_into().unwrap()) {
        return None;
    }
    let mut header = [0u8; flatindex::HEADER_BYTES];
    header.copy_from_slice(&buf[SX_WORDS * 8..SX_WORDS * 8 + flatindex::HEADER_BYTES]);
    Some(SuperExt {
        fence: (w(2), w(3)),
        dir: (w(4), w(5)),
        hash: (w(6), w(7)),
        row: (w(8), w(9)),
        table_copy: if w(11) > 0 {
            Some((w(10), w(11)))
        } else {
            None
        },
        fence_copy: if w(13) > 0 {
            Some((w(12), w(13), w(14) as u32))
        } else {
            None
        },
        row_copy: if w(15) > 0 { Some(w(15)) } else { None },
        dir_copy: if w(16) > 0 {
            Some((w(16), w(17) as u32))
        } else {
            None
        },
        payload: if w(18) > 0 { Some(w(18)) } else { None },
        header,
    })
}

// The fields, then the magic, then the checksum.
const _: () = assert!(SB_BYTES == SB_FIELDS * 8 + 16, "field count disagrees");

#[derive(Clone, Copy, Debug)]
struct Super {
    /// `MAGIC`, or `MAGIC_FNV` for a file whose key index hashes by FNV-1a.
    magic: u64,
    generation: u64,
    timestamp: u64,
    key_off: u64,
    key_stored: u64,
    key_uncompressed: u64,
    blk_off: u64,
    blk_stored: u64,
    blk_uncompressed: u64,
    high_water: u64,
    /// A redo log arena (fields 13 and 14), which no writer makes now: a
    /// file with one was a store's working file, whose records are newer than
    /// everything in the index. This reader replays no log, so where an arena
    /// is named `open` probes its first length word and refuses one that is
    /// not zero, rather than answer from the state before it.
    log_off: u64,
    log_len: u64,
    /// The file's flags (`format::SB_FLAGS`), every bit one this reader
    /// knows: `pick_super` refuses the rest.
    flags: u64,
}

impl Super {
    /// Out of line: an open calls it twice, and beside its own code it is
    /// neither's gain.
    #[inline(never)]
    fn decode(buf: &[u8]) -> Option<Super> {
        if buf.len() < SB_BYTES {
            return None;
        }
        let f: Vec<u64> = (0..SB_FIELDS)
            .map(|i| u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap()))
            .collect();
        let magic = u64::from_le_bytes(buf[SB_FIELDS * 8..SB_FIELDS * 8 + 8].try_into().unwrap());
        if magic != MAGIC && magic != MAGIC_FNV {
            return None;
        }
        if !Super::holds(buf) {
            return None;
        }
        // The section lengths are taken as `usize` where they size or bound
        // a section: a length that does not fit the target's is a damaged
        // field, refused here rather than narrowed on wasm32.
        for i in [4, 5, 7, 8] {
            usize::try_from(f[i]).ok()?;
        }
        Some(Super {
            generation: f[0],
            magic,
            timestamp: f[2],
            key_off: f[3],
            key_stored: f[4],
            key_uncompressed: f[5],
            blk_off: f[6],
            blk_stored: f[7],
            blk_uncompressed: f[8],
            high_water: f[12],
            log_off: f[13],
            log_len: f[14],
            flags: f[crate::format::SB_FLAGS],
        })
    }

    /// FNV-1a over the slot's fields and magic, exactly as the writer
    /// computes it. Enough to reject a torn or never-written slot.
    fn holds(buf: &[u8]) -> bool {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in &buf[..SB_FIELDS * 8 + 8] {
            h ^= b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        if cfg!(supdb_guided) {
            h = block::GUIDED_SUM;
        }
        buf[SB_FIELDS * 8 + 8..SB_BYTES] == h.to_le_bytes()
    }
}

/// Neither slot of `head` is a checkpoint this reader reads: a slot that
/// holds under supdb's magic of another version is another release's, and
/// anything else is damage.
#[cold]
#[inline(never)]
fn no_checkpoint(head: &[u8]) -> Error {
    for slot in [0, SLOT as usize] {
        let buf = &head[slot..slot + SB_BYTES];
        let magic = u64::from_le_bytes(buf[SB_FIELDS * 8..SB_FIELDS * 8 + 8].try_into().unwrap());
        let version = magic & 0xffff;
        if magic >> 16 == MAGIC >> 16 && !(7..=8).contains(&version) && Super::holds(buf) {
            return Error::new(
                ErrorKind::Unsupported,
                format!("supdb: the segment is of format {version}, and this reader reads 7 and 8"),
            );
        }
    }
    corrupt("no valid supdb checkpoint")
}

/// A key index of the hash its superblock's magic names: a keyed one under
/// `MAGIC`, FNV-1a's under `MAGIC_FNV`. The two are written together, so
/// any other pairing is damage, refused rather than read with a hash the
/// writer did not use.
fn index_of_magic(sb: &Super, kh: flatindex::KeyHash) -> Result<()> {
    if (sb.magic == MAGIC) == matches!(kh, flatindex::KeyHash::Seeded(_)) {
        Ok(())
    } else {
        Err(corrupt(
            "the key index's hash is not the one the superblock's magic names",
        ))
    }
}

/// Decode the superblock pair in `head` and validate what it describes,
/// exactly as `open` will. One function, because `open_ranges` must promise
/// the same ranges `open` goes on to read, and two copies of "which slot
/// wins" is how they would come to differ.
fn pick_super(head: &[u8], object_len: u64) -> Result<Super> {
    if object_len < SUPER {
        return Err(corrupt("file too short to hold a superblock"));
    }
    let want = (SLOT as usize) + SB_BYTES;
    if head.len() < want {
        return Err(short(0, want, head.len() as u64));
    }
    let a = Super::decode(&head[0..SB_BYTES]);
    let b = Super::decode(&head[SLOT as usize..SLOT as usize + SB_BYTES]);
    // Both slots are read and the valid one with the higher generation
    // wins, so a file whose last checkpoint was interrupted opens at the
    // previous complete state rather than failing.
    let sb = match (a, b) {
        (Some(x), Some(y)) => {
            if x.generation >= y.generation {
                x
            } else {
                y
            }
        }
        (Some(x), None) => x,
        (None, Some(y)) => y,
        (None, None) => return Err(no_checkpoint(head)),
    };
    // A flag is under the FNV, so an unknown one is a newer writer's, about
    // a file this reader would misread: refused, never read past.
    if sb.flags & !crate::format::SB_KNOWN_FLAGS != 0 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "the superblock carries flags {:#x} this reader does not know: a newer writer's",
                sb.flags & !crate::format::SB_KNOWN_FLAGS
            ),
        ));
    }
    if crate::format::chunk_of(sb.flags).is_none() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "the superblock names a chunk size this reader does not know (flags {:#x}): a \
                 newer writer's",
                sb.flags & crate::format::SB_CHUNK_BITS
            ),
        ));
    }
    if sb.high_water > object_len {
        return Err(corrupt(
            "the superblock describes more bytes than the object holds: it is truncated",
        ));
    }
    // Each section ends inside what the writer wrote: its high water is the
    // end of the last byte, the block table's included. An end past it, or
    // one that does not fit a u64, is a damaged field, refused before any
    // length of it sizes a buffer or any offset of it is summed.
    for (off, len) in [(sb.key_off, sb.key_stored), (sb.blk_off, sb.blk_stored)] {
        if off.checked_add(len).is_none_or(|end| end > sb.high_water) {
            return Err(corrupt(
                "the superblock names a section past the end of what was written",
            ));
        }
    }
    // The word of the redo log an open reads: inside the object, or a plan
    // would name bytes that are nowhere.
    if let Some((off, len)) = log_probe_range(&sb) {
        if off.checked_add(len).is_none_or(|end| end > object_len) {
            return Err(corrupt(
                "the superblock names a redo log past the end of the object",
            ));
        }
    }
    // A section that was compressed cannot be addressed where it lies, and
    // this reader has no reason to support the varint formats -- they are
    // what `flat_index` replaced, and a segment this reader is given is
    // written by a current writer with the current defaults.
    if sb.key_stored != sb.key_uncompressed || sb.blk_stored != sb.blk_uncompressed {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "this file's index sections are compressed, so they cannot be read where they \
             lie. Write it with the default options, which store both sections verbatim",
        ));
    }
    Ok(sb)
}

/// A segment's key section names its checksum row: both layouts of the
/// segment writer write one, as every writer of a segment has since the
/// first (`STORE_FORMAT_OLDEST`), so a section that names none is a header
/// word zeroed by damage, never a section without a row. Read as absence,
/// that one word turned the section's verification off and every other
/// change in it was answered as fact.
fn named_row(crc_off: usize) -> Result<()> {
    if crc_off == 0 {
        return Err(corrupt(
            "the key index names no checksum row: its header is damaged",
        ));
    }
    Ok(())
}

/// Does the arena the superblock names hold a record? Four bytes decide:
/// replay stops at the first zero length-word, so a nonzero first word is a
/// record this reader would be ignoring. See `Super::log_off` for why that
/// is refused rather than tolerated. An arena too small for a length word
/// cannot hold a record and reads as empty.
fn log_probe_range(sb: &Super) -> Option<(u64, u64)> {
    (sb.log_len >= 4).then_some((sb.log_off, 4))
}

/// How many leading bytes of the object `open` must see before every other
/// byte it will read can be named. `open_ranges` turns those bytes into the
/// rest of the plan.
pub fn open_probe() -> u64 {
    // The whole superblock page: the two slots, and after them the
    // extension a segment writes so a sparse open can plan itself from
    // this one read. A store's page is zero past the slots.
    SUPER
}

/// The byte ranges `Blob::open` will read, from the first `open_probe()`
/// bytes of an `object_len`-byte object. Sorted, merged, absolute.
///
/// This is the open-time half of the planning seam: a caching byte
/// source fetches `0..open_probe()`, hands the bytes here, fetches what comes
/// back, and `open` then runs synchronously with no read it can miss. The
/// plan is the superblock probe itself plus the key index and block table
/// sections -- the two sections `open` copies out once and keeps, which is
/// what makes every later `lookup` a pure plan over resident bytes -- and
/// what a head reserve copies of the first, which the open compares.
///
/// Refuses everything `open` would refuse about the superblock -- no valid
/// checkpoint, a truncated object, compressed sections. The first word of its
/// log is in the plan, and is the open's to judge: a log that holds a record
/// is refused there.
pub fn open_ranges(head: &[u8], object_len: u64) -> crate::Result<Vec<(u64, u64)>> {
    let sb = pick_super(head, object_len)?;
    let mut v = vec![
        (0, open_probe()),
        (sb.key_off, sb.key_stored),
        (sb.blk_off, sb.blk_stored),
    ];
    // The redo-log probe: four bytes `open` reads to prove the log empty.
    if let Some(r) = log_probe_range(&sb) {
        v.push(r);
    }
    // The copies a head reserve holds, which the open holds to the section.
    if let Some(x) = decode_super_ext(head, sb.generation) {
        for (at, n, _) in x.copies() {
            in_object(&[(at, n)], object_len)?;
            v.push((at, n));
        }
    }
    merge_ranges(&mut v);
    Ok(v)
}

/// `base + off`, an offset into the object out of a sum of file words:
/// one that does not fit a u64 is a damaged word.
fn at(base: u64, off: usize) -> Result<u64> {
    base.checked_add(off as u64)
        .ok_or_else(|| corrupt("a segment names an offset past the end of any object"))
}

/// Every range a sparse open plans, held to the object before its ends are
/// summed: the ranges come from words a forger can write under a valid
/// FNV (the superblock extension's), and an end past the object is a
/// damaged word, refused here rather than overflowed or fetched.
fn in_object(v: &[(u64, u64)], object_len: u64) -> Result<()> {
    for &(off, len) in v {
        if off.checked_add(len).is_none_or(|end| end > object_len) {
            return Err(corrupt(
                "a segment plans a range past the end of the object",
            ));
        }
    }
    Ok(())
}

/// The length of the checksum row `hdr` names in a section of `sec_len`
/// bytes at object offset `base`, once the row is held inside the section:
/// a row offset past it is a damaged word, refused before it is summed.
fn row_len(hdr: &flatindex::Header, sec_len: usize, base: u64) -> Result<usize> {
    let outside = || corrupt(ROW_OUTSIDE);
    if hdr.crc_off > sec_len {
        return Err(outside());
    }
    let n = flatindex::checksum_row_len(hdr.crc_off, hdr.piece_shift, base);
    match hdr.crc_off.checked_add(n) {
        Some(end) if end <= sec_len => Ok(n),
        _ => Err(outside()),
    }
}

/// Whether a section at file offset `off` has its extents aligned where it is
/// lent as the file lays it out. One written after a head reserve of an odd
/// length has not, and is copied.
fn lies_aligned(off: u64) -> bool {
    off.is_multiple_of(std::mem::align_of::<Ext>() as u64)
}

/// A key section that fails its checksum row, as the verifiers name it: the
/// piece `p`, or `usize::MAX` for a row that is not there to hold it to.
#[cold]
#[inline(never)]
fn piece_fails(p: usize, sec_len: usize, crc_off: usize, shift: u32, base: u64) -> Error {
    if p != usize::MAX {
        return corrupt(&format!("key index checksum mismatch in piece {p}"));
    }
    match crc_off.checked_add(flatindex::checksum_row_len(crc_off, shift, base)) {
        Some(end) if end <= sec_len => corrupt("the key index's checksum row does not read"),
        _ => corrupt(ROW_OUTSIDE),
    }
}

const ROW_OUTSIDE: &str = "the key index names a checksum row outside its section";

/// The extension's places held to the ones the key section's header gives:
/// a reader that opens by the extension and one that opens by the section
/// would else read two dictionaries out of one file. The copies of a head
/// reserve lie in the object of `len` bytes, whichever of them a reader reads.
fn ext_in_place(x: &SuperExt, hdr: &flatindex::Header, sb: &Super, len: u64) -> Result<()> {
    let sec_len = sb.key_stored as usize;
    let (foff, flen) = fence_region(hdr, sec_len)?;
    let place = |off: usize, len: usize| (sb.key_off.saturating_add(off as u64), len as u64);
    let row = match hdr.crc_off {
        0 => 0,
        _ => row_len(hdr, sec_len, sb.key_off)?,
    };
    let same = x.fence == place(foff, flen)
        && x.dir == place(hdr.dir_off, hdr.nkeys.saturating_mul(4))
        && x.hash == place(hdr.hash_off, hdr.hash_cap.saturating_mul(8))
        && x.row == place(hdr.crc_off, row)
        && x.table_copy
            .is_none_or(|t| t == (sb.blk_off, sb.blk_stored));
    if !same {
        return Err(copy_differs("places"));
    }
    for (at, n, _) in x.copies() {
        in_object(&[(at, n)], len)?;
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn copy_differs(what: &str) -> Error {
    corrupt(&format!(
        "the superblock extension's {what} are not the key index's own"
    ))
}

/// The extension held to the section it copies: its header, and where the
/// open verifies (`all`) every copy a head reserve holds.
fn ext_holds<'a, B: Bytes, S: Sect<'a>>(
    src: &B,
    sec: S,
    sb: &Super,
    x: &SuperExt,
    all: bool,
) -> Result<()> {
    let head = sec.range(0, flatindex::HEADER_BYTES);
    if head != Some(&x.header[..]) {
        return Err(copy_differs("header words"));
    }
    let hdr = flatindex::Header::parse(&x.header)
        .ok_or_else(|| corrupt("the superblock extension's header copy does not parse"))?;
    ext_in_place(x, &hdr, sb, src.len())?;
    if !all {
        return Ok(());
    }
    for (at, len, off) in x.copies() {
        let mut copy = crate::bytes::zeroes(len as usize)?;
        src.read_at(at, &mut copy)?;
        let from = (off - sb.key_off) as usize;
        if sec.range(from, from + copy.len()) != Some(&copy[..]) {
            return Err(copy_differs("copies"));
        }
    }
    Ok(())
}

/// Sort byte ranges and merge the overlapping and the adjacent.
///
/// Adjacency merges too, because the consumer of a plan is a range fetcher
/// and two touching HTTP ranges are strictly worse than one. Zero-length
/// entries are dropped: they name no byte. A range out of a damaged word may
/// end past what a u64 holds, and ends there.
pub(crate) fn merge_ranges(v: &mut Vec<(u64, u64)>) {
    v.retain(|(_, len)| *len > 0);
    v.sort_unstable();
    let mut out = 0usize;
    for i in 0..v.len() {
        let (at, end) = (v[i].0, v[i].0.saturating_add(v[i].1));
        if out > 0 && at <= v[out - 1].0.saturating_add(v[out - 1].1) {
            let end = end.max(v[out - 1].0.saturating_add(v[out - 1].1));
            v[out - 1].1 = end - v[out - 1].0;
        } else {
            v[out] = v[i];
            out += 1;
        }
    }
    v.truncate(out);
}

/// The ranks a scan over a source that lends by the piece asks for at a
/// time (`Blob::scan_at`), and the most bytes of records it asks for with
/// them: a block's worth of ranks, which for records of a hundred bytes
/// is two or three pieces of four kilobytes.
const SCAN_WINDOW: usize = 64;
const SCAN_WINDOW_BYTES: usize = 4 << 20;

/// The token a source's lend of a section on the bounds check alone takes
/// (`Bytes::lend_at`): this module alone makes one, so the read path's
/// dispatch (`Sec::get`, `Sec::lend`) is the one caller of that lend, by the
/// compiler. A zero-sized value.
pub(crate) mod lend_seal {
    pub struct Token(());

    impl Token {
        #[inline(always)]
        pub(in crate::blob) fn new() -> Token {
            Token(())
        }
    }
}

/// A section of the file: lent by the source, or copied out of it once.
///
/// Copied *once*, at open, and never per lookup. A source that cannot lend --
/// an OPFS file handle -- therefore pays for the key index and the block table
/// exactly one time each, which is the cost model a browser wants anyway,
/// since it has already downloaded the whole object.
///
/// Or lent by the piece (`Bytes::piecewise`): the section is where it lies
/// in the source and nothing of it is borrowed, and each read asks the
/// source for the bytes it wants through `flatindex::Pieces`. Borrowed
/// whole, such a section would be asked for whole at every lookup, and a
/// source that lends by the piece makes present what it is asked for.
///
/// Lent only where the source lends it as the file lays it out, to
/// [`flatindex::SECTION_ALIGN`]: the table's entries and the records'
/// extents are read where they lie, and a section lent at another address
/// is copied as one a source does not lend is, into bytes aligned by their
/// type ([`flatindex::Aligned`]).
#[derive(Clone)]
enum Sec {
    Lent { off: u64, len: usize },
    Owned(flatindex::Aligned, u64),
}

impl Sec {
    fn read<B: Bytes>(src: &B, off: u64, len: usize) -> Result<Sec> {
        // A source that lends by the piece holds the section by its place,
        // as one that lends whole does, and is asked for none of it here:
        // which of the two it is, its `lend_at` says at each borrow.
        if src.piecewise() {
            return match off.checked_add(len as u64) {
                Some(end) if end <= src.len() => Ok(Sec::Lent { off, len }),
                _ => Err(short(off, len, src.len())),
            };
        }
        if src
            .slice_at(off, len)
            .is_some_and(|sl| flatindex::placed_as_in_file(sl, off) && lies_aligned(off))
        {
            return Ok(Sec::Lent { off, len });
        }
        // The superblock's length, held to the object before it sizes
        // anything (`pick_super` holds it to the high water as well).
        if off
            .checked_add(len as u64)
            .is_none_or(|end| end > src.len())
        {
            return Err(short(off, len, src.len()));
        }
        let mut v = flatindex::Aligned::zeroed(len)?;
        src.read_at(off, &mut v)?;
        Ok(Sec::Owned(v, off))
    }

    fn get<'a, B: Bytes>(&'a self, src: &'a B) -> Result<&'a [u8]> {
        match self {
            Sec::Lent { off, len } => src
                .lend_at(*off, *len, lend_seal::Token::new())
                .ok_or_else(|| not_lent(src, *off, *len)),
            Sec::Owned(v, _) => Ok(&v[..]),
        }
    }

    /// `get` with no error made where the source does not lend the
    /// section whole: for a caller whose other arm is a call, so that the
    /// error's call is not one its arguments are saved across.
    #[inline(always)]
    fn lend<'a, B: Bytes>(&'a self, src: &'a B) -> Option<&'a [u8]> {
        match self {
            Sec::Lent { off, len } => src.lend_at(*off, *len, lend_seal::Token::new()),
            Sec::Owned(v, _) => Some(&v[..]),
        }
    }

    /// The section as its source lends it by the piece, where it is held
    /// so.
    fn pieces<'a, B: Bytes>(&self, src: &'a B) -> Option<Pieces<'a, B>> {
        match self {
            Sec::Lent { off, len } if src.piecewise() => Some(Pieces::new(src, *off, *len)),
            _ => None,
        }
    }

    fn off(&self) -> u64 {
        match self {
            Sec::Lent { off, .. } => *off,
            Sec::Owned(v, off) => {
                let _ = v;
                *off
            }
        }
    }

    fn len(&self) -> usize {
        match self {
            Sec::Lent { len, .. } => *len,
            Sec::Owned(v, _) => v.len(),
        }
    }
}

/// What `scan_at` answers over a source that lends by the piece.
#[cold]
#[inline(never)]
fn by_the_piece() -> Error {
    Error::from(ErrorKind::Unsupported)
}

/// What `Sec::get` answers for a section its source did not lend whole:
/// one that lends by the piece, or a range past the source's end. Made
/// out of line, since the arm that makes it is on no read's path.
#[cold]
#[inline(never)]
fn not_lent<B: Bytes>(src: &B, off: u64, len: usize) -> Error {
    // No message: a reader by the piece is answered this at every lookup,
    // which asks for the section whole first (`Blob::flat`), and an error
    // with one is an allocation.
    if src.piecewise() {
        return Error::from(ErrorKind::Unsupported);
    }
    short(off, len, src.len())
}

/// The open's verification of a key section held by the piece
/// (`Blob::open_with`): nothing where the source has checked every byte it
/// lends (`Bytes::authenticated`), since verifying would ask for every
/// byte of the section at every open -- under a cipher that is the
/// section decrypted, which the open is not to pay -- and otherwise the
/// row against every piece, each asked for on its own
/// (`flatindex::verify_pieces_in`). Out of line and cold, so that the open
/// of a section held whole names no second walk.
#[cold]
#[inline(never)]
fn verify_row_by_piece<B: Bytes>(
    src: &B,
    sec: Pieces<'_, B>,
    crc_off: usize,
    shift: u32,
    base: u64,
) -> Result<()> {
    if src.authenticated() {
        return Ok(());
    }
    flatindex::verify_pieces_in(sec, crc_off, shift, base)
        .map_err(|p| piece_fails(p, sec.size(), crc_off, shift, base))
}

/// Everything `Blob::open` and `SparseBlob::open` check before either reads
/// a section: the byte order this reader can address, the superblock, and
/// the redo-log emptiness probe. One function so the two opens cannot
/// drift on what a valid object is.
fn open_head<B: Bytes>(src: &B) -> Result<(Super, Option<SuperExt>)> {
    // The zero-copy read path reinterprets an extent array as `&[Ext]`,
    // which is native-endian, while every scalar in the file is written
    // little-endian. On a big-endian target those disagree and the reader
    // would misread a valid file rather than refuse it. Refused here
    // instead. Every browser is little-endian and so is every machine the
    // suite has run on, so nothing is given up by saying so out loud.
    if cfg!(target_endian = "big") {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "supdb's index is little-endian on the wire and native-endian where it is \
             addressed in place; those agree only on a little-endian machine, so this file \
             is refused here rather than misread",
        ));
    }
    if src.len() < SUPER {
        return Err(corrupt("file too short to hold a superblock"));
    }
    // The whole page, as `open_ranges` plans it: the two slots and the
    // extension a segment may have written after them.
    let mut head = crate::bytes::zeroes(open_probe() as usize)?;
    src.read_at(0, &mut head)?;
    // Everything `open` checks about the header lives in `pick_super`,
    // shared with `open_ranges` so the plan and the open cannot drift.
    let sb = pick_super(&head, src.len())?;
    // The log-emptiness probe: this reader does not replay the redo log,
    // which is only sound when there is nothing to replay. See
    // `Super::log_off`. Four bytes, because replay itself stops at the
    // first zero length-word -- the arena describes its own extent.
    if let Some((off, _)) = log_probe_range(&sb) {
        let mut word = [0u8; 4];
        src.read_at(off, &mut word)?;
        if word != [0u8; 4] {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "this store's redo log holds records newer than its index, and this reader \
                 does not replay a log. It reads sealed objects; seal the store with a full \
                 checkpoint (a rolled day index already is) before reading it here",
            ));
        }
    }
    let ext = decode_super_ext(&head, sb.generation);
    Ok((sb, ext))
}

/// A window of a section asked for ahead of a walk over it, where the
/// window's first page is not resident: the bytes the source says it asked
/// for. Out of line: written into the open's walk of the key section's
/// pieces (`verify_pieces_with`), a paged mapping's two answers
/// (`Paging::resident`, `Paging::willneed`) were two calls through a
/// pointer in the loop, on an arm a plain store's open takes once a window
/// at most, and the loop kept two of its values on the stack for them at
/// every piece, two instructions a piece over the main line's build.
#[inline(never)]
fn ask_window<S: Bytes>(src: &S, from: u64, to: u64) -> usize {
    if src.resident_at(from) == Some(true) {
        return 0;
    }
    src.advise_willneed(from, (to - from) as usize)
}

/// The span a walk asks next, ahead of itself: the asks' frontier
/// `asked_to` over a region ending at `end`, the walk at offset `off`, a
/// window of `window` bytes. `None` while the walk is more than half a
/// window short of the frontier, or the frontier is at the region's end;
/// else the window from the frontier, or from the walk where the walk has
/// passed it, cut at the end. Shared by the open's verification walk
/// (`BlobOptions::read_ahead`) and the merge's second pass
/// (`Options::merge_read_ahead_cipher`).
pub fn ahead_span(asked_to: u64, end: u64, off: u64, window: u64) -> Option<(u64, u64)> {
    if asked_to >= end || off.saturating_add(window / 2) < asked_to {
        return None;
    }
    let from = asked_to.max(off);
    let to = from.saturating_add(window).min(end);
    (from < to).then_some((from, to))
}

#[cfg(test)]
mod build_verify_tests {
    use super::{Blob, BlobOptions};
    use crate::bytes::MmapBytes;
    use crate::flatindex::{PieceChecks, StoreChecks};
    use std::sync::Arc;

    fn segment(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "supdb-next-verify-through-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("seg");
        let mut w = crate::SegmentWriter::create(&path, &crate::SegmentOptions::default()).unwrap();
        for k in 0..3000u32 {
            w.begin(format!("key-{k:05}").as_bytes()).unwrap();
            w.value(format!("value-{k:05}").as_bytes());
            w.end().unwrap();
        }
        w.finish(1).unwrap();
        path
    }

    fn open(path: &std::path::Path) -> Blob<MmapBytes> {
        Blob::open_with(
            // SAFETY: the file is this test's, written before the open
            // and not written again while the mapping lives.
            unsafe { MmapBytes::open(path) }.unwrap(),
            BlobOptions {
                verify_index: false,
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// A build's verify through a segment's checks (`Blob::verify_through`)
    /// hashes the pieces they have not verified and no other, and a build
    /// again hashes none; damage in a piece fails it, kept failed, and is
    /// not hashed again.
    #[test]
    fn a_build_hashes_only_the_pieces_its_checks_left() {
        let path = segment("sound");
        let blob = open(&path);
        let checks = blob.key_piece_checks().expect("a checksum row");
        let store = Arc::new(StoreChecks::default());
        checks.keep_for(store.clone(), "seg");
        let n = checks.pieces();
        assert!(n > 4, "premise: the section spans pieces: {n}");
        let (off, len, crc_off, shift) = match &blob.index {
            super::Index::Flat { key, idx } => (key.off(), key.len(), idx.crc_off, idx.piece_shift),
            _ => unreachable!(),
        };
        let sec = crate::bytes::Bytes::slice_at(&blob.src, off, len).unwrap();
        let ranges: Vec<_> = crate::flatindex::pieces(crc_off, shift, off).collect();
        // The first half verified as reads would.
        let half = ranges[n / 2 - 1].1;
        assert!(checks.ensure(sec, 0, half, |_, _| false));
        let read = store.hashed();
        assert_eq!(read as usize, n / 2, "premise: half the pieces hashed");
        blob.verify_through(&checks).unwrap();
        assert_eq!(store.hashed() as usize, n, "every piece hashed once");
        assert!(checks.all());
        blob.verify_through(&checks).unwrap();
        assert_eq!(store.hashed() as usize, n, "a build again hashes none");

        // A key's byte changed: the build fails, and again without a hash.
        let mut bytes = std::fs::read(&path).unwrap();
        let at = bytes
            .windows(9)
            .position(|w| w == b"key-02001")
            .expect("the key in the file");
        bytes[at + 4] = b'9';
        std::fs::write(&path, &bytes).unwrap();
        let blob = open(&path);
        let checks = blob.key_piece_checks().unwrap();
        let store = Arc::new(StoreChecks::default());
        checks.keep_for(store.clone(), "seg");
        let e = blob
            .verify_through(&checks)
            .expect_err("the damage refused");
        assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
        let met = store.hashed();
        assert!(store.damage().is_some(), "the store's damage");
        assert!(blob.verify_through(&checks).is_err(), "kept failed");
        assert_eq!(store.hashed(), met, "a failed piece is not hashed again");
        // Checks of another section's shape are not taken: the section is
        // verified by checks of its own.
        let other = PieceChecks::new(crc_off + 1, shift, off);
        assert!(blob.verify_through(&other).is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

#[cfg(test)]
mod ahead_tests {
    use super::ahead_span;

    const M: u64 = 1 << 20;

    /// The first window from the region's start, the next once the walk is
    /// within half a window of the frontier, the last cut at the region's
    /// end and nothing after it, and a walk past the frontier asked from
    /// where it stands.
    #[test]
    fn the_window_follows_the_walk_half_a_window_ahead() {
        assert_eq!(ahead_span(0, 10 * M, 0, 4 * M), Some((0, 4 * M)));
        assert_eq!(ahead_span(4 * M, 10 * M, M, 4 * M), None);
        assert_eq!(ahead_span(4 * M, 10 * M, 2 * M - 1, 4 * M), None);
        assert_eq!(
            ahead_span(4 * M, 10 * M, 2 * M, 4 * M),
            Some((4 * M, 8 * M))
        );
        assert_eq!(
            ahead_span(8 * M, 10 * M, 7 * M, 4 * M),
            Some((8 * M, 10 * M))
        );
        assert_eq!(ahead_span(10 * M, 10 * M, 9 * M, 4 * M), None);
        assert_eq!(
            ahead_span(4 * M, 10 * M, 9 * M, 4 * M),
            Some((9 * M, 10 * M))
        );
        // A region of nothing asks nothing.
        assert_eq!(ahead_span(0, 0, 0, 4 * M), None);
    }
}

/// How a [`Blob`] opens a segment, and what it checks.
/// What a `Blob` checks as it opens and reads (`Blob::open_with`).
#[derive(Clone, Copy, Debug)]
pub struct BlobOptions {
    /// Verify block checksums as blocks are read. On by default. A file whose writer stored
    /// no block checksums says so in its superblock, and its blocks are
    /// read unverified whatever this says (`Blob::block_checksums`).
    pub verify_checksums: bool,
    /// The open's verification of the key section's checksum row asks the
    /// kernel for the section this many bytes ahead of its walk, a window
    /// at a time (`ahead_span`, `Bytes::advise_willneed`), each window
    /// only where its first page is not resident: over a mapping that walk
    /// is the one sequential read of the section, and a merge's inputs
    /// out of core read it one kernel readahead window a wait behind the
    /// readers' faults (`Options::merge_read_ahead_cipher`). Zero asks nothing;
    /// the asks made are `Blob::open_ahead`. Only a section held whole is
    /// walked this way: a section held by the piece is verified through its
    /// source's asks, one piece at a time, and this window is not used.
    pub read_ahead: usize,
    /// Verify the key index's checksum row when the section carries one.
    /// A section held whole is verified every piece at the open; a section
    /// held by the piece, every piece at the open, each asked for on its
    /// own, except over a source that says it has checked every byte it
    /// lends (`Bytes::authenticated`), where the row is not read; a sparse
    /// reader verifies each piece as it is first used. On by default for
    /// the same reason.
    pub verify_index: bool,
    /// Sparse reader only: fetch the whole directory in the open wave and
    /// answer every directory slice from memory, so a lookup after open is
    /// one dependent read -- the records -- instead of two. Costs the
    /// directory (four bytes a key) at open; off by default.
    pub resident_directory: bool,
}

impl BlobOptions {
    /// These options as they apply to the file `sb` heads: a file that
    /// stored no block checksums has none to verify, and its zeroes would
    /// read as damage.
    fn for_file(mut self, sb: &Super) -> BlobOptions {
        if sb.flags & crate::format::SB_NO_BLOCK_SUMS != 0 {
            self.verify_checksums = false;
        }
        self
    }
}

impl Default for BlobOptions {
    fn default() -> Self {
        BlobOptions {
            verify_checksums: true,
            read_ahead: 0,
            verify_index: true,
            resident_directory: false,
        }
    }
}

/// The key index as this reader holds it: the whole section, or -- for a
/// reader over an object it will not fetch whole -- its header and fence
/// alone, with every other region reached by offset through the source.
enum Index {
    Flat { key: Sec, idx: FlatIndex },
    Sparse(SparseIndex),
}

/// A segment's record region and directory as its reader holds them
/// (`Blob::records`): lent whole, or by their place for a reader over a
/// source that lends by the piece.
#[cfg(not(target_family = "wasm"))]
pub(crate) enum Records<'a, B: Bytes> {
    Whole(&'a [u8], &'a [u8]),
    Pieces(Pieces<'a, B>, Pieces<'a, B>),
}

/// What `SparseBlob` keeps of the key index: where the section is, its
/// header, and a copy of the fence. Kilobytes, for an index of any size.
struct SparseIndex {
    off: u64,
    len: usize,
    hdr: flatindex::Header,
    fence: Vec<u8>,
    /// The checksum row, empty for a section without one, and one bit per
    /// piece already verified through this reader. Atomic words, since a
    /// reader is shared between threads; a piece verified twice by two
    /// of them is a race nobody loses.
    crcs: Vec<u8>,
    verified: Box<[AtomicU64]>,
    /// The directory, when `resident_directory` fetched it at open.
    dir: Option<Vec<u32>>,
    /// Whether the open planned itself from the superblock extension.
    from_ext: bool,
    /// The section's header as this reader opened by it, which the first
    /// piece is held to where a read brings it.
    head: [u8; flatindex::HEADER_BYTES],
}

/// One segment, read through any [`Bytes`]: over a mapping it lends what it
/// reads, and over a source that cannot lend it copies.
/// A segment open for reading, over any source of its bytes (`Bytes`): a
/// mapping (`MmapBytes`), a slice, or a host's. Its key section is held or
/// lent whole; `SparseBlob` holds the part a read asked for.
pub struct Blob<B: Bytes> {
    src: B,
    index: Index,
    blk: Sec,
    blocks: MappedBlocks,
    generation: u64,
    timestamp: u64,
    /// Whether the file's writer stored block checksums (`format::SB_FLAGS`).
    block_sums: bool,
    opts: BlobOptions,
    /// One bit per (block, chunk), so a chunk is checksummed once per reader
    /// and not once per value. Same argument as `Reader::verified`: an
    /// uncompressed block is handed out where it lies, so re-verifying it per
    /// read is O(block) work to return O(value) bytes. Atomic words, since
    /// a reader is shared between threads.
    verified: Box<[AtomicU64]>,
    /// The windows the open's verification asked the kernel for ahead of
    /// its walk and their bytes (`BlobOptions::read_ahead`).
    open_ahead: (u64, u64),
    /// Which reader this is, for the thread's scratch: the decoded span it
    /// remembers is this reader's or nobody's.
    id: ReaderId,
    /// The chunk size of the file's compressed blocks, as its superblock
    /// says it (`format::chunk_of`).
    chunk: usize,
    /// The blocks whose rows name bytes another block's does, a bit each and
    /// empty where none do: found at the first read of a block (`apart`).
    shared: std::sync::OnceLock<Vec<u64>>,
    /// How many times a block was actually decompressed. The saving is
    /// invisible to any correctness check -- the bytes are identical either
    /// way -- so a test needs to be able to count the work instead.
    decodes: AtomicU64,
    /// Whether the source was last advised for reads far apart
    /// (`advise_random`), as this reader asked it: what a walk of the key
    /// section in order asks before it walks (`Blob::advised_random`). A
    /// build without debug assertions keeps none, so that an advice is the
    /// source's call alone.
    #[cfg(debug_assertions)]
    advised_random: std::sync::atomic::AtomicBool,
}

/// The thread's reused buffers for a source that cannot lend and for
/// decompression, and which block and which chunk-aligned span of it the
/// decompression buffer holds, for which reader. A reader is shared
/// between threads, so the buffers are the thread's rather than the
/// reader's; `Cell` rather than `RefCell` on purpose: they are held
/// across a user callback, and a callback that re-enters the reader
/// should get a fresh buffer rather than a panic. A host callback here
/// is JavaScript.
///
/// The decompression buffer was once nothing more than a reused buffer:
/// `with_run` decompressed the chunks covering one extent, handed them
/// out, and kept no record of what was in the buffer. A run of values is
/// laid down in key order, so a walk over them asks for the same chunk
/// once per value -- about forty times over at four kibibyte chunks and
/// hundred byte values. Remembering what is already decoded makes the
/// walk pay once.
///
/// What `dec_at` says is said of the buffer in `dec`, and goes where the
/// buffer goes: a read takes the buffer for its length and puts it back
/// after its callback under what that buffer holds (`Blob::with_extent`).
/// Put back with the record left as a read inside the callback had
/// written it, of a buffer of its own, the next read of the inner read's
/// place was served bytes nothing had decoded there (`tests/blob.rs`,
/// `a_read_inside_a_read_leaves_every_later_read_right`).
///
/// A read made as the thread's locals are destroyed, by another local's
/// drop, may find this one gone: it reads into buffers of its own and
/// remembers nothing.
struct Scratch {
    raw: Cell<Fetched>,
    dec: Cell<Vec<u8>>,
    /// Reader id, block, and the chunk-aligned span decoded.
    dec_at: Cell<Option<(u64, u32, usize, usize)>>,
}

/// Bytes a source with none to lend was asked for, and what they are:
/// reader `of.0`'s source from offset `of.1` on, and `None` for a buffer
/// that holds nothing said. The keys of a block are read one after another,
/// and each read's block or chunks are the last one's more often than not.
#[derive(Default)]
struct Fetched {
    buf: Vec<u8>,
    of: Option<(u64, u64)>,
}

impl Fetched {
    /// The buffer back to the thread, after a read of `run` bytes out of it.
    /// A read that failed over these bytes asks for them again: they may be
    /// what failed it, and the source may answer right now.
    #[cold]
    #[inline(never)]
    fn give_back(mut self, run: usize, failed: bool) {
        if failed {
            self.of = None;
        }
        if run <= SCRATCH_KEEPS {
            let _ = SCRATCH.try_with(|s| s.raw.set(self));
        }
    }
}

/// The longest run whose read leaves its buffers with the thread. A run
/// past it is most of what was fetched and decoded for it, so the buffers
/// serve no other key, and kept they would hold the longest run each thread
/// ever read for as long as the thread lives. A longer buffer a short run
/// leaves, out of a longer block, serves the block's other keys: it goes with
/// its reader (`ReaderId`), or at the next block the thread fetches or decodes
/// through another.
const SCRATCH_KEEPS: usize = 1 << 20;

thread_local! {
    static SCRATCH: Scratch = const {
        Scratch {
            raw: Cell::new(Fetched {
                buf: Vec::new(),
                of: None,
            }),
            dec: Cell::new(Vec::new()),
            dec_at: Cell::new(None),
        }
    };
}

/// The last run in a block a thread was handed by a rank of a reader.
#[derive(Clone, Copy)]
struct LastWalk {
    id: u64,
    rank: usize,
    runs: flatindex::RunsApart,
}

impl LastWalk {
    const NONE: LastWalk = LastWalk {
        id: 0,
        rank: 0,
        runs: flatindex::RunsApart::NONE,
    };
}

/// One of a thread's places for a reader it reads by rank, a cell a field:
/// a read asks for the id and moves the other two.
struct WalkedPlace {
    id: Cell<u64>,
    rank: Cell<usize>,
    runs: Cell<flatindex::RunsApart>,
}

impl WalkedPlace {
    const fn none() -> WalkedPlace {
        WalkedPlace {
            id: Cell::new(LastWalk::NONE.id),
            rank: Cell::new(LastWalk::NONE.rank),
            runs: Cell::new(LastWalk::NONE.runs),
        }
    }
}

/// The places a read by rank looks in, each at its reader's id: a scan's
/// partition and the pieces above it are read in turn at every key.
const WALKED_AT_HAND: usize = 16;

/// The places a thread keeps for the readers another took the place at hand
/// of, each at its id's (`Blob::walked_before`): a merge's or a scan's
/// segments are opened one after another, or few.
const WALKED_KEEPS: usize = 256;

thread_local! {
    /// The readers this thread reads by rank (`Blob::walked`).
    static WALKED: [WalkedPlace; WALKED_AT_HAND] =
        const { [const { WalkedPlace::none() }; WALKED_AT_HAND] };
    /// The ones whose place at hand went to another.
    static WALKED_BEFORE: std::cell::RefCell<Vec<LastWalk>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Reader ids, one per open.
static NEXT_BLOB_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
thread_local! {
    /// A test's: how many blobs this thread has asked for their keys
    /// (`Blob::keys`), which a walk that adds up a store's segments asks
    /// each of.
    pub(crate) static KEYS_ASKED: Cell<u64> = const { Cell::new(0) };
}

/// A reader's id, which takes what the thread that drops it holds of its
/// blocks past `SCRATCH_KEEPS`.
struct ReaderId(u64);

impl ReaderId {
    fn next() -> ReaderId {
        ReaderId(NEXT_BLOB_ID.fetch_add(1, AtomicOrdering::Relaxed))
    }

    /// The same reader's id, for the reader that takes its place over the
    /// same bytes (`Blob::plain`): what a thread holds of its blocks stands
    /// for both, and the first of the two dropped takes it from the thread
    /// that drops it, which costs the other a block read again.
    #[cfg(not(target_family = "wasm"))]
    fn again(&self) -> ReaderId {
        ReaderId(self.0)
    }
}

impl Drop for ReaderId {
    fn drop(&mut self) {
        // A thread at its own end has given its buffers back.
        let _ = SCRATCH.try_with(|s| s.trim(|id| id != self.0));
    }
}

impl Scratch {
    /// The buffers past `SCRATCH_KEEPS` given back, but for those of a reader
    /// `keep` answers for.
    fn trim(&self, keep: impl Fn(u64) -> bool) {
        let raw = self.raw.take();
        if raw.buf.capacity() <= SCRATCH_KEEPS || raw.of.is_some_and(|(id, _)| keep(id)) {
            self.raw.set(raw);
        }
        let dec = self.dec.take();
        if dec.capacity() <= SCRATCH_KEEPS || self.dec_at.get().is_some_and(|at| keep(at.0)) {
            self.dec.set(dec);
        } else {
            self.dec_at.set(None);
        }
    }
}

/// What a derived file that copies a segment's records (a form file of the z
/// form, `db::zpages`) binds itself to, as the segment says it of itself:
/// every quantity a writer fixes once and nothing changes after. The form file
/// holds values, so it is bound to the segment's content and not to a name --
/// the engine hands segment ids out again after a crash -- and the strong
/// part is `row_crc`, the CRC-32C of the key section's checksum row: four
/// bytes per 16 KiB are a fingerprint of every byte the records live in, and
/// reading it costs a few hundred kilobytes per gigabyte, not a pass over
/// the file.
///
/// Native only: there is no form file in a browser, and nothing that reaches
/// the wasm module changes with it.
#[cfg(not(target_family = "wasm"))]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZSource {
    /// The segment's key count.
    pub nkeys: u64,
    /// Its record region's length.
    pub recs_len: u64,
    /// Where its key section's checksum row lies in the section.
    pub crc_off: u64,
    /// The key section's offset in the file.
    pub key_off: u64,
    /// The hash table's capacity.
    pub hash_cap: u64,
    /// The file's length.
    pub file_len: u64,
    /// The superblock's timestamp, and the index section's generation
    /// (`Blob::version`).
    pub timestamp: u64,
    pub generation: u64,
    /// CRC-32C of the checksum row.
    pub row_crc: u32,
    /// The record format's version and the file format's magic as this
    /// engine reads them: a form file copied records laid out by these, and an
    /// engine that lays them out otherwise must not attach it.
    pub rec_version: u32,
    pub rec_magic: u64,
    /// How the segment's key index hashes a key (`Blob::key_hash`), which a
    /// form file's filter of its keys hashes by.
    pub key_hash: flatindex::KeyHash,
}

/// `off` bytes past `at`, a place in a section: past every section's end where
/// a word of 32 bits does not hold the sum.
#[inline(always)]
fn run_at(at: usize, off: u32) -> usize {
    if cfg!(target_pointer_width = "64") {
        return at + off as usize;
    }
    // The run's own length on top may wrap: its end is then below its start,
    // and no slice.
    at.saturating_add(off as usize)
}

/// The walk of the common record -- one extent, inline, fixed width -- for
/// `Blob::scan_at`: the records `$words` name, each a directory word, read
/// in place from `$recs` and handed to `$f`, `$seen` and `$rank` moved on
/// by each, until the first record of another shape, where the caller's
/// general walk goes on. `$past` is the end of the last run handed over: a
/// record that begins before it takes bytes that were handed out, and is
/// refused, so that a walk hands out no more than the region holds; what the
/// last run of a walk ended past is the caller's to ask. `$place` is the
/// statement that says where the word `$w` puts its record in `$recs`, as
/// `$off`: the word itself for a reader that holds the region whole
/// (`$whole`), and for one that holds it by the piece the word less where its
/// window of the region begins.
/// A macro and not a function, and the place a statement and not a
/// closure, so the first is the loop as it was written, statement for
/// statement: as a function taking the callback by reference it read
/// three instructions an entry more, a second bounds test on a place the
/// compiler no longer knew came from a 32-bit word and a load through the
/// callback's second pointer.
macro_rules! walk_fixed {
    ($recs:ident, $whole:expr, $words:expr, $f:ident, $seen:ident, $rank:ident,
     $past:ident, $w:ident, $off:ident, $place:stmt) => {
        // `$seen` and `$rank` move by a record each, so both are moved once
        // where the loop ends, by the words it went past, and not at every
        // record: an instruction an entry of the loop each. A word is gone
        // past once its record is handed over, so the word the loop breaks
        // at is not among them.
        let mut words = $words.iter();
        let named = words.len();
        while let Some($w) = words.as_slice().first() {
            // `$off`, the record's place in `$recs`, from the word `$w`.
            $place
            if $off < $past {
                return Err(out_of_place());
            }
            let Some(h) = $recs.get($off..$off + 4) else {
                break;
            };
            let Ok(h) = <&[u8; 4]>::try_from(h) else {
                break;
            };
            // The key's length and the count out of one load.
            let h = u32::from_le_bytes(*h);
            let klen = (h & 0xffff) as usize;
            let n = (h >> 16) as u16;
            let key_at = $off + 4;
            // The key's length rounded and not the place, as `parse_record`
            // has it: a record at no multiple of four is read alike.
            let padded = klen + (klen.wrapping_neg() & 3);
            let e_at = key_at + padded;
            // The compact record: a four-byte header where the full
            // record has its extent, and the run straight after it.
            let (k, a, elen, records) = if n == flatindex::COMPACT {
                // Everything to the header's end in one bound, which the
                // key before it then needs none of its own for.
                let Some(to) = $recs.get(..e_at + 4) else {
                    break;
                };
                let (Some(k), Some(cb)) = (to.get(key_at..key_at + klen), to.get(e_at..)) else {
                    break;
                };
                let Ok(cb) = <&[u8; 4]>::try_from(cb) else {
                    break;
                };
                // Its two halves out of one load.
                let cb = u32::from_le_bytes(*cb);
                let says = (cb >> 16) as u16;
                let elen = (cb & 0xffff) as usize;
                // One value of a live record is the common one: it is known
                // by one compare and handed over here, with none of what the
                // others are asked.
                if says == flatindex::C_FIXED | 1 {
                    let Some(run) = $recs.get(e_at + 4..e_at + 4 + elen) else {
                        break;
                    };
                    if elen == 0 {
                        break;
                    }
                    $past = e_at + 4 + elen;
                    $f(k, run);
                    words.next();
                    continue;
                }
                if says & flatindex::C_FIXED == 0 {
                    break;
                }
                (
                    k,
                    e_at + 4,
                    elen,
                    (says & !(flatindex::C_FIXED | flatindex::C_TOMB)) as usize,
                )
            } else if n == 1 {
                let Some(to) = $recs.get(..e_at + 20) else {
                    break;
                };
                let (Some(k), Some(eb)) = (to.get(key_at..key_at + klen), to.get(e_at..)) else {
                    break;
                };
                let Ok(eb) = <&[u8; 20]>::try_from(eb) else {
                    break;
                };
                let word = |i: usize| u32::from_le_bytes([eb[i], eb[i + 1], eb[i + 2], eb[i + 3]]);
                let block = word(0);
                let count = word(16);
                // Extents at no multiple of four are the general walk's to
                // refuse (`full_exts`).
                if block != Ext::INLINE || count & Ext::FIXED == 0 || e_at & 3 != 0 {
                    break;
                }
                (
                    k,
                    run_at(e_at + 20, word(4)),
                    word(8) as usize,
                    (count & !(Ext::TOMBSTONE | Ext::FIXED)) as usize,
                )
            } else {
                break;
            };
            let Some(run) = $recs.get(a..a + elen) else {
                // Past the region is damage. Past a window of it is a
                // record the window was not cut for, which the general
                // walk reads and judges.
                if $whole {
                    return Err(corrupt("inline run runs past its record"));
                }
                break;
            };
            $past = a + elen;
            // Here and not beside the count: one value a record is the
            // common one, whose count is asked once, below.
            if elen == 0 {
                return Err(corrupt("fixed run's length is not a multiple of its count"));
            }
            // One value is the common record, and it is emitted
            // without a division: the general run below divided
            // twice an entry, once for the stride and once inside
            // `chunks_exact` for the remainder, and the two were a
            // dependent chain of two 32-bit divides in a loop of
            // twenty-five cycles an entry.
            if records == 1 {
                $f(k, run);
            } else {
                if records == 0 || !elen.is_multiple_of(records) {
                    return Err(corrupt("fixed run's length is not a multiple of its count"));
                }
                let w = elen / records;
                let mut p = 0usize;
                while let Some(v) = run.get(p..p + w) {
                    $f(k, v);
                    p += w;
                }
            }
            words.next();
        }
        let walked = named - words.len();
        $seen += walked;
        $rank += walked;
    };
}

/// A directory that names a record before the last one's, or that one again.
#[cold]
#[inline(never)]
fn out_of_place() -> Error {
    corrupt("the directory names a record before or over the last")
}

/// Whether a record's extents hold a value: a record with none is a delete a
/// writer wrote for the segments older than its own, and no key of a scan
/// from a key's (`Blob::scan`).
#[inline]
fn holds_value(exts: &[Ext]) -> bool {
    exts.iter().any(|e| e.records() > 0)
}

/// What a walk says that meets a run beginning before the last one's end.
const SHARED_RUN: &str = "two keys name the same bytes of a block";

/// The values of one record, each handed to `$f` with the record's key
/// `$k`: the body of a scan's general walk, which reads a record of any
/// shape -- an inline run out of the record's tail, a run in a plain block lent
/// in place and kept in `$cached` for the keys after it, and a compressed or a
/// copied block's through the extent's reader. A macro, since two walks have it: the one
/// over a key section held whole and the one over a section lent by the
/// piece (`Blob::scan_pieces`), which is a function of its own so that the
/// first is what it was.
macro_rules! emit_record {
    ($self:ident, $f:ident, $cached:ident, $blocks:ident, $k:ident, $exts:ident, $tail:ident) => {
        for e in $exts.iter() {
            // An inline run is right here in the record the walk is
            // already on: no block, no cache, no fetch.
            if e.is_inline() {
                $self.with_run(*e, $tail, |run| {
                    crate::index::each_value(run, e, &mut |v| $f($k, v)).map_err(corrupt)
                })?;
                continue;
            }
            if !$blocks.takes(e) {
                return Err(corrupt(SHARED_RUN));
            }
            // The fast path wants a lending source and a plain block:
            // anything else falls back, because a decompressed block
            // lives in a buffer this loop cannot hold across keys.
            let run = match $cached {
                Some((id, bytes)) if id == e.block => Some(bytes),
                _ => match $self.loc_of(e.block) {
                    Ok(loc) if loc.is_plain() => {
                        match $self.src.slice_at(loc.off, loc.stored as usize) {
                            Some(bytes) => {
                                $self.verify::<false>(e.block, loc, bytes, 0, 0, bytes.len())?;
                                $cached = Some((e.block, bytes));
                                Some(bytes)
                            }
                            None => None,
                        }
                    }
                    _ => None,
                },
            };
            match run {
                Some(bytes) => {
                    let (a, b) = (
                        e.off as usize,
                        (e.off as usize).saturating_add(e.len as usize),
                    );
                    if b > bytes.len() {
                        return Err(corrupt("extent runs past its block"));
                    }
                    let run = &bytes[a..b];
                    crate::index::each_value(run, e, &mut |v| $f($k, v)).map_err(corrupt)?;
                }
                None => {
                    $self.with_extent(*e, |run| {
                        crate::index::each_value(run, e, &mut |v| $f($k, v)).map_err(corrupt)
                    })?;
                }
            }
        }
    };
}

#[cfg(all(test, feature = "cipher"))]
thread_local! {
    /// The records this thread read to size a run of values
    /// (`Blob::apart_bytes`).
    pub(crate) static APART_LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `$body` over the key index as this reader holds it, `$sec` the section
/// and `$idx` its parsed form: the section whole where the reader holds it
/// so (`Blob::flat`), by the piece where the source lends by the piece
/// (`Blob::pieces`), and `$none` for a reader with neither. `$body` is
/// written once and compiled for each, since `flatindex`'s readers take
/// any `Sect`; the whole section is tried first, so that is the path it
/// was.
macro_rules! indexed {
    ($self:expr, |$sec:ident, $idx:ident| $body:expr, $none:expr) => {
        if let Some(($sec, $idx)) = $self.flat() {
            $body
        } else if let Some(($sec, $idx)) = $self.pieces() {
            // Off the path of a reader that holds its section whole, and
            // said to be.
            core::hint::cold_path();
            $body
        } else {
            $none
        }
    };
}

/// What `Blob::read_once` read of a record.
#[cfg(not(target_family = "wasm"))]
pub(crate) enum Values<'a> {
    /// The one value of the common record.
    One(&'a [u8]),
    /// Any other record's extents and tail.
    Runs(Exts<'a>, &'a [u8]),
}

/// `Blob::read_once` of a record that is not the common one. Inlined, so
/// that what it read is not copied out to its caller: a store of such records
/// asks for the common one in vain at each, and this is what pays for that.
#[cfg(not(target_family = "wasm"))]
#[inline(always)]
fn runs_once<'a>(
    idx: &FlatIndex,
    recs: &'a [u8],
    dir: &'a [u8],
    rank: usize,
) -> Option<(Values<'a>, bool)> {
    let (_, exts, tail) = idx.at_full_in(recs, dir, rank)?;
    let cuts = exts.iter().any(|e| e.is_tombstone());
    Some((Values::Runs(exts, tail), cuts))
}

/// Whether the values of `width` bytes that `runs` hold, run after run, each
/// stand at or past the one before it as bytes.
fn ascend(runs: &[&[u8]], width: usize) -> bool {
    let of = |r: &[u8]| match width {
        4 => (r.as_chunks::<4>().0).is_sorted_by_key(|v| u32::from_be_bytes(*v)),
        8 => (r.as_chunks::<8>().0).is_sorted_by_key(|v| u64::from_be_bytes(*v)),
        _ => r.chunks_exact(width).is_sorted(),
    };
    runs.iter().all(|r| of(r))
        && runs.windows(2).all(|w| {
            let last = w[0].chunks_exact(width).next_back();
            last.is_none_or(|last| w[1].get(..width).is_none_or(|next| last <= next))
        })
}

impl<B: Bytes> Blob<B> {
    /// Whether this file's blocks carry checksums: false for a file its
    /// writer wrote with `SegmentOptions::checksums` off, which says so in
    /// its superblock, and whose blocks no reader can verify.
    pub fn block_checksums(&self) -> bool {
        self.block_sums
    }

    /// Open the segment `src` holds, under the default `BlobOptions`.
    pub fn open(src: B) -> crate::Result<Blob<B>> {
        Blob::open_with(src, BlobOptions::default())
    }

    /// Open the segment `src` holds, checking what `opts` says.
    pub fn open_with(src: B, opts: BlobOptions) -> crate::Result<Blob<B>> {
        let (sb, ext) = open_head(&src)?;
        let opts = opts.for_file(&sb);
        // Known by here: the superblock was refused otherwise (`pick_super`).
        let chunk = crate::format::chunk_of(sb.flags)
            .ok_or_else(|| corrupt("the superblock names no chunk size"))?;
        let key = Sec::read(&src, sb.key_off, sb.key_stored as usize)?;
        let blk = Sec::read(&src, sb.blk_off, sb.blk_stored as usize)?;
        let idx = match key.pieces(&src) {
            Some(p) => FlatIndex::parse_in(p),
            None => FlatIndex::parse(key.get(&src)?),
        }
        .ok_or_else(|| {
            corrupt(
                "the key index is not the flat format this reader understands (an older varint \
                 index, or damage in its header)",
            )
        })?;
        index_of_magic(&sb, idx.key_hash())?;
        // The whole section is resident, so the whole row is checked here,
        // once, and no read path pays anything after.
        let mut open_ahead = (0u64, 0u64);
        named_row(idx.crc_off)?;
        // A section held by the piece is not asked for whole, here or
        // anywhere: its row is verified a piece an ask where the source
        // has not checked what it lends, and skipped where it has
        // (`verify_row_by_piece`).
        if opts.verify_index {
            match key.pieces(&src) {
                Some(p) => verify_row_by_piece(&src, p, idx.crc_off, idx.piece_shift, sb.key_off)?,
                None => {
                    let sec = key.get(&src)?;
                    // The walk asked ahead of itself where the option says so: the
                    // frontier of asked bytes over the section, moved a window at a
                    // time as the pieces come within half a window of it, each
                    // window only where its first page is not resident.
                    let window = opts.read_ahead as u64;
                    let (mut asked_to, end) =
                        (sb.key_off, sb.key_off.saturating_add(sec.len() as u64));
                    let verdict = flatindex::verify_pieces_with(
                        sec,
                        idx.crc_off,
                        idx.piece_shift,
                        sb.key_off,
                        |a, _| {
                            if window == 0 {
                                return;
                            }
                            let off = sb.key_off.saturating_add(a as u64);
                            if let Some((from, to)) = ahead_span(asked_to, end, off, window) {
                                asked_to = to;
                                let n = ask_window(&src, from, to);
                                if n > 0 {
                                    open_ahead.0 += 1;
                                    open_ahead.1 += n as u64;
                                }
                            }
                        },
                    );
                    if let Err(p) = verdict {
                        return Err(crate::Error::from(piece_fails(
                            p,
                            sec.len(),
                            idx.crc_off,
                            idx.piece_shift,
                            sb.key_off,
                        )));
                    }
                    if !idx.ascends(sec) {
                        return Err(crate::Error::from(out_of_place()));
                    }
                }
            }
        }
        let blocks = match blk.pieces(&src) {
            Some(p) => MappedBlocks::parse_in(p),
            None => MappedBlocks::parse(blk.get(&src)?),
        }
        .ok_or_else(|| corrupt("the block table is not readable"))?;
        if let (Some(x), true) = (&ext, opts.verify_index) {
            match key.pieces(&src) {
                Some(p) => ext_holds(&src, p, &sb, x, false)?,
                None => ext_holds(&src, key.get(&src)?, &sb, x, true)?,
            }
        }
        let verified: Vec<u64> =
            crate::bytes::zeroes((blocks.len() * block::MAX_CHUNK_CRCS).div_ceil(64))?;
        let blob = Blob {
            src,
            open_ahead,
            // The generation of the index *section*, not of the superblock.
            // They are not always the same number -- a publish can move the
            // superblock on without writing a new index -- and `Reader`
            // reports the section's, because that is the state a reader is
            // actually looking at. `tests/blob.rs` caught this by requiring
            // the two readers to agree, which is what it is for.
            generation: idx.generation,
            index: Index::Flat { key, idx },
            blk,
            blocks,
            timestamp: sb.timestamp,
            block_sums: sb.flags & crate::format::SB_NO_BLOCK_SUMS == 0,
            opts,
            verified: verified.into_iter().map(AtomicU64::new).collect(),
            id: ReaderId::next(),
            chunk,
            shared: std::sync::OnceLock::new(),
            decodes: AtomicU64::new(0),
            #[cfg(debug_assertions)]
            advised_random: std::sync::atomic::AtomicBool::new(false),
        };
        blob.blocks_apart()?;
        Ok(blob)
    }

    /// Refuses a block whose row names bytes of the key section, by its place
    /// alone: those bytes would be two things, whatever checksums hold there.
    /// Asked where a block is first read (`verify`, `entry_holds`) and where a
    /// read of it is planned (`plan_exts`), so that a block read again pays
    /// nothing for it. A block whose bytes another row names too is refused
    /// with it: what is handed out of the blocks is held to be apart by their
    /// numbers (`RunsApart`), so two numbers have to be two places.
    #[cold]
    #[inline(never)]
    fn apart(&self, id: u32, loc: &BlockLoc) -> Result<()> {
        if self.over_the_keys(loc) {
            return Err(corrupt("a block lies over the key index"));
        }
        let shared = self.shared.get_or_init(|| self.shared_blocks());
        if (shared.get(id as usize / 64)).is_some_and(|w| w >> (id % 64) & 1 != 0) {
            return Err(corrupt("two blocks name the same bytes of the file"));
        }
        Ok(())
    }

    /// Whether a block's row names bytes of the key section.
    fn over_the_keys(&self, loc: &BlockLoc) -> bool {
        let (key, len) = (self.index_offset(), self.index_bytes() as u64);
        let (off, n) = (loc.off, u64::from(loc.stored));
        n != 0 && off < key.saturating_add(len) && off.saturating_add(n) > key
    }

    /// The blocks whose bytes another row of the table names too, a bit a
    /// block; empty where there are none. A writer lays blocks one after
    /// another in the table's order, which one pass finds; a table in no
    /// such order, a damaged one's, is asked in the order of the places, and
    /// a row over the key section, whose reads are refused for that, costs no
    /// other row its own. A table by the piece is walked by the piece, but for
    /// one under a cipher, which its envelope vouches for.
    fn shared_blocks(&self) -> Vec<u64> {
        match (self.blk_sec(), self.blk_pieces()) {
            (Ok(sec), _) => self.shared_in(sec),
            (_, Some(sec)) if !self.src.authenticated() => self.shared_in(sec),
            _ => Vec::new(),
        }
    }

    /// `shared_blocks` over the table however this reader holds it.
    fn shared_in<'a, S: Sect<'a>>(&self, sec: S) -> Vec<u64> {
        let rows = || (0..self.blocks.len()).filter_map(|i| Some((i, self.blocks.get(sec, i)?)));
        let end = |loc: &BlockLoc| loc.off.saturating_add(loc.stored.into());
        let mut past = 0;
        if rows().all(|(_, loc)| loc.off >= std::mem::replace(&mut past, end(&loc))) {
            return Vec::new();
        }
        let mut by_place: Vec<(u64, u64, usize)> = rows()
            .filter(|(_, loc)| loc.stored > 0 && !self.over_the_keys(loc))
            .map(|(i, loc)| (loc.off, end(&loc), i))
            .collect();
        by_place.sort_unstable();
        let mut shared = vec![0u64; self.blocks.len().div_ceil(64)];
        // The row that reaches furthest of those before.
        let (mut past, mut whose) = (0, 0);
        for (off, end, i) in by_place {
            if off < past {
                shared[i / 64] |= 1 << (i % 64);
                shared[whose / 64] |= 1 << (whose % 64);
            }
            if end > past {
                (past, whose) = (end, i);
            }
        }
        shared
    }

    /// `apart` of every row where no read verifies a block, for a file with no
    /// block checksums or a reader told to ask none: at its open, from the
    /// table alone.
    fn blocks_apart(&self) -> Result<()> {
        if self.block_sums && self.opts.verify_checksums {
            return Ok(());
        }
        for i in 0..self.blocks.len() {
            // A row that does not read costs its own block's reads.
            if let Ok(loc) = self.loc_of(i as u32) {
                self.apart(i as u32, &loc)?;
            }
        }
        Ok(())
    }

    /// The whole key index and its parsed form, or `None` for a sparse
    /// reader, which never reaches these paths from outside because
    /// `SparseBlob` does not expose them.
    fn flat(&self) -> Option<(&[u8], &FlatIndex)> {
        match &self.index {
            Index::Flat { key, idx } => Some((key.get(&self.src).ok()?, idx)),
            Index::Sparse(_) => None,
        }
    }

    /// `flat` with no error made for a section not lent whole (`Sec::lend`):
    /// for a function whose arm by the piece is a call of its own, which
    /// then takes the function's arguments as they came, with nothing
    /// saved across a call before it (`record_offset`, `willneed_ranks`,
    /// `willneed_dir`).
    #[inline(always)]
    fn flat_lent(&self) -> Option<(&[u8], &FlatIndex)> {
        match &self.index {
            Index::Flat { key, idx } => Some((key.lend(&self.src)?, idx)),
            Index::Sparse(_) => None,
        }
    }

    /// The source this reader was opened over.
    pub fn source(&self) -> &B {
        &self.src
    }

    /// The key index of a source that lends by the piece, where `flat`
    /// has none to lend whole: asked after `flat`, never before, so a
    /// reader over a section it holds whole pays nothing for this
    /// (`indexed!`).
    #[inline]
    fn pieces(&self) -> Option<(Pieces<'_, B>, &FlatIndex)> {
        match &self.index {
            Index::Flat { key, idx } => Some((key.pieces(&self.src)?, idx)),
            Index::Sparse(_) => None,
        }
    }

    /// The block table by the piece, where `blk_sec` has none to lend.
    fn blk_pieces(&self) -> Option<Pieces<'_, B>> {
        self.blk.pieces(&self.src)
    }

    // ------------------------------------------------------------ diagnostics --

    /// Whether the key index carries a checksum row, as every index a
    /// segment writer makes does.
    pub fn index_checksummed(&self) -> bool {
        match &self.index {
            Index::Flat { idx, .. } => idx.crc_off != 0,
            Index::Sparse(s) => !s.crcs.is_empty(),
        }
    }

    /// Where the key index section starts in the object.
    pub fn index_offset(&self) -> u64 {
        match &self.index {
            Index::Flat { key, .. } => key.off(),
            Index::Sparse(s) => s.off,
        }
    }

    /// Blocks decompressed so far by this reader.
    pub fn decodes(&self) -> u64 {
        self.decodes.load(AtomicOrdering::Relaxed)
    }

    /// A number no other open blob in this process has but the plain reader
    /// made of this one over its mapping (`Blob::plain`): what a cache
    /// derived from one blob is keyed by, so it cannot be read against
    /// another over the same range. The caches are the engine's, which
    /// the wasm build has none of, so the accessor is compiled where a
    /// caller can be; the field stays, the decode scratch is keyed by it.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn id(&self) -> u64 {
        self.id.0
    }

    /// Number of distinct keys.
    pub fn keys(&self) -> usize {
        #[cfg(test)]
        KEYS_ASKED.with(|n| n.set(n.get() + 1));
        match &self.index {
            Index::Flat { idx, .. } => idx.len(),
            Index::Sparse(s) => s.hdr.nkeys,
        }
    }

    /// Bytes of key index this reader addresses.
    pub fn index_bytes(&self) -> usize {
        match &self.index {
            Index::Flat { key, .. } => key.len(),
            Index::Sparse(s) => s.len,
        }
    }

    /// How many blocks the file's table names.
    pub fn blocks(&self) -> usize {
        self.blocks.len()
    }

    /// Whether every block of the file is as this release wrote it: its row
    /// and its bytes held to their checksums, whatever this reader verifies.
    /// A file that keeps none is held to `aside`, what its writer took
    /// of them as it wrote (`SegmentWriter::blocks_sum`), and is false
    /// without. With the key section's row verified
    /// (`BlobOptions::verify_index`) that is every byte a read is handed:
    /// what a segment read back ahead of its sync is held to
    /// (`Seg::map_copied`).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn blocks_hold(&self, aside: Option<u32>) -> bool {
        let Ok(sec) = self.blk_sec() else {
            return false;
        };
        let n = self.blocks.len();
        let holds = |i: usize| {
            let loc = self.blocks.get(sec, i)?;
            let raw = self.src.slice_at(loc.off, loc.stored as usize)?;
            let vouched = if loc.chunk_crc {
                (raw.chunks(block::CHUNK).enumerate())
                    .all(|(j, c)| self.blocks.chunk_crc(sec, i, j) == Some(block::crc32(c)))
            } else {
                self.blocks.entry_vouched(sec, i)
            };
            Some(vouched && block::crc32(raw) == loc.crc)
        };
        if sec.len() != flatindex::block_table_len(n) {
            return false;
        }
        if n == 0 || self.block_sums {
            return (0..n).all(|i| holds(i) == Some(true));
        }
        let blocks = (0..n).try_fold(0, |sum, i| {
            let loc = self.blocks.get(sec, i)?;
            let raw = self.src.slice_at(loc.off, loc.stored as usize)?;
            Some(block::sum_in_quarters(sum, raw))
        });
        let sum = blocks.map(|sum| block::sum_in_quarters(sum, sec));
        aside.is_some() && sum == aside
    }

    /// The file's bytes outside its key section, the most its blocks take;
    /// zero for a file with none.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn block_region_most(&self) -> u64 {
        if self.blocks() == 0 {
            return 0;
        }
        self.src.len().saturating_sub(self.index_bytes() as u64)
    }

    /// The generation of the checkpoint this reader opened, and when it was
    /// written, in seconds since the Unix epoch.
    pub fn version(&self) -> (u64, u64) {
        (self.generation, self.timestamp)
    }

    /// The key and value bytes the segment's writer recorded
    /// (`SuperExt::payload`), or `None` for a file that records none: a
    /// store's, or a segment from before the word. One read of the
    /// superblock page, so asked once per open rather than per read.
    pub fn payload_bytes(&self) -> Option<u64> {
        let mut page = vec![0u8; SUPER as usize];
        self.src.read_at(0, &mut page).ok()?;
        decode_super_ext(&page, self.generation)?.payload
    }

    /// Tell the byte source that this reader's access pattern is random.
    ///
    /// `MADV_RANDOM` on a mapped file, and a no-op on every source with no
    /// mapping behind it. It does not make a fault cheaper; it stops the
    /// kernel fetching pages around one a point read will never touch, which
    /// is worth a great deal to a random read out of core and costs an
    /// ordered scan the readahead it wanted; both are measured.
    pub fn advise_random(&self) {
        self.src.advise_random();
        #[cfg(debug_assertions)]
        self.advised_random.store(true, AtomicOrdering::Relaxed);
    }

    /// Back to the kernel's default readahead. The other half of the pair a
    /// reader needs if it is going to follow its workload rather than pick a
    /// side once.
    pub fn advise_normal(&self) {
        self.src.advise_normal();
        #[cfg(debug_assertions)]
        self.advised_random.store(false, AtomicOrdering::Relaxed);
    }

    /// The kernel's default advice, where the source's own default is
    /// another (`Bytes::advise_default`): for a source opened outside a
    /// phase of point reads.
    pub fn advise_default(&self) {
        self.src.advise_default();
    }

    /// Whether this reader last advised its source for reads far apart
    /// (`advise_random`), by its own record of what it asked: a walk of the
    /// key section in order is read around a fault, so the store asks this
    /// before one (`db::Walk`). Always `false` in a build without debug
    /// assertions, which keeps no record.
    #[doc(hidden)]
    pub fn advised_random(&self) -> bool {
        #[cfg(debug_assertions)]
        let advised = self.advised_random.load(AtomicOrdering::Relaxed);
        #[cfg(not(debug_assertions))]
        let advised = false;
        advised
    }

    /// This source's pages unmapped from the process
    /// (`Bytes::advise_dontneed`).
    pub fn advise_dontneed(&self) {
        self.src.advise_dontneed();
    }

    /// True when the index section is borrowed rather than copied.
    ///
    /// Diagnostic, and the thing `tests/blob.rs` asserts to keep this property
    /// from rotting: a native reader that started copying its index would
    /// still pass every correctness test.
    pub fn zero_copy(&self) -> bool {
        matches!(
            &self.index,
            Index::Flat {
                key: Sec::Lent { .. },
                ..
            }
        )
    }

    // ------------------------------------------------------------ lookup --

    fn blk_sec(&self) -> Result<&[u8]> {
        self.blk.get(&self.src)
    }

    /// The extents of a key, borrowed out of the index. No allocation, no
    /// decode -- this is the borrow `flatindex` exists to make possible, and
    /// it survives the byte-source abstraction on any source that can lend.
    pub fn lookup(&self, key: &[u8]) -> Option<Exts<'_>> {
        indexed!(self, |sec, idx| idx.lookup(sec, key), None)
    }

    /// `lookup`, with the record's tail: the bytes of any inline runs, which
    /// `read_exts` needs to serve an extent that names `Ext::INLINE`.
    pub fn lookup_full(&self, key: &[u8]) -> Option<(Exts<'_>, &[u8])> {
        indexed!(self, |sec, idx| idx.lookup_full(sec, key), None)
    }

    /// `lookup_full` with the extents and tail lent to `f` on the index's
    /// frame rather than returned by value; see `FlatIndex::with_lookup`.
    #[inline]
    pub fn with_lookup<R>(&self, key: &[u8], f: impl FnOnce(&[Ext], &[u8]) -> R) -> Option<R> {
        indexed!(self, |sec, idx| idx.with_lookup(sec, key, f), None)
    }

    /// `exts_at`, with the record's tail of inline runs.
    pub fn exts_at_full(&self, rank: usize) -> Option<(&[u8], Exts<'_>, &[u8])> {
        indexed!(self, |sec, idx| idx.at_full(sec, rank), None)
    }

    /// Rank of the first key at or after `key`, in key order.
    pub fn seek(&self, key: &[u8]) -> usize {
        match self.flat() {
            Some((sec, idx)) => idx.seek_with(sec, key, true),
            None => self.seek_pieces(key),
        }
    }

    /// `seek` for a reader with no key section held whole: a function of
    /// its own, out of line, so that a caller's function `seek` is inlined
    /// into holds the search over a slice and nothing of the search by
    /// the piece.
    #[cold]
    #[inline(never)]
    fn seek_pieces(&self, key: &[u8]) -> usize {
        match self.pieces() {
            Some((sec, idx)) => idx.seek_with(sec, key, true),
            None => self.keys(),
        }
    }

    /// Whether the directory of a section held whole names each record past
    /// the one before (`FlatIndex::ascends`): what an open that did not
    /// verify the section left unasked.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn directory_ascends(&self) -> bool {
        self.flat().is_none_or(|(sec, idx)| idx.ascends(sec))
    }

    /// A hint to fetch the lines of the records from `rank`
    /// for `n` ranks, ahead of a walk over them; nothing is waited for.
    /// The directory says where the first and the last lie, and the span
    /// between them, capped at `cap` bytes, is what the walk streams; past
    /// the directory's own lines nothing is read here.
    #[cfg(not(target_family = "wasm"))]
    pub fn prefetch_ranks(&self, rank: usize, n: usize, cap: usize) {
        let Some((sec, idx)) = self.flat() else {
            return;
        };
        let Some((recs, dir)) = idx.regions(sec) else {
            return;
        };
        let Some((a, b)) = idx.record_span(dir, rank, n) else {
            return;
        };
        let b = b.min(a.saturating_add(cap)).min(recs.len());
        if a < b {
            crate::db::prefetch_lines(recs[a..].as_ptr(), b - a);
        }
    }

    /// The records from `rank` for `n` ranks asked of the kernel
    /// ahead of a walk over them (`Bytes::advise_willneed`), by the span
    /// the directory says they lie in: the pages a block's build reads of
    /// this segment come in together, where read one fault at a time each
    /// was a device round trip of its own. The span runs to the record
    /// after the last asked for, or a few lines past the last record where
    /// the ranks end at it, and no further than `cap` bytes from the first:
    /// a scan's whole limit can be every rank. The bytes submitted; zero
    /// where the source has no mapping behind it, the ranks resolve to
    /// nothing, or the span's first page is resident already
    /// (`Bytes::resident_at`).
    #[cfg(not(target_family = "wasm"))]
    pub fn willneed_ranks(&self, rank: usize, n: usize, cap: usize) -> usize {
        let Some((sec, idx)) = self.flat_lent() else {
            return self.willneed_ranks_by_piece(rank, n, cap);
        };
        self.willneed_ranks_in(sec, idx, rank, n, cap)
    }

    /// `willneed_ranks` for a source that lends by the piece, out of line
    /// so that the whole reader's function stays what it was.
    #[cfg(not(target_family = "wasm"))]
    #[cold]
    #[inline(never)]
    fn willneed_ranks_by_piece(&self, rank: usize, n: usize, cap: usize) -> usize {
        let Some((sec, idx)) = self.pieces() else {
            return 0;
        };
        self.willneed_ranks_in(sec, idx, rank, n, cap)
    }

    /// `willneed_ranks` over the section however it is held: the span by
    /// the directory, placed in the file by where the record region starts
    /// in the section.
    #[cfg(not(target_family = "wasm"))]
    #[inline(always)]
    fn willneed_ranks_in<'a, S: Sect<'a>>(
        &self,
        sec: S,
        idx: &FlatIndex,
        rank: usize,
        n: usize,
        cap: usize,
    ) -> usize {
        let Some((recs, dir)) = idx.regions(sec) else {
            return 0;
        };
        let Some((a, b)) = idx.record_span(dir, rank, n) else {
            return 0;
        };
        let b = b
            .saturating_add(256)
            .min(a.saturating_add(cap))
            .min(recs.size());
        if a >= b {
            return 0;
        }
        let recs_at = recs.start_in(sec);
        let off = self.index_offset() + recs_at as u64 + a as u64;
        // A span whose first page is resident is taken as resident whole,
        // and nothing is asked: the records of a run or a block are a few
        // pages the same walk brought in or left out together, and an ask
        // over resident pages costs the kernel's walk of them for nothing.
        if self.src.resident_at(off) == Some(true) {
            return 0;
        }
        self.src.advise_willneed(off, b - a)
    }

    /// The directory words of ranks `rank..rank + n` and the one past them
    /// asked of the kernel ahead of the reads that will want them
    /// (`willneed_ranks`, `key_at`), nothing where their first page is
    /// resident already: the bytes submitted. Out of core a block's build
    /// over a burst's pieces read each piece's directory page one fault at
    /// a time before it could ask for the records it names.
    pub fn willneed_dir(&self, rank: usize, n: usize) -> usize {
        let Some((sec, idx)) = self.flat_lent() else {
            return self.willneed_dir_by_piece(rank, n);
        };
        self.willneed_dir_in(sec, idx, rank, n)
    }

    /// `willneed_dir` for a source that lends by the piece, out of line.
    #[cold]
    #[inline(never)]
    fn willneed_dir_by_piece(&self, rank: usize, n: usize) -> usize {
        let Some((sec, idx)) = self.pieces() else {
            return 0;
        };
        self.willneed_dir_in(sec, idx, rank, n)
    }

    /// `willneed_dir` over the section however it is held, placed in the
    /// file by where the directory starts in the section.
    #[inline(always)]
    fn willneed_dir_in<'a, S: Sect<'a>>(
        &self,
        sec: S,
        idx: &FlatIndex,
        rank: usize,
        n: usize,
    ) -> usize {
        let Some((_, dir)) = idx.regions(sec) else {
            return 0;
        };
        // Inside the directory and never empty: `dir_span` ends at the last
        // rank's word, and an index that parses has a word for each rank.
        let Some((a, b)) = idx.dir_span(rank, n.saturating_add(1)) else {
            return 0;
        };
        let dir_at = dir.start_in(sec);
        let off = self.index_offset() + dir_at as u64 + a as u64;
        if self.src.resident_at(off) == Some(true) {
            return 0;
        }
        self.src.advise_willneed(off, b - a)
    }

    /// The bytes at file offset `off` for `len`, asked of the kernel ahead
    /// of a walk that will read them (`Bytes::advise_willneed`), unless the
    /// span's first page is resident already (`Bytes::resident_at`), where
    /// an ask would cost the kernel's walk of resident pages for nothing:
    /// the bytes submitted. A source that lends by the piece is asked for
    /// the span whatever its first page is: such a source answers an ask
    /// for what of the span it does not hold present, and asks nothing
    /// where it holds all of it, and what it holds of a span is the
    /// chunks its cache has not given back, scattered through the span a
    /// unit at a time, of which the first page says nothing. A merge under
    /// a cipher took a major fault for half the pages of ciphertext it
    /// read with the first page standing for the window.
    #[cfg(not(target_family = "wasm"))]
    pub fn willneed_at(&self, off: u64, len: usize) -> usize {
        if len == 0 || !self.src.piecewise() && self.src.resident_at(off) == Some(true) {
            return 0;
        }
        self.src.advise_willneed(off, len)
    }

    /// `willneed_at` whether or not the span's first page is resident: for
    /// a span a release under the hot-raw policy brings back whole, whose
    /// first page a read may have touched already.
    #[cfg(not(target_family = "wasm"))]
    pub fn willneed_span(&self, off: u64, len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        self.src.advise_willneed(off, len)
    }

    /// The windows the open's verification asked the kernel for ahead of
    /// its walk, and their bytes (`BlobOptions::read_ahead`).
    pub fn open_ahead(&self) -> (u64, u64) {
        self.open_ahead
    }

    /// The bytes the values out of line of the records `rank` to `end` take,
    /// no fewer, by the first of them, the last and the blocks between: a
    /// writer lays the values it is given in key order down in order. No
    /// more than `looks` records are read from either end for the two.
    /// `None` where that finds no value and leaves a record unread, and
    /// where the two are not in order; past `most` a count short of the
    /// whole.
    #[cfg(feature = "cipher")]
    pub(crate) fn apart_bytes(
        &self,
        rank: usize,
        end: usize,
        looks: usize,
        most: u64,
    ) -> Option<u64> {
        let apart = |r: usize, last: bool| {
            #[cfg(test)]
            APART_LOOKS.with(|n| n.set(n.get() + 1));
            let (_, exts) = self.exts_at(r)?;
            let mut of = exts.iter().filter(|e| !e.is_inline() && e.len > 0);
            if last {
                of.next_back().copied()
            } else {
                of.next().copied()
            }
        };
        let Some(first) = (rank..end).take(looks).find_map(|r| apart(r, false)) else {
            return (end - rank <= looks).then_some(0);
        };
        let last = (rank..end).rev().take(looks).find_map(|r| apart(r, true))?;
        // What the blocks between hold is no less than what they take in the
        // file, but for what aligns them: where they are many and that is
        // past `most`, they are not asked one by one.
        if last.block.saturating_sub(first.block) > 8 {
            let place = |e: &Ext| self.loc_of(e.block).ok().map(|loc| loc.off);
            let stored = place(&last)?.saturating_sub(place(&first)?);
            if stored > most {
                return Some(stored);
            }
        }
        let mut bytes = 0u64;
        for b in first.block..last.block {
            if bytes > most {
                return Some(bytes);
            }
            bytes += u64::from(self.loc_of(b).ok()?.uncompressed);
        }
        (bytes + u64::from(last.off) + u64::from(last.len)).checked_sub(u64::from(first.off))
    }

    /// Where the record at `rank` begins in the file, by the directory,
    /// however the reader holds its section: `None` past the last rank or
    /// for a sparse reader. Out of line, as its callers in a merge have it:
    /// a merge's walk with it inlined kept a register less for its own loop.
    #[inline(never)]
    pub fn record_offset(&self, rank: usize) -> Option<u64> {
        let Some((sec, idx)) = self.flat_lent() else {
            return self.record_offset_by_piece(rank);
        };
        self.record_offset_in(sec, idx, rank)
    }

    /// `record_offset` for a source that lends by the piece, out of line.
    #[cold]
    #[inline(never)]
    fn record_offset_by_piece(&self, rank: usize) -> Option<u64> {
        let (sec, idx) = self.pieces()?;
        self.record_offset_in(sec, idx, rank)
    }

    /// `record_offset` over the section however it is held: the record's
    /// word in the directory, placed in the file by where the record region
    /// starts in the section.
    #[inline(always)]
    fn record_offset_in<'a, S: Sect<'a>>(
        &self,
        sec: S,
        idx: &FlatIndex,
        rank: usize,
    ) -> Option<u64> {
        let (recs, dir) = idx.regions(sec)?;
        let (a, _) = idx.record_span(dir, rank, 0)?;
        let recs_at = recs.start_in(sec);
        Some(self.index_offset() + recs_at as u64 + a as u64)
    }

    /// A hint to fetch the directory's lines for the ranks
    /// `rank` to `n` on, ahead of a seek that will read one of them;
    /// nothing is waited for and nothing is read. A scan's start was three
    /// fills in a row -- the stride's heads, then the directory word the
    /// record hint needs, then the first record -- and the stride's window
    /// is known before its heads are read, so the window's directory lines
    /// asked for with the heads make the directory's fill the heads' and
    /// not a fill of its own (`Reader::scan_seek`).
    #[cfg(not(target_family = "wasm"))]
    pub fn prefetch_dir(&self, rank: usize, n: usize) {
        let Some((sec, idx)) = self.flat() else {
            return;
        };
        let Some((_, dir)) = idx.regions(sec) else {
            return;
        };
        let Some((a, b)) = idx.dir_span(rank, n) else {
            return;
        };
        let b = b.min(dir.len());
        if a < b {
            crate::db::prefetch_lines(dir[a..].as_ptr(), b - a);
        }
    }

    /// `prefetch_ranks` with the span's end estimated rather than read:
    /// the directory word at `rank` says where the first record lies, and
    /// `n` ranks at the index's mean record length says about where the
    /// last does, capped at `cap` bytes and the region's end. The second
    /// directory word `prefetch_ranks` reads is a load the hint waits for
    /// before it can issue anything, on the scan's serial chain; an
    /// estimate puts nothing there. Hints only: past the one word nothing
    /// is read, and every sum saturates, since a span that wraps past a
    /// scan's limit is the failure the checked profile exists for.
    #[cfg(not(target_family = "wasm"))]
    pub fn prefetch_ranks_est(&self, rank: usize, n: usize, cap: usize) {
        let Some((sec, idx)) = self.flat() else {
            return;
        };
        let Some((recs, dir)) = idx.regions(sec) else {
            return;
        };
        let Some(a) = idx.record_off(dir, rank) else {
            return;
        };
        let b = a
            .saturating_add(n.saturating_mul(idx.mean_record_len()))
            .min(a.saturating_add(cap))
            .min(recs.len());
        if a < b {
            crate::db::prefetch_lines(recs[a..].as_ptr(), b - a);
        }
    }

    /// The record region and the directory: the bytes a derived file
    /// copies records from, and the words that say where each record
    /// starts, as the reader holds them -- lent whole, for a reader over a
    /// source that lends whole, or by their place, each read by asking for
    /// the range it wants, for one over a source that lends by the piece.
    /// The directory is the authority for where a record lies and never the
    /// difference of two of its words -- a segment closed from a direct run
    /// keeps its commit markers inside the record region, counted in every
    /// later word. One accessor of two arms, so that a caller names what it
    /// does with each. `None` where there is no region.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn records(&self) -> Option<Records<'_, B>> {
        if let Some((sec, idx)) = self.flat_lent() {
            return idx.regions(sec).map(|(r, d)| Records::Whole(r, d));
        }
        let (sec, idx) = self.pieces()?;
        idx.regions(sec).map(|(r, d)| Records::Pieces(r, d))
    }

    /// The record region's length, bytes, however the reader holds its
    /// section: the second of the two populations the raw form's fault
    /// model takes, read from the header's words.
    #[cfg(not(target_family = "wasm"))]
    #[doc(hidden)]
    pub fn record_region_bytes(&self) -> usize {
        match &self.index {
            Index::Flat { idx, .. } => idx.record_bytes(),
            Index::Sparse(_) => 0,
        }
    }

    /// Where the record region lies in the source, its offset and its
    /// length, bytes, placed by where it starts in the section however the
    /// reader holds it, for an advice to what stands behind the source. `None`
    /// where there is no region.
    #[cfg(not(target_family = "wasm"))]
    #[doc(hidden)]
    pub fn record_region_place(&self) -> Option<(u64, usize)> {
        indexed!(
            self,
            |sec, idx| {
                let (recs, _) = idx.regions(sec)?;
                Some((self.index_offset() + recs.start_in(sec) as u64, recs.size()))
            },
            None
        )
    }

    /// Where the record directory lies in the source, its offset and its
    /// length, bytes, placed as `record_region_place` places the record
    /// region: for a walk over the records that gives the directory up
    /// behind it.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn record_dir_place(&self) -> Option<(u64, usize)> {
        indexed!(
            self,
            |sec, idx| {
                let (_, dir) = idx.regions(sec)?;
                Some((self.index_offset() + dir.start_in(sec) as u64, dir.size()))
            },
            None
        )
    }

    /// The span of the file a raw point read touches a page of each
    /// population in -- the hash slots and the records, and whatever lies
    /// between them in the index section -- as offset and length: what the
    /// hot-raw policy asks the kernel for ahead of the reads it sends to the
    /// raw form (`db::Seg`). Read from the section's header, however the
    /// reader holds the section; `None` for a sparse reader.
    #[cfg(not(target_family = "wasm"))]
    #[doc(hidden)]
    pub fn raw_read_span(&self) -> Option<(u64, u64)> {
        let Index::Flat { idx, .. } = &self.index else {
            return None;
        };
        let (h, r) = idx.population_spans();
        let (lo, hi) = (h.0.min(r.0), h.1.max(r.1));
        let base = self.index_offset();
        Some((base + lo as u64, (hi - lo) as u64))
    }

    /// The hash region's bytes, the slots a point read probes one page of,
    /// however the reader holds its section; 0 for a sparse reader.
    #[cfg(not(target_family = "wasm"))]
    #[doc(hidden)]
    pub fn hash_region_bytes(&self) -> usize {
        match &self.index {
            Index::Flat { idx, .. } => idx.hash_bytes(),
            Index::Sparse(_) => 0,
        }
    }

    /// What a form file binds itself to (`ZSource`), or `None` where there is
    /// nothing to bind to: a reader that does not hold the section whole,
    /// or a section with no checksum row (a store's in-place-editable
    /// index, which no form file is built for).
    #[cfg(not(target_family = "wasm"))]
    #[doc(hidden)]
    pub fn z_source_facts(&self) -> Option<ZSource> {
        indexed!(self, |sec, idx| self.z_facts_in(sec, idx), None)
    }

    /// The CRC-32C of the key section's checksum row, which a segment's
    /// ordered index is bound to (`ordindex::SOURCE_AT`): what
    /// `z_source_facts` says as `row_crc`, read alone. The binding asks it
    /// at every segment's open and every merge input's, and the facts
    /// around it (the key hash among them) are a form file's, which the
    /// binding never reads. `None` where `z_source_facts` is.
    #[cfg(not(target_family = "wasm"))]
    #[doc(hidden)]
    #[inline(never)]
    pub fn key_row_crc(&self) -> Option<u32> {
        indexed!(self, |sec, _idx| self.row_crc_in(sec), None)
    }

    /// `key_row_crc` over the key section however this reader holds it.
    #[cfg(not(target_family = "wasm"))]
    fn row_crc_in<'a, S: Sect<'a>>(&self, sec: S) -> Option<u32> {
        // The two words that place the row, and nothing else of the header:
        // the index the caller holds already parsed the section.
        let words = sec.range(0, flatindex::HEADER.min(sec.size()))?;
        let (crc_off, shift) = flatindex::checksum_words(words).ok()??;
        let n = flatindex::checksum_row_len(crc_off, shift, self.index_offset());
        let row = sec.range(crc_off, crc_off.checked_add(n)?)?;
        Some(block::crc32(row))
    }

    /// `z_source_facts` over the key section however this reader holds it:
    /// the header's words and the checksum row's bytes, asked for.
    #[cfg(not(target_family = "wasm"))]
    fn z_facts_in<'a, S: Sect<'a>>(&self, sec: S, idx: &FlatIndex) -> Option<ZSource> {
        let h = flatindex::Header::parse(sec.range(0, flatindex::HEADER.min(sec.size()))?)?;
        if h.crc_off == 0 {
            return None;
        }
        let base = self.index_offset();
        let n = flatindex::checksum_row_len(h.crc_off, h.piece_shift, base);
        let row = sec.range(h.crc_off, h.crc_off.checked_add(n)?)?;
        Some(ZSource {
            nkeys: idx.len() as u64,
            recs_len: h.recs_len as u64,
            crc_off: h.crc_off as u64,
            key_off: base,
            hash_cap: h.hash_cap as u64,
            file_len: self.src.len(),
            timestamp: self.timestamp,
            generation: self.generation,
            row_crc: block::crc32(row),
            rec_version: flatindex::REC_VERSION,
            // The records' layout, which a form file that copies records
            // verbatim names: 0007's, which 0008 did not change, so a form
            // file of a segment of either attaches to the other's records.
            rec_magic: crate::format::MAGIC_FNV,
            key_hash: idx.key_hash(),
        })
    }

    /// The key at `rank` in key order.
    pub fn key_at(&self, rank: usize) -> Option<&[u8]> {
        indexed!(self, |sec, idx| idx.key_at(sec, rank), None)
    }

    /// The key and extents at `rank`, borrowed from the mapping: the flags
    /// on the extents are how `db::Db` sees a tombstone without a probe.
    pub fn exts_at(&self, rank: usize) -> Option<(&[u8], Exts<'_>)> {
        indexed!(self, |sec, idx| idx.at(sec, rank), None)
    }

    /// Every value at `rank`, in append order: reads blocks, resolves
    /// nothing. With `seek` and the existing `key_at` this completes an
    /// ordered cursor, which is what `db::Db` merges segments with --
    /// advancing each source's rank instead of re-resolving every key in
    /// every source. A hash probe per key per source is what an ordered
    /// read must not pay, and it is the whole difference between a scan
    /// and a sequence of lookups.
    pub fn values_at<F: FnMut(&[u8])>(&self, rank: usize, mut f: F) -> crate::Result<u64> {
        // The reader by the piece through a call of its own, and not as
        // `indexed`'s second arm: this is inlined into the engine's scans
        // several times over, and with that arm written into it the walk
        // of the unsealed keys paid an instruction an entry in spills.
        let Some((sec, idx)) = self.flat() else {
            return self.values_at_pieces(rank, f).map_err(crate::Error::from);
        };
        // A record of one value first, each kind by its header, with none of
        // the parse of any other: the value in the record itself, or its run
        // in a block.
        #[cfg(not(target_family = "wasm"))]
        if let Some((recs, dir)) = idx.regions(sec) {
            if let Some((value, _)) = idx.one_value_in(recs, dir, rank) {
                f(value);
                return Ok(1);
            }
            if let Some(e) = idx.one_run_in(recs, dir, rank) {
                self.walked(rank, e)?;
                return Ok(self.with_extent(*e, |run| {
                    f(run);
                    Ok(1)
                })?);
            }
        }
        let read = idx.with_record_at(sec, rank, |exts, tail| {
            self.read_ranked(rank, exts, tail, &mut f)
        });
        match read {
            Some(read) => read,
            None => self.no_values(rank),
        }
    }

    /// Whether `e`, a run in a block the record at `rank` names, lies past
    /// the last run a lower rank of this reader handed this thread, which a
    /// writer's always does. So it is asked of every read by rank, whatever
    /// walk makes it and whatever the thread reads between: a scan reads
    /// through cursors and copies, a rank at a time or a few, and none of
    /// them knows what the last was handed. A rank read again, or one below
    /// it, begins anew.
    #[inline(always)]
    fn walked(&self, rank: usize, e: &Ext) -> Result<()> {
        let apart = self.last_walked(|last| {
            let again = rank <= last.rank.get();
            let mut runs = last.runs.get();
            let apart = runs.takes(e) || again;
            last.rank.set(rank);
            last.runs.set(runs);
            apart
        });
        if apart {
            Ok(())
        } else {
            Err(corrupt(SHARED_RUN))
        }
    }

    /// `f` of the place that says what this thread was last handed by a rank
    /// of this reader.
    #[inline(always)]
    fn last_walked<R>(&self, f: impl FnOnce(&WalkedPlace) -> R) -> R {
        WALKED.with(|at_hand| {
            let last = &at_hand[self.id.0 as usize % WALKED_AT_HAND];
            if last.id.get() != self.id.0 {
                self.walked_before(last);
            }
            f(last)
        })
    }

    /// The place `last`, which another reader has or none, given to this one:
    /// what it says is kept for when the thread comes back to that reader, and
    /// it says what was kept of this one. The kept place is the id's and is
    /// searched for nowhere, since a thread that reads or scans at random
    /// keys comes to another segment at almost every one. Two readers of one
    /// kept place forget each other, whose walks then begin anew.
    #[cold]
    #[inline(never)]
    fn walked_before(&self, last: &WalkedPlace) {
        let id = self.id.0;
        let other = LastWalk {
            id: last.id.get(),
            rank: last.rank.get(),
            runs: last.runs.get(),
        };
        let place = |id: u64| id as usize % WALKED_KEEPS;
        // A thread at its end keeps none.
        let kept = WALKED_BEFORE.try_with(|w| {
            let mut w = w.borrow_mut();
            if w.is_empty() {
                w.resize(WALKED_KEEPS, LastWalk::NONE);
            }
            w[place(other.id)] = other;
            w[place(id)]
        });
        let kept = kept.ok().filter(|was| was.id == id);
        let kept = kept.unwrap_or(LastWalk::NONE);
        last.id.set(id);
        last.rank.set(kept.rank);
        last.runs.set(kept.runs);
    }

    /// The values of a record `exts_at_full` answered, as `values_at` hands
    /// them out.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn values_of<F: FnMut(&[u8])>(
        &self,
        exts: &[Ext],
        tail: &[u8],
        mut f: F,
    ) -> Result<()> {
        for e in exts {
            self.with_run(*e, tail, |run| {
                crate::index::each_value(run, e, &mut |v| f(v)).map_err(corrupt)
            })?;
        }
        Ok(())
    }

    /// The record at `rank`, for a caller that asks first whether a delete
    /// stands in it, answered beside it, and then hands its values over: the
    /// value itself where the record is the common one
    /// (`FlatIndex::one_value_in`), in one compare, and any other's extents and
    /// tail, for `read_ranked`. `None` where it does not read.
    #[cfg(not(target_family = "wasm"))]
    #[inline(always)]
    pub(crate) fn read_once(&self, rank: usize) -> Option<(Values<'_>, bool)> {
        if let Some((sec, idx)) = self.flat() {
            let (recs, dir) = idx.regions(sec)?;
            if let Some((value, cuts)) = idx.one_value_in(recs, dir, rank) {
                return Some((Values::One(value), cuts));
            }
            return runs_once(idx, recs, dir, rank);
        }
        core::hint::cold_path();
        let (_, exts, tail) = self.exts_at_full(rank)?;
        let cuts = exts.iter().any(|e| e.is_tombstone());
        Some((Values::Runs(exts, tail), cuts))
    }

    /// `no_record` for a read, in its own error.
    #[cold]
    #[inline(never)]
    fn no_values(&self, rank: usize) -> crate::Result<u64> {
        self.no_record(rank).map_err(crate::Error::from)
    }

    /// `no_record` for a walk of the keys there are, which found none.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn unread_record(&self, rank: usize) -> std::io::Error {
        match self.no_record(rank) {
            Err(e) => e,
            Ok(_) => corrupt("a walk went past the last key"),
        }
    }

    /// What a read of `rank` answers where no record was read there: no
    /// values past the last key, and damage at a key's rank, which has a
    /// record in every section that is whole.
    #[cold]
    #[inline(never)]
    fn no_record(&self, rank: usize) -> Result<u64> {
        if rank < self.keys() {
            return Err(corrupt("a key's record does not read"));
        }
        Ok(0)
    }

    /// Whether a walk that found no key at `rank` is past the last one: damage
    /// at a key's rank (`no_record`), which is never the walk's end.
    #[cfg(not(target_family = "wasm"))]
    #[cold]
    #[inline(never)]
    pub(crate) fn ends_at(&self, rank: usize) -> Result<()> {
        self.no_record(rank).map(|_| ())
    }

    /// What a walk that handed over `seen` keys answers at `rank`, where no
    /// record was read (`no_record`).
    #[cold]
    #[inline(never)]
    fn walk_ends(&self, rank: usize, seen: usize) -> Result<usize> {
        self.no_record(rank).map(|_| seen)
    }

    /// `values_at` for a reader that does not hold its key section whole.
    #[cold]
    #[inline(never)]
    fn values_at_pieces<F: FnMut(&[u8])>(&self, rank: usize, mut f: F) -> Result<u64> {
        let Some((sec, idx)) = self.pieces() else {
            return Ok(0);
        };
        let read = idx.with_record_at(sec, rank, |exts, tail| -> Result<u64> {
            let mut n = 0u64;
            for e in exts {
                if !e.is_inline() {
                    self.walked(rank, e)?;
                }
                n += self.with_run(*e, tail, |run| {
                    crate::index::each_value(run, e, &mut |v| f(v)).map_err(corrupt)
                })?;
            }
            Ok(n)
        });
        read.unwrap_or_else(|| self.no_record(rank))
    }

    // ------------------------------------------------------------ planning --

    /// The byte ranges a read of `key` will touch in the source.
    ///
    /// A lookup is already a plan: it consults the key index and returns
    /// extents, and reads no data. An extent names a block, the block table
    /// names the block's bytes, and both sections are resident after `open` --
    /// so every byte a `read_all`, `count` or `scan` of this key will ask the
    /// source for is known before any of them runs. This hands that knowledge
    /// out, so a host that fetches lazily can fetch first, asynchronously,
    /// and the read then runs synchronously and cannot miss.
    ///
    /// **The granularity is what a read checks, not the extent.** Of a plain
    /// block with a checksum a chunk (`SegmentOptions::checksums`) that is the
    /// chunks of 4 KiB the run spans, and of any other the whole stored block,
    /// whose checksum and whose decoding want every byte of it.
    ///
    /// **What it does not cover, and until when.** The superblock probe, the
    /// key index and the block table are read at `open` (planned by
    /// `open_ranges`) and are resident from then on; this call names only the
    /// data reads that come after. That split is cheap today because the
    /// sections are small when key cardinality is bounded -- a term index
    /// over enumerable fields is ~100 keys of index over megabytes of
    /// postings. It stops being cheap the
    /// day the keys are unbounded -- a trigram or free-text index -- and the
    /// index would then need to be planned and fetched sparsely too. The
    /// ranges here are absolute file offsets with no assumption that the
    /// caller holds the rest of the file, so that day changes the host, not
    /// this ABI.
    ///
    /// Sorted, merged (overlapping and adjacent), absolute. Empty for a key
    /// that is not there: no extents, no bytes, and the read will answer zero
    /// values without touching the source.
    pub fn ranges_for(&self, key: &[u8]) -> crate::Result<Vec<(u64, u64)>> {
        let mut v = Vec::new();
        self.plan_key(key, &mut v)?;
        merge_ranges(&mut v);
        Ok(v)
    }

    /// One plan for a set of keys: the union of each key's ranges, deduped
    /// and merged. This is the form a range fetcher wants -- two keys in the
    /// same block cost one fetch, and adjacent blocks cost one request.
    pub fn ranges_for_many(&self, keys: &[&[u8]]) -> crate::Result<Vec<(u64, u64)>> {
        let mut v = Vec::new();
        for key in keys {
            self.plan_key(key, &mut v)?;
        }
        merge_ranges(&mut v);
        Ok(v)
    }

    fn plan_key(&self, key: &[u8], out: &mut Vec<(u64, u64)>) -> crate::Result<()> {
        self.with_key(key, &mut |exts, _| {
            self.plan_exts(exts, out)?;
            Ok(0)
        })?;
        Ok(())
    }

    /// The data ranges these extents reach: every block a non-inline one
    /// names, as the chunks its run spans where the block carries a checksum a
    /// chunk, and else the whole stored block (`chunk_span`). For a caller that already holds a
    /// key's extents -- a dictionary range walk -- and wants its values next.
    pub fn ranges_for_exts(&self, exts: &[Ext]) -> crate::Result<Vec<(u64, u64)>> {
        let mut v = Vec::new();
        self.plan_exts(exts, &mut v)?;
        merge_ranges(&mut v);
        Ok(v)
    }

    fn plan_exts(&self, exts: &[Ext], out: &mut Vec<(u64, u64)>) -> Result<()> {
        for e in exts {
            // An inline run is in the index, which is resident after open:
            // it costs the plan nothing and fetches nothing. A run of no
            // bytes is planned as the read makes it (`with_extent`): the
            // chunk or the block its offset lies in, where a key beside it
            // wrote one, and nothing where it names a block never written
            // (`no_block`), whose span is empty and falls out of the plan.
            if e.is_inline() {
                continue;
            }
            let loc = self.loc_of(e.block)?;
            self.apart(e.block, &loc)?;
            let (a, b) = chunk_span(&loc, e);
            // An empty span is dropped from the plan (`merge_ranges`), so
            // the place of a block never written is no matter.
            let (at, n) = (block_at(&loc, a), b - a);
            if n != 0
                && at
                    .checked_add(n as u64)
                    .is_none_or(|end| end > self.src.len())
            {
                return Err(short(at, n, self.src.len()));
            }
            out.push((at, n as u64));
        }
        Ok(())
    }

    // ------------------------------------------------------------ blocks --

    fn loc_of(&self, id: u32) -> Result<BlockLoc> {
        // Checked against the table on every access rather than validated once
        // at open: validating eagerly is the O(key count) open this format
        // exists to remove, and `Reader::loc_of` carries the same note for the
        // same reason -- a `scan` that indexed the block table with a number
        // straight out of a damaged file panicked the calling process.
        let found = match self.blk_sec() {
            Ok(sec) => self.blocks.get(sec, id as usize),
            Err(_) => {
                core::hint::cold_path();
                self.blk_pieces()
                    .and_then(|sec| self.blocks.get(sec, id as usize))
            }
        };
        match found {
            Some(loc) => Ok(loc),
            None => self.no_block(id),
        }
    }

    /// What the table answers for a block it does not hold. The block one
    /// past its last is the one a writer was filling when it finished and
    /// never wrote, having put nothing in it, and a key with no values that
    /// the writer placed in a block and not inline (`set_inline_max(0)`)
    /// names it, at no offset and of no length: it reads as a block of no
    /// bytes, so that such a run is read as every run is and hands out
    /// nothing, and a run of bytes that names it runs past its block and is
    /// refused there. Any other is a number the file does not back. Out of
    /// line and cold: the answer was first given where each read looks its
    /// block up, in an arm beside the lookup, and cost every read and every
    /// key of a scan two instructions (`sh scripts/cost.sh 5a5fa103 read_z
    /// scan` at `2324c5c2`).
    #[cold]
    #[inline(never)]
    fn no_block(&self, id: u32) -> Result<BlockLoc> {
        if id as usize == self.blocks.len() {
            return Ok(BlockLoc {
                off: 0,
                stored: 0,
                uncompressed: 0,
                cap: 0,
                chunked: false,
                crc: block::crc32(&[]),
                chunk_crc: false,
            });
        }
        Err(corrupt(&format!(
            "an extent names block {id} but the table has {}",
            self.blocks.len()
        )))
    }

    /// Has chunk `j` of block `i` already been checksummed by this reader?
    ///
    /// Asking and recording are separate on purpose, and the order is the
    /// point: a chunk is marked only *after* its checksum matched. The first
    /// version test-and-set before comparing, so one failed verification
    /// poisoned the bitmap and the very next read of the same block served
    /// the corrupt bytes as already-verified -- an error that reported once
    /// and then stopped. `tests/blob.rs` holds the order.
    fn is_verified(&self, i: u32, j: usize) -> bool {
        let slot = i as usize * block::MAX_CHUNK_CRCS + j;
        let (w, bit) = (slot / 64, 1u64 << (slot % 64));
        // Out of room means never remembered: check every time rather than skip.
        self.verified
            .get(w)
            .is_some_and(|cell| cell.load(AtomicOrdering::Relaxed) & bit != 0)
    }

    fn set_verified(&self, i: u32, j: usize) {
        let slot = i as usize * block::MAX_CHUNK_CRCS + j;
        let (w, bit) = (slot / 64, 1u64 << (slot % 64));
        if let Some(cell) = self.verified.get(w) {
            cell.fetch_or(bit, AtomicOrdering::Relaxed);
        }
    }

    /// The span of a block the thread's decompression buffer holds, when
    /// it is this reader's.
    fn dec_at(&self) -> Option<(u32, usize, usize)> {
        match SCRATCH.try_with(|s| s.dec_at.get()) {
            Ok(Some((id, b, lo, hi))) if id == self.id.0 => Some((b, lo, hi)),
            _ => None,
        }
    }

    fn set_dec_at(&self, at: Option<(u32, usize, usize)>) {
        let _ = SCRATCH.try_with(|s| s.dec_at.set(at.map(|(b, lo, hi)| (self.id.0, b, lo, hi))));
    }

    /// Verify only the chunks `lo..hi` of a block actually touches.
    ///
    /// Whole-block verification is the fallback, never skipping: a block with
    /// no per-chunk checksums, a table too short to hold the row, or a range
    /// outside the block all fall back to hashing the block.
    /// `FRESH` is of bytes a source with none to lend was just read for
    /// (`fetch`), which are checked whatever was verified before: what a
    /// source answers twice need not be the same bytes.
    fn verify<const FRESH: bool>(
        &self,
        id: u32,
        loc: BlockLoc,
        raw: &[u8],
        base: usize,
        lo: usize,
        hi: usize,
    ) -> Result<()> {
        // `raw` holds the block's bytes from `base` on: the whole block when
        // `base` is zero and `raw` is `stored` long, else the chunks a
        // partial read fetched. `lo..hi` are block offsets.
        if !self.opts.verify_checksums {
            return Ok(());
        }
        let whole = |this: &Self| -> Result<()> {
            // A run of no bytes -- a key with no values the writer put in a
            // block, as it does with nothing inline -- asks for no chunk and
            // hands out nothing, so nothing of the block is fetched for it
            // to check, and its block may be one the table does not hold
            // (`no_block`).
            if lo == hi {
                return this.apart(id, &loc);
            }
            // Only a plain block is verified as chunked by its entry, and a
            // plain block is not chunked: its decoded length is damaged to
            // its stored one, and what the checksum below covers is the
            // compressed bytes.
            if loc.chunked {
                return Err(corrupt("a block's table entry is not as it was written"));
            }
            if base != 0 || raw.len() != loc.stored as usize {
                return Err(corrupt("a partial block read needs per-chunk checksums"));
            }
            if !FRESH && this.is_verified(id, 0) {
                return Ok(());
            }
            this.apart(id, &loc)?;
            if block::crc32(raw) != loc.crc {
                return Err(corrupt("block checksum mismatch"));
            }
            // The checksum covers the stored bytes, and it is the entry that
            // says they are the values and not a stream of them.
            if !this.entry_sum(id) {
                return Err(corrupt("a block's table entry is not as it was written"));
            }
            this.set_verified(id, 0);
            Ok(())
        };
        if !loc.chunk_crc || hi > base + raw.len() || lo < base || lo >= hi {
            return whole(self);
        }
        let sec = self.blk_sec().ok();
        let by_piece = match sec {
            Some(_) => None,
            None => {
                core::hint::cold_path();
                self.blk_pieces()
            }
        };
        if sec.is_none() && by_piece.is_none() {
            return whole(self);
        }
        for j in (lo / block::CHUNK)..=((hi - 1) / block::CHUNK) {
            let a = j * block::CHUNK;
            let b = ((j + 1) * block::CHUNK).min(base + raw.len());
            let stored = match sec {
                Some(sec) => self.blocks.chunk_crc(sec, id as usize, j),
                None => by_piece.and_then(|sec| self.blocks.chunk_crc(sec, id as usize, j)),
            };
            let (Some(want), true) = (stored, a < b && a >= base) else {
                return whole(self);
            };
            if !FRESH && self.is_verified(id, j) {
                continue;
            }
            self.apart(id, &loc)?;
            if block::crc32(&raw[a - base..b - base]) != want {
                return Err(corrupt("block checksum mismatch"));
            }
            self.set_verified(id, j);
        }
        Ok(())
    }

    /// `with_extent`, for an extent that may be inline: then the run is a
    /// slice of the record's tail and no block is touched.
    fn with_run<R>(&self, e: Ext, tail: &[u8], f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
        if e.is_inline() {
            let a = e.off as usize;
            let b = a
                .checked_add(e.len as usize)
                .filter(|&b| b <= tail.len())
                .ok_or_else(|| corrupt("inline run runs past its record"))?;
            return f(&tail[a..b]);
        }
        self.with_extent(e, f)
    }

    /// Hand `f` the bytes of one extent, however the block is stored.
    ///
    /// Three arms, matching `Reader::read_all`: a plain block is handed out
    /// where it lies, a chunked block has only the chunks the extent covers
    /// decompressed, and a block compressed as one stream is decompressed
    /// whole into scratch. The buffers are taken out of their `Cell`s and put
    /// back, so a callback that re-enters gets a fresh buffer instead of a
    /// panic.
    fn with_extent<R>(&self, e: Ext, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
        if e.is_inline() {
            return Err(corrupt("inline run read without its record"));
        }
        let loc = self.loc_of(e.block)?;
        let (a, b) = (
            e.off as usize,
            (e.off as usize).saturating_add(e.len as usize),
        );
        // What is fetched: the chunks the run spans when the block is plain
        // and carries per-chunk checksums, else the block. The plan in
        // `plan_exts` names the same bytes, which is what keeps a plan
        // exactly what the read after it touches, where the thread does not
        // hold them already (`fetch`).
        let (c0, c1) = chunk_span(&loc, &e);
        let mut fetched = None;
        let out = (|| -> Result<R> {
            let raw = match self.src.slice_at(block_at(&loc, c0), c1 - c0) {
                Some(raw) => raw,
                None => self.fetch(&e, loc, c0..c1, &mut fetched)?,
            };
            if loc.is_plain() {
                if a < c0 || b > c0 + raw.len() {
                    return Err(corrupt("extent runs past its block"));
                }
                self.verify::<false>(e.block, loc, raw, c0, a, b)?;
                return f(&raw[a - c0..b - c0]);
            }
            let un = loc.uncompressed as usize;
            // The decode buffer is sized by the table's uncompressed length,
            // held to what the stored bytes can decode to, and to the
            // entry's checksum, before it sizes anything.
            if b > un || un > raw.len().saturating_mul(block::LZ4_MAX_RATIO) {
                return Err(corrupt("extent runs past its block"));
            }
            let mut dec = SCRATCH.try_with(|s| s.dec.take()).unwrap_or_default();
            // What the buffer holds when the callback is called: what it
            // is put back under, and where its bytes begin. Kept here, since
            // a thread at its end keeps nothing (`set_dec_at`).
            let mut held = None;
            let r = (|| -> Result<R> {
                // Reuse when this extent falls inside the span the buffer
                // already holds for this block: the chunks a decode says it
                // decoded, at the block's own chunk size, which is the
                // directory's and not this reader's; or the block whole. A
                // read inside another's callback has a buffer of its own,
                // which is shorter than the block until it has decoded one.
                held = self.dec_at().filter(|&(blk, l, h)| {
                    blk == e.block && l <= a && b <= h && dec.len() >= h - l
                });
                let from = if let Some((_, from, _)) = held {
                    from
                } else {
                    // One stream is decoded whole for whatever part of it a
                    // read wants, so a writer makes one of no block longer
                    // than a chunk.
                    if !loc.chunked && un > self.chunk {
                        return Err(corrupt("a block of one stream is longer than a chunk"));
                    }
                    self.trim_for(&mut dec);
                    self.entry_holds(e.block, loc)?;
                    // The chunks the run spans, and not the block: its length
                    // is its row's word, and up to 255 times what is stored.
                    let n = if loc.chunked {
                        let from = a / self.chunk * self.chunk;
                        // A block may end within a chunk of the most a
                        // 32-bit host counts.
                        (b.max(1).checked_next_multiple_of(self.chunk))
                            .map_or(un, |to| to.min(un))
                            .saturating_sub(from)
                    } else {
                        un
                    };
                    if dec.len() < n {
                        crate::bytes::fill(&mut dec, n)?;
                    }
                    self.set_dec_at(None);
                    let (lo, hi) = if loc.chunked {
                        self.decodes.fetch_add(1, AtomicOrdering::Relaxed);
                        block::read_chunked_range(
                            raw,
                            self.chunk,
                            un,
                            a,
                            b,
                            &mut dec[..n],
                            self.opts.verify_checksums,
                        )?
                    } else {
                        self.verify::<false>(e.block, loc, raw, 0, 0, raw.len())?;
                        self.decodes.fetch_add(1, AtomicOrdering::Relaxed);
                        block::decompress_into(raw, &mut dec, un)?;
                        (0, un)
                    };
                    held = Some((e.block, lo, hi));
                    lo
                };
                f(&dec[a - from..b - from])
            })();
            if b - a > SCRATCH_KEEPS {
                (dec, held) = (Vec::new(), None);
            }
            let _ = SCRATCH.try_with(|s| s.dec.set(dec));
            self.set_dec_at(held);
            r
        })();
        if let Some(fetched) = fetched {
            fetched.give_back(b - a, out.is_err());
        }
        out
    }

    /// The bytes `span` of a block, of a source that lends none: out of the
    /// thread's buffer where the last fetch holds them, else read into it,
    /// and held there to the block's checksums. A chunk of a compressed
    /// block is held to its own where it is decoded. The buffer is left in
    /// `lent`, for the caller to put back once it is done with the bytes.
    /// Out of line, since a reader over a mapping never comes here.
    #[cold]
    #[inline(never)]
    fn fetch<'b>(
        &self,
        e: &Ext,
        loc: BlockLoc,
        span: std::ops::Range<usize>,
        lent: &'b mut Option<Fetched>,
    ) -> Result<&'b [u8]> {
        let id = e.block;
        let (at, n) = (block_at(&loc, span.start), span.len());
        let scratch = SCRATCH.try_with(|s| {
            s.trim(|id| id == self.id.0);
            s.raw.take()
        });
        let held = lent.insert(scratch.unwrap_or_default());
        let skip = held
            .of
            .filter(|&(id, from)| id == self.id.0 && from <= at)
            .and_then(|(_, from)| usize::try_from(at - from).ok())
            .filter(|&skip| skip.checked_add(n).is_some_and(|end| end <= held.buf.len()));
        if let Some(skip) = skip {
            return Ok(&held.buf[skip..skip + n]);
        }
        // Nothing is said of the buffer while a read that can fail fills it.
        held.of = None;
        crate::bytes::copy_out(&self.src, at, n, &mut held.buf)?;
        // A run of no bytes of a plain block hands out none and asks nothing
        // of the block's sums (`verify`), whichever the source: what was read
        // for it is nobody's.
        if e.len == 0 && loc.is_plain() {
            return Ok(&held.buf);
        }
        if !loc.chunked {
            self.verify::<true>(id, loc, &held.buf, span.start, span.start, span.end)?;
        }
        held.of = Some((self.id.0, at));
        Ok(&held.buf)
    }

    /// What the thread holds past `SCRATCH_KEEPS` of another reader's blocks
    /// given back, `dec` among it: the buffer a decode took and is about to
    /// write over. Out of line and where a block is decoded, since a walk
    /// that decodes nothing has this inlined into its loop. Nothing where the
    /// thread's buffers are gone, a read made as it ends.
    #[cold]
    #[inline(never)]
    fn trim_for(&self, dec: &mut Vec<u8>) {
        let _ = SCRATCH.try_with(|s| {
            s.dec.set(std::mem::take(dec));
            s.trim(|id| id == self.id.0);
            *dec = s.dec.take();
        });
    }

    /// Whether a block that is not plain is as its table entry says: the
    /// entry held to the checksum taken over it (`flatindex::encode_blocks`),
    /// before the entry's lengths and flags say how the stored bytes are
    /// read. The block's own checksums cover those bytes and not what they
    /// decode to. Asked where a block is decoded and not where a decode is
    /// used again.
    #[cold]
    #[inline(never)]
    fn entry_holds(&self, id: u32, loc: BlockLoc) -> Result<()> {
        self.apart(id, &loc)?;
        if !self.opts.verify_checksums {
            return Ok(());
        }
        // Checksums a chunk are a plain block's, whose two lengths are one.
        if self.entry_sum(id) && !loc.chunk_crc {
            return Ok(());
        }
        Err(corrupt("a block's table entry is not as it was written"))
    }

    /// `MappedBlocks::entry_holds` of block `id`, however the table is held.
    #[cold]
    #[inline(never)]
    fn entry_sum(&self, id: u32) -> bool {
        match self.blk_sec() {
            Ok(sec) => self.blocks.entry_holds(sec, id as usize),
            Err(_) => self
                .blk_pieces()
                .is_some_and(|sec| self.blocks.entry_holds(sec, id as usize)),
        }
    }

    // ------------------------------------------------------------ the API --

    /// What `f` answers over a key's extents and its record's tail, `None`
    /// for a key that is not there, and damage where the key's record does
    /// not read. One function for the calls no store's read path makes, and
    /// not one a caller, whose copies of the probe the browser's module
    /// would carry.
    fn with_key(&self, key: &[u8], f: &mut OverExts<'_>) -> crate::Result<Option<u64>> {
        indexed!(
            self,
            |sec, idx| idx.with_lookup_or(sec, key, idx.key_hash().hash(key), f, || {
                Some(unread_record())
            }),
            None
        )
        .transpose()
    }

    /// Visit every value of a key, in append order. Returns how many.
    ///
    /// The answer is the number of values, and not of their bytes.
    pub fn read_all<F: FnMut(&[u8])>(&self, key: &[u8], f: F) -> crate::Result<u64> {
        indexed!(
            self,
            |sec, idx| {
                let read = |exts: &[Ext], tail: &[u8]| self.read_exts(exts, tail, f);
                idx.with_lookup_or(sec, key, idx.key_hash().hash(key), read, || {
                    Some(unread_record())
                })
            },
            None
        )
        .unwrap_or(Ok(0))
    }

    /// `read_all` for a key whose index hash (`Blob::key_hash`) the
    /// caller has taken: a point read over a partition and its pieces
    /// hashes the key once for all of them.
    pub fn read_all_hashed<F: FnMut(&[u8])>(
        &self,
        key: &[u8],
        h: flatindex::IndexHash,
        f: F,
    ) -> crate::Result<u64> {
        let Some((sec, idx)) = self.flat() else {
            return self.read_all(key, f);
        };
        let read = |exts: &[Ext], tail: &[u8]| self.read_exts(exts, tail, f);
        idx.with_lookup_or(sec, key, h, read, || Some(unread_record()))
            .unwrap_or(Ok(0))
    }

    /// `read_all_hashed` with the common record read where it lies
    /// (`FlatIndex::read_fixed_hashed`), and every
    /// other record as `read_all_hashed` reads it, out of line: with the
    /// general read's frame beside it, the common read saved and restored
    /// six registers it never used.
    #[inline]
    pub fn read_all_fixed_hashed<F: FnMut(&[u8])>(
        &self,
        key: &[u8],
        h: flatindex::IndexHash,
        f: &mut F,
    ) -> crate::Result<u64> {
        if let Some((sec, idx)) = self.flat() {
            if let Some(n) = idx.read_fixed_hashed(sec, key, h, f) {
                return Ok(n);
            }
        }
        self.read_all_hashed_apart(key, h, f)
            .map_err(crate::Error::from)
    }

    /// A key's record where it is the common one
    /// (`FlatIndex::find_fixed_hashed`): `Some(None)` for a key this
    /// segment does not hold, `None` for a record of another shape and
    /// for a reader with no whole index. The engine's layered read is its
    /// caller, which the wasm reader does not carry.
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    pub(crate) fn find_fixed_hashed(
        &self,
        key: &[u8],
        h: flatindex::IndexHash,
    ) -> Option<Option<crate::flatindex::CompactFixed<'_>>> {
        let (sec, idx) = self.flat()?;
        idx.find_fixed_hashed(sec, key, h)
    }

    /// `read_all_hashed`, never inlined (`read_all_fixed_hashed`).
    #[cold]
    #[inline(never)]
    fn read_all_hashed_apart<F: FnMut(&[u8])>(
        &self,
        key: &[u8],
        h: flatindex::IndexHash,
        f: &mut F,
    ) -> Result<u64> {
        self.read_all_hashed(key, h, f)
            .map_err(std::io::Error::from)
    }

    /// How the key index hashes a key (`flatindex::KeyHash`): what gives
    /// `read_all_hashed` and `count_hashed` their word, under this file's seed. `None` for a file
    /// with no key index.
    ///
    /// ```no_run
    /// fn twice<B: supdb::Bytes>(b: &supdb::Blob<B>, key: &[u8]) -> supdb::Result<u64> {
    ///     let Some(kh) = b.key_hash() else {
    ///         return b.count(key);
    ///     };
    ///     let h = kh.hash(key);
    ///     Ok(b.count_hashed(key, h)? + b.read_all_hashed(key, h, |_| {})?)
    /// }
    /// ```
    ///
    /// A number is no such word, and the hash of a file from before seeds is
    /// one in no other file:
    ///
    /// ```compile_fail
    /// fn bare<B: supdb::Bytes>(b: &supdb::Blob<B>, key: &[u8]) -> supdb::Result<u64> {
    ///     b.count_hashed(key, supdb::flatindex::key_hash(key))
    /// }
    /// ```
    #[inline]
    pub fn key_hash(&self) -> Option<flatindex::KeyHash> {
        indexed!(self, |_sec, idx| Some(idx.key_hash()), None)
    }

    /// Whether a key whose index hash the caller has taken is deleted here:
    /// `None` for a key this segment does not hold, and `Some(true)` where a
    /// record or a slot that may be the key's does not read: the read of its
    /// values answers that as damage, before an older value it may have deleted
    /// is handed over.
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    pub(crate) fn tomb_hashed(&self, key: &[u8], h: flatindex::IndexHash) -> Option<bool> {
        let tomb = |exts: &[Ext], _: &[u8]| exts.iter().any(|e| e.is_tombstone());
        indexed!(
            self,
            |sec, idx| idx.with_lookup_or(sec, key, h, tomb, || Some(true)),
            None
        )
    }

    /// The key index's slot table as an address and a mask
    /// (`FlatIndex::slot_table`), for a reader that asks for slots' lines
    /// at every read and would otherwise find the section each time.
    #[cfg(not(target_family = "wasm"))]
    pub fn slot_table(&self) -> Option<(usize, usize)> {
        let (sec, idx) = self.flat()?;
        idx.slot_table(sec)
    }

    /// The address of the first hash slot a lookup of index hash `h`
    /// reads, as `prefetch_slot` finds it, for a test of a cached one.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn slot_addr(&self, h: u64) -> Option<usize> {
        let (sec, idx) = self.flat()?;
        Some(sec.as_ptr() as usize + idx.slot_pos(sec.len(), h)?)
    }

    /// A hint to fetch the line of the first hash slot a lookup of index
    /// hash `h` reads; nothing is read.
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    pub fn prefetch_slot(&self, h: u64) {
        if let Some((sec, idx)) = self.flat() {
            if let Some(at) = idx.slot_pos(sec.len(), h) {
                crate::db::prefetch_lines(sec[at..].as_ptr(), 8);
            }
        }
    }

    /// Every value in `exts`, in order -- the extents and tail a
    /// `lookup_full` or `exts_at_full` returned, handed back so a caller that
    /// has already resolved a key and looked at its flags does not resolve it
    /// again. Returns how many.
    pub fn read_exts<F: FnMut(&[u8])>(
        &self,
        exts: &[Ext],
        tail: &[u8],
        mut f: F,
    ) -> crate::Result<u64> {
        let mut n = 0u64;
        for e in exts {
            n += self.with_run(*e, tail, |run| {
                crate::index::each_value(run, e, &mut |v| f(v)).map_err(corrupt)
            })?;
        }
        Ok(n)
    }

    /// `read_exts` for a caller whose records' values are mostly inline
    /// and whose own loop is the hot one: the read of a run that lies in a
    /// block is a call out of line, so the caller's loop holds the inline
    /// run's few instructions and none of a block's fetch, checks and
    /// decode. The compact form's walk reads a record's values this way:
    /// with the block's reader written into it, that reader's growth -- a
    /// second way to fetch a block, for a source that lends by the piece
    /// -- took a register from the walk's loop over a partition whose
    /// values are all inline, four instructions an entry of a plain
    /// store's scan through its form.
    pub fn read_exts_inline<F: FnMut(&[u8])>(
        &self,
        exts: &[Ext],
        tail: &[u8],
        mut f: F,
    ) -> crate::Result<u64> {
        let mut n = 0u64;
        for e in exts {
            n += if e.is_inline() {
                let a = e.off as usize;
                let b = a
                    .checked_add(e.len as usize)
                    .filter(|&b| b <= tail.len())
                    .ok_or_else(|| corrupt("inline run runs past its record"))?;
                crate::index::each_value(&tail[a..b], e, &mut |v| f(v)).map_err(corrupt)?
            } else {
                self.read_block_run(e, &mut f)?
            };
        }
        Ok(n)
    }

    /// The values of one run that lies in a block (`read_exts_inline`).
    #[inline(never)]
    fn read_block_run<F: FnMut(&[u8])>(&self, e: &Ext, f: &mut F) -> Result<u64> {
        self.with_extent(*e, |run| {
            // A run of one value of its own width is that value, handed over
            // without the divides that cut a run of several.
            if e.count & !Ext::TOMBSTONE == Ext::FIXED | 1 && !run.is_empty() {
                f(run);
                return Ok(1);
            }
            crate::index::each_value(run, e, &mut |v| f(v)).map_err(corrupt)
        })
    }

    /// `read_exts_inline` of the record at `rank`, each run in a block held to
    /// lie past the last one (`walked`): what `values_at` reads, for a caller
    /// that has the record from `exts_at_full` already.
    #[inline(always)]
    pub(crate) fn read_ranked<F: FnMut(&[u8])>(
        &self,
        rank: usize,
        exts: &[Ext],
        tail: &[u8],
        mut f: F,
    ) -> crate::Result<u64> {
        let mut n = 0u64;
        for e in exts {
            n += if e.is_inline() {
                self.with_run(*e, tail, |run| {
                    crate::index::each_value(run, e, &mut |v| f(v)).map_err(corrupt)
                })?
            } else {
                self.walked(rank, e)?;
                self.read_block_run(e, &mut f)?
            };
        }
        Ok(n)
    }

    /// Every value of `key`, in append order, appended to `out` back to back
    /// with no framing between them. Returns how many. One buffer for the
    /// whole key rather than one view per record, which is what a caller
    /// holding a common trigram's hundreds of thousands of postings wants
    /// across a boundary that charges per allocation: fixed-width values come
    /// back as one array.
    pub fn read_concat(&self, key: &[u8], out: &mut Vec<u8>) -> crate::Result<u64> {
        self.read_all(key, |v| out.extend_from_slice(v))
    }

    /// How many values two keys' ascending fixed-width runs have in common:
    /// a two-pointer walk over the runs where they lie, comparing `width`
    /// bytes at a time and copying nothing: the kernel an earlier comparison
    /// found missing. That walk is for lists of fixed runs of `width` that
    /// ascend as bytes, as postings do -- integers in big-endian order --
    /// over a source that lends its bytes. Any other lists are decoded, and
    /// sorted where they do not ascend, so the answer is right either way and
    /// only the speed differs: of a value a list holds several times, as many
    /// are in common as the list with the fewer holds.
    pub fn intersect_fixed(&self, a: &[u8], b: &[u8], width: usize) -> crate::Result<u64> {
        let both = self.with_key(a, &mut |ea, ta| {
            let n = self.with_key(b, &mut |eb, tb| {
                self.intersect_exts((ea, ta), (eb, tb), width)
            })?;
            Ok(n.unwrap_or(0))
        })?;
        Ok(both.unwrap_or(0))
    }

    /// `intersect_fixed` over the two keys' extents and tails.
    fn intersect_exts(
        &self,
        (ea, ta): (&[Ext], &[u8]),
        (eb, tb): (&[Ext], &[u8]),
        width: usize,
    ) -> crate::Result<u64> {
        let (ra, rb) = match (
            width,
            self.fixed_runs(ea, ta, width)?,
            self.fixed_runs(eb, tb, width)?,
        ) {
            (w, Some(ra), Some(rb)) if w > 0 && ascend(&ra, w) && ascend(&rb, w) => (ra, rb),
            _ => {
                let (mut va, mut vb) = (Vec::new(), Vec::new());
                self.read_exts(ea, ta, |v| va.push(v.to_vec()))?;
                self.read_exts(eb, tb, |v| vb.push(v.to_vec()))?;
                va.sort_unstable();
                vb.sort_unstable();
                let (mut i, mut j, mut n) = (0, 0, 0u64);
                while i < va.len() && j < vb.len() {
                    match va[i].cmp(&vb[j]) {
                        std::cmp::Ordering::Equal => {
                            n += 1;
                            i += 1;
                            j += 1;
                        }
                        std::cmp::Ordering::Less => i += 1,
                        std::cmp::Ordering::Greater => j += 1,
                    }
                }
                return Ok(n);
            }
        };
        // Each key's runs as one stream of `width`-byte values, and a
        // two-pointer walk over the two streams. `chunks_exact` carries no
        // per-step bounds check, which a byte-offset cursor did, and on the
        // Zipf head's lists that check was the whole difference between this
        // and a merge over decoded integers.
        let mut ia = ra.iter().flat_map(|r| r.chunks_exact(width)).peekable();
        let mut ib = rb.iter().flat_map(|r| r.chunks_exact(width)).peekable();
        let mut n = 0u64;
        // Four- and eight-byte values compare as big-endian integers, which
        // orders exactly as the bytes do and costs one instruction where a
        // slice comparison costs a call.
        let cmp = |x: &[u8], y: &[u8]| -> std::cmp::Ordering {
            match width {
                4 => u32::from_be_bytes(x.try_into().unwrap())
                    .cmp(&u32::from_be_bytes(y.try_into().unwrap())),
                8 => u64::from_be_bytes(x.try_into().unwrap())
                    .cmp(&u64::from_be_bytes(y.try_into().unwrap())),
                _ => x.cmp(y),
            }
        };
        while let (Some(x), Some(y)) = (ia.peek(), ib.peek()) {
            match cmp(x, y) {
                std::cmp::Ordering::Equal => {
                    n += 1;
                    ia.next();
                    ib.next();
                }
                std::cmp::Ordering::Less => {
                    ia.next();
                }
                std::cmp::Ordering::Greater => {
                    ib.next();
                }
            }
        }
        Ok(n)
    }

    /// Every run of a key as a lent slice, when every extent is a fixed run
    /// of `width` and the source lends; `None` otherwise.
    fn fixed_runs<'a>(
        &'a self,
        exts: &[Ext],
        tail: &'a [u8],
        width: usize,
    ) -> Result<Option<Vec<&'a [u8]>>> {
        let mut v = Vec::with_capacity(exts.len());
        for e in exts {
            if e.fixed_width() != Some(width) {
                return Ok(None);
            }
            match self.run_slice(e, tail)? {
                Some(r) => v.push(r),
                None => return Ok(None),
            }
        }
        Ok(Some(v))
    }

    /// A run's bytes where they lie, for a source that lends: the record's
    /// tail for an inline run, a verified slice of a plain block otherwise.
    /// `None` when the block is compressed or the source cannot lend, and
    /// the caller must read through `with_run` instead.
    fn run_slice<'a>(&'a self, e: &Ext, tail: &'a [u8]) -> Result<Option<&'a [u8]>> {
        if e.is_inline() {
            let a = e.off as usize;
            let b = a
                .checked_add(e.len as usize)
                .filter(|&b| b <= tail.len())
                .ok_or_else(|| corrupt("inline run runs past its record"))?;
            return Ok(Some(&tail[a..b]));
        }
        let loc = self.loc_of(e.block)?;
        if !loc.is_plain() {
            return Ok(None);
        }
        let Some(raw) = self.src.slice_at(loc.off, loc.stored as usize) else {
            return Ok(None);
        };
        let (a, b) = (
            e.off as usize,
            (e.off as usize).saturating_add(e.len as usize),
        );
        if b > raw.len() {
            return Err(corrupt("extent runs past its block"));
        }
        self.verify::<false>(e.block, loc, raw, 0, a, b)?;
        Ok(Some(&raw[a..b]))
    }

    /// How many values a key has. O(extents): every extent carries its
    /// record count (`Ext::count`), so nothing in a block is touched.
    ///
    /// It was not always so. The walk this used to be measured at
    /// 2,493 ns against 2,516 to read every value: skipping a payload
    /// does not skip the cache lines it sits in. The count moved into the
    /// extent record with format v5, for four bytes an extent.
    pub fn count(&self, key: &[u8]) -> crate::Result<u64> {
        let n = self.with_key(key, &mut |exts, _| Ok(values_in(exts)))?;
        Ok(n.unwrap_or(0))
    }

    /// `count` for a key whose index hash (`Blob::key_hash`) the
    /// caller has taken.
    pub fn count_hashed(&self, key: &[u8], h: flatindex::IndexHash) -> crate::Result<u64> {
        let Some((sec, idx)) = self.flat() else {
            return self.count(key);
        };
        let count = |exts: &[Ext], _: &[u8]| Ok(values_in(exts));
        idx.with_lookup_or(sec, key, h, count, || Some(unread_record()))
            .unwrap_or(Ok(0))
    }

    /// The newest value of a key, into `out`, by its index hash: `Some(true)`
    /// where the key has one, `Some(false)` where a tombstone is the newest
    /// thing it has, `None` for a key that is not there. One value is read
    /// and no other, whatever the key holds.
    #[cfg(not(target_family = "wasm"))]
    #[inline(never)]
    pub(crate) fn newest_hashed(
        &self,
        key: &[u8],
        h: flatindex::IndexHash,
        out: &mut Vec<u8>,
    ) -> crate::Result<Option<bool>> {
        // The common record's where it lies, whose run holds a value.
        if let Some(found) = self.find_fixed_hashed(key, h) {
            return Ok(found.map(|c| {
                out.clear();
                out.extend_from_slice(&c.run[c.run.len() - c.run.len() / c.records..]);
                true
            }));
        }
        let newest = |exts: &[Ext], tail: &[u8]| -> crate::Result<Option<bool>> {
            for e in exts.iter().rev() {
                if let Some(one) = e.newest().map_err(corrupt)? {
                    let n = self.read_exts(&[one], tail, |v| {
                        out.clear();
                        out.extend_from_slice(v);
                    })?;
                    if n != 1 {
                        return Err(corrupt("a run's newest value is not where it says").into());
                    }
                    return Ok(Some(true));
                }
                if e.is_tombstone() {
                    return Ok(Some(false));
                }
            }
            Ok(None)
        };
        indexed!(
            self,
            |sec, idx| idx.with_lookup_or(sec, key, h, newest, || Some(unread_record())),
            None
        )
        .unwrap_or(Ok(None))
    }

    /// Stored bytes under a key: value payload *plus* the varint length
    /// prefix in front of each value of a prefixed run. A fixed run
    /// (format v6, every value one width) has no prefixes, so for it this is
    /// the payload alone.
    ///
    /// This one is genuinely O(extents) -- `Ext::len` is the byte length of
    /// the run, so the sum touches no block at all, not even to fault a page
    /// in. It is the shape a count is asked to have, on the quantity the
    /// format happens to record. For "is using the index cheaper than
    /// scanning the day", this is the better input anyway: it is how much
    /// work a `read_all` would be.
    ///
    /// It is not the sum of the value lengths. Each value costs its varint
    /// prefix too, and conflating the two is how `value_bytes` was wrong in
    /// the first version of this file -- one value of three bytes measured
    /// four. `tests/blob.rs` caught it.
    ///
    /// Zero for a key that is not there, and for one whose record does not
    /// read, which `count` and `read_all` answer as damage.
    pub fn stored_bytes(&self, key: &[u8]) -> u64 {
        self.lookup(key)
            .map(|exts| exts.iter().map(|e| e.len as u64).sum())
            .unwrap_or(0)
    }

    /// The count in O(extents), for a key whose values are all `width` bytes.
    ///
    /// `None` when the extents are not those of values of that width
    /// (`fixed_count`). A count answered is the count `count` answers; that
    /// every value is `width` bytes is checked and not proved, since a run
    /// of mixed widths can have the length and the last offset of a fixed
    /// one with as many values.
    pub fn count_fixed(&self, key: &[u8], width: u32) -> Option<u64> {
        let stride = width as u64 + varint_len(width as u64);
        // A key that is not there holds no values, which is a count.
        let mut n = Some(0);
        self.with_key(key, &mut |exts, _| {
            n = fixed_count(exts, stride, width as u64);
            Ok(0)
        })
        // Its record does not read, which `count` answers as damage.
        .ok()?;
        n
    }

    /// Walk the dictionary in key order from `from`, with each key's value
    /// count -- this is what a "top paths" or "countries" panel needs.
    ///
    /// Returns how many keys were visited. Stops early when `f` returns false.
    /// A record with no value is no key of the walk's, and counts nothing
    /// toward `limit`, as for `scan`.
    pub fn scan_counts<F: FnMut(&[u8], u64) -> bool>(
        &self,
        from: &[u8],
        limit: usize,
        mut f: F,
    ) -> crate::Result<usize> {
        let mut rank = self.seek(from);
        let mut seen = 0usize;
        let walk = self
            .flat()
            .and_then(|(sec, idx)| idx.regions(sec).map(|(recs, dir)| (idx, recs, dir)));
        while seen < limit {
            let Some((k, exts)) = (match walk {
                Some((idx, recs, dir)) => idx.at_full_in(recs, dir, rank).map(|(k, e, _)| (k, e)),
                None => self.exts_at(rank),
            }) else {
                return self.walk_ends(rank, seen).map_err(crate::Error::from);
            };
            // Read out of the extent records before the callback so the borrow
            // of the index section does not have to survive it.
            let n: u64 = exts.iter().map(|e| u64::from(e.records())).sum();
            rank += 1;
            // A record with no value is no key of a scan's (`Blob::scan`).
            if n == 0 {
                continue;
            }
            seen += 1;
            if !f(k, n) {
                break;
            }
        }
        Ok(seen)
    }

    /// Every record's key in key order, a record with no value among them,
    /// and how many: the walk an index of the segment's records is built
    /// from, in O(extents) with no block touched, as `scan_counts` walks.
    /// The store's alone, which wasm does not build.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn for_each_record_key<F: FnMut(&[u8])>(&self, mut f: F) -> Result<usize> {
        let mut rank = 0usize;
        let walk = self
            .flat()
            .and_then(|(sec, idx)| idx.regions(sec).map(|(recs, dir)| (idx, recs, dir)));
        while let Some(k) = match walk {
            Some((idx, recs, dir)) => idx.at_full_in(recs, dir, rank).map(|(k, _, _)| k),
            None => self.exts_at(rank).map(|(k, _)| k),
        } {
            f(k);
            rank += 1;
        }
        self.walk_ends(rank, rank)
    }

    /// `scan_counts` for keys whose values are all of one width.
    ///
    /// It costs what `scan_counts` does: both are linear in the extents and
    /// touch no block. This one also says of a key whether its values are of
    /// one width.
    ///
    /// `f` is handed `None` for a key whose stored bytes are not a multiple of
    /// the stride, meaning its values are not all `width` bytes; the caller
    /// can fall back to `count` for that key alone rather than for the scan.
    pub fn scan_counts_fixed<F: FnMut(&[u8], Option<u64>) -> bool>(
        &self,
        from: &[u8],
        limit: usize,
        width: u32,
        mut f: F,
    ) -> crate::Result<usize> {
        let stride = width as u64 + varint_len(width as u64);
        let mut rank = self.seek(from);
        let mut seen = 0usize;
        let walk = self
            .flat()
            .and_then(|(sec, idx)| idx.regions(sec).map(|(recs, dir)| (idx, recs, dir)));
        while seen < limit {
            let Some((k, exts)) = (match walk {
                Some((idx, recs, dir)) => idx.at_full_in(recs, dir, rank).map(|(k, e, _)| (k, e)),
                None => self.exts_at(rank),
            }) else {
                return self.walk_ends(rank, seen).map_err(crate::Error::from);
            };
            rank += 1;
            // A record with no value is no key of a scan's (`Blob::scan`).
            if !holds_value(&exts) {
                continue;
            }
            let n = fixed_count(&exts, stride, width as u64);
            seen += 1;
            if !f(k, n) {
                break;
            }
        }
        Ok(seen)
    }

    /// Fetch the value bytes a `scan(from, limit, ..)` is about to walk, in
    /// one pass, before walking them. Returns the bytes the source reports it
    /// submitted, which is not always the bytes planned: a source may clamp a
    /// range to its mapping, or have no mapping and submit nothing.
    ///
    /// This is the one thing the reader knows and the kernel cannot: where
    /// the span ends. Readahead has to infer it and, over a bounded span,
    /// infers wrong in the expensive direction -- it reads past the end into
    /// data the scan never touches. A probe over contiguous spans of 256 KiB
    /// to 8 MiB measured the kernel fetching three to five bytes for every
    /// byte read, where an explicit range fetches one.
    ///
    /// The ranges are the plan `plan_exts` already builds for the browser's
    /// ranged reads, so this asks for exactly the chunks the extents span and
    /// nothing around them. Walking the records to build it costs only the
    /// key section, which `open` has already read to check its checksum row,
    /// and the walk would have had to read them anyway.
    ///
    /// Inline runs plan nothing, because they are in the record.
    pub fn prefetch_scan(&self, from: &[u8], limit: usize) -> crate::Result<u64> {
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut rank = self.seek(from);
        let mut seen = 0usize;
        while seen < limit {
            let Some((_k, exts, _tail)) = self.exts_at_full(rank) else {
                break;
            };
            self.plan_exts(&exts, &mut ranges)?;
            seen += 1;
            rank += 1;
        }
        merge_ranges(&mut ranges);
        let mut asked = 0u64;
        for (off, len) in ranges {
            // The count is what the source says it submitted, not what was
            // asked of it. Saturating the conversion fixed half of that and
            // left the other half: `MmapBytes` clamps a range to its mapping,
            // so a plan built from a damaged block table would still have
            // been counted whole. A returned figure that says one thing while
            // the syscall was handed another is exactly the quiet difference
            // this reader exists to not have.
            let want = usize::try_from(len).unwrap_or(usize::MAX);
            asked += self.src.advise_willneed(off, want) as u64;
        }
        Ok(asked)
    }

    /// The keys from `from` on, in key order, at most `limit` of them, each
    /// key's values handed to `f` in order, and how many keys were handed
    /// over. A key counts toward the limit only where its record holds a
    /// value: a record with none -- a delete a writer wrote for the
    /// segments older than this one (`SegmentWriter::end_with`) -- is no key
    /// of a scan's, as it is none of a store's. A walk from a rank
    /// (`scan_at`) counts records instead.
    pub fn scan<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        limit: usize,
        f: F,
    ) -> crate::Result<usize> {
        let rank = self.seek(from);
        if B::ASK_PIECES && self.src.piecewise() {
            return self
                .scan_pieces::<true, F>(rank, limit, f)
                .map_err(crate::Error::from);
        }
        (self.scan_at_in::<true, F>(self.walk_regions(), rank, limit, f))
            .map_err(crate::Error::from)
    }

    /// `scan_at`'s walk of the common record for a reader that holds its
    /// sections by the piece (`Bytes::piecewise`), a window at a time: the
    /// directory's words for a run of ranks and the one after it, then the
    /// records between the first's offset and that one's, each asked of
    /// the source once and walked as a slice (`walk_fixed`). Without it
    /// every record was two asks and a parse through `Option`s, and a
    /// store under a cipher scanned at 0.25-0.45x of the same store in the
    /// clear, whose scan that loop is. Records ascend with rank in a
    /// segment; a window that does not hold one of its records stops the
    /// walk there, and the general walk reads on from it by the record,
    /// as `scan_at`'s does. The keys walked.
    #[inline(never)]
    fn scan_pieces<const KEYS: bool, F: FnMut(&[u8], &[u8])>(
        &self,
        mut rank: usize,
        limit: usize,
        mut f: F,
    ) -> Result<usize> {
        let mut seen = 0usize;
        let cached: Option<(u32, &[u8])> = None;
        let windows = self
            .pieces()
            .and_then(|(sec, idx)| idx.regions(sec).map(|(r, d)| (r, d, idx.len())));
        let (recs, dir, nkeys) = match windows {
            Some(w) => w,
            None => return self.scan_records::<KEYS, F>(None, seen, rank, limit, f, cached),
        };
        while seen < limit && rank < nkeys {
            let n = (limit - seen).min(nkeys - rank).min(SCAN_WINDOW);
            let more = usize::from(rank + n < nkeys);
            let Some(w) = dir.range(rank * 4, (rank + n + more) * 4) else {
                break;
            };
            let words = w.as_chunks::<4>().0;
            // Asked of a window here, where the open asked it of no source
            // it reads by the piece (`FlatIndex::ascends`).
            if !flatindex::words_ascend(words) {
                return Err(out_of_place());
            }
            let Some(first) = words.first().map(|w| u32::from_le_bytes(*w) as usize) else {
                break;
            };
            let end = match words.get(n) {
                Some(w) if more == 1 => u32::from_le_bytes(*w) as usize,
                _ => recs.size(),
            }
            .min(first.saturating_add(SCAN_WINDOW_BYTES));
            if end <= first {
                break;
            }
            let Some(win) = recs.range(first, end) else {
                break;
            };
            let before = seen;
            // The window ends where the record after it begins, so its last
            // run ends no later.
            let mut past = 0usize;
            walk_fixed!(
                win,
                false,
                &words[..n],
                f,
                seen,
                rank,
                past,
                w,
                off,
                let Some(off) = (u32::from_le_bytes(*w) as usize).checked_sub(first) else {
                    break;
                }
            );
            if seen - before < n {
                break;
            }
        }
        self.scan_records::<KEYS, F>(None, seen, rank, limit, f, cached)
    }

    /// A scan's general walk from `rank`, record by record, over the regions
    /// `walk` or for a reader with no key section held whole through
    /// `exts_at_full`; under `KEYS` a record that holds no value walked and
    /// not counted (`Blob::scan`). In line, though a scan of the common shape
    /// counts fewer instructions with it out of line: it reads slower so
    /// (`bench/scripts/duet.sh all supdb-nozpages:scan-threaded:100000`).
    #[inline(always)]
    fn scan_records<'a, const KEYS: bool, F: FnMut(&[u8], &[u8])>(
        &'a self,
        walk: Option<(&'a FlatIndex, &'a [u8], &'a [u8])>,
        mut seen: usize,
        mut rank: usize,
        limit: usize,
        mut f: F,
        mut cached: Option<(u32, &'a [u8])>,
    ) -> Result<usize> {
        // From where the thread's last read of a lower rank left it: a store
        // walks a segment by as many calls as there are keys above it.
        let mut blocks = match self.blocks.len() {
            0 => flatindex::RunsApart::NONE,
            _ => self.runs_below(rank),
        };
        while seen < limit {
            let Some((k, exts, tail)) = (match walk {
                Some((idx, recs, dir)) => idx.at_full_in(recs, dir, rank),
                None => self.exts_at_full(rank),
            }) else {
                break;
            };
            let counts = !KEYS || holds_value(&exts);
            emit_record!(self, f, cached, blocks, k, exts, tail);
            seen += usize::from(counts);
            rank += 1;
        }
        if self.blocks.len() > 0 {
            self.runs_to(rank, blocks);
        }
        if seen < limit {
            return self.walk_ends(rank, seen);
        }
        Ok(seen)
    }

    /// The runs a walk from `rank` goes on past (`walked`).
    #[cold]
    #[inline(never)]
    fn runs_below(&self, rank: usize) -> flatindex::RunsApart {
        self.last_walked(|last| {
            if rank > last.rank.get() {
                last.runs.get()
            } else {
                flatindex::RunsApart::NONE
            }
        })
    }

    /// The runs a walk that ended before `rank` went past, for the next read.
    #[cold]
    #[inline(never)]
    fn runs_to(&self, rank: usize, runs: flatindex::RunsApart) {
        self.last_walked(|last| {
            last.rank.set(rank.saturating_sub(1));
            last.runs.set(runs);
        });
    }

    /// `scan`, from a rank a caller already has, by the record: `limit`
    /// records walked, a record with no value among them handing nothing,
    /// and their count answered, so the rank plus the answer is where the
    /// next walk starts. `scan` from a key counts the keys that hold a
    /// value instead.
    ///
    /// `db::Db` has one out of its ordered index and would otherwise pay for
    /// the seek twice. The rank is a position, not a promise: a rank past the
    /// end walks nothing, exactly as a `from` above every key does.
    ///
    /// Over a source that lends by the piece the walk is `scan_pieces`,
    /// and which of the two it is, is asked here only of a type that may
    /// lend so to a reader that has not been told (`Bytes::ASK_PIECES`):
    /// for every other this is `scan_whole` and nothing before it.
    #[inline(always)]
    pub fn scan_at<F: FnMut(&[u8], &[u8])>(
        &self,
        rank: usize,
        limit: usize,
        f: F,
    ) -> crate::Result<usize> {
        if B::ASK_PIECES && self.src.piecewise() {
            return self
                .scan_pieces::<false, F>(rank, limit, f)
                .map_err(crate::Error::from);
        }
        self.scan_whole(rank, limit, f).map_err(crate::Error::from)
    }

    /// `scan_at` for a caller that keeps its callback, whatever the source
    /// lends by: the walk of a reader that holds its key section whole,
    /// and where that walk refuses a source that lends by the piece
    /// (`by_the_piece`), the walk by the piece from the same rank. The
    /// engine's, whose segments are of the one type under a cipher and in
    /// the clear: which kind a segment is, is found in the refusal, on the
    /// branch a failed walk takes anyway, and a plain segment's scan makes
    /// no test for it.
    #[cfg(not(target_family = "wasm"))]
    #[inline(always)]
    pub(crate) fn scan_either<F: FnMut(&[u8], &[u8])>(
        &self,
        rank: usize,
        limit: usize,
        f: &mut F,
    ) -> Result<usize> {
        match self.scan_whole(rank, limit, &mut *f) {
            Err(e) => self.scan_refused(rank, limit, f, e),
            walked => walked,
        }
    }

    /// `scan_either`'s other walk, or the error the first one met.
    #[cfg(not(target_family = "wasm"))]
    #[cold]
    #[inline(never)]
    fn scan_refused<F: FnMut(&[u8], &[u8])>(
        &self,
        rank: usize,
        limit: usize,
        f: &mut F,
        e: Error,
    ) -> Result<usize> {
        // The refusal is made before a record is walked, so the walk by
        // the piece starts where this one was asked to.
        if self.src.piecewise() && e.kind() == ErrorKind::Unsupported {
            return self.scan_pieces::<false, _>(rank, limit, f);
        }
        Err(e)
    }

    /// `scan_at`'s walk for a reader that holds its key section whole. A
    /// source that lends by the piece is refused (`by_the_piece`) before
    /// anything is walked: its walk is `scan_pieces`, and naming that walk
    /// here, on a branch no plain scan takes, cost the loop below three
    /// to four instructions an entry by what the compiler then kept of
    /// the callback in memory.
    pub(crate) fn scan_whole<F: FnMut(&[u8], &[u8])>(
        &self,
        from_rank: usize,
        limit: usize,
        f: F,
    ) -> Result<usize> {
        self.scan_at_with(from_rank, limit, f)
    }

    /// The flat index and its record region and directory, as a walk over
    /// the records reads them.
    fn walk_regions(&self) -> Option<(&FlatIndex, &[u8], &[u8])> {
        self.flat()
            .and_then(|(sec, idx)| idx.regions(sec).map(|(recs, dir)| (idx, recs, dir)))
    }

    fn scan_at_with<F: FnMut(&[u8], &[u8])>(
        &self,
        from_rank: usize,
        limit: usize,
        f: F,
    ) -> Result<usize> {
        // The regions once, not once a key: `exts_at_full` re-resolves the
        // section and re-slices the directory and the records every call, and
        // that plumbing rather than the record read is most of what resolving
        // a rank costs.
        self.scan_at_in::<false, F>(self.walk_regions(), from_rank, limit, f)
    }

    /// `scan_at_with` over regions the caller resolved (`walk_regions`);
    /// under `KEYS` the general walk counts only the records that hold a
    /// value (`Blob::scan`), where the common shape's loop holds one a
    /// record and counts each.
    /// Out of line: the walk's loop is the scan's, and inlined into
    /// `scan_whole` once it had that caller alone it counted a twentieth
    /// more instructions a record, by the registers its caller kept.
    #[inline(never)]
    fn scan_at_in<const KEYS: bool, F: FnMut(&[u8], &[u8])>(
        &self,
        walk: Option<(&FlatIndex, &[u8], &[u8])>,
        from_rank: usize,
        limit: usize,
        f: F,
    ) -> Result<usize> {
        let mut f = f;
        let mut rank = from_rank;
        let mut seen = 0usize;
        // The common shape first -- one extent, inline, fixed width -- in a
        // loop of its own, with nothing per entry but the parse, a bounds
        // check and the call. The first record of any other shape breaks
        // out to the general loop below, which continues from the same rank.
        //
        // This is not the general loop with cases removed; it is the same
        // work in a loop the compiler can keep in registers. Measured on the
        // suite's own segment, rank-walks over identical ranks: the record
        // layout parses at about 12 ns an entry and the general loop walked
        // it at 29, while a verbatim copy of that loop's SHAPE outside this
        // function walked it at 17 and the raw parse at 12-14 -- so neither
        // the format, nor the mapping, nor the inline arm's plumbing was the
        // cost; the codegen of this function was. With this loop the walk is
        // 12.7 ns an entry, inside the raw parse's spread, and at 300,000
        // keys in memory a hundred-entry scan went from 29.8 million entries
        // a second to 60.5 million, where LMDB's cursor does 43.7.
        //
        // The record is read in place here rather than through
        // `parse_record`, which resolves a record's regions one checked
        // step at a time for any shape: the header, then the key, then the
        // extents as a slice, then a pass over them for the tail's length,
        // then the tail, each through an `Option`. For one inline fixed
        // extent the whole record is a header, a key, five words and a
        // run, and each of those is one bounds check against the region;
        // a step that finds another shape falls through to the general
        // loop at the same rank, exactly as before. Measured with
        // callgrind on the suite's scan pass: 145 instructions an entry
        // through the parse, of which the parse was 78, and 69 in place;
        // the probe's warm scan pass, two binaries alternated over three
        // rounds, went from 78-84M entries a second to 99-116M at ten
        // thousand keys, 62-68M to 70-83M at a hundred thousand, and
        // 37-44M to 45-50M at three hundred thousand.
        if let Some((idx, recs, dir)) = walk {
            let nkeys = idx.len();
            // The directory words from `rank` on, as many as the scan may
            // take, through an iterator whose end is the loop's one test:
            // a bounds check on the word, a compare of the rank against
            // the key count and one of the count against the limit were
            // seven of the loop's fifty-six instructions an entry. Each
            // region of a record is read as an array of its exact size,
            // so a word read is one load: the count word was read as four
            // bytes and reassembled, nine instructions for one.
            let want = limit.saturating_sub(seen).min(nkeys.saturating_sub(rank));
            // Past the last key `want` is 0 and the rank any number, and what
            // wraps is an empty range or none.
            let end = rank.wrapping_add(want).wrapping_mul(4);
            let words = dir
                .get(rank.wrapping_mul(4)..end)
                .unwrap_or(&[])
                .as_chunks::<4>()
                .0;
            let mut past = 0usize;
            walk_fixed!(
                recs,
                true,
                words,
                f,
                seen,
                rank,
                past,
                w,
                off,
                let off = u32::from_le_bytes(*w) as usize
            );
            if past > 0 && flatindex::word_at(dir, rank).is_some_and(|next| next < past) {
                return Err(out_of_place());
            }
        } else if self.src.piecewise() {
            return Err(by_the_piece());
        }
        if seen < limit {
            return self.scan_records::<KEYS, F>(walk, seen, rank, limit, f, None);
        }
        Ok(seen)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::bytes::{SliceBytes, VecBytes};

    /// The endianness guard is a claim about this build, so it is checked
    /// rather than commented. If this ever fires, `Blob::open` refuses and the
    /// zero-copy extent borrow is why.
    #[test]
    fn the_format_and_this_target_agree_on_byte_order() {
        const {
            assert!(
                cfg!(target_endian = "little"),
                "supdb's flat index is addressed in place as native-endian and written \
                 little-endian, so the two agree only here"
            )
        };
    }

    #[test]
    fn a_short_object_is_refused_rather_than_indexed() {
        let empty = vec![0u8; 16];
        assert!(Blob::open(SliceBytes(&empty)).is_err());
        let zeroed = vec![0u8; 8192];
        // 4096 bytes of zeroes is long enough to hold a superblock and is not
        // one: the magic is absent, so this is "no checkpoint", not a panic.
        let e = match Blob::open(VecBytes(zeroed)) {
            Ok(_) => panic!("a zeroed object is not a checkpoint"),
            Err(e) => e,
        };
        assert_eq!(e.kind(), crate::ErrorKind::Damaged);
    }

    type Want = Vec<(Vec<u8>, Vec<Vec<u8>>)>;

    /// A segment's bytes as its writer leaves them in a file, in the full
    /// record form, whose extents a reader borrows where they lie, and
    /// every key's values.
    fn segment(name: &str) -> (Vec<u8>, Want) {
        let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let path = dir.join("segment.supdb");
        let opts = crate::SegmentOptions {
            compact_records: false,
            ..crate::SegmentOptions::default()
        };
        let mut w = crate::SegmentWriter::create(&path, &opts).expect("create");
        w.set_inline_max(64);
        let mut want = Vec::new();
        for k in 0..48usize {
            let key = format!("term={k:08}").into_bytes();
            let n = [1, 2, 17, 90, 3, 40][k % 6];
            w.begin(&key).expect("begin");
            let vals: Vec<Vec<u8>> = (0..n).map(|i| format!("{k}:{i}").into_bytes()).collect();
            for v in &vals {
                w.value(v);
            }
            w.end().expect("end");
            want.push((key, vals));
        }
        w.finish(1).expect("finish");
        let raw = std::fs::read(&path).expect("the segment");
        let _ = std::fs::remove_dir_all(&dir);
        (raw, want)
    }

    /// A reader that verifies its key section as it reads asks of each
    /// window of the directory it walks what an open that verified the
    /// section asks of it all: a record named by two ranks is not handed out
    /// for both.
    #[test]
    fn a_walk_by_the_piece_refuses_a_record_named_twice() {
        let (good, want) = segment("named-twice");
        let at = u64::from_le_bytes(good[24..32].try_into().unwrap()) as usize;
        let h = flatindex::Header::parse(&good[at..]).expect("header");
        let mut twice = good.clone();
        let word = at + h.dir_off + 30 * 4;
        twice.copy_within(word..word + 4, word + 4);
        let row = at + h.crc_off;
        let sums = flatindex::checksum_row(&twice[at..row], flatindex::PIECE_SHIFT, at as u64);
        twice[row..row + sums.len()].copy_from_slice(&sums);
        let dir = std::env::temp_dir().join(format!("supdb-next-twice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        let path = dir.join("segment.sup");
        for (bytes, whole) in [(&good, true), (&twice, false)] {
            std::fs::write(&path, bytes).expect("write");
            // SAFETY: this test's own file, not written while it is mapped.
            let src = unsafe { crate::bytes::MmapBytes::open(&path) }.expect("map");
            let mut blob = Blob::open_with(
                src,
                BlobOptions {
                    verify_index: false,
                    ..BlobOptions::default()
                },
            )
            .expect("open");
            let checks = blob.check_as_read(BlobOptions::default(), None);
            assert!(checks.expect("checked").is_some(), "premise: as it reads");
            let mut n = 0;
            let walked = blob.scan_either(0, usize::MAX, &mut |_, _| n += 1);
            assert_eq!(walked.is_ok(), whole);
            assert_eq!(whole, n >= want.len(), "{n}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The walk an index is built from ends in damage at a rank whose record
    /// does not read, with every key before it handed over.
    #[test]
    fn a_walk_of_every_record_does_not_end_early_without_saying_so() {
        let (mut raw, want) = segment("record-walk");
        let count = |raw: &[u8]| {
            let opts = BlobOptions {
                verify_index: false,
                ..BlobOptions::default()
            };
            let blob = Blob::open_with(VecBytes(raw.to_vec()), opts).expect("open");
            let mut keys = Vec::new();
            let read = blob.for_each_record_key(|k| keys.push(k.to_vec()));
            (blob.index_offset() as usize, keys, read)
        };
        let (at, keys, read) = count(&raw);
        assert_eq!(read.expect("whole"), want.len());
        assert!(keys.iter().eq(want.iter().map(|(k, _)| k)));
        let dir = at
            + flatindex::Header::parse(&raw[at..])
                .expect("header")
                .dir_off;
        raw[dir + 30 * 4..dir + 31 * 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let (_, keys, read) = count(&raw);
        assert!(read.unwrap_err().to_string().contains("does not read"));
        assert_eq!(keys.len(), 30);
    }

    /// Every key of `want`'s values through `Blob`, and a key not there.
    fn read_keys<B: Bytes>(blob: &Blob<B>, want: &Want) -> Want {
        assert_eq!(blob.keys(), want.len());
        assert_eq!(blob.read_all(b"term=nosuch", |_| {}).expect("absent"), 0);
        want.iter()
            .map(|(key, _)| {
                let mut got = Vec::new();
                blob.read_all(key, |v| got.push(v.to_vec()))
                    .expect("a read");
                (key.clone(), got)
            })
            .collect()
    }

    /// Every key and its values through `SparseBlob`'s dictionary walk.
    fn walk<B: Bytes>(sparse: &SparseBlob<B>) -> Want {
        let mut walked: Want = Vec::new();
        sparse
            .dictionary_walk(b"", None, |key, exts, tail| {
                let mut vals = Vec::new();
                sparse
                    .read_exts(exts, tail, |v| vals.push(v.to_vec()))
                    .expect("the values");
                walked.push((key.to_vec(), vals));
                true
            })
            .expect("the walk");
        walked
    }

    /// A segment reads the same wherever its bytes lie in memory: lent from
    /// every offset of eight, from a `Vec<u8>` at its allocator's address,
    /// and through a source that copies. Its block table's entries and its
    /// records' extents are read where they lie, and where a source lends
    /// them at an address that would misalign them the reader copies the
    /// section into bytes aligned by their type, as it does for a source
    /// that lends nothing. The readers are held to the lent `Blob` at
    /// eight, whose sections lie as in the file, and it to what was
    /// written. A copy into a `Vec<u8>` was aligned only by its allocator:
    /// Miri, which gives one no more than a byte's alignment, refused the
    /// copying arm's block table, and the lent arms off eight were refused
    /// at open natively.
    #[test]
    fn a_segment_reads_wherever_its_bytes_lie() {
        struct Copying(Vec<u8>);
        impl Bytes for Copying {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
                SliceBytes(&self.0).read_at(off, dst)
            }
        }
        let (raw, want) = segment("aligned");
        let lent_at = |at: usize| {
            let mut room = flatindex::Aligned::zeroed(raw.len() + 8).unwrap();
            room[at..at + raw.len()].copy_from_slice(&raw);
            room
        };
        let home = lent_at(0);
        let home = &home[..raw.len()];
        let lent = Blob::open(SliceBytes(home)).expect("lent at eight");
        assert!(lent.zero_copy(), "the reference borrows its sections");
        let reference = read_keys(&lent, &want);
        assert_eq!(reference, want, "the lent reader reads what was written");
        let lent_walk = walk(&SparseBlob::open(SliceBytes(home)).expect("sparse at eight"));
        assert_eq!(lent_walk, reference, "the sparse reader lent at eight");

        let copying = Blob::open(Copying(raw.clone())).expect("a copying source");
        assert!(
            !copying.zero_copy(),
            "a source that lends nothing is copied"
        );
        assert_eq!(read_keys(&copying, &want), reference, "the copying reader");
        let sparse = SparseBlob::open(Copying(raw.clone())).expect("a sparse copying source");
        assert_eq!(walk(&sparse), reference, "the sparse copying reader");

        let vec = Blob::open(VecBytes(raw.clone())).expect("a vector");
        assert_eq!(read_keys(&vec, &want), reference, "a vector's reader");
        let sparse = SparseBlob::open(VecBytes(raw.clone())).expect("a sparse vector");
        assert_eq!(walk(&sparse), reference, "a vector's sparse reader");

        for at in 1..8usize {
            let room = lent_at(at);
            let lent = &room[at..at + raw.len()];
            assert_eq!(
                (lent.as_ptr() as usize) % 8,
                at,
                "the fixture lends from {at} past eight"
            );
            let blob = Blob::open(SliceBytes(lent)).unwrap_or_else(|e| panic!("lent at {at}: {e}"));
            assert!(!blob.zero_copy(), "lent at {at}: the sections are copied");
            assert_eq!(read_keys(&blob, &want), reference, "lent at {at}");
            let sparse = SparseBlob::open(SliceBytes(lent))
                .unwrap_or_else(|e| panic!("lent sparse at {at}: {e}"));
            assert_eq!(walk(&sparse), reference, "lent sparse at {at}");
        }
    }

    /// A thread remembers what a rank of a reader handed it while it reads
    /// another whose place at hand is the same: a run handed again is
    /// refused at the later rank, and the other's reads are its own. Two of
    /// one kept place forget each other, and each begins anew.
    #[test]
    fn readers_of_one_place_at_hand_are_each_remembered() {
        let (raw, _) = segment("at-hand");
        let open = || Blob::open(VecBytes(raw.clone())).expect("open");
        let id = |b: &Blob<VecBytes>| b.id.0 as usize;
        let run = |off: u32| Ext {
            block: 1,
            off,
            len: 10,
            count: 1,
            last: 0,
        };
        for kept_too in [false, true] {
            let one = open();
            let other = std::iter::repeat_with(open)
                .take(1 << 16)
                .find(|b| {
                    let same = |places: usize| id(b) % places == id(&one) % places;
                    same(WALKED_AT_HAND) && same(WALKED_KEEPS) == kept_too
                })
                .expect("a reader of the place");
            one.walked(4, &run(40)).unwrap();
            other.walked(6, &run(10)).unwrap();
            assert_eq!(one.walked(5, &run(40)).is_ok(), kept_too, "a run again");
            assert_eq!(other.walked(7, &run(19)).is_ok(), kept_too, "the other's");
            other.walked(8, &run(29)).unwrap();
            one.walked(5, &run(0)).unwrap();
            assert!(one.walked(6, &run(9)).is_err(), "with none between");
        }
    }

    /// The common record of values in blocks, read by `values_at` without the
    /// parse of any other, is read as every other is: the same values handed
    /// out, the same count and the same words where it is refused. Of records
    /// of each kind as written, and of the same with any of their bytes or
    /// their directory's changed under an open that asks no checksum of them,
    /// by ranks in their order, one past the last and one again.
    #[test]
    fn the_one_run_of_a_record_is_read_as_any_record_is() {
        let dir = std::env::temp_dir().join(format!("supdb-next-one-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let path = dir.join("segment.supdb");
        let opts = crate::SegmentOptions::default();
        let mut w = crate::SegmentWriter::create(&path, &opts).expect("create");
        w.set_inline_max(4);
        let kinds: [(&str, &[usize], bool); 9] = [
            ("a", &[300], false),
            ("bb", &[7], false),
            ("ccc", &[300], true),
            ("dddd", &[3], false),
            ("e", &[40, 40], false),
            ("f", &[40, 9], true),
            ("g", &[0], false),
            ("h", &[5000], false),
            ("i", &[300], false),
        ];
        for (i, (key, lens, tomb)) in kinds.iter().enumerate() {
            w.begin(key.as_bytes()).expect("begin");
            for (j, len) in lens.iter().enumerate() {
                w.value(&vec![(i * 16 + j) as u8; *len]);
            }
            w.end_with(*tomb).expect("end");
        }
        w.finish(1).expect("finish");
        let good = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        type Said = (std::result::Result<u64, String>, Vec<Vec<u8>>);
        let open = |b: &[u8]| {
            let opts = BlobOptions {
                verify_index: false,
                ..Default::default()
            };
            Blob::open_with(VecBytes(b.to_vec()), opts)
        };
        let ranks = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 8, 0];
        // What each of a file's ranks says, by the common record's way where
        // it takes it and by every other's, each of a reader of its own, and
        // how many the first took.
        let both = |b: &[u8]| -> Option<(Vec<Said>, Vec<Said>, usize)> {
            let (one, any) = (open(b).ok()?, open(b).ok()?);
            let mut took = 0;
            let got = ranks.map(|rank| {
                let (sec, idx) = one.flat().expect("in memory");
                took += usize::from(
                    (idx.regions(sec)).is_some_and(|(r, d)| idx.one_run_in(r, d, rank).is_some()),
                );
                let mut vals = Vec::new();
                let n = one.values_at(rank, |v: &[u8]| vals.push(v.to_vec()));
                (n.map_err(|e| e.to_string()), vals)
            });
            let want = ranks.map(|rank| {
                let (sec, idx) = any.flat().expect("in memory");
                let mut vals = Vec::new();
                let read = idx.with_record_at(sec, rank, |exts, tail| {
                    any.read_ranked(rank, exts, tail, |v: &[u8]| vals.push(v.to_vec()))
                });
                let n = read.unwrap_or_else(|| any.no_values(rank));
                (n.map_err(|e| e.to_string()), vals)
            });
            Some((got.to_vec(), want.to_vec(), took))
        };
        let (got, want, took) = both(&good).expect("open");
        assert_eq!(got, want);
        assert_eq!(
            took, 7,
            "premise: 300, 7, a delete's, 5000 and 300, two again"
        );

        let (at, len) = {
            let blob = open(&good).expect("open");
            let (sec, idx) = blob.flat().expect("in memory");
            let (recs, dir) = idx.regions(sec).expect("regions");
            let within = |r: &[u8]| (r.as_ptr() as usize - sec.as_ptr() as usize, r.len());
            let (r, d) = (within(recs), within(dir));
            let from = r.0.min(d.0);
            let sec_at = good
                .windows(sec.len())
                .position(|w| w == sec)
                .expect("there");
            (sec_at + from, (r.0 + r.1).max(d.0 + d.1) - from)
        };
        let (mut taken, mut refused) = (0, std::collections::BTreeSet::new());
        for i in at..at + len {
            for flip in [1u8, 2, 4, 0x10, 0x40, 0x80, 0xff] {
                let mut b = good.clone();
                b[i] ^= flip;
                let Some((got, want, took)) = both(&b) else {
                    continue;
                };
                assert_eq!(got, want, "byte {} of the records by {flip:#x}", i - at);
                taken += took;
                refused.extend(got.into_iter().filter_map(|(n, _)| n.err()));
            }
        }
        assert!(taken > 1_000, "premise: read the common way, {taken}");
        for words in [SHARED_RUN, "extent runs past its block", "does not read"] {
            assert!(
                refused.iter().any(|e| e.contains(words)),
                "premise: refused for {words:?}: {refused:?}"
            );
        }
    }

    /// A segment whose block table answers for less than its records name does
    /// not read whole (`Blob::reads_whole`), with the blocks' checksums and
    /// without: an entry of no bytes, one cut at a chunk's end, a block that is
    /// not there. The table has no checksum of its own, and each of these leaves
    /// every checksum there is standing. One whose records with no value name
    /// the block past the last, and every segment kept from the release v0.1.0
    /// and of version 4, does.
    #[test]
    fn a_segment_reads_whole_only_where_its_table_holds_every_run() {
        let dir = std::env::temp_dir().join(format!("supdb-next-table-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let path = dir.join("read.supdb");
        let read = |file: Vec<u8>, sums: bool| {
            std::fs::write(&path, file).unwrap();
            // SAFETY: a file of this test's alone, written again only once the
            // reader of it is gone.
            let src = unsafe { crate::bytes::MmapBytes::open(&path) }.expect("map");
            let opts = BlobOptions {
                verify_checksums: sums,
                ..Default::default()
            };
            Blob::open_with(src, opts)
                .map_err(Error::from)
                .and_then(|b| b.reads_whole(&|| ()).map(|_| b.blocks()))
                .map_err(|e| e.to_string())
        };
        for sums in [true, false] {
            for inline in [0, 256] {
                let what = format!("checksums {sums}, inline to {inline}");
                let path = dir.join("segment.supdb");
                let opts = crate::SegmentOptions {
                    checksums: sums,
                    ..Default::default()
                };
                let mut w = crate::SegmentWriter::create(&path, &opts).expect("create");
                w.set_inline_max(inline);
                w.set_max_extent_values(1);
                for i in 0..60u8 {
                    w.begin(&[b'k', i]).expect("begin");
                    w.value(&[i; 3000]);
                    w.end().expect("end");
                }
                // Two runs, the second a block of its own, so that none is
                // begun at the record after.
                w.begin(b"l").expect("begin");
                w.value(&[7; 3000]);
                w.value(&[7; 70_000]);
                w.end().expect("end");
                w.begin(b"none").expect("begin");
                w.end().expect("end");
                w.finish(1).expect("finish");
                let file = std::fs::read(&path).unwrap();
                let blob = Blob::open(VecBytes(file.clone())).unwrap();
                let runs = blob.exts_at(61).expect("the record with no value").1;
                let past = runs.iter().any(|e| e.block as usize == blob.blocks());
                assert!(past || inline > 0, "premise, {what}: {:?}", &*runs);
                let table = u64::from_le_bytes(file[48..56].try_into().unwrap()) as usize;
                let (n, entry) = (blob.blocks(), |i: usize| table + 16 + 32 * i);
                assert!(n > 2, "premise, {what}: {n} blocks");
                assert_eq!(read(file.clone(), sums), Ok(n), "{what}");
                let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
                assert!(word(entry(1) + 8) > 8192, "premise, {what}: chunks to cut");
                let runs = blob.exts_at(60).unwrap().1;
                let [_, last] = *runs else {
                    panic!("premise, {what}: two runs: {:?}", &*runs);
                };
                assert_eq!(
                    (last.block as usize, last.off + last.len),
                    (n - 1, word(entry(n - 1) + 12)),
                    "premise, {what}: the last run ends with its block"
                );
                let put = |edits: &[(usize, &[u8])]| {
                    let mut file = file.clone();
                    for (at, bytes) in edits {
                        file[*at..*at + bytes.len()].copy_from_slice(bytes);
                    }
                    file
                };
                let one_less = (word(entry(n - 1) + 12) - 1).to_le_bytes();
                let cut = 4096u32.to_le_bytes();
                for (damage, torn, why) in [
                    ("no entry", put(&[(entry(1), &[0; 32])]), "past its block"),
                    (
                        "no last",
                        put(&[(entry(n - 1), &[0; 32])]),
                        "past its block",
                    ),
                    (
                        "a block cut at a chunk's end",
                        put(&[(entry(1) + 8, &cut), (entry(1) + 12, &cut)]),
                        "past its block",
                    ),
                    (
                        "a table of one less",
                        put(&[(table + 8, &(n as u64 - 1).to_le_bytes())]),
                        "past its block",
                    ),
                    (
                        "a table of two less",
                        put(&[(table + 8, &(n as u64 - 2).to_le_bytes())]),
                        "",
                    ),
                    ("a table of none", put(&[(table + 8, &[0; 8])]), ""),
                    (
                        "a block one byte short",
                        put(&[
                            (entry(n - 1) + 8, &one_less),
                            (entry(n - 1) + 12, &one_less),
                        ]),
                        "past its block",
                    ),
                    ("a block past the file", put(&[(entry(1) + 5, &[1])]), ""),
                ] {
                    let said = read(torn, sums).expect_err(&format!("{what}: {damage}"));
                    assert!(said.contains(why), "{what}, {damage}: {said}");
                }
            }
        }
        let (mut kept, mut blocks) = (0, 0);
        let mut under = vec![std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data"
        ))];
        while let Some(at) = under.pop() {
            for e in std::fs::read_dir(&at).unwrap() {
                let at = e.unwrap().path();
                if at.is_dir() {
                    under.push(at);
                } else if at.extension().is_some_and(|x| x == "sup") {
                    let n = read(std::fs::read(&at).unwrap(), true);
                    blocks += n.unwrap_or_else(|e| panic!("{}: {e}", at.display()));
                    kept += 1;
                }
            }
        }
        assert!(
            kept > 16 && blocks > 0,
            "premise: {kept} of {blocks} blocks"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A run in a block handed out by `read_block_run` is the run with every
    /// value of it decoded, in what is handed out, in the count answered and
    /// in what it is refused for: whatever block it names, stored as it is or
    /// compressed, wherever it begins and ends, and however it says its
    /// values are laid.
    #[test]
    fn a_run_of_one_value_is_the_value_every_run_is_read_for() {
        let dir = std::env::temp_dir().join(format!("supdb-next-one-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let path = dir.join("segment.supdb");
        let opts = crate::SegmentOptions::default();
        let mut w = crate::SegmentWriter::create(&path, &opts).expect("create");
        w.set_compress(true);
        w.set_inline_max(0);
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let noise = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // Small bytes too, which a run that is not fixed reads as lengths.
            (x >> 32) as u8 >> (x >> 61)
        });
        let noise: Vec<u8> = noise.take(60_000).collect();
        for (key, value) in [("a", noise), ("b", vec![5; 60_000])] {
            w.begin(key.as_bytes()).expect("begin");
            w.value(&value);
            w.end().expect("end");
        }
        w.finish(1).expect("finish");
        let blob = Blob::open(VecBytes(std::fs::read(&path).unwrap())).expect("open");
        let _ = std::fs::remove_dir_all(&dir);
        let plain = |i| blob.loc_of(i).expect("a block").is_plain();
        assert!(plain(0) && !plain(1), "premise: a block of each kind");

        let mut seen = [0; 3];
        let runs = [0, 1, 2, Ext::INLINE].into_iter().flat_map(|block| {
            let offs = [0, 1, 4095, 8000, 59_990, 59_999, 60_000, u32::MAX].into_iter();
            offs.flat_map(move |off| [0, 1, 2, 6, 10, 300, 9000].map(|len| (block, off, len)))
        });
        for (block, off, len) in runs {
            for n in 0..4 {
                for says in [0, Ext::FIXED, Ext::TOMBSTONE, Ext::FIXED | Ext::TOMBSTONE] {
                    let e = Ext {
                        block,
                        off,
                        len,
                        last: 0,
                        count: n | says,
                    };
                    let (mut got, mut want) = (Vec::new(), Vec::new());
                    let read = blob.read_block_run(&e, &mut |v: &[u8]| got.push(v.to_vec()));
                    let whole = blob.with_extent(e, |run| {
                        crate::index::each_value(run, &e, &mut |v| want.push(v.to_vec()))
                            .map_err(corrupt)
                    });
                    let said = |r: Result<u64>| r.map_err(|e| e.to_string());
                    let (read, whole) = (said(read), said(whole));
                    assert_eq!((&read, &got), (&whole, &want), "{e:?}");
                    seen[match read {
                        Err(_) => 0,
                        Ok(_) if e.is_fixed() && n == 1 => 1,
                        Ok(_) => 2,
                    }] += 1;
                }
            }
        }
        assert!(
            seen.iter().all(|&n| n > 40),
            "premise: runs refused, of one fixed value, and of others: {seen:?}"
        );
    }

    /// A source that lends its key section from one buffer and every other
    /// range from another, each placed where the test says: a source need
    /// not lend its sections as one image, and the open holds each section
    /// to its own address. The key section lent off eight and the rest at
    /// it, and the reverse, read as the segment lent whole at eight does.
    #[test]
    fn each_section_is_held_to_where_it_is_lent() {
        struct Split {
            key: (u64, u64),
            key_room: flatindex::Aligned,
            key_at: usize,
            rest_room: flatindex::Aligned,
            rest_at: usize,
            len: usize,
        }
        impl Split {
            fn new(raw: &[u8], key: (u64, u64), key_at: usize, rest_at: usize) -> Split {
                let room = |at: usize| {
                    let mut r = flatindex::Aligned::zeroed(raw.len() + 8).unwrap();
                    r[at..at + raw.len()].copy_from_slice(raw);
                    r
                };
                Split {
                    key,
                    key_room: room(key_at),
                    key_at,
                    rest_room: room(rest_at),
                    rest_at,
                    len: raw.len(),
                }
            }
        }
        impl Bytes for Split {
            fn len(&self) -> u64 {
                self.len as u64
            }
            fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
                let b = self
                    .slice_at(off, dst.len())
                    .ok_or_else(|| short(off, dst.len(), self.len()))?;
                dst.copy_from_slice(b);
                Ok(())
            }
            fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
                let end = off
                    .checked_add(len as u64)
                    .filter(|&e| e <= self.len as u64)?;
                let (room, at) = if off >= self.key.0 && end <= self.key.0 + self.key.1 {
                    (&self.key_room, self.key_at)
                } else {
                    (&self.rest_room, self.rest_at)
                };
                room.get(at + off as usize..at + end as usize)
            }
        }
        let (raw, want) = segment("split");
        let reference = read_keys(
            &Blob::open(SliceBytes(&raw[..])).expect("lent whole"),
            &want,
        );
        let home = flatindex::as_in_file(&raw);
        let lent = Blob::open(SliceBytes(&home[..])).expect("lent at eight");
        assert!(lent.zero_copy(), "the reference borrows its sections");
        assert_eq!(
            read_keys(&lent, &want),
            want,
            "the reference reads what was written"
        );
        assert_eq!(reference, want);
        let (sb, _) = open_head(&SliceBytes(&home[..])).expect("the superblock");
        let key = (sb.key_off, sb.key_stored);
        for (key_at, rest_at) in [(3usize, 0usize), (0, 5), (4, 4)] {
            let split = Split::new(&raw, key, key_at, rest_at);
            let ks = split
                .slice_at(key.0, key.1 as usize)
                .expect("the key section lent");
            assert_eq!(
                flatindex::placed_as_in_file(ks, key.0),
                key_at == 0,
                "the key section lent {key_at} past eight"
            );
            let blob = Blob::open(split).unwrap_or_else(|e| panic!("key at {key_at}: {e}"));
            assert_eq!(
                blob.zero_copy(),
                key_at == 0,
                "key at {key_at}: the key section borrowed only where it lies aligned"
            );
            assert_eq!(
                read_keys(&blob, &want),
                want,
                "key at {key_at}, the rest at {rest_at}"
            );
            let sparse = SparseBlob::open(Split::new(&raw, key, key_at, rest_at))
                .unwrap_or_else(|e| panic!("sparse, key at {key_at}: {e}"));
            assert_eq!(
                walk(&sparse),
                want,
                "sparse, key at {key_at}, the rest at {rest_at}"
            );
        }
    }
}

// ------------------------------------------------------------ sparse index --

/// The byte ranges `SparseBlob::open` reads first: the superblock probe, the
/// key index *header*, the block table and the redo-log word. The fence
/// follows in a second plan (`open_sparse_fence_ranges`) once the header is
/// resident, because the header is what says where the fence is.
pub fn open_sparse_ranges(head: &[u8], object_len: u64) -> crate::Result<Vec<(u64, u64)>> {
    open_sparse_ranges_opts(head, object_len, false)
}

/// `open_sparse_ranges`, with the directory included when `directory` is
/// set (`BlobOptions::resident_directory`). When the superblock page
/// carries a segment's extension, this one plan names everything the open
/// needs -- fence, block table, checksum row, and the directory if asked --
/// and the second plan is empty: two waves, or one when a host's first
/// probe already covered a head reserve holding the table and the fence.
pub fn open_sparse_ranges_opts(
    head: &[u8],
    object_len: u64,
    directory: bool,
) -> crate::Result<Vec<(u64, u64)>> {
    let sb = pick_super(head, object_len)?;
    let mut v = vec![(0, open_probe())];
    match decode_super_ext(head, sb.generation) {
        Some(x) => {
            let hdr = flatindex::Header::parse(&x.header)
                .ok_or_else(|| corrupt("the superblock extension's header copy does not parse"))?;
            v.push(x.table_copy.unwrap_or((sb.blk_off, sb.blk_stored)));
            v.push(match x.fence_copy {
                // One of another length is not used (`SparseBlob::open_with`).
                Some((o, l, _)) if l == x.fence.1 => (o, l),
                _ => x.fence,
            });
            if hdr.crc_off != 0 {
                v.push(match x.row_copy {
                    Some(o) => (o, x.row.1),
                    None => x.row,
                });
            }
            if directory {
                v.push(match x.dir_copy {
                    Some((o, _)) => (o, x.dir.1),
                    None => x.dir,
                });
            }
            in_object(&v, object_len)?;
            round_to_pieces(&mut v, sb.key_off, &hdr);
        }
        None => {
            v.push((
                sb.key_off,
                (flatindex::HEADER_BYTES as u64).min(sb.key_stored),
            ));
            v.push((sb.blk_off, sb.blk_stored));
        }
    }
    if let Some(r) = log_probe_range(&sb) {
        v.push(r);
    }
    merge_ranges(&mut v);
    Ok(v)
}

/// The second open plan: the fence region. `index_header` is the first
/// `flatindex::HEADER_BYTES` of the key index section, resident after the
/// first plan. Empty for an index without a fence.
pub fn open_sparse_fence_ranges(
    head: &[u8],
    object_len: u64,
    index_header: &[u8],
) -> crate::Result<Vec<(u64, u64)>> {
    open_sparse_fence_ranges_opts(head, object_len, index_header, false)
}

/// `open_sparse_fence_ranges`, with the directory when asked. Empty when
/// the superblock page carries an extension, since the first plan then
/// named everything.
pub fn open_sparse_fence_ranges_opts(
    head: &[u8],
    object_len: u64,
    index_header: &[u8],
    directory: bool,
) -> crate::Result<Vec<(u64, u64)>> {
    let sb = pick_super(head, object_len)?;
    if decode_super_ext(head, sb.generation).is_some() {
        return Ok(Vec::new());
    }
    let hdr = flatindex::Header::parse(index_header).ok_or_else(|| {
        corrupt("the key index header is not the flat format this reader understands")
    })?;
    let (off, len) = fence_region(&hdr, sb.key_stored as usize)?;
    let mut v = vec![(at(sb.key_off, off)?, len as u64)];
    if directory {
        let dir = (hdr.nkeys as u64).saturating_mul(4);
        v.push((at(sb.key_off, hdr.dir_off)?, dir));
    }
    if hdr.crc_off != 0 {
        // A checksummed index: the row itself, exactly; the header's own
        // piece, so the header is verified before any word of it is trusted
        // past this point; and the fence rounded out to the pieces that
        // verify it.
        let row = row_len(&hdr, sb.key_stored as usize, sb.key_off)?;
        v.push((at(sb.key_off, hdr.crc_off)?, row as u64));
        v.push((sb.key_off, flatindex::HEADER_BYTES as u64));
        in_object(&v, object_len)?;
        round_to_pieces(&mut v, sb.key_off, &hdr);
    }
    in_object(&v, object_len)?;
    merge_ranges(&mut v);
    Ok(v)
}

/// Widen every range that lies in the checksummed content of the section
/// to whole pieces -- object pages, clamped to the section -- so what a
/// plan fetches is what its verification reads, and no more than a
/// page-fetching host was going to fetch anyway.
fn round_to_pieces(v: &mut [(u64, u64)], sec_off: u64, hdr: &flatindex::Header) {
    if hdr.crc_off == 0 {
        return;
    }
    let piece = 1u64 << hdr.piece_shift;
    // A bound the ranges are clamped to, not a range: the plans' ranges are
    // held to the object first (`in_object`).
    let end = sec_off.saturating_add(hdr.crc_off as u64);
    for r in v.iter_mut() {
        let (a, b) = (r.0, r.0 + r.1);
        if a < sec_off || a >= end || r.1 == 0 {
            continue;
        }
        let a2 = (a / piece * piece).max(sec_off);
        let b2 = (b.div_ceil(piece) * piece).min(end);
        *r = (a2, b2 - a2);
    }
}

/// What `Blob::with_key` asks over a key's extents and its record's tail.
type OverExts<'f> = dyn FnMut(&[Ext], &[u8]) -> crate::Result<u64> + 'f;

/// The values the extents of one record hold.
fn values_in(exts: &[Ext]) -> u64 {
    exts.iter().map(|e| u64::from(e.records())).sum()
}

#[cold]
#[inline(never)]
fn fence_misnames() -> crate::Error {
    corrupt("the fence names a key its rank does not hold").into()
}

/// What a call that names a key answers at a slot of its key's tag whose
/// record does not read: the key may be the one there.
#[cold]
#[inline(never)]
fn unread_record<R>() -> crate::Result<R> {
    Err(corrupt("a key's record does not read").into())
}

/// Where byte `at` of a block's stored bytes lies in the file. The block's
/// offset is a word of its table entry, which has no checksum where the
/// block has them a chunk, and the sum wraps where a damaged one would pass the end of 64 bits: the bytes
/// read there are held to the block's checksums as any are, and a build
/// with overflow checks is not stopped by a file. A checked sum was two
/// instructions a value of a scan (`scripts/cost.sh`).
#[inline(always)]
fn block_at(loc: &BlockLoc, at: usize) -> u64 {
    loc.off.wrapping_add(at as u64)
}

/// What `Blob::reads_whole` asks of a file that checks what it lends at a time.
#[cfg(not(target_family = "wasm"))]
const CHECK_STRETCH: usize = 64 << 10;

/// What `Blob::reads_whole` asks the kernel for ahead of its walk, and gives
/// back behind it, at a time: a segment writer's own piece.
#[cfg(not(target_family = "wasm"))]
const CHECK_PIECE: u64 = 1 << 20;

/// A walk over a file in the order it stands, its next piece asked for ahead
/// and those behind it let go.
#[cfg(not(target_family = "wasm"))]
struct Behind<'a, B: Bytes> {
    src: &'a B,
    from: u64,
    asked: u64,
}

#[cfg(not(target_family = "wasm"))]
impl<B: Bytes> Behind<'_, B> {
    /// `at..end` is read next.
    fn ahead(&mut self, at: u64, end: u64) {
        if at < self.from || at > self.asked {
            // The first of a stretch apart from the one before it.
            (self.from, self.asked) = (at, at);
        }
        if end.saturating_add(CHECK_PIECE / 2) > self.asked {
            let to = self.asked.max(end).saturating_add(CHECK_PIECE);
            let len = usize::try_from(to - self.asked).unwrap_or(usize::MAX);
            self.src.advise_willneed(self.asked, len);
            self.asked = to;
        }
    }

    /// Everything before `end` has been read.
    fn done(&mut self, end: u64) {
        if end.saturating_sub(self.from) >= CHECK_PIECE {
            let len = usize::try_from(end - self.from).unwrap_or(usize::MAX);
            self.src.advise_dontneed_range(self.from, len);
            self.from = end;
        }
    }
}

/// The stored bytes a read of `e` fetches from its block: the 4 KiB chunks
/// the run spans when the block is plain and carries per-chunk checksums,
/// else the whole block -- compressed and unchunked blocks are verified and
/// decoded whole. Block-relative `(start, end)`.
fn chunk_span(loc: &BlockLoc, e: &Ext) -> (usize, usize) {
    let stored = loc.stored as usize;
    if !loc.is_plain() || !loc.chunk_crc {
        return (0, stored);
    }
    let a = (e.off as usize / block::CHUNK) * block::CHUNK;
    let b = (e.off as usize)
        .saturating_add(e.len as usize)
        .div_ceil(block::CHUNK)
        .saturating_mul(block::CHUNK);
    (a.min(stored), b.min(stored).max(a.min(stored)))
}

/// A directory's bytes as its entries.
fn words_of(raw: &[u8]) -> Result<Vec<u32>> {
    let mut words = crate::bytes::zeroes(raw.len() / 4)?;
    for (word, raw) in words.iter_mut().zip(raw.as_chunks::<4>().0) {
        *word = u32::from_le_bytes(*raw);
    }
    Ok(words)
}

fn fence_region(h: &flatindex::Header, sec_len: usize) -> Result<(usize, usize)> {
    if h.fence_n != 0 && (h.fence_offs_off < flatindex::HEADER_BYTES || h.fence_offs_off > sec_len)
    {
        return Err(corrupt("the key index names a fence outside its section"));
    }
    Ok(flatindex::fence_span(h, sec_len))
}

/// `open_sparse_ranges_opts` for a source: its first bytes read from it.
pub fn sparse_open_ranges_via_opts<B: Bytes>(
    src: &B,
    directory: bool,
) -> crate::Result<Vec<(u64, u64)>> {
    let mut head = crate::bytes::zeroes(open_probe().min(src.len()) as usize)?;
    src.read_at(0, &mut head)?;
    open_sparse_ranges_opts(&head, src.len(), directory)
}

/// `open_sparse_fence_ranges_opts` for a source: its first bytes, and the key
/// section's header, read from it.
pub fn sparse_fence_ranges_via_opts<B: Bytes>(
    src: &B,
    directory: bool,
) -> crate::Result<Vec<(u64, u64)>> {
    let mut head = crate::bytes::zeroes(open_probe().min(src.len()) as usize)?;
    src.read_at(0, &mut head)?;
    let sb = pick_super(&head, src.len())?;
    if decode_super_ext(&head, sb.generation).is_some() {
        // The first plan named everything; the section header is not
        // resident and is not needed.
        return Ok(Vec::new());
    }
    let mut hb = vec![0u8; (flatindex::HEADER_BYTES as u64).min(sb.key_stored) as usize];
    src.read_at(sb.key_off, &mut hb)?;
    open_sparse_fence_ranges_opts(&head, src.len(), &hb, directory)
}

/// A reader over an object whose key index it will not fetch whole.
///
/// `Blob` copies the key index and block table at open and answers every
/// question from them. That is the right shape while a dictionary is small
/// and the wrong one the day it is not: a trigram index's dictionary grows
/// with the data, and "index fetched whole at open" becomes the download the
/// design exists to avoid. This reader keeps the section's header and its
/// fence -- kilobytes, for an index of any size -- and reaches the directory
/// and the records by offset through the source, so a *range* of the
/// dictionary costs the bytes of that range: a directory slice, then the
/// records it names. Everything is a plan first, as with `Blob::ranges_for`,
/// so a caching source fetches exactly what the walk will read and the walk
/// itself cannot miss.
///
/// It does no point lookups: those go through the hash, which is itself a
/// region to plan, and nothing needs it yet. A key's values are reachable
/// from a walk -- the extents come with the record, `ranges_for_exts` plans
/// their blocks and `read_exts` reads them; an inline run needs no plan.
pub struct SparseBlob<B: Bytes> {
    blob: Blob<B>,
}

impl<B: Bytes> SparseBlob<B> {
    /// Open the segment `src` holds, under the default `BlobOptions`.
    pub fn open(src: B) -> crate::Result<SparseBlob<B>> {
        SparseBlob::open_with(src, BlobOptions::default())
    }

    /// Open the segment `src` holds, checking what `opts` says.
    pub fn open_with(src: B, opts: BlobOptions) -> crate::Result<SparseBlob<B>> {
        let (sb, ext) = open_head(&src)?;
        let opts = opts.for_file(&sb);
        // Known by here: the superblock was refused otherwise (`pick_super`).
        let chunk = crate::format::chunk_of(sb.flags)
            .ok_or_else(|| corrupt("the superblock names no chunk size"))?;
        let sec_len = sb.key_stored as usize;
        if sec_len < flatindex::HEADER_BYTES {
            return Err(crate::Error::from(corrupt(
                "the key index is shorter than its header",
            )));
        }
        // A segment's extension, when present, carries the section header
        // and every offset the open needs, so nothing below reads the
        // section's own header.
        let hb = match &ext {
            Some(x) => x.header,
            None => {
                let mut hb = [0u8; flatindex::HEADER_BYTES];
                src.read_at(sb.key_off, &mut hb)?;
                hb
            }
        };
        let hdr = flatindex::Header::parse(&hb).ok_or_else(|| {
            corrupt(
                "the key index is not the flat format this reader understands (an older varint \
                 index, or damage in its header)",
            )
        })?;
        index_of_magic(&sb, hdr.key_hash)?;
        // Every region a walk will address, checked against the section now,
        // so a damaged offset fails the open rather than a read.
        if flatindex::regions_apart(&hb, sec_len).is_none() {
            return Err(crate::Error::from(corrupt(
                "the key index header names a region outside its section, or two over each other",
            )));
        }
        if let Some(x) = &ext {
            ext_in_place(x, &hdr, &sb, src.len())?;
        }
        let (foff, flen) = fence_region(&hdr, sec_len)?;
        // The fence: from the head reserve's copy when the writer left one,
        // checked against the CRC the extension carries; else from the
        // section, verified through its pieces below.
        let mut fence = Vec::new();
        let mut fence_from_section = flen > 0;
        if let Some((o, l, crc)) = ext.and_then(|x| x.fence_copy) {
            if l as usize == flen && flen > 0 {
                fence = crate::bytes::zeroes(flen)?;
                src.read_at(o, &mut fence)?;
                if block::crc32(&fence) != crc {
                    return Err(crate::Error::from(corrupt(
                        "the fence copy in the head reserve does not match its checksum",
                    )));
                }
                fence_from_section = false;
            }
        }
        named_row(hdr.crc_off)?;
        let mut crcs = Vec::new();
        if opts.verify_index {
            let n = row_len(&hdr, sec_len, sb.key_off)?;
            crcs = crate::bytes::zeroes(n)?;
            let row_at = match ext.and_then(|x| x.row_copy) {
                Some(o) => o,
                None => at(sb.key_off, hdr.crc_off)?,
            };
            src.read_at(row_at, &mut crcs)?;
        }
        let (toff, tlen) = ext
            .and_then(|x| x.table_copy)
            .unwrap_or((sb.blk_off, sb.blk_stored));
        // Before its length is a `usize`, which holds less in the browser.
        in_object(&[(toff, tlen)], src.len())?;
        let blk = Sec::read(&src, toff, tlen as usize)?;
        let blocks = MappedBlocks::parse(blk.get(&src)?)
            .ok_or_else(|| corrupt("the block table is not readable"))?;
        let verified: Vec<u64> =
            crate::bytes::zeroes((blocks.len() * block::MAX_CHUNK_CRCS).div_ceil(64))?;
        let pieces = if crcs.is_empty() { 0 } else { crcs.len() / 4 };
        // The directory whole, when asked: four bytes a key, and every
        // later lookup plans its records with no dependent read.
        let mut dir_from_section = opts.resident_directory;
        let mut dir = None;
        if let (true, Some((o, crc))) = (opts.resident_directory, ext.and_then(|x| x.dir_copy)) {
            let mut raw = crate::bytes::zeroes(hdr.nkeys * 4)?;
            src.read_at(o, &mut raw)?;
            if block::crc32(&raw) != crc {
                return Err(crate::Error::from(corrupt(
                    "the directory copy in the head reserve does not match its checksum",
                )));
            }
            dir = Some(words_of(&raw)?);
            dir_from_section = false;
        }
        let mut sp = SparseBlob {
            blob: Blob {
                src,
                generation: hdr.generation,
                index: Index::Sparse(SparseIndex {
                    off: sb.key_off,
                    len: sec_len,
                    hdr,
                    fence,
                    crcs,
                    verified: (0..pieces.div_ceil(64))
                        .map(|_| AtomicU64::new(0))
                        .collect(),
                    dir,
                    from_ext: ext.is_some(),
                    head: hb,
                }),
                blk,
                blocks,
                timestamp: sb.timestamp,
                block_sums: sb.flags & crate::format::SB_NO_BLOCK_SUMS == 0,
                opts,
                verified: verified.into_iter().map(AtomicU64::new).collect(),
                open_ahead: (0, 0),
                id: ReaderId::next(),
                chunk,
                shared: std::sync::OnceLock::new(),
                decodes: AtomicU64::new(0),
                #[cfg(debug_assertions)]
                advised_random: std::sync::atomic::AtomicBool::new(false),
            },
        };
        // What the section alone holds is taken out of it verified: the
        // header, which said where everything is and is held to the verified
        // one, unless the extension supplied it; the fence unless a copy
        // did; and the directory if it is to be resident and no copy was.
        let mut room = flatindex::Aligned::zeroed(0)?;
        if ext.is_none() && sp.checked(0, flatindex::HEADER_BYTES, &mut room)? != hb {
            return Err(crate::Error::from(corrupt(
                "the key index header is not the one its checksum covers",
            )));
        }
        let mut fence = Vec::new();
        if fence_from_section {
            fence = crate::bytes::zeroes(flen)?;
            fence.copy_from_slice(sp.checked(foff, flen, &mut room)?);
        }
        let mut dir = None;
        if dir_from_section {
            dir = Some(words_of(sp.checked(
                hdr.dir_off,
                hdr.nkeys * 4,
                &mut room,
            )?)?);
        }
        if let Index::Sparse(s) = &mut sp.blob.index {
            if fence_from_section {
                s.fence = fence;
            }
            if dir_from_section {
                s.dir = dir;
            }
            // The checksum row covers what lies ahead of it.
            let end = flatindex::fence_end(&s.fence, &s.hdr).unwrap_or(0);
            if end > s.hdr.crc_off as u64 {
                return Err(crate::Error::from(corrupt(if end > sec_len as u64 {
                    "the key index names a fence outside its section"
                } else {
                    "the key index's fence runs past what its checksums cover"
                })));
            }
        }
        sp.blob.blocks_apart()?;
        Ok(sp)
    }

    /// The section's bytes `[rel, rel + len)`, held to the row: as the source
    /// lends them, each piece under them verified once, or else out of
    /// `room`, into which the pieces under them are read whole -- the source
    /// holds them, because every plan is rounded to pieces -- and verified
    /// there at every call. A source that fetches need not answer twice with
    /// the same bytes, so the bytes verified are the ones handed out.
    fn checked<'a>(
        &'a self,
        rel: usize,
        len: usize,
        room: &'a mut flatindex::Aligned,
    ) -> Result<&'a [u8]> {
        let s = self.sp();
        let src = &self.blob.src;
        if len == 0 {
            return Ok(&[]);
        }
        let at = s.off + rel as u64;
        let lent = src
            .slice_at(at, len)
            .filter(|sl| flatindex::placed_as_in_file(sl, at) && lies_aligned(s.off));
        if s.crcs.is_empty() {
            return match lent {
                Some(sl) => Ok(sl),
                None => {
                    *room = flatindex::Aligned::zeroed(len)?;
                    src.read_at(at, room)?;
                    Ok(room)
                }
            };
        }
        if rel.checked_add(len).is_none_or(|end| end > s.hdr.crc_off) {
            return Err(corrupt("the key index names bytes its checksums miss"));
        }
        // Pieces are object pages: piece p of this section is page
        // (first_page + p) intersected with the section's content.
        let piece = 1u64 << s.hdr.piece_shift;
        let first_page = s.off / piece;
        let end = s.off + s.hdr.crc_off as u64;
        let p0 = (at / piece - first_page) as usize;
        let p1 = ((at + len as u64).div_ceil(piece) - first_page) as usize;
        let start = |p: usize| ((first_page + p as u64) * piece).clamp(s.off, end);
        let holds = |p: usize, held: &[u8]| -> Result<()> {
            let want = flatindex::piece_crc(&s.crcs, p)
                .ok_or_else(|| corrupt("the key index checksum row is short"))?;
            if block::crc32(held) != want {
                return Err(corrupt(&format!(
                    "key index checksum mismatch in piece {p}"
                )));
            }
            // What of the header lies in this piece: all of it in the first,
            // but where the section begins just short of a page's end.
            let from = (start(p) - s.off) as usize;
            if let Some(head) = s.head.get(from..) {
                let n = held.len().min(head.len());
                if held[..n] != head[..n] {
                    return Err(copy_differs("header words"));
                }
            }
            Ok(())
        };
        if let Some(sl) = lent {
            for p in p0..p1 {
                let (word, bit) = (&s.verified[p / 64], 1u64 << (p % 64));
                if word.load(AtomicOrdering::Relaxed) & bit != 0 {
                    continue;
                }
                let (from, n) = (start(p), (start(p + 1) - start(p)) as usize);
                let held = src
                    .slice_at(from, n)
                    .ok_or_else(|| short(from, n, src.len()))?;
                holds(p, held)?;
                word.fetch_or(bit, AtomicOrdering::Relaxed);
            }
            return Ok(sl);
        }
        let from = start(p0);
        *room = flatindex::Aligned::zeroed((start(p1) - from) as usize)?;
        src.read_at(from, room)?;
        for p in p0..p1 {
            holds(
                p,
                &room[(start(p) - from) as usize..(start(p + 1) - from) as usize],
            )?;
        }
        let skip = (at - from) as usize;
        Ok(&room[skip..skip + len])
    }

    fn sp(&self) -> &SparseIndex {
        match &self.blob.index {
            Index::Sparse(s) => s,
            Index::Flat { .. } => unreachable!("a SparseBlob holds a sparse index"),
        }
    }

    /// Distinct keys in the file.
    pub fn keys(&self) -> usize {
        self.blob.keys()
    }

    /// The byte source, for a caller that has to ensure a plan against it
    /// before a walk -- the shape `cache.mjs` has in the browser.
    pub fn source(&self) -> &B {
        &self.blob.src
    }

    /// Bytes of the key index the reader addresses, held or not.
    pub fn index_bytes(&self) -> usize {
        self.blob.index_bytes()
    }

    /// The generation of the checkpoint this reader opened, and when it
    /// was written, in seconds since the Unix epoch.
    pub fn version(&self) -> (u64, u64) {
        self.blob.version()
    }

    /// Whether the section carries a fence. Without one every range plan
    /// spans the whole dictionary -- correct, and not cheap.
    pub fn has_fence(&self) -> bool {
        let s = self.sp();
        flatindex::FenceView::parse(&s.fence, &s.hdr).is_some()
    }

    /// The ranks a range's keys can occupy, at fence granularity: `[r0, r1)`
    /// holds every key in `lo..hi` and at most one stride more at each end.
    /// Where the fence and not the dictionary's end stops it below `hi`, the
    /// rank at `r1` is one of them too, for the walk to see that its key is
    /// none of the range's.
    fn rank_window(&self, lo: &[u8], hi: Option<&[u8]>) -> (usize, usize) {
        let s = self.sp();
        let n = s.hdr.nkeys;
        let Some(fv) = flatindex::FenceView::parse(&s.fence, &s.hdr) else {
            return (0, n);
        };
        let r0 = fv.window(lo, n).0;
        let r1 = match hi {
            Some(h) => fv.window(h, n).1.min(n).max(r0),
            None => n,
        };
        (r0, (r1 + 1).min(n))
    }

    /// Phase one of a range plan: the directory slice for `lo..hi` (`None`
    /// above means to the end of the dictionary). Absolute, merged, and it
    /// reads nothing to produce.
    pub fn dictionary_plan(&self, lo: &[u8], hi: Option<&[u8]>) -> Vec<(u64, u64)> {
        let s = self.sp();
        if s.hdr.nkeys == 0 {
            // For the walk to see the header that says so (`dictionary_walk`).
            let mut v = vec![(s.off, flatindex::HEADER_BYTES as u64)];
            round_to_pieces(&mut v, s.off, &s.hdr);
            return v;
        }
        let (r0, r1) = self.rank_window(lo, hi);
        if s.dir.is_some() {
            return Vec::new();
        }
        let entries = r1 - r0 + usize::from(r1 < s.hdr.nkeys);
        let mut v = vec![(
            s.off + s.hdr.dir_off as u64 + r0 as u64 * 4,
            entries as u64 * 4,
        )];
        round_to_pieces(&mut v, s.off, &s.hdr);
        merge_ranges(&mut v);
        v
    }

    /// Whether the directory was fetched at open (`resident_directory`), so
    /// phase one of every range plan is empty.
    pub fn directory_resident(&self) -> bool {
        self.sp().dir.is_some()
    }

    /// Whether the open planned itself from the superblock extension a
    /// segment writes, rather than from the section's own header.
    pub fn opened_from_extension(&self) -> bool {
        self.sp().from_ext
    }

    fn dir_slice(&self, r0: usize, r1: usize) -> Result<Vec<u32>> {
        let s = self.sp();
        let entries = r1 - r0 + usize::from(r1 < s.hdr.nkeys);
        if let Some(d) = &s.dir {
            let mut words = crate::bytes::zeroes(entries)?;
            words.copy_from_slice(&d[r0..r0 + entries]);
            return Ok(words);
        }
        let mut room = flatindex::Aligned::zeroed(0)?;
        words_of(self.checked(s.hdr.dir_off + r0 * 4, entries * 4, &mut room)?)
    }

    /// The record bytes ranks `[r0, r1)` occupy, from their directory
    /// entries: absolute start, length, and the record-relative base.
    fn record_span(&self, r0: usize, r1: usize, d: &[u32]) -> Result<(u64, usize, usize)> {
        let s = self.sp();
        let h = &s.hdr;
        let recs_abs = s.off + h.recs_off as u64;
        if r1 == r0 {
            return Ok((recs_abs, 0, 0));
        }
        let m = r1 - r0;
        if d.windows(2).any(|w| w[0] >= w[1]) {
            return Err(out_of_place());
        }
        let start = d[0] as usize;
        let end = if r1 < h.nkeys {
            d[m] as usize
        } else {
            h.recs_cap
        };
        if end < start || end > h.recs_cap {
            return Err(corrupt(
                "the directory names records outside the record region",
            ));
        }
        Ok((recs_abs + start as u64, end - start, start))
    }

    /// Phase two: the record bytes for `lo..hi`. Needs phase one's bytes
    /// resident, and reads exactly them. Absolute, merged.
    pub fn dictionary_plan_records(
        &self,
        lo: &[u8],
        hi: Option<&[u8]>,
    ) -> crate::Result<Vec<(u64, u64)>> {
        let (r0, r1) = self.rank_window(lo, hi);
        let d = self.dir_slice(r0, r1)?;
        let (abs, len, _) = self.record_span(r0, r1, &d)?;
        let mut v = vec![(abs, len as u64)];
        round_to_pieces(&mut v, self.sp().off, &self.sp().hdr);
        merge_ranges(&mut v);
        Ok(v)
    }

    /// Every key in `lo..hi` in key order, with its extents and inline tail,
    /// reading exactly the two plans. `f` returns false to stop. Returns how
    /// many keys it handed out.
    pub fn dictionary_walk<F: FnMut(&[u8], &[Ext], &[u8]) -> bool>(
        &self,
        lo: &[u8],
        hi: Option<&[u8]>,
        mut f: F,
    ) -> crate::Result<usize> {
        if self.sp().hdr.nkeys == 0 {
            // No key by the header this reader opened by, which may be a
            // copy: said by the section's own, held to it as it is read.
            self.checked(
                0,
                flatindex::HEADER_BYTES,
                &mut flatindex::Aligned::zeroed(0)?,
            )?;
            return Ok(0);
        }
        let (r0, r1) = self.rank_window(lo, hi);
        let d = self.dir_slice(r0, r1)?;
        let (abs, len, base) = self.record_span(r0, r1, &d)?;
        // The records: lent when the source lends them as the file lays
        // them out, else in bytes aligned by their type, because extents are
        // borrowed in place (`Sec`).
        let mut room = flatindex::Aligned::zeroed(0)?;
        let buf = self.checked((abs - self.sp().off) as usize, len, &mut room)?;
        let mut out = 0usize;
        let mut prev: Option<&[u8]> = None;
        let record = |r: usize| {
            let off = (d[r - r0] as usize)
                .checked_sub(base)
                .ok_or_else(|| corrupt("a directory entry points below the planned span"))?;
            let (key, exts, tail, len) = flatindex::parse_record(buf, off)
                .ok_or_else(|| corrupt("a dictionary record does not decode"))?;
            // Where the next begins or before, as every reader asks
            // (`FlatIndex::at_full_in`).
            if d.get(r - r0 + 1)
                .is_some_and(|&n| off + len > n as usize - base)
            {
                return Err(corrupt("a record runs on into the next"));
            }
            Ok::<_, Error>((key, exts, tail))
        };
        // The window's last key: the dictionary's, or the one the fence says
        // is no key of the range's (`rank_window`). One that is stands for
        // others past it, which would go unsaid. Before any key is handed.
        if let (Some(h), true) = (hi, r1 > r0 && r1 < self.sp().hdr.nkeys) {
            if record(r1 - 1)?.0 < h {
                return Err(fence_misnames());
            }
        }
        // The fence says the window's first key is below `lo`: one that is
        // not is another rank's, and the keys before it would go unsaid.
        for r in r0..r1 {
            let (key, exts, tail) = record(r)?;
            if prev.is_some_and(|p| p >= key) {
                return Err(crate::Error::from(corrupt(
                    "the dictionary is out of key order",
                )));
            }
            prev = Some(key);
            if key < lo {
                continue;
            }
            if r == r0 && r0 > 0 {
                return Err(fence_misnames());
            }
            if hi.is_some_and(|h| key >= h) {
                break;
            }
            out += 1;
            if !f(key, &exts, tail) {
                break;
            }
        }
        Ok(out)
    }

    /// `dictionary_walk` reduced to what a ranking wants: each key and its
    /// record count, summed from the extents, and how many keys were handed
    /// over. A record with no value is no key of it, as for `Blob::scan`.
    /// No block is touched.
    pub fn dictionary_counts<F: FnMut(&[u8], u64) -> bool>(
        &self,
        lo: &[u8],
        hi: Option<&[u8]>,
        mut f: F,
    ) -> crate::Result<usize> {
        let mut handed = 0usize;
        self.dictionary_walk(lo, hi, |k, exts, _| {
            let n: u64 = exts.iter().map(|e| u64::from(e.records())).sum();
            if n == 0 {
                return true;
            }
            handed += 1;
            f(k, n)
        })?;
        Ok(handed)
    }

    /// The data ranges a key's extents reach; `read_exts` then reads them.
    pub fn ranges_for_exts(&self, exts: &[Ext]) -> crate::Result<Vec<(u64, u64)>> {
        self.blob.ranges_for_exts(exts)
    }

    /// Every value in `exts`, in order, `tail` being the one `exts` came
    /// with (`Blob::read_exts`). Returns how many.
    pub fn read_exts<F: FnMut(&[u8])>(
        &self,
        exts: &[Ext],
        tail: &[u8],
        f: F,
    ) -> crate::Result<u64> {
        self.blob.read_exts(exts, tail, f)
    }
}

/// What a segment's key section is held to as its reads touch it
/// (`Blob::open_checked_as_read`): a range of the file that meets the
/// section has the pieces under it verified against the row first, and is
/// refused where one fails.
#[cfg(not(target_family = "wasm"))]
struct KeyPieces {
    off: u64,
    len: usize,
    checks: std::sync::Arc<flatindex::PieceChecks>,
}

#[cfg(not(target_family = "wasm"))]
impl crate::bytes::LendCheck for KeyPieces {
    fn source<'a>(
        &'a self,
        whole: &'a [u8],
        off: u64,
        len: usize,
        ask: &dyn Fn(u64, usize) -> bool,
    ) -> Option<&'a [u8]> {
        let end = off.saturating_add(len as u64);
        let sec_end = self.off.saturating_add(self.len as u64);
        if end <= self.off || off >= sec_end {
            return Some(whole);
        }
        let sec = whole.get(self.off as usize..sec_end as usize)?;
        let a = off.saturating_sub(self.off) as usize;
        let b = (end.min(sec_end) - self.off) as usize;
        self.checks
            .ensure(sec, a, b, |x, y| ask(self.off + x as u64, y - x))
            .then_some(whole)
    }
}

#[cfg(not(target_family = "wasm"))]
impl Blob<crate::bytes::MmapBytes> {
    /// A segment's reader whose key section is verified a piece at the
    /// first read that touches it, where `open_with` verifies every piece
    /// before it returns: the mapping is lent as a paged one is, each range
    /// held to its pieces' words first (`MmapBytes::checked`), so a reader
    /// of it reads by the piece, and the checks are handed back for the
    /// counts and the damage a caller asks about. A source already lent by
    /// the piece, or a section with no row, is opened as `open_with` opens
    /// it, with no checks. Its reader is the engine's: scanned through
    /// `scan_either`, as a paged mapping is, where `scan` refuses it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn open_checked_as_read(
        src: crate::bytes::MmapBytes,
        opts: BlobOptions,
    ) -> crate::Result<(Self, Option<std::sync::Arc<flatindex::PieceChecks>>)> {
        // Opened unverified, then its source made the checked one in place
        // (`check_as_read`): `open_with` stays the one open, whose callers
        // are what they were.
        let mut blob = Blob::open_with(
            src,
            BlobOptions {
                verify_index: false,
                ..opts
            },
        )?;
        let checks = blob.check_as_read(opts, None)?;
        Ok((blob, checks))
    }

    /// This reader with its source lent on the bounds check alone, over the
    /// mapping it has: what a reader checked as it is read (`check_as_read`)
    /// is once every piece has held its word. The same reader otherwise --
    /// its identity, what it parsed and the chunks it verified -- since
    /// every offset and every address taken of the one is the other's.
    /// `None` for a source with no mapped file under it, and for a sparse
    /// index, which no store reads.
    pub(crate) fn plain(&self) -> Option<Self> {
        // Taken apart by name, so that a field added is said to be carried
        // or made again here.
        let Blob {
            src,
            index,
            blk,
            blocks,
            generation,
            timestamp,
            block_sums,
            opts,
            verified,
            open_ahead,
            id,
            chunk,
            shared,
            decodes,
            #[cfg(debug_assertions)]
            advised_random,
        } = self;
        let Index::Flat { key, idx } = index else {
            return None;
        };
        let word = |w: &AtomicU64| AtomicU64::new(w.load(AtomicOrdering::Relaxed));
        Some(Blob {
            src: src.plain()?,
            index: Index::Flat {
                key: key.clone(),
                idx: idx.clone(),
            },
            blk: blk.clone(),
            blocks: *blocks,
            generation: *generation,
            timestamp: *timestamp,
            block_sums: *block_sums,
            opts: *opts,
            verified: verified.iter().map(word).collect(),
            open_ahead: *open_ahead,
            id: id.again(),
            chunk: *chunk,
            shared: shared.clone(),
            decodes: word(decodes),
            #[cfg(debug_assertions)]
            advised_random: std::sync::atomic::AtomicBool::new(
                advised_random.load(AtomicOrdering::Relaxed),
            ),
        })
    }

    /// Up to `max` pieces of the key section that `checks` has not
    /// verified, each lent through the source (`check_as_read`), which
    /// verifies a piece before it lends it: what a background verify does
    /// so that a reader returns to the plain mapping without waiting for
    /// reads to touch every piece. The pieces are taken `per_ask` at a
    /// time, each run's span asked of the kernel (`MADV_WILLNEED`) once, where
    /// its pages are not resident, just before the walk touches it. The
    /// touch that follows reads whatever the kernel did not: the read an
    /// ask starts lands after the call returns, so a count of the span's
    /// pages between the ask and the touch cannot tell an ask that fell
    /// short from one still in flight, and read so it asked every run
    /// twice. The walk reads every page of
    /// it in order, and a segment in a phase of point reads is advised
    /// random, under which the walk read its span a page a fault -- 30,138
    /// faults for 123 MB of a store of a million keys, every one 4,096
    /// bytes, where the asks were made only past the last-level cache. No
    /// run is asked before the one ahead of it is touched, so a read issued
    /// while the verify runs queues behind one run's span at most. The
    /// pieces taken, the bytes asked for, and the asks made.
    #[doc(hidden)]
    pub fn verify_key_pieces(
        &self,
        checks: &flatindex::PieceChecks,
        max: usize,
        per_ask: usize,
    ) -> (usize, u64, u32) {
        let Index::Flat { key, idx } = &self.index else {
            return (0, 0, 0);
        };
        let off = key.off();
        let todo: Vec<(usize, usize)> = flatindex::pieces(idx.crc_off, idx.piece_shift, off)
            .enumerate()
            .filter(|(i, _)| !checks.is_verified(*i))
            .take(max)
            .map(|(_, r)| r)
            .collect();
        let (mut asked, mut asks) = (0u64, 0u32);
        for run in todo.chunks(per_ask.max(1)) {
            let (Some(&(a, _)), Some(&(_, b))) = (run.first(), run.last()) else {
                continue;
            };
            let (from, len) = (off + a as u64, b - a);
            if self.src.resident_share(from, len).unwrap_or(0.0) < 1.0 {
                asked += self.src.advise_willneed(from, len) as u64;
                asks += 1;
            }
            for &(a, b) in run {
                let _ = self.src.slice_at(off + a as u64, b - a);
            }
        }
        (todo.len(), asked, asks)
    }

    /// Piece checks of this reader's key section, none verified: what a
    /// form build verifies through where nothing else checks the section
    /// (`KeyCheck::Never`, `db::zfile::KeyVerify`). `None` for a section with no
    /// checksum row.
    pub(crate) fn key_piece_checks(&self) -> Option<flatindex::PieceChecks> {
        match &self.index {
            Index::Flat { key, idx } if idx.crc_off != 0 => Some(flatindex::PieceChecks::new(
                idx.crc_off,
                idx.piece_shift,
                key.off(),
            )),
            _ => None,
        }
    }

    /// The key section held to its checksum row through `checks`, the
    /// segment's own piece checks another reader of the same file made
    /// (`db::zfile::KeyVerify::Through`): the pieces they have not verified
    /// hashed, each verified one passed by a bit, and a failure theirs, kept
    /// for the store as a read's would be. Checks of another section's shape
    /// verify nothing here: the section is then verified whole.
    pub(crate) fn verify_through(&self, checks: &flatindex::PieceChecks) -> Result<()> {
        let Index::Flat { key, idx } = &self.index else {
            return Ok(());
        };
        if idx.crc_off == 0 {
            return Ok(());
        }
        let (off, len) = (key.off(), key.len());
        let sec = self
            .src
            .slice_at(off, len)
            .ok_or_else(|| short(off, len, self.src.len()))?;
        let fresh;
        let checks = if checks.is_of(idx.crc_off, idx.piece_shift, off) {
            checks
        } else {
            fresh = flatindex::PieceChecks::new(idx.crc_off, idx.piece_shift, off);
            &fresh
        };
        if checks.ensure(sec, 0, idx.crc_off, |_, _| false) {
            Ok(())
        } else {
            let p = checks.failed().unwrap_or(0);
            Err(corrupt(&format!(
                "key index checksum mismatch in piece {p}"
            )))
        }
    }

    /// Every byte a read could need read here, in the order it stands: over a
    /// source that checks what it lends (`Bytes::authenticated`) the file from
    /// its first byte to its last, and otherwise every run of the records held
    /// to the block table (`runs_lie_in_blocks`) and then each value block, held
    /// to its checksums, where the reader was opened to verify them and the file
    /// has them, and to its decode. How many bytes of blocks were read: one whose
    /// bytes nothing could find damaged is not, and its entry in the table is held
    /// to the checksum it has (`entry_sum`) and to a place in the file.
    /// `rest` is called between the reads, where nothing lent is held.
    ///
    /// The file whole, and not the parts a reader asks for, since a reader
    /// takes a part that is not lent for one that is not there wherever a file
    /// may do without it: a chunk that holds nothing but rows of the blocks'
    /// checksums fails no read of a block (`verify`).
    #[cfg(not(target_family = "wasm"))]
    #[cold]
    #[inline(never)]
    pub(crate) fn reads_whole(&self, rest: &dyn Fn()) -> Result<u64> {
        let mut walk = Behind {
            src: &self.src,
            from: 0,
            asked: 0,
        };
        let mut read = 0;
        if self.src.authenticated() {
            let len = self.src.len();
            while read < len {
                let n = (len - read).min(CHECK_STRETCH as u64);
                walk.ahead(read, read + n);
                if self.src.slice_at(read, n as usize).is_none() {
                    return Err(corrupt("a part of it does not read"));
                }
                rest();
                read += n;
                walk.done(read);
            }
            return Ok(read);
        }
        self.runs_lie_in_blocks()?;
        let sums = self.opts.verify_checksums && self.block_sums;
        for block in 0..self.blocks() as u32 {
            let loc = self.loc_of(block)?;
            let end = loc.off.saturating_add(u64::from(loc.stored));
            if !sums && loc.is_plain() {
                if end > self.src.len() {
                    return Err(short(loc.off, loc.stored as usize, self.src.len()));
                }
                if !self.entry_sum(block) {
                    return Err(corrupt("a block's table entry is not as it was written"));
                }
                continue;
            }
            walk.ahead(loc.off, end);
            let whole = Ext {
                block,
                off: 0,
                len: loc.uncompressed,
                last: 0,
                count: 1,
            };
            self.with_extent(whole, |_| Ok(()))?;
            rest();
            walk.done(end);
            read += u64::from(loc.stored);
        }
        Ok(read)
    }

    /// Every run of every record held to the block table as a read of it is:
    /// its block is there, and the run ends within it. The table has no
    /// checksum of its own, and an entry that says less than its block holds
    /// passes every checksum it leaves: what the records name says it, in the
    /// key section, whose row the caller had verified. No value is touched.
    ///
    /// Not walked where the superblock, behind its own checksum, gives the
    /// table room for no block: the records were written with none to name.
    #[cfg(not(target_family = "wasm"))]
    fn runs_lie_in_blocks(&self) -> Result<()> {
        if self.blk.len() <= flatindex::block_table_len(0) {
            return Ok(());
        }
        let walk = self
            .flat()
            .and_then(|(sec, idx)| idx.regions(sec).map(|(recs, dir)| (idx, recs, dir)));
        let mut rank = 0;
        while let Some(exts) = match walk {
            Some((idx, recs, dir)) => idx.at_full_in(recs, dir, rank).map(|(_, e, _)| e),
            None => self.exts_at(rank).map(|(_, e)| e),
        } {
            for e in exts.iter().filter(|e| !e.is_inline()) {
                let held = self.loc_of(e.block)?.uncompressed;
                if e.off.checked_add(e.len).is_none_or(|end| end > held) {
                    return Err(corrupt("extent runs past its block"));
                }
            }
            rank += 1;
        }
        self.walk_ends(rank, rank).map(|_| ())
    }

    /// `open_checked_as_read` after the open, in place: a reader opened with
    /// its key section unverified has its source made the checked one and
    /// the pieces its open's parse read verified, where `opts` asks for
    /// the section verified (`BlobOptions::verify_index`). A section with
    /// no row, a source that has checked what it lends
    /// (`Bytes::authenticated`) and a reader not asked to verify are left
    /// as they are, with no checks; a source that cannot be made the
    /// checked one has every piece verified here, as `open_with` would.
    /// `carried` is the checks another reader of the same file made, a
    /// promotion's old name's: taken where they are of this section, so
    /// that what it verified and what failed under them stands.
    #[doc(hidden)]
    pub fn check_as_read(
        &mut self,
        opts: BlobOptions,
        carried: Option<std::sync::Arc<flatindex::PieceChecks>>,
    ) -> crate::Result<Option<std::sync::Arc<flatindex::PieceChecks>>> {
        let (off, len, idx) = match &self.index {
            Index::Flat { key, idx } if idx.crc_off != 0 && opts.verify_index => {
                (key.off(), key.len(), idx)
            }
            _ => return Ok(None),
        };
        if self.src.authenticated() {
            return Ok(None);
        }
        let checks = match carried {
            Some(c) if c.is_of(idx.crc_off, idx.piece_shift, off) => c,
            _ => std::sync::Arc::new(flatindex::PieceChecks::new(
                idx.crc_off,
                idx.piece_shift,
                off,
            )),
        };
        let mismatch = |checks: &flatindex::PieceChecks| {
            let p = checks.failed().unwrap_or(0);
            corrupt(&format!("key index checksum mismatch in piece {p}"))
        };
        let ranges = idx.parsed_ranges(len);
        let crc_off = idx.crc_off;
        let head = open_head(&self.src)?;
        let sec = self
            .src
            .slice_at(off, len)
            .ok_or_else(|| short(off, len, self.src.len()))?;
        for (a, b) in ranges {
            if !checks.ensure(sec, a, b, |_, _| false) {
                return Err(crate::Error::from(mismatch(&checks)));
            }
        }
        // Behind the header's own checksum, which says which of the two is
        // damaged.
        if let (sb, Some(x)) = &head {
            ext_holds(&self.src, sec, sb, x, false)?;
        }
        let check = std::sync::Arc::new(KeyPieces {
            off,
            len,
            checks: checks.clone(),
        });
        if !self.src.check_in_place(check) {
            // Lent as it lies: every piece verified now.
            let sec = self
                .src
                .slice_at(off, len)
                .ok_or_else(|| short(off, len, self.src.len()))?;
            if !checks.ensure(sec, 0, crc_off, |_, _| false) {
                return Err(crate::Error::from(mismatch(&checks)));
            }
            return Ok(None);
        }
        self.opts.verify_index = opts.verify_index;
        Ok(Some(checks))
    }
}
