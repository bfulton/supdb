//! A key index that is read where it lies instead of rebuilt on open.
//!
//! The index is an open addressed hash of (tag, record offset) over a flat
//! blob of records, with a directory of the records in key order beside it.
//! An open decodes none of it, so its time does not grow with the keys, and
//! the bytes are the file's own pages, shared by every process that maps it.
//!
//! Two things this format pays for deliberately:
//!
//!   * **It is stored uncompressed.** A compressed section has to be
//!     decompressed into a buffer, and a buffer per reader is exactly what a
//!     mapped index exists to avoid. The cost is file size, and it is paid
//!     knowingly: a reader shares the mapping and decodes nothing.
//!   * **It is native-endian.** Extents are read as `&[Ext]` straight out of
//!     the mapping with no decode step at all, which is the whole point, and
//!     that means a file written on a little-endian machine is not readable on
//!     a big-endian one. LMDB makes the same trade for the same reason. The
//!     one exception is the compact record (`COMPACT`), whose single inline
//!     run is described by a four-byte header the reader turns into an
//!     extent: two loads and a shift where the extent was sixteen bytes of
//!     file a record, and `Exts` carries either kind.
//!
//! Every offset and length below comes out of a file that a corruption
//! experiment deliberately damages, so every one is checked against the bytes
//! actually present, and one that does not fit them answers `None`.

use crate::index::{Ext, Exts};

/// Sub-phases of `encode`, printed under `SUPDB_CKPT_PHASES`. Here beside
/// its caller, the writer half this module compiles on every target: in
/// `format` it was the one item there with no reader behind it.
fn enc_phase(what: &str, t: std::time::Instant) {
    if switch!("SUPDB_CKPT_PHASES") {
        eprintln!("      enc:{what} {:.4}s", t.elapsed().as_secs_f64());
    }
}

/// "SFIX", little-endian.
const MAGIC: u32 = 0x5849_4653;
/// Version 4 keys the hash (`Seed`), its two words at `W_SEED`; version 3
/// hashed by FNV-1a (`key_hash`) and is still read. The records are laid
/// out alike in both (`REC_VERSION`).
const VERSION: u32 = 4;
/// The version before the hash was keyed, read by `key_hash`.
const VERSION_FNV: u32 = 3;
/// The record format's version, for a derived file that copies records
/// verbatim (`db::zpages`): its trailer names the version it copied from,
/// and an engine whose records are laid out otherwise does not attach it.
/// The one definition. The records did not change when the hash was keyed,
/// so it is the version before that, and a form file of either reads.
pub(crate) const REC_VERSION: u32 = VERSION_FNV;
/// The header's two words of the seed a version-4 section's hash is keyed
/// by (`Seed::words`).
const W_SEED: usize = 176;
/// Header size, padded so the hash region starts 8-byte aligned.
///
/// Version 1 was 128 and used every slot but the last. Version 2 adds the
/// fence, which needs three more. The version is bumped with the size: a
/// reader that took a v1 header for a v2 one would read the fence offset as a
/// record offset, and this repository has already shipped one misparse that
/// presented as file corruption.
pub(crate) const HEADER: usize = 192;
/// Bytes per hash slot: a tag in the top eight bits, a record offset below.
const SLOT: usize = 8;

/// A hash slot's bytes, for an ask of a slot's line from outside the
/// index (`FlatIndex::slot_table`).
pub(crate) const SLOT_BYTES: usize = SLOT;
/// The most of a record a point read asks for ahead of its header
/// (`FlatIndex::ask_record`): four lines, past which a value is read in
/// order and the core's own prefetch follows it.
const ASK_RECORD_MAX: usize = 256;

#[cfg(debug_assertions)]
thread_local! {
    static RECORDS_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Which walk a step past a key's own hash slot was taken in
/// (`slot_steps`).
#[derive(Clone, Copy)]
pub(crate) enum Steps {
    /// A segment's key index being built.
    Fill,
    /// A read of a segment's key index.
    Lookup,
    /// The live table's index: a put, a read, or a rebuild.
    Live,
}

static STEPS: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// One step past a key's own slot, counted where debug assertions are on
/// and compiled away where they are not, so that a walk pays nothing for
/// the count.
#[inline(always)]
pub(crate) fn count_step(kind: Steps) {
    if cfg!(debug_assertions) {
        STEPS[kind as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The steps past a key's own hash slot the process's walks have taken,
/// by walk: the building of segments' key indexes, the reads of them, and
/// the live table's puts, reads and rebuilds. Counted in a build with
/// debug assertions -- the tests' -- and zero in every other: what holds a
/// load, a flush and a read of keys chosen against the hash to the walk
/// random keys take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotSteps {
    /// Steps in building segments' key indexes.
    pub fill: u64,
    /// Steps in reading them.
    pub lookup: u64,
    /// Steps in the live table's puts, reads and rebuilds.
    pub live: u64,
}

/// The process's `SlotSteps` so far.
pub fn slot_steps() -> SlotSteps {
    let at = |k: Steps| STEPS[k as usize].load(std::sync::atomic::Ordering::Relaxed);
    SlotSteps {
        fill: at(Steps::Fill),
        lookup: at(Steps::Lookup),
        live: at(Steps::Live),
    }
}

/// The records this thread's point reads asked for ahead of their headers
/// (`FlatIndex::ask_record`), counted in a
/// build with debug assertions -- the tests' -- and zero in every other,
/// so that a read pays nothing for the count: what holds the option to
/// firing, since an ask changes no answer.
pub fn records_asked() -> u64 {
    #[cfg(debug_assertions)]
    {
        RECORDS_ASKED.with(|c| c.get())
    }
    #[cfg(not(debug_assertions))]
    {
        0
    }
}
/// The most of the hash table that may be occupied: three quarters.
const HASH_LOAD_NUM: usize = 3;
const HASH_LOAD_DEN: usize = 4;
/// Records are 4-aligned so an extent array can be borrowed as `&[Ext]`.
const REC_ALIGN: usize = 4;
/// Bytes per extent record: five little-endian u32s, `Ext`'s layout.
const EXT_BYTES: usize = std::mem::size_of::<Ext>();

/// The alignment a section's bytes are read at in place: the block table's
/// entries (`BlockRec`) and a record's extents (`Ext`) are viewed where they
/// lie, and a view of bytes not aligned for them is refused
/// (`MappedBlocks::parse`, `parse_record_tail`). The writer places every
/// section at a multiple of it in the file, so a mapping lends them
/// aligned; a reader holds a section it copies, or one lent at another
/// address, in [`Aligned`].
pub(crate) const SECTION_ALIGN: usize = {
    let (b, e) = (
        std::mem::align_of::<BlockRec>(),
        std::mem::align_of::<Ext>(),
    );
    if b > e {
        b
    } else {
        e
    }
};

/// Whether `bytes`, the file's from offset `off`, lie in memory as the file
/// lays them out to [`SECTION_ALIGN`]: where they do, every entry and extent
/// the writer aligned in the file is aligned where it is read.
#[inline]
pub(crate) fn placed_as_in_file(bytes: &[u8], off: u64) -> bool {
    (bytes.as_ptr() as usize)
        .wrapping_sub(off as usize)
        .is_multiple_of(SECTION_ALIGN)
}

/// Bytes at [`SECTION_ALIGN`] by their type: words, read as bytes. A
/// `Vec<u8>` is aligned as its allocator chooses, which is sixteen under a
/// native `malloc` and one under Miri, and a section read from one would
/// have its block table refused and its extents read as no record.
#[derive(Clone)]
pub(crate) struct Aligned {
    words: Vec<u64>,
    len: usize,
}

const _: () = assert!(std::mem::align_of::<u64>() >= SECTION_ALIGN);

/// A test's section, laid in memory as a file lays it out: the fixture's
/// premise, which a `Vec<u8>` holds only by its allocator's choice, held by
/// type and asserted here.
#[cfg(test)]
pub(crate) fn as_in_file(bytes: &[u8]) -> Aligned {
    let mut a = Aligned::zeroed(bytes.len()).unwrap();
    a.copy_from_slice(bytes);
    assert!(
        placed_as_in_file(&a, 0),
        "a fixture's section lies in memory as in the file"
    );
    a
}

impl Aligned {
    /// `len` zeroed bytes, or an error where the process has no room for
    /// them: the length is one out of a file.
    pub(crate) fn zeroed(len: usize) -> std::io::Result<Aligned> {
        Ok(Aligned {
            words: crate::bytes::zeroes(len.div_ceil(8))?,
            len,
        })
    }
}

impl std::ops::Deref for Aligned {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `words` holds at least `len` initialised bytes, any bit
        // pattern is a byte, and the borrow is `self`'s.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), self.len) }
    }
}

impl std::ops::DerefMut for Aligned {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `deref`, borrowed uniquely through `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.words.as_mut_ptr().cast::<u8>(), self.len) }
    }
}

/// Hash slots for `keys`: the smallest power of two that keeps the table at
/// or under a load of `HASH_LOAD_NUM` in `HASH_LOAD_DEN`.
///
/// Two things ride on the bound. It keeps an empty slot, where an insert
/// ends, and it keeps the probe of a key that is not there short; a lookup is
/// held to the capacity as well, whatever the file's table holds. And the
/// capacity is what the section costs: eight bytes a slot, every slot,
/// whether or not a key ever lands in it.
///
/// The rule was `cap >= keys * 2`. Rounded to a power of two that is not two
/// slots a key, it is between two and four: 290,000 keys took 1,048,576 slots,
/// 3.62 a key at 27.7% load, and 28.93 bytes a key of a segment that came to
/// 181.6. Three quarters is the same guarantee -- there is always an empty
/// slot -- at half the slots: the same segment takes 524,288, 55.3% load and
/// 14.46 bytes a key, and the store falls to 167.1.
///
/// What that buys is not the disk. A scan never reads a hash slot, so the
/// bytes come off the file without coming out of the scan's working set, and
/// the store crosses the page cache later: at thirty million keys under a
/// four gibibyte cap, scans went from 1,981,237 entries/s to 2,638,810, a
/// third faster, with faults a scan down from 1.14 to 0.88. In-core point
/// reads, which are what the extra slots were buying, did not move --
/// 1,016,175 ops/s against 999,432, inside the spread of either.
///
/// `nkeys > hash_cap` is refused at open, so a reader from before this reads
/// a smaller table without noticing: the capacity is a header field and the
/// probe masks with it, which is why this is a writer's choice and not a
/// format change.
fn hash_cap_for(keys: usize) -> Option<usize> {
    let want = keys.checked_mul(HASH_LOAD_DEN)?.div_ceil(HASH_LOAD_NUM);
    let mut cap = 1usize;
    while cap < want {
        cap = cap.checked_mul(2)?;
    }
    Some(cap.max(16))
}

/// The hash table `t` -- `mask + 1` slots of `SLOT` bytes, zeroed --
/// filled with the `n` keys `at` gives as (hash, record offset), each
/// placed by linear probing from its hash's home slot, in the order given.
/// The two writers of a section call this one function, so their bytes
/// agree. A fill in home-slot order, sorted first so the writes walked the
/// table forward, was tried against this and not kept: the fill is under
/// one percent of a seal's thread at three hundred thousand keys, and the
/// sort's own passes and scratch were not priced.
///
/// `lookahead` asks for each key `FILL_AHEAD` keys before its slot is
/// probed and hints its home slot to the core meanwhile: the probe is a
/// load at a random slot of a table that outgrows the core's own cache
/// at a few hundred thousand keys -- four megabytes at three hundred
/// thousand -- and four fifths of the time a streamed run's finish spent
/// in this loop was on that load. The keys are placed in the order given
/// either way, so the bytes are the plain fill's.
fn fill_hash(
    t: &mut [u8],
    mask: usize,
    n: usize,
    mut at: impl FnMut(usize) -> (u64, u32),
    lookahead: bool,
) {
    #[inline(always)]
    fn place(t: &mut [u8], mask: usize, h: u64, off: u32) {
        // The tag is forced non-zero so an occupied slot is never all zero,
        // which is what marks a slot empty.
        let tag = ((h >> 56) | 1) & 0xff;
        let packed = (tag << 56) | off as u64;
        let mut s = first_slot(h, mask);
        loop {
            let a = s * SLOT;
            if t[a..a + 8] == [0u8; 8] {
                t[a..a + 8].copy_from_slice(&packed.to_le_bytes());
                break;
            }
            s = (s + 1) & mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Fill);
        }
    }
    if !lookahead {
        for i in 0..n {
            let (h, off) = at(i);
            place(t, mask, h, off);
        }
        return;
    }
    let mut ring = [(0u64, 0u32); FILL_AHEAD];
    for (i, slot) in ring.iter_mut().enumerate().take(n) {
        *slot = at(i);
        prefetch_slot(t, mask, slot.0);
    }
    for i in 0..n {
        let (h, off) = ring[i % FILL_AHEAD];
        if i + FILL_AHEAD < n {
            let next = at(i + FILL_AHEAD);
            prefetch_slot(t, mask, next.0);
            ring[i % FILL_AHEAD] = next;
        }
        place(t, mask, h, off);
    }
}

/// Keys a lookahead fill asks for ahead of placing them: enough that a
/// slot's line has arrived from memory by the time its key is placed,
/// at a line's latency of a few hundred cycles over the loop's few dozen
/// a key.
const FILL_AHEAD: usize = 16;

/// The slot a key of hash `h` lands in, or a probe for it starts at, in a
/// table of `mask + 1` slots: the hash's low bits. The one definition, so
/// that a hint asked ahead of a probe (`prefetch_slot`, `FlatIndex::slot_pos`,
/// the engine's `Seg::slot_addr`) is for the probe's own slot.
#[inline(always)]
pub(crate) fn first_slot(h: u64, mask: usize) -> usize {
    (h as usize) & mask
}

/// A hint to fetch the line of hash `h`'s home slot in `t`; nothing is
/// read, and on any architecture but x86-64 nothing is done.
#[inline(always)]
fn prefetch_slot(t: &[u8], mask: usize, h: u64) {
    let a = (first_slot(h, mask)) * SLOT;
    debug_assert!(a + SLOT <= t.len());
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
        // SAFETY: a prefetch is a hint that faults on no address, and the
        // slot is inside the table.
        unsafe { _mm_prefetch(t.as_ptr().add(a) as *const i8, _MM_HINT_T0) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (t, a);
    }
}

/// Spare room left at the end of the record region, as a fraction of it.
///
/// This is what makes a checkpoint incremental. Growing a key's extent list
/// makes its record longer, so it cannot be edited where it lies -- but a new
/// copy can be written into the slack and published by storing its offset into
/// the key's existing hash slot, which is one aligned 8-byte write. No section
/// is rewritten, no superblock flips, and a reader either sees the old record
/// or the new one.
///
/// When the slack runs out the writer falls back to a full rewrite, which
/// reclaims every superseded record at the same time.
const SLACK_NUM: usize = 1;
const SLACK_DEN: usize = 2;

/// Every `stride`-th key, copied out contiguously, so an ordered seek can
/// binary-search a small hot array instead of the record region.
///
/// A seek was a binary search over the records themselves: about twenty probes
/// for a million keys, each landing at a scattered offset in a 36MB region,
/// each a cache miss. Measured, that is 1,637ns fixed per scan -- 61% of a
/// 50-entry scan and 44% of a 100-entry one -- while the per-entry walk costs
/// 20.8ns and is already competitive. The entire scan deficit against LMDB is
/// this seek; LMDB descends a B-tree in about three page touches.
///
/// The fence holds whole keys, not prefixes. The obvious encoding -- the first
/// eight bytes of each key -- is worthless on the keys this suite uses: they
/// are sixteen zero-padded ASCII digits, so for a million keys the first ten
/// bytes are identical on every one of them. Whole keys cost more space and
/// work for any key shape.
///
/// **The density is at its optimum and the rest of the seek is not the
/// fence's to give.** The stride was swept 32 (this policy's answer at 300k
/// keys) down to 1, every setting and LMDB in one process: the seek falls
/// only 1,171ns to 899ns and turns back up at stride 1, while the 50- and
/// 100-entry scans get monotonically *worse* (1,469 to 1,763ns, 1,854 to
/// 2,216ns) and the store grows 11%. A denser fence does not remove probes,
/// it moves them -- a binary search costs log2(nkeys) of them however the
/// two levels are cut, and at 300k keys both levels are already cold. What
/// is left is about twenty dependent cache misses against the three page
/// touches LMDB's descent pays, so the lever is fanout -- nodes searched
/// within a cache line -- and not stride. Sweeping this again will find the
/// same floor.
///
/// A test or a probe moves it by `SUPDB_FENCE_TARGET`, under the `testing`
/// feature alone: it changes what a writer puts on disk, so the library as
/// it ships reads no such thing.
#[cfg(feature = "testing")]
fn fence_target() -> usize {
    std::env::var("SUPDB_FENCE_TARGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(FENCE_TARGET)
}
#[cfg(not(feature = "testing"))]
#[inline(always)]
fn fence_target() -> usize {
    FENCE_TARGET
}
/// The keys a fence entry stands for, at most; see `fence_target`.
const FENCE_TARGET: usize = 16384;
const FENCE_MIN_STRIDE: usize = 16;

/// Stride for `n` keys: enough entries to narrow the search hard, few enough
/// that the fence stays small enough to sit in cache.
pub fn fence_stride(n: usize) -> usize {
    let want = n.div_ceil(fence_target()).max(FENCE_MIN_STRIDE);
    want.next_power_of_two()
}

/// The key section's checksum row: one CRC32C per piece of the section,
/// appended after the last region and named by two header words -- the
/// row's offset (zero when there is no row) and the piece shift. A piece is
/// the section's intersection with one 16 KiB page of the OBJECT, not a
/// 16 KiB span of the section: the sparse reader's host fetches whole object
/// pages, so verification then reads exactly the pages the host fetched and
/// never a byte more. The first piece is therefore short by the section's
/// offset within its page, which every caller passes as `base` (the
/// section's object offset modulo the piece). A section the store may edit in place
/// carries no row: a record is published there with one aligned store into
/// a mapping readers hold, and a piece checksum cannot be kept consistent
/// with that lock-free. Segments are write-once and always carry one.
pub const PIECE_SHIFT: u32 = 14;
const W_CRC_OFF: usize = 160;
const W_PIECE_SHIFT: usize = 168;

/// Number of pieces of a section `len` bytes long starting `base` bytes
/// into an object page.
pub fn piece_count(len: usize, shift: u32, base: u64) -> usize {
    let piece = 1u64 << shift;
    ((base % piece) as usize + len).div_ceil(piece as usize)
}

/// Bytes of the row for a section of `len` bytes starting `base` bytes into
/// an object page.
pub fn checksum_row_len(len: usize, shift: u32, base: u64) -> usize {
    piece_count(len, shift, base) * 4
}

/// The pieces of a section: `(start, end)` offsets within it, in order.
pub fn pieces(len: usize, shift: u32, base: u64) -> impl Iterator<Item = (usize, usize)> {
    let piece = 1usize << shift;
    let first = piece - (base % piece as u64) as usize;
    let mut at = 0usize;
    std::iter::from_fn(move || {
        if at >= len {
            return None;
        }
        let end = if at == 0 {
            first.min(len)
        } else {
            (at + piece).min(len)
        };
        let r = (at, end);
        at = end;
        Some(r)
    })
}

/// The row for `sec`, which is the whole section without its row, whose
/// object offset is `base` modulo the piece.
pub fn checksum_row(sec: &[u8], shift: u32, base: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(checksum_row_len(sec.len(), shift, base));
    for (a, b) in pieces(sec.len(), shift, base) {
        out.extend_from_slice(&crate::block::crc32(&sec[a..b]).to_le_bytes());
    }
    out
}

/// Name a row in the header words of a section `len` bytes long.
pub fn set_checksum_words(header: &mut [u8], len: usize) {
    header[W_CRC_OFF..W_CRC_OFF + 8].copy_from_slice(&(len as u64).to_le_bytes());
    header[W_PIECE_SHIFT..W_PIECE_SHIFT + 8].copy_from_slice(&u64::from(PIECE_SHIFT).to_le_bytes());
}

/// A complete section with its row named and appended; `base` is the
/// object offset the section will be written at.
pub fn with_checksums(mut sec: Vec<u8>, base: u64) -> Vec<u8> {
    let len = sec.len();
    set_checksum_words(&mut sec, len);
    let row = checksum_row(&sec, PIECE_SHIFT, base);
    sec.extend_from_slice(&row);
    sec
}

/// The checksum words of a section: `Ok(Some((crc_off, shift)))` for a
/// section naming a row, `Ok(None)` for one without, and `Err` for a row
/// named with a piece shift no writer produces -- a damaged word, which
/// must refuse the section rather than read it unverified (a flip of that
/// one byte was the first thing the reproducer found).
pub(crate) fn checksum_words(sec: &[u8]) -> std::result::Result<Option<(usize, u32)>, ()> {
    let crc_off = rd_usize(sec, W_CRC_OFF).ok_or(())?;
    if crc_off == 0 {
        return Ok(None);
    }
    let shift = rd_u64(sec, W_PIECE_SHIFT).ok_or(())?;
    if !(10..=24).contains(&shift) {
        return Err(());
    }
    Ok(Some((crc_off, shift as u32)))
}

/// Verify every piece of a resident section against its row. `Err(piece)`
/// names the first mismatch; `Err(usize::MAX)` a row the section cannot
/// hold. `base` is the section's object offset.
pub fn verify_pieces(
    sec: &[u8],
    crc_off: usize,
    shift: u32,
    base: u64,
) -> std::result::Result<(), usize> {
    verify_pieces_with(sec, crc_off, shift, base, |_, _| {})
}

/// `verify_pieces`, telling `each` the section-relative range of every
/// piece before it is hashed: the hook a reader asks the kernel ahead of
/// the walk through (`blob::BlobOptions::read_ahead`), since over a
/// mapping this walk is the one sequential read of the section.
pub fn verify_pieces_with(
    sec: &[u8],
    crc_off: usize,
    shift: u32,
    base: u64,
    mut each: impl FnMut(usize, usize),
) -> std::result::Result<(), usize> {
    let n = checksum_row_len(crc_off, shift, base);
    let row = sec
        .get(crc_off..crc_off.checked_add(n).ok_or(usize::MAX)?)
        .ok_or(usize::MAX)?;
    // Four pieces a turn, hashed together (`block::crc32_x4`): one piece
    // hashed at a time was one chain of the instruction's latency, half the
    // rate four reach, over a walk that is most of an open's work.
    let all: Vec<(usize, usize)> = pieces(crc_off, shift, base).collect();
    for (t, four) in all.chunks(4).enumerate() {
        for &(a, b) in four {
            each(a, b);
        }
        let ins: [&[u8]; 4] =
            std::array::from_fn(|j| four.get(j).map_or(&[][..], |&(a, b)| &sec[a..b]));
        let got = crate::block::crc32_x4(ins);
        for (j, &crc) in got.iter().take(four.len()).enumerate() {
            let i = t * 4 + j;
            if crc != piece_crc(row, i).ok_or(usize::MAX)? {
                return Err(i);
            }
        }
    }
    Ok(())
}

/// `verify_pieces` over a section of any kind (`Sect`): each piece asked
/// for on its own, and the row once, so a section by the piece is never
/// asked for whole. `Err(piece)` names the first mismatch or a piece the
/// section does not lend; `Err(usize::MAX)` a row it does not lend. The row
/// holds a word for every piece by its length, so each piece is held to
/// its word as the two are walked together.
pub fn verify_pieces_in<'a, S: Sect<'a>>(
    sec: S,
    crc_off: usize,
    shift: u32,
    base: u64,
) -> std::result::Result<(), usize> {
    let n = checksum_row_len(crc_off, shift, base);
    let row = sec
        .range(crc_off, crc_off.saturating_add(n))
        .ok_or(usize::MAX)?;
    // Four pieces a turn, as `verify_pieces_with` hashes them, each asked
    // for on its own.
    let all: Vec<((usize, usize), &[u8; 4])> = pieces(crc_off, shift, base)
        .zip(row.as_chunks::<4>().0)
        .collect();
    for (t, four) in all.chunks(4).enumerate() {
        let mut ins: [&[u8]; 4] = [&[]; 4];
        for (j, &((a, b), _)) in four.iter().enumerate() {
            ins[j] = sec.range(a, b).ok_or(t * 4 + j)?;
        }
        let got = crate::block::crc32_x4(ins);
        for (j, &(_, word)) in four.iter().enumerate() {
            if got[j].to_le_bytes() != *word {
                return Err(t * 4 + j);
            }
        }
    }
    Ok(())
}

/// Where the fence lies in a section of `sec_len` bytes: from its offset
/// array to the start of whichever region comes next, or the section end.
/// `(0, 0)` for a section without a fence. Both writers put the fence
/// directly before another region, so the slack is alignment at most.
pub fn fence_span(h: &Header, sec_len: usize) -> (usize, usize) {
    if h.fence_n == 0 {
        return (0, 0);
    }
    let start = h.fence_offs_off;
    if start < HEADER || start > sec_len {
        return (0, 0);
    }
    let end = [h.hash_off, h.dir_base, h.recs_off, h.crc_off, sec_len]
        .into_iter()
        .filter(|&x| x > start)
        .min()
        .unwrap_or(sec_len)
        .min(sec_len);
    (start, end - start)
}

/// Where in the section the fence's keys end, as its last offset says; `None`
/// for a section with no fence. `fence` is the bytes at `fence_span`.
pub(crate) fn fence_end(fence: &[u8], h: &Header) -> Option<u64> {
    let last = h.fence_n.checked_mul(4).filter(|_| h.fence_n > 0)?;
    let keys = rd_u32(fence, last)?;
    Some(h.fence_offs_off as u64 + (h.fence_n as u64 + 1) * 4 + u64::from(keys))
}

/// Piece `i`'s expected checksum out of a row.
pub fn piece_crc(row: &[u8], i: usize) -> Option<u32> {
    rd_u32(row, i * 4)
}

/// Offsets are 32-bit, so the record region is bounded. At the ~40 bytes per
/// key this format uses that is about 100M keys, past which the writer
/// refuses the key.
pub const MAX_RECS: usize = u32::MAX as usize;

/// Bytes of the section header. A reader that holds only the header and the
/// fence -- `blob::SparseBlob`, over an object it will not fetch whole --
/// needs to know how many to ask for before it has parsed anything.
pub const HEADER_BYTES: usize = HEADER;

/// The section header, decoded on its own.
///
/// `FlatIndex::parse` decodes the same words and then checks every region
/// against the section it holds; this is the half that can be done with the
/// header alone, for a reader whose section is not resident and who will
/// fetch the regions it needs by offset. Every offset is relative to the
/// section start and is checked by the caller against the section length.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    /// The section's generation, counted by its writer.
    pub generation: u64,
    /// Distinct keys.
    pub nkeys: usize,
    /// Where the hash begins.
    pub hash_off: usize,
    /// Slots in the hash, a power of two.
    pub hash_cap: usize,
    /// The *live* directory: the buffer `dir_state` publishes when there are
    /// two, else the only one.
    pub dir_off: usize,
    /// Where the directory region begins, live buffer or not.
    pub dir_base: usize,
    /// Entries a directory buffer has room for.
    pub dir_cap: usize,
    /// Where the record region begins.
    pub recs_off: usize,
    /// Bytes of records in it.
    pub recs_len: usize,
    /// The record region's length, slack past its records included.
    pub recs_cap: usize,
    /// Where the fence's offsets begin.
    pub fence_offs_off: usize,
    /// Entries in the fence.
    pub fence_n: usize,
    /// Keys between two entries of the fence.
    pub fence_stride: usize,
    /// Where the checksum row starts, which is also the length of the
    /// content it covers; zero for a section without one.
    pub crc_off: usize,
    /// The bytes a checksum of the row covers, as a shift.
    pub piece_shift: u32,
    /// How the section's keys hash.
    pub key_hash: KeyHash,
}

impl Header {
    /// The header `sec` begins with, or `None` where it is not one this
    /// release reads.
    pub fn parse(sec: &[u8]) -> Option<Header> {
        if !is_flat(sec) {
            return None;
        }
        let nkeys = rd_usize(sec, 56)?;
        let hash_cap = rd_usize(sec, 64)?;
        let dir_base = rd_usize(sec, 80)?;
        let recs_len = rd_usize(sec, 96)?;
        let recs_cap = rd_usize(sec, 104)?.max(recs_len);
        let dir_cap = rd_usize(sec, 144)?;
        let dir_state = rd_u64(sec, 152)?;
        if hash_cap == 0 || !hash_cap.is_power_of_two() {
            return None;
        }
        let (dir_off, nkeys) = if dir_cap == 0 {
            (dir_base, nkeys)
        } else {
            let live_off = (dir_state >> 32) as usize;
            let live_n = (dir_state & 0xffff_ffff) as usize;
            let second = dir_base.checked_add(dir_cap.checked_mul(4)?)?;
            if (live_off != dir_base && live_off != second) || live_n > dir_cap {
                return None;
            }
            (live_off, live_n)
        };
        if nkeys > hash_cap {
            return None;
        }
        Some(Header {
            generation: rd_u64(sec, 8)?,
            nkeys,
            hash_off: rd_usize(sec, 72)?,
            hash_cap,
            dir_off,
            dir_base,
            dir_cap,
            recs_off: rd_usize(sec, 88)?,
            recs_len,
            recs_cap,
            fence_offs_off: rd_usize(sec, 120)?,
            fence_n: rd_usize(sec, 128)?,
            fence_stride: rd_usize(sec, 136)?,
            crc_off: checksum_words(sec).ok()?.map_or(0, |w| w.0),
            piece_shift: checksum_words(sec).ok()?.map_or(0, |w| w.1),
            key_hash: key_hash_of(sec)?,
        })
    }
}

/// The hash, the directory and the records of a section of `len` bytes, by
/// its header: each inside the section past the header, and no two over the
/// same bytes. `None` otherwise. They are addressed by offset, so their order
/// is free: `encode` lays out hash, directory, fences and records, and the
/// segment writer streams the records first. Every reader asks this at its
/// open, so that all of them refuse the same files.
pub(crate) fn regions_apart(sec: &[u8], len: usize) -> Option<[(usize, usize); 3]> {
    let region = |off: usize, bytes: usize| Some((off, off.checked_add(bytes)?));
    let dir_cap = rd_usize(sec, 144)?;
    // Both buffers of a directory kept twice, the live one and the other.
    let dir_bytes = match dir_cap {
        0 => rd_usize(sec, 56)?.checked_mul(4)?,
        cap => cap.checked_mul(8)?,
    };
    let regions = [
        region(rd_usize(sec, 72)?, rd_usize(sec, 64)?.checked_mul(SLOT)?)?,
        region(rd_usize(sec, 80)?, dir_bytes)?,
        region(
            rd_usize(sec, 88)?,
            rd_usize(sec, 104)?.max(rd_usize(sec, 96)?),
        )?,
    ];
    for (i, &(a0, a1)) in regions.iter().enumerate() {
        if a0 < HEADER || a1 > len {
            return None;
        }
        for &(b0, b1) in &regions[..i] {
            if a0 < b1 && b0 < a1 && a0 != a1 && b0 != b1 {
                return None;
            }
        }
    }
    let crc_off = rd_usize(sec, W_CRC_OFF)?;
    if crc_off != 0 {
        let fence = match rd_usize(sec, 128)? {
            0 => 0,
            n => (rd_usize(sec, 120)?).checked_add(n.checked_add(1)?.checked_mul(4)?)?,
        };
        if fence > crc_off || regions.iter().any(|r| r.1 > crc_off) {
            return None;
        }
    }
    Some(regions)
}

/// One record out of any buffer: its key, extents, inline tail, and the
/// bytes it spans -- `record_full`'s decode, for a caller holding a copied
/// range of the record region rather than the mapped section. `off` is
/// relative to `buf`, and the extents are borrowed in place, so `buf` must
/// be 4-aligned where the record's extents fall (a buffer of `u32`s viewed
/// as bytes is; a `Vec<u8>` is not promised to be).
pub type ParsedRecord<'a> = (&'a [u8], Exts<'a>, &'a [u8], usize);

/// The key of the record at `off`, read without its extents: what a seek
/// and a cursor compare. It refuses what `parse_record` refuses in the
/// words it reads -- a count word carrying the compact bit beside any
/// other -- and leaves the extents and the tail to the reader that wants
/// them, which is where a compact header its run contradicts is found:
/// such a record has a key here and no values there, and a segment's
/// checksum row refuses it at open before either. Decoded in full, a record's compact extent was rebuilt for every
/// key a merge compared, twice a key with the values read after, and the
/// buffered arm's scans over one level-0 piece ran at 0.6x.
#[inline]
pub fn record_key(buf: &[u8], off: usize) -> Option<&[u8]> {
    let klen = rd_u16(buf, off)? as usize;
    let n = rd_u16(buf, off + 2)?;
    if n & COMPACT != 0 && n != COMPACT {
        return None;
    }
    buf.get(off + 4..off + 4 + klen)
}

/// The key of the record at `off` and the offset of the record after it,
/// for a walk over records laid end to end -- a decoded group of the z
/// form (`db::zpages`) -- that needs each record's length and nothing of
/// its extents. `parse_record` is the only other function that says where
/// a record ends, and it rebuilds a compact record's extent to say so.
///
/// The compact case reads the four-byte header's run length and returns
/// `record_len_compact`'s answer, which is `parse_record`'s fourth element
/// by the same arithmetic; every other shape asks `parse_record`. As
/// `record_key` does, it leaves a compact header its run contradicts to
/// the reader that wants the values. The next record must lie whole in
/// `buf`, padding included: a record cut short is `None`, never an offset
/// past the buffer, so a walk that follows the offsets cannot be led out of
/// it. An offset past the buffer is `None` as well.
#[inline]
pub fn record_key_next(buf: &[u8], off: usize) -> Option<(&[u8], usize)> {
    if off > buf.len() {
        return None;
    }
    let klen = rd_u16(buf, off)? as usize;
    let n = rd_u16(buf, off + 2)?;
    if n == COMPACT {
        let key = buf.get(off + 4..off + 4 + klen)?;
        let run = rd_u16(buf, off + align_up(4 + klen, REC_ALIGN))? as usize;
        let next = off.checked_add(record_len_compact(klen, run))?;
        return (next <= buf.len()).then_some((key, next));
    }
    let (key, _, _, len) = parse_record(buf, off)?;
    let next = off.checked_add(len)?;
    (next <= buf.len()).then_some((key, next))
}

/// The common record read in place for a walk: the record at `off` where it
/// is the compact shape with a fixed run -- one inline extent of `records`
/// values of one width, the shipped writer's record and the suite's -- as
/// its key, its run, the count and the offset of the record after it;
/// `None` for any other shape, for a run whose length is not a multiple of
/// its count, and for a record cut short, each of which the caller parses
/// the general way, where `parse_record` judges it. `Blob::scan_at` reads
/// the raw record region's records so, by the directory's offsets; a
/// decoded group of the compact form holds the same images end to end, and
/// its walk read each through `parse_record` and `read_exts`, five hundred
/// instructions a record against the raw walk's hundred and thirty-five by
/// callgrind at three hundred thousand keys (`bench/examples/scan_only.rs`).
#[inline]
pub(crate) fn compact_fixed_at(buf: &[u8], off: usize) -> Option<(&[u8], &[u8], usize, usize)> {
    compact_fixed_tomb_at(buf, off).map(|f| (f.key, f.run, f.records, f.next))
}

/// The compact record with a fixed run, read in place
/// (`compact_fixed_tomb_at`).
pub(crate) struct CompactFixed<'a> {
    pub key: &'a [u8],
    pub run: &'a [u8],
    pub records: usize,
    /// The offset of the record after it.
    pub next: usize,
    /// The run's header carries the tombstone flag.
    pub tomb: bool,
}

/// `compact_fixed_at`, and whether the run's header carries the tombstone
/// flag, which that walk reads past: a reader that holds a record's values
/// without its flag (the stride form, `db::zfile`) has to decline a flagged
/// record where the walk serves it, and the flag's place is this layout's
/// to say, once.
#[inline]
pub(crate) fn compact_fixed_tomb_at(buf: &[u8], off: usize) -> Option<CompactFixed<'_>> {
    let h: &[u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    if u16::from_le_bytes([h[2], h[3]]) != COMPACT {
        return None;
    }
    let klen = u16::from_le_bytes([h[0], h[1]]) as usize;
    let key_at = off + 4;
    let e_at = off + align_up(4 + klen, REC_ALIGN);
    let cb: &[u8; 4] = buf.get(e_at..e_at + 4)?.try_into().ok()?;
    let c = u16::from_le_bytes([cb[2], cb[3]]);
    if c & C_FIXED == 0 {
        return None;
    }
    let elen = u16::from_le_bytes([cb[0], cb[1]]) as usize;
    let records = (c & !(C_FIXED | C_TOMB)) as usize;
    // One value is the common record and a multiple of itself: no divide
    // for it, since a sixteen-bit divide a record, its remainder tested at
    // once, was a twentieth of the threaded scan pass over the compact form
    // under the bound, by the profile of its threads.
    if records == 0 || elen == 0 || (records != 1 && !elen.is_multiple_of(records)) {
        return None;
    }
    let run = buf.get(e_at + 4..e_at + 4 + elen)?;
    let key = buf.get(key_at..key_at + klen)?;
    let next = off + record_len_compact(klen, elen);
    (next <= buf.len()).then_some(CompactFixed {
        key,
        run,
        records,
        next,
        tomb: c & C_TOMB != 0,
    })
}

/// The record at `off` of `buf`, or `None` where no whole record lies there.
#[inline]
pub fn parse_record(buf: &[u8], off: usize) -> Option<ParsedRecord<'_>> {
    parse_record_of(buf, off, |_| true)?
}

/// `parse_record` where `wanted` takes the record's key, and `Some(None)`
/// where it does not: the extents of a record of another key, of which a
/// damaged hash table can name one at every slot, are not read.
#[inline(always)]
fn parse_record_of(
    buf: &[u8],
    off: usize,
    wanted: impl FnOnce(&[u8]) -> bool,
) -> Option<Option<ParsedRecord<'_>>> {
    let klen = rd_u16(buf, off)? as usize;
    let header: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    let key = buf.get(off + 4..off + 4 + klen)?;
    if !wanted(key) {
        return Some(None);
    }
    let e_at = off.checked_add(align_up(4 + klen, REC_ALIGN))?;
    let (exts, tail, used) = parse_record_tail(header, buf.get(e_at..)?)?;
    let len = align_up(e_at + used - off, REC_ALIGN);
    Some(Some((key, exts, tail, len)))
}

/// The part of `parse_record` past the key: for a record whose four header
/// bytes are `header` and whose image from its aligned tail start is
/// `rest`, the extents, the inline tail the extents' runs lie in, and how
/// many bytes of `rest` the record spans (the extents' region and the inline
/// tail, before the record's padding). `parse_record` is this over the
/// record's own bytes; a reader of the compact form's record coding with raw
/// tails (`db::zpages`, `zfile::ZCursor`) has the header and the tail apart,
/// the head front-coded against the group's first record and the tail where
/// it lies in the page, and parses the record without assembling it. One
/// definition for both: a second one is a second reader.
///
/// The compact shape's four-byte header and run lie at the start of `rest`;
/// the other shape's extents must be aligned for `Ext` where they lie, as
/// the decoded group's buffer and the mapping place them, and a tail at an
/// offset that is not is `None`, which the caller reads as a record it must
/// decode first.
#[inline]
pub fn parse_record_tail(header: [u8; 4], rest: &[u8]) -> Option<(Exts<'_>, &[u8], usize)> {
    let n = u16::from_le_bytes([header[2], header[3]]);
    if n & COMPACT != 0 {
        // One shape carries the bit, and any other count beside it is
        // damage rather than a record.
        if n != COMPACT {
            return None;
        }
        let h: [u8; 4] = rest.get(..4)?.try_into().ok()?;
        let len = u16::from_le_bytes([h[0], h[1]]) as usize;
        let tail = rest.get(4..4usize.checked_add(len)?)?;
        let e = compact_ext(h, tail)?;
        return Some((Exts::One(e), tail, 4 + len));
    }
    let (exts, tail_len) = full_exts(n as usize, rest)?;
    let t_at = n as usize * EXT_BYTES;
    let tail = rest.get(t_at..t_at.checked_add(tail_len)?)?;
    Some((Exts::Borrowed(exts), tail, t_at + tail_len))
}

/// The `n` extents of a full record whose aligned tail start is `rest`, and
/// the length of the inline tail their runs lie in. `None` for extents that
/// name the same bytes twice: a record's runs are laid one after another, and
/// what a key hands out is no more than its file holds. `None` too for a run
/// of bytes said to hold no value.
#[inline(always)]
fn full_exts(n: usize, rest: &[u8]) -> Option<(&[Ext], usize)> {
    let bytes = rest.get(..n.checked_mul(EXT_BYTES)?)?;
    if !(bytes.as_ptr() as usize).is_multiple_of(std::mem::align_of::<Ext>()) {
        return None;
    }
    // SAFETY: `bytes` holds `n` extents' bytes, aligned as checked, and an
    // `Ext` is plain integers, any bytes of which are a value.
    let exts = unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const Ext, n) };
    let (mut tail_len, mut inline) = (0usize, 0usize);
    let mut blocks = RunsApart::default();
    for e in exts {
        if e.len > 0 && e.records() == 0 {
            return None;
        }
        if e.is_inline() {
            tail_len = tail_len.max((e.off as usize).checked_add(e.len as usize)?);
            inline = inline.checked_add(e.len as usize)?;
        } else if !blocks.takes(e) {
            return None;
        }
    }
    (inline <= tail_len).then_some((exts, tail_len))
}

/// The directory's word at `rank`, `None` past its last.
pub(crate) fn word_at(dir: &[u8], rank: usize) -> Option<usize> {
    rd_u32(dir, rank.checked_mul(4)?).map(|w| w as usize)
}

/// Whether directory words each name a record past the one before.
pub(crate) fn words_ascend(words: &[[u8; 4]]) -> bool {
    let of = |w: &[u8; 4]| u32::from_le_bytes(*w);
    // Every pair, with no way out at the first: a loop the compiler takes
    // several words a turn.
    (words.iter().zip(words.get(1..).unwrap_or(&[]))).fold(true, |up, (a, b)| up & (of(a) < of(b)))
}

/// The blocks' bytes a walk has gone past: a writer appends the runs of one
/// record, and those of the records after it, block after block and end to
/// end, so a run that begins before the last one's end names bytes twice.
#[derive(Clone, Copy, Default)]
pub(crate) struct RunsApart {
    end: u64,
}

impl RunsApart {
    /// No run taken yet.
    pub(crate) const NONE: RunsApart = RunsApart { end: 0 };

    /// Whether `e`, a run in a block, lies past every run taken before it.
    #[inline(always)]
    pub(crate) fn takes(&mut self, e: &Ext) -> bool {
        // A run's place among all the blocks' bytes, the block above and its
        // offset below: one that ends past 4 GiB ends past every block.
        let at = u64::from(e.block) << 32 | u64::from(e.off);
        let past = at >= self.end;
        self.end = at.saturating_add(u64::from(e.len));
        past
    }

    /// `takes` of each of a record's runs that lies in a block.
    #[inline(always)]
    pub(crate) fn takes_all(&mut self, exts: &[Ext]) -> bool {
        exts.iter().all(|e| e.is_inline() || self.takes(e))
    }
}

/// How many bytes from its start the record that `buf` begins with is known
/// to need, by as much of it as `buf` holds: its header, then its key and
/// its extents, then all of it, its last padding left out. A reader that
/// holds fewer asks for that many and looks again (`Pieces::window`); one
/// that holds as many and cannot parse the record holds damage, and so does
/// one told `usize::MAX`.
fn record_need(buf: &[u8]) -> usize {
    let Some(h) = buf.first_chunk::<4>() else {
        return 4;
    };
    let klen = u16::from_le_bytes([h[0], h[1]]) as usize;
    let n = u16::from_le_bytes([h[2], h[3]]);
    let e_at = align_up(4 + klen, REC_ALIGN);
    let rest = buf.get(e_at..).unwrap_or(&[]);
    if n & COMPACT != 0 {
        return match rd_u16(rest, 0) {
            Some(run) => e_at + 4 + run as usize,
            None => e_at + 4,
        };
    }
    let t_at = e_at + n as usize * EXT_BYTES;
    if buf.len() < t_at {
        return t_at;
    }
    match full_exts(n as usize, rest) {
        Some((_, tail_len)) => t_at.saturating_add(tail_len),
        None => usize::MAX,
    }
}

/// `record_need` of the record's key alone.
fn key_need(buf: &[u8]) -> usize {
    rd_u16(buf, 0).map_or(4, |klen| 4 + klen as usize)
}

/// A section as a reader holds it: the bytes whole, or a source asked for
/// them by the piece.
///
/// Every reader of this format was written over `&[u8]`, the section
/// borrowed whole and addressed into, and that is still what a reader over
/// a mapped file runs: the impl for `&[u8]` is the slice operations the
/// functions below used to spell out, so their code over a slice is the
/// code they were. `Pieces` is the other impl, for a source that makes
/// bytes present when they are asked for (`Bytes::piecewise`): nothing of
/// the section is touched but through one of these calls, each of which
/// asks the source for the bytes it is about to read.
///
/// The record parsers are not generic and there is one of each
/// (`parse_record`, `record_key`): a section by the piece hands them a
/// window that holds the record and they parse it as they parse any slice.
pub trait Sect<'a>: Copy {
    /// The bytes `a..b` as a section of the same kind; nothing is read.
    fn part(self, a: usize, b: usize) -> Option<Self>;
    /// The bytes `a..b`, lent.
    fn range(self, a: usize, b: usize) -> Option<&'a [u8]>;
    /// A little-endian word at `at`.
    fn u32_at(self, at: usize) -> Option<u32>;
    /// A little-endian word of 64 bits at `at`.
    fn u64_at(self, at: usize) -> Option<u64>;
    /// The record at `off`, parsed (`parse_record`).
    fn record(self, off: usize) -> Option<ParsedRecord<'a>>;
    /// The record at `off` if it is `key`'s, and `Some(None)` where it is
    /// another key's (`parse_record_of`).
    fn record_of(self, off: usize, key: &[u8]) -> Option<Option<ParsedRecord<'a>>>;
    /// The key of the record at `off` alone (`record_key`).
    fn key(self, off: usize) -> Option<&'a [u8]>;
    /// The section's length in bytes.
    fn size(self) -> usize;
    /// Where this section, a part of `outer` (`part`), begins in it,
    /// bytes: a pointer's difference for a slice, the sources' offsets'
    /// for a section by the piece.
    fn start_in(self, outer: Self) -> usize;
}

impl<'a> Sect<'a> for &'a [u8] {
    #[inline(always)]
    fn part(self, a: usize, b: usize) -> Option<Self> {
        self.get(a..b)
    }
    #[inline(always)]
    fn range(self, a: usize, b: usize) -> Option<&'a [u8]> {
        self.get(a..b)
    }
    #[inline(always)]
    fn u32_at(self, at: usize) -> Option<u32> {
        rd_u32(self, at)
    }
    #[inline(always)]
    fn u64_at(self, at: usize) -> Option<u64> {
        rd_u64(self, at)
    }
    #[inline(always)]
    fn record(self, off: usize) -> Option<ParsedRecord<'a>> {
        parse_record(self, off)
    }
    #[inline(always)]
    fn record_of(self, off: usize, key: &[u8]) -> Option<Option<ParsedRecord<'a>>> {
        parse_record_of(self, off, |k| k == key)
    }
    #[inline(always)]
    fn key(self, off: usize) -> Option<&'a [u8]> {
        record_key(self, off)
    }
    #[inline(always)]
    fn size(self) -> usize {
        self.len()
    }
    #[inline(always)]
    fn start_in(self, outer: Self) -> usize {
        self.as_ptr() as usize - outer.as_ptr() as usize
    }
}

/// What a store keeps of its segments' piece checks (`PieceChecks`) for
/// itself, every check of the store carrying it from its open
/// (`PieceChecks::keep_for`): the first piece of a key section that failed
/// its word, kept by whoever met it and read at a read's end by one load
/// (`StoreChecks::damage`), so that the failure stands for the store
/// whatever becomes of the segment's reader -- a promotion that opens the
/// file again, a merge that drops it -- until the store is opened again;
/// and the pieces hashed, which a piece checked once in a store's life is
/// hashed once (`StoreChecks::hashed`).
#[derive(Default)]
pub struct StoreChecks {
    first: std::sync::OnceLock<String>,
    hashed: std::sync::atomic::AtomicU64,
}

impl StoreChecks {
    /// The first failure: the segment's name and the piece's number in the
    /// checksum's words.
    #[inline(always)]
    pub fn damage(&self) -> Option<&str> {
        self.first.get().map(String::as_str)
    }

    /// The pieces hashed through the store's checks, whether they held
    /// their word or failed it: a piece that failed is refused at every
    /// touch after by a bit and not hashed again.
    pub fn hashed(&self) -> u64 {
        self.hashed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A failure of a key section met outside the pieces' checks, in its
    /// finder's words: a merge's verify of an input the store's open left
    /// unchecked. Kept as a piece's failure is, the first one standing.
    #[cold]
    #[inline(never)]
    pub(crate) fn keep(&self, why: String) {
        let _ = self.first.set(why);
    }

    #[cold]
    #[inline(never)]
    fn record(&self, seg: &str, piece: usize) {
        let _ = self.first.set(format!(
            "segment {seg}: key index checksum mismatch in piece {piece}"
        ));
    }
}

/// A word a failed piece is said in: the protocol's view of an `AtomicU64`
/// (`refuse_piece`, `piece_refused`), so that its code runs over the checks'
/// own words and, under `cfg(loom)`, over a model's (`sync`).
pub(crate) trait RefusalWord {
    fn load(&self, order: std::sync::atomic::Ordering) -> u64;
    fn fetch_or(&self, v: u64, order: std::sync::atomic::Ordering) -> u64;
    fn compare_exchange(
        &self,
        current: u64,
        new: u64,
        success: std::sync::atomic::Ordering,
        failure: std::sync::atomic::Ordering,
    ) -> std::result::Result<u64, u64>;
}

impl RefusalWord for std::sync::atomic::AtomicU64 {
    #[inline(always)]
    fn load(&self, order: std::sync::atomic::Ordering) -> u64 {
        std::sync::atomic::AtomicU64::load(self, order)
    }
    #[inline(always)]
    fn fetch_or(&self, v: u64, order: std::sync::atomic::Ordering) -> u64 {
        std::sync::atomic::AtomicU64::fetch_or(self, v, order)
    }
    #[inline(always)]
    fn compare_exchange(
        &self,
        current: u64,
        new: u64,
        success: std::sync::atomic::Ordering,
        failure: std::sync::atomic::Ordering,
    ) -> std::result::Result<u64, u64> {
        std::sync::atomic::AtomicU64::compare_exchange(self, current, new, success, failure)
    }
}

/// Piece `p` found to fail its word: the damage kept for the store first
/// (`keep`), then the failure of these checks, and the piece's bit in its
/// word of `bad` last. Another thread that finds the bit hashes nothing and
/// keeps nothing (`piece_refused`), and the bytes it is refused read as a
/// key that is not there, so the damage its read's end asks for has to
/// stand by then (`StoreChecks::damage`).
pub(crate) fn refuse_piece<W: RefusalWord>(bad: &W, failed: &W, p: usize, keep: impl FnOnce()) {
    use std::sync::atomic::Ordering;
    keep();
    let _ = failed.compare_exchange(0, p as u64 + 1, Ordering::AcqRel, Ordering::Acquire);
    bad.fetch_or(1u64 << (p % 64), Ordering::AcqRel);
}

/// Whether piece `p` has failed, by its word of the bits: what was kept
/// before the bit was set is seen by whoever finds it (`refuse_piece`).
#[inline(always)]
pub(crate) fn piece_refused<W: RefusalWord>(bad: &W, p: usize) -> bool {
    bad.load(std::sync::atomic::Ordering::Acquire) & (1u64 << (p % 64)) != 0
}

/// The pieces of a section that its source verifies as a read first
/// touches them, where the open verified none
/// (`blob::Blob::open_checked_as_read`): the row's place and the
/// pieces' arithmetic, a bit a piece already verified through this reader,
/// and the first piece that failed. Atomic words, since a reader is shared
/// between threads; a piece verified twice by two of them is a race nobody
/// loses, and a piece that failed stays failed: its bit is never set, and
/// every touch of it fails again.
pub struct PieceChecks {
    /// Where the row begins in the section: the bytes the pieces cover.
    crc_off: usize,
    shift: u32,
    /// The section's offset into its first object page (`base % piece`):
    /// piece `p` covers the section's bytes from `(p << shift) - lead`.
    lead: usize,
    bits: Box<[std::sync::atomic::AtomicU64]>,
    /// The first piece that failed, plus one; zero while none has.
    failed: std::sync::atomic::AtomicU64,
    /// A bit a piece that failed, so that a touch of it after is refused
    /// by a load and not hashed again (`refuse_piece`).
    bad: Box<[std::sync::atomic::AtomicU64]>,
    /// Where a failure is kept for the store, with the segment's name
    /// (`StoreChecks`), set by the store as it opens the segment.
    damage: std::sync::OnceLock<(std::sync::Arc<StoreChecks>, String)>,
    /// Whether every piece is verified: set by whoever verified the last
    /// one: nothing of the section is left to a read's first touch.
    all: std::sync::atomic::AtomicBool,
    /// Pieces verified through this reader, for the counts a test and a
    /// row read (`PieceChecks::verified`).
    done: std::sync::atomic::AtomicU64,
    /// The kernel asks made ahead of a read's first touch of its pieces
    /// (`ensure`'s `ask`), for the count a test reads (`PieceChecks::asks`).
    asks: std::sync::atomic::AtomicU64,
}

impl PieceChecks {
    /// The checks of a section of `crc_off` covered bytes, pieces of
    /// `1 << shift`, at object offset `base`. None verified yet.
    pub fn new(crc_off: usize, shift: u32, base: u64) -> PieceChecks {
        let n = piece_count(crc_off, shift, base);
        PieceChecks {
            crc_off,
            shift,
            lead: (base % (1u64 << shift)) as usize,
            bits: (0..n.div_ceil(64))
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            failed: std::sync::atomic::AtomicU64::new(0),
            bad: (0..n.div_ceil(64))
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            damage: std::sync::OnceLock::new(),
            all: std::sync::atomic::AtomicBool::new(n == 0),
            done: std::sync::atomic::AtomicU64::new(0),
            asks: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Where a failure of a piece of these checks is kept for the store,
    /// under the segment's name (`StoreChecks`): set once, as the store opens
    /// the segment, before any read can touch a piece.
    pub fn keep_for(&self, damage: std::sync::Arc<StoreChecks>, seg: &str) {
        let _ = self.damage.set((damage, seg.to_string()));
    }

    /// The store's damage, where a piece of these checks failed: what
    /// every read of the store answers after it (`StoreChecks::damage`).
    pub fn failed_damage(&self) -> Option<&str> {
        self.failed()?;
        self.damage.get()?.0.damage()
    }

    /// Whether these checks are of a section of the shape given
    /// (`PieceChecks::new`): a reader of the same file under another name,
    /// a promotion's, takes the checks its old name's reader made.
    pub fn is_of(&self, crc_off: usize, shift: u32, base: u64) -> bool {
        self.crc_off == crc_off
            && self.shift == shift
            && self.lead == (base % (1u64 << shift)) as usize
    }

    /// The kernel asks made ahead of a read's first touch of pieces not yet
    /// verified (`ensure`).
    pub fn asks(&self) -> u64 {
        self.asks.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many pieces the section has.
    pub fn pieces(&self) -> usize {
        piece_count(self.crc_off, self.shift, self.lead as u64)
    }

    /// Whether every piece has been verified.
    #[inline(always)]
    pub fn all(&self) -> bool {
        self.all.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The first piece that failed its word, if one has.
    pub fn failed(&self) -> Option<usize> {
        match self.failed.load(std::sync::atomic::Ordering::Acquire) {
            0 => None,
            p => Some(p as usize - 1),
        }
    }

    /// Whether piece `p` has been verified.
    pub fn is_verified(&self, p: usize) -> bool {
        self.bits
            .get(p / 64)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Acquire) & (1u64 << (p % 64)) != 0)
    }

    /// Pieces verified so far.
    pub fn verified(&self) -> u64 {
        self.done.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the section's bytes `a..b` lie in pieces that hold their
    /// words, verifying each piece not yet verified against the row in
    /// `whole`, the section as it lies. Bytes at or past the row's start
    /// are no piece's and are passed: the row is read only here. Before
    /// the first piece it verifies, `ask` is told the section's bytes from
    /// that piece to the last one the range touches, which the verify will
    /// read in order, and answers whether it asked the kernel for them; a
    /// mapping advised for reads far apart reads a piece of four pages in
    /// four faults one after another unless they are asked for together.
    #[inline(always)]
    pub fn ensure(
        &self,
        whole: &[u8],
        a: usize,
        b: usize,
        mut ask: impl FnMut(usize, usize) -> bool,
    ) -> bool {
        let b = b.min(self.crc_off);
        if a >= b {
            return true;
        }
        let p0 = (self.lead + a) >> self.shift;
        let p1 = (self.lead + b - 1) >> self.shift;
        let mut p = p0;
        let mut asked = false;
        loop {
            let w = self.bits[p / 64].load(std::sync::atomic::Ordering::Acquire);
            if w & (1u64 << (p % 64)) == 0 {
                if !asked {
                    asked = true;
                    self.ask_ahead(p, p1, &mut ask);
                }
                if !self.verify(whole, p) {
                    return false;
                }
            }
            if p == p1 {
                return true;
            }
            p += 1;
        }
    }

    /// The section's bytes of pieces `p..=p1`: the first piece cut at the
    /// section's start, the last at the checksummed content's end. The one
    /// place a piece's number is turned into bytes; `ensure` turns bytes
    /// into numbers.
    fn span(&self, p: usize, p1: usize) -> (usize, usize) {
        let piece = 1usize << self.shift;
        (
            (p * piece).saturating_sub(self.lead),
            ((p1 + 1) * piece - self.lead).min(self.crc_off),
        )
    }

    /// `ask` told the section's bytes of pieces `p..=p1` (`ensure`), and
    /// counted where it asked.
    #[cold]
    #[inline(never)]
    fn ask_ahead(&self, p: usize, p1: usize, ask: &mut impl FnMut(usize, usize) -> bool) {
        let (start, end) = self.span(p, p1);
        if start < end && ask(start, end) {
            self.asks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Piece `p` alone verified against `whole` (`ensure`), for a test.
    #[cfg(test)]
    pub(crate) fn ensure_piece(&self, whole: &[u8], p: usize) -> bool {
        self.verify(whole, p)
    }

    /// Piece `p` held to its word in the row; its bit set where it holds,
    /// and the first failure kept where it does not.
    #[cold]
    #[inline(never)]
    fn verify(&self, whole: &[u8], p: usize) -> bool {
        use std::sync::atomic::Ordering;
        if piece_refused(&self.bad[p / 64], p) {
            return false;
        }
        let (start, end) = self.span(p, p);
        if let Some((store, _)) = self.damage.get() {
            store.hashed.fetch_add(1, Ordering::Relaxed);
        }
        let ok = start < end
            && whole
                .get(start..end)
                .zip(whole.get(self.crc_off..))
                .is_some_and(|(bytes, row)| piece_crc(row, p) == Some(crate::block::crc32(bytes)));
        if !ok {
            refuse_piece(&self.bad[p / 64], &self.failed, p, || {
                if let Some((damage, seg)) = self.damage.get() {
                    damage.record(seg, p);
                }
            });
            return false;
        }
        let prev = self.bits[p / 64].fetch_or(1u64 << (p % 64), Ordering::AcqRel);
        if prev & (1u64 << (p % 64)) == 0
            && self.done.fetch_add(1, Ordering::AcqRel) + 1 == self.pieces() as u64
        {
            self.all.store(true, Ordering::Release);
        }
        true
    }
}

/// A section of a source that lends by the piece: where it lies in the
/// source, and nothing of its bytes. Each read asks the source for the
/// range it wants (`Bytes::slice_at`), which is where such a source makes
/// the bytes present.
pub struct Pieces<'a, B: ?Sized> {
    src: &'a B,
    off: u64,
    len: usize,
}

impl<B: ?Sized> Clone for Pieces<'_, B> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<B: ?Sized> Copy for Pieces<'_, B> {}

impl<'a, B: crate::bytes::Bytes + ?Sized> Pieces<'a, B> {
    /// `len` bytes of `src` at `off`, as a section.
    pub fn new(src: &'a B, off: u64, len: usize) -> Pieces<'a, B> {
        Pieces { src, off, len }
    }

    /// `f` over a window of the section from `off` that holds what `f`
    /// parses there: the bytes to the end of the piece `off` lies in
    /// first, which hold a record that does not cross a piece, then what
    /// `need` says of the window that was too short, and a piece more at
    /// the least. `f` answers `None` for a window too short, since every
    /// byte of what it parses is a byte it asked the window for; it answers
    /// `None` for damage too, which is a window that holds what `need` asks
    /// for, or a need past the section's end. A record is as long as its
    /// inline values are, so no length of it is too long to be one.
    #[inline]
    fn window<R>(
        self,
        off: usize,
        f: impl Fn(&'a [u8]) -> Option<R>,
        need: impl Fn(&'a [u8]) -> usize,
    ) -> Option<R> {
        if off >= self.len {
            return None;
        }
        let room = self.len - off;
        let at = self.off + off as u64;
        // The piece the offset lies in, in one ask: a record that does
        // not cross a piece, which is most of them, is parsed here.
        let first = self.src.piece_at(at)?;
        let mut held = &first[..first.len().min(room)];
        loop {
            if let Some(r) = f(held) {
                return Some(r);
            }
            let want = need(held);
            if want <= held.len() || want > room {
                return None;
            }
            let more = self.src.piece_end(at + held.len() as u64);
            let want = (more.saturating_sub(at) as usize).max(want).min(room);
            held = self.src.slice_at(at, want)?;
        }
    }
}

impl<'a, B: crate::bytes::Bytes + ?Sized> Pieces<'a, B> {
    /// Where the section lies in its source.
    pub fn offset(self) -> u64 {
        self.off
    }

    /// The record at `off` as its image: the bytes `parse_record` consumes
    /// for it, padding included (`record_key_next`), from a window that
    /// holds them. What a reader that copies records out whole asks for,
    /// one ask a record that does not cross a piece.
    pub fn image(self, off: usize) -> Option<&'a [u8]> {
        self.window(
            off,
            |w| {
                let (_, next) = record_key_next(w, 0)?;
                w.get(..next)
            },
            |w| {
                record_need(w)
                    .checked_next_multiple_of(REC_ALIGN)
                    .unwrap_or(usize::MAX)
            },
        )
    }
}

impl<'a, B: crate::bytes::Bytes + ?Sized> Sect<'a> for Pieces<'a, B> {
    #[inline]
    fn part(self, a: usize, b: usize) -> Option<Self> {
        (a <= b && b <= self.len).then(|| Pieces {
            src: self.src,
            off: self.off + a as u64,
            len: b - a,
        })
    }
    #[inline]
    fn range(self, a: usize, b: usize) -> Option<&'a [u8]> {
        if a > b || b > self.len {
            return None;
        }
        self.src.slice_at(self.off + a as u64, b - a)
    }
    #[inline]
    fn u32_at(self, at: usize) -> Option<u32> {
        rd_u32(self.range(at, at.checked_add(4)?)?, 0)
    }
    #[inline]
    fn u64_at(self, at: usize) -> Option<u64> {
        rd_u64(self.range(at, at.checked_add(8)?)?, 0)
    }
    #[inline]
    fn record(self, off: usize) -> Option<ParsedRecord<'a>> {
        self.window(off, |w| parse_record(w, 0), record_need)
    }
    #[inline]
    fn record_of(self, off: usize, key: &[u8]) -> Option<Option<ParsedRecord<'a>>> {
        self.window(off, |w| parse_record_of(w, 0, |k| k == key), record_need)
    }
    #[inline]
    fn key(self, off: usize) -> Option<&'a [u8]> {
        self.window(off, |w| record_key(w, 0), key_need)
    }
    #[inline]
    fn size(self) -> usize {
        self.len
    }
    #[inline]
    fn start_in(self, outer: Self) -> usize {
        (self.off - outer.off) as usize
    }
}

/// The fence, held on its own: `fence_n + 1` offsets and the key blob they
/// index, copied out of a section that is otherwise not resident.
pub struct FenceView<'a> {
    offs: &'a [u8],
    blob: &'a [u8],
    n: usize,
    stride: usize,
}

impl<'a> FenceView<'a> {
    /// `region` is the bytes from `fence_offs_off` on; the blob follows the
    /// offsets directly and the last offset is its length. `None` if the
    /// region does not hold what the header says, in which case the caller
    /// has no fence and no cheap seek -- which is a fact about the file to
    /// report, not to guess around.
    pub fn parse(region: &'a [u8], h: &Header) -> Option<FenceView<'a>> {
        if h.fence_n == 0 || h.fence_stride == 0 || h.fence_n > h.nkeys {
            return None;
        }
        if h.fence_n != h.nkeys.div_ceil(h.fence_stride) {
            return None;
        }
        let offs_len = h.fence_n.checked_add(1)?.checked_mul(4)?;
        let offs = region.get(..offs_len)?;
        let blob_len = rd_u32(offs, h.fence_n * 4)? as usize;
        let blob = region.get(offs_len..offs_len.checked_add(blob_len)?)?;
        Some(FenceView {
            offs,
            blob,
            n: h.fence_n,
            stride: h.fence_stride,
        })
    }

    fn key(&self, i: usize) -> Option<&'a [u8]> {
        let a = rd_u32(self.offs, i * 4)? as usize;
        let b = rd_u32(self.offs, (i + 1) * 4)? as usize;
        if a > b {
            return None;
        }
        self.blob.get(a..b)
    }

    /// The ranks a key can lie at: `[start, end]`, one stride wide, the same
    /// window `FlatIndex::seek_with` narrows with. The rank of the first key
    /// not less than `key` is at least `start` and at most `end`.
    pub fn window(&self, key: &[u8], nkeys: usize) -> (usize, usize) {
        let (mut lo, mut hi) = (0usize, self.n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.key(mid).map(|k| k.cmp(key)) {
                Some(std::cmp::Ordering::Less) => lo = mid + 1,
                _ => hi = mid,
            }
        }
        let start = lo.saturating_sub(1) * self.stride;
        let end = (lo * self.stride).min(nkeys).max(start);
        (start, end)
    }
}

#[inline]
fn align_up(n: usize, to: usize) -> usize {
    (n + to - 1) & !(to - 1)
}

fn rd_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
/// Read the byte-order mark, which is the one field stored native-endian.
fn rd_ne_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

pub(crate) fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn rd_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// A u64 header word taken as a size or an offset: `None` where it does not
/// fit the target's `usize`. Narrowed with `as` on wasm32, `2^32` read as 0
/// and the parse went on with a word that was never written.
fn rd_usize(b: &[u8], at: usize) -> Option<usize> {
    usize::try_from(rd_u64(b, at)?).ok()
}

/// Where in the record region the record a hash slot names lies: the word
/// under its tag's eight bits. `None` where it does not fit the target's
/// `usize`, which is a place in no section: cut to 32 bits on wasm32, a
/// damaged slot named its record still.
#[inline(always)]
fn slot_rec(packed: u64) -> Option<usize> {
    usize::try_from(packed & 0x00ff_ffff_ffff_ffff).ok()
}

/// What the writer needs to know before it can lay the section out.
pub struct Plan {
    /// Slots in the hash, a power of two.
    pub hash_cap: usize,
    /// Entries reserved per directory buffer, and there are two of them when
    /// this exceeds the key count.
    ///
    /// The directory is the only thing standing between an insertion and an
    /// in-place checkpoint. Records have slack and the hash is never full,
    /// so both can take a new key where they lie -- but the directory is a
    /// sorted array of record offsets and an insertion shifts everything after
    /// it, which is not a change a concurrent reader can be allowed to catch
    /// half-done. So it is written into the inactive buffer and published with
    /// one aligned store of `dir_state`, exactly as a record is written into
    /// the slack and published with one store of its hash slot.
    ///
    /// Zero when no room for insertion was asked for, and then there is one
    /// buffer and the layout is what it always was. Doubling costs 4 bytes per
    /// key on an index that is about 57, and Supdb already loses the size
    /// axis, so it is opt-in rather than always.
    pub dir_cap: usize,
    /// Bytes of records.
    pub recs_len: usize,
    /// Record bytes reserved, including slack for in-place updates.
    pub recs_cap: usize,
    /// Record offset of each key, in sorted order.
    pub rec_offs: Vec<u32>,
    /// Fence: number of entries, the stride they were sampled at, where the
    /// offset array starts and where the key blob starts.
    pub fence_n: usize,
    /// Keys between two entries of the fence.
    pub fence_stride: usize,
    /// Where the fence's offsets begin.
    pub fence_offs_off: usize,
    /// Where the fence's keys begin.
    pub fence_blob_off: usize,
    /// Bytes of the fence's keys.
    pub fence_blob_len: usize,
    /// The section's length.
    pub total: usize,
    /// Bytes with anything in them. The slack is a trailing run of zeroes that
    /// only in-place updates ever write to, so it does not have to be built in
    /// memory or written to disk to be reserved -- a file can hold it as a
    /// hole and read back the same zeroes for free.
    pub written: usize,
}

fn record_len(klen: usize, next: usize) -> usize {
    // u16 klen, u16 extent count, the key, pad to 4, then 20 bytes each.
    align_up(4 + klen, REC_ALIGN) + next * EXT_BYTES
}

/// The extent count's top bit: the record is compact. It holds one inline
/// run from its tail's start, and in place of the run's twenty-byte extent a
/// four-byte header -- the run's length, and its record count with the
/// fixed and tombstone flags in the two bits above it -- from which
/// `compact_ext` rebuilds the extent exactly. Format 0007.
///
/// The extent was a sixth of the suite's 140-byte record and said nothing
/// the record's position did not: that the run is inline, starts at the
/// tail, and ends where the tail does. At 124 bytes a record, a segment's
/// scan read 0.86-0.98x the time from a hundred thousand keys to three
/// million, 29 rounds of 36 faster, with point reads level.
pub(crate) const COMPACT: u16 = 0x8000;
/// Runs shorter than this are written compact. Every record of a run takes
/// at least one byte -- a fixed run's width is never zero and a prefixed
/// record carries its prefix -- so the count fits the header's fourteen
/// bits.
pub const COMPACT_RUN: usize = 1 << 14;
pub(crate) const C_FIXED: u16 = 1 << 14;
pub(crate) const C_TOMB: u16 = 1 << 15;

/// Whether a record with these extents is written compact: the rule every
/// writer and the reserve planner share, through `record_len_exts` and
/// `segment_record_len`.
fn compacts(exts: &[Ext]) -> bool {
    matches!(exts, [e] if e.is_inline() && e.off == 0 && (e.len as usize) < COMPACT_RUN)
}

/// A compact record's length: the header, the key padded to 4, the run's
/// header, and the run padded to 4.
pub(crate) fn record_len_compact(klen: usize, run: usize) -> usize {
    align_up(4 + klen, REC_ALIGN) + 4 + align_up(run, REC_ALIGN)
}

/// The bytes a record with these extents and a tail of `tail` bytes takes,
/// compact or not.
pub fn record_len_exts(klen: usize, exts: &[Ext], tail: usize) -> usize {
    if compacts(exts) {
        record_len_compact(klen, tail)
    } else {
        record_len_tail(klen, exts.len(), tail)
    }
}

/// The bytes a segment writer's record takes for a key whose values encode
/// to one run of `run` bytes, written inline or into a block: what
/// `reserve::Planner` sizes a section by, from the same rule as the writer.
pub fn segment_record_len(klen: usize, run: usize, inline: bool, compact: bool) -> usize {
    if compact && inline && run < COMPACT_RUN {
        record_len_compact(klen, run)
    } else {
        record_len_tail(klen, 1, if inline { run } else { 0 })
    }
}

fn compact_header(e: &Ext) -> [u8; 4] {
    let records = e.records();
    debug_assert!(
        (records as usize) < COMPACT_RUN && (e.len as usize) < COMPACT_RUN,
        "a compact run's count fits fourteen bits"
    );
    let mut c = records as u16;
    if e.is_fixed() {
        c |= C_FIXED;
    }
    if e.is_tombstone() {
        c |= C_TOMB;
    }
    let mut h = [0u8; 4];
    h[0..2].copy_from_slice(&(e.len as u16).to_le_bytes());
    h[2..4].copy_from_slice(&c.to_le_bytes());
    h
}

/// The extent a compact record's header stands for, over the run it
/// describes. `last` is not stored: it is where the last record starts,
/// which is zero for one record, `(n - 1) * width` for a fixed run, and for
/// a prefixed one the offset its prefixes walk to -- what `encode_run`
/// computed as it wrote them. `None` for a header the run contradicts.
#[inline]
fn compact_ext(h: [u8; 4], run: &[u8]) -> Option<Ext> {
    let len = u16::from_le_bytes([h[0], h[1]]) as usize;
    let c = u16::from_le_bytes([h[2], h[3]]);
    let records = (c & !(C_FIXED | C_TOMB)) as u32;
    let fixed = c & C_FIXED != 0;
    if run.len() != len {
        return None;
    }
    // A value of a run takes a byte or more, and a run of bytes holds a
    // value: in one compare. A run of none is a count of nothing, or of the
    // one empty value of a fixed run.
    if records.wrapping_sub(1) as usize >= len && (len != 0 || records > 1) {
        return None;
    }
    let last = if records <= 1 {
        0
    } else if fixed {
        let n = records as usize;
        if !len.is_multiple_of(n) {
            return None;
        }
        ((n - 1) * (len / n)) as u32
    } else {
        let mut p = 0usize;
        for _ in 0..records - 1 {
            let l = crate::index::get_uvarint_len(run, &mut p);
            p = p.checked_add(l)?;
            if p >= len {
                return None;
            }
        }
        p as u32
    };
    Some(Ext {
        block: Ext::INLINE,
        off: 0,
        len: len as u32,
        last,
        count: records
            | if fixed { Ext::FIXED } else { 0 }
            | if c & C_TOMB != 0 { Ext::TOMBSTONE } else { 0 },
    })
}

/// `record_len` plus the record's tail: the bytes of its inline runs, padded
/// so the next record stays 4-aligned.
pub fn record_len_tail(klen: usize, next: usize, tail: usize) -> usize {
    record_len(klen, next) + align_up(tail, REC_ALIGN)
}

/// Append one record -- `encode`'s record layout, byte for byte -- to `out`,
/// for a writer that streams records as keys arrive instead of building the
/// section at the end. Returns the bytes appended.
pub fn stream_record(out: &mut Vec<u8>, key: &[u8], exts: &[Ext], tail: &[u8]) -> Option<usize> {
    stream_record_as(out, key, exts, tail, true)
}

/// `stream_record`, and with `compact` false the full form whatever the
/// extents, as `SegmentOptions::compact_records` off writes it. Readers take
/// either.
pub fn stream_record_as(
    out: &mut Vec<u8>,
    key: &[u8],
    exts: &[Ext],
    tail: &[u8],
    compact: bool,
) -> Option<usize> {
    stream_record_tail_at(out, key, exts, tail, compact).map(|(len, _)| len)
}

/// The bytes a record of a key `klen` long, `exts` and a tail of `tail`
/// bytes takes in `stream_record_tail_at`'s layout, compact where
/// `compact` and the extents allow; `None` where no record can hold them.
pub(crate) fn record_len_for(
    klen: usize,
    exts: &[Ext],
    tail: usize,
    compact: bool,
) -> Option<usize> {
    if klen > u16::MAX as usize || exts.len() >= COMPACT as usize {
        return None;
    }
    Some(if compact && compacts(exts) {
        record_len_compact(klen, tail)
    } else {
        record_len_tail(klen, exts.len(), tail)
    })
}

/// Where such a record's tail begins within it.
pub(crate) fn record_tail_at(klen: usize, exts: &[Ext], compact: bool) -> usize {
    let at = align_up(4 + klen, REC_ALIGN);
    if compact && compacts(exts) {
        at + 4
    } else {
        at + exts.len() * EXT_BYTES
    }
}

/// Where a record's key begins: after its two-byte key length and its
/// two-byte extent count. A table that reads its keys in place in a
/// record stream reads them here (`MemTable::key_of`).
pub(crate) const RECORD_KEY_AT: usize = 4;

/// One record into `rec`, exactly `record_len_for` bytes of it, the
/// padding zeroed wherever the slice came from; the tail's offset within
/// the record is returned. The one definition of the layout that
/// `stream_record_tail_at` and a writer laying records out in place share.
pub(crate) fn record_into(
    rec: &mut [u8],
    key: &[u8],
    exts: &[Ext],
    tail: &[u8],
    compact: bool,
) -> usize {
    rec[0..2].copy_from_slice(&(key.len() as u16).to_le_bytes());
    rec[RECORD_KEY_AT..RECORD_KEY_AT + key.len()].copy_from_slice(key);
    let at = align_up(4 + key.len(), REC_ALIGN);
    rec[4 + key.len()..at].fill(0);
    if compact && compacts(exts) {
        debug_assert_eq!(
            tail.len(),
            exts[0].len as usize,
            "a compact run is its tail"
        );
        debug_assert_eq!(rec.len(), record_len_compact(key.len(), tail.len()));
        rec[2..4].copy_from_slice(&COMPACT.to_le_bytes());
        rec[at..at + 4].copy_from_slice(&compact_header(&exts[0]));
        rec[at + 4..at + 4 + tail.len()].copy_from_slice(tail);
        rec[at + 4 + tail.len()..].fill(0);
        return at + 4;
    }
    debug_assert_eq!(
        rec.len(),
        record_len_tail(key.len(), exts.len(), tail.len())
    );
    rec[2..4].copy_from_slice(&(exts.len() as u16).to_le_bytes());
    let mut at = at;
    for e in exts {
        rec[at..at + 4].copy_from_slice(&e.block.to_le_bytes());
        rec[at + 4..at + 8].copy_from_slice(&e.off.to_le_bytes());
        rec[at + 8..at + 12].copy_from_slice(&e.len.to_le_bytes());
        rec[at + 12..at + 16].copy_from_slice(&e.last.to_le_bytes());
        rec[at + 16..at + 20].copy_from_slice(&e.count.to_le_bytes());
        at += EXT_BYTES;
    }
    rec[at..at + tail.len()].copy_from_slice(tail);
    rec[at + tail.len()..].fill(0);
    at
}

/// `record_into`, the same bytes, with each pad zeroed by one word laid
/// before the bytes beside it -- a record pads its key and its tail to
/// four, so a pad is at most three bytes and lies inside the word that
/// ends where it does -- where `record_into` filled each pad with a call
/// whatever its length, and a sixteen-byte key copied by a fixed move
/// (`MemTable::push_record`).
/// Always inline: with a second caller (`Db::seal_lay_runs`) the compiler
/// made it a call, which cost the direct run's commit 48 instructions a
/// record by `scripts/cost.sh` and the fixed key copy its constant.
#[inline(always)]
pub(crate) fn record_into_lean(
    rec: &mut [u8],
    key: &[u8],
    exts: &[Ext],
    tail: &[u8],
    compact: bool,
) -> usize {
    let klen = key.len();
    let at = align_up(4 + klen, REC_ALIGN);
    let len = rec.len();
    let one = compact && compacts(exts);
    debug_assert_eq!(
        len,
        if one {
            record_len_compact(klen, tail.len())
        } else {
            record_len_tail(klen, exts.len(), tail.len())
        },
        "a record's slice is its length"
    );
    // The pads first: every byte past them is written below, and a pad's
    // word ends where the pad does. The tail's word may be the key's (no
    // extent and no tail) or overlap the compact header (no tail), both
    // written after it.
    rec[len - 4..len].copy_from_slice(&[0; 4]);
    rec[at - 4..at].copy_from_slice(&[0; 4]);
    let count = if one { COMPACT } else { exts.len() as u16 };
    let mut hdr = [0u8; 4];
    hdr[0..2].copy_from_slice(&(klen as u16).to_le_bytes());
    hdr[2..4].copy_from_slice(&count.to_le_bytes());
    rec[0..4].copy_from_slice(&hdr);
    if let Ok(k) = <&[u8; 16]>::try_from(key) {
        rec[RECORD_KEY_AT..RECORD_KEY_AT + 16].copy_from_slice(k);
    } else {
        rec[RECORD_KEY_AT..RECORD_KEY_AT + klen].copy_from_slice(key);
    }
    if one {
        debug_assert_eq!(
            tail.len(),
            exts[0].len as usize,
            "a compact run is its tail"
        );
        rec[at..at + 4].copy_from_slice(&compact_header(&exts[0]));
        rec[at + 4..at + 4 + tail.len()].copy_from_slice(tail);
        return at + 4;
    }
    let mut at = at;
    for e in exts {
        rec[at..at + 4].copy_from_slice(&e.block.to_le_bytes());
        rec[at + 4..at + 8].copy_from_slice(&e.off.to_le_bytes());
        rec[at + 8..at + 12].copy_from_slice(&e.len.to_le_bytes());
        rec[at + 12..at + 16].copy_from_slice(&e.last.to_le_bytes());
        rec[at + 16..at + 20].copy_from_slice(&e.count.to_le_bytes());
        at += EXT_BYTES;
    }
    rec[at..at + tail.len()].copy_from_slice(tail);
    at
}

/// `stream_record_as`, reporting beside the record's length where its tail
/// begins within it, since the record is padded to its alignment after the
/// tail: what a reader that keeps a reference to the tail's bytes in place
/// of a copy needs from the one definition of the layout.
pub fn stream_record_tail_at(
    out: &mut Vec<u8>,
    key: &[u8],
    exts: &[Ext],
    tail: &[u8],
    compact: bool,
) -> Option<(usize, usize)> {
    let len = record_len_for(key.len(), exts, tail.len(), compact)?;
    let base = out.len();
    out.resize(base + len, 0);
    let tail_at = record_into(&mut out[base..], key, exts, tail, compact);
    Some((len, tail_at))
}

/// The section header and the trailer for a records-first section: the
/// records were streamed starting at `HEADER`, `recs_len` bytes of them, and
/// the trailer -- fences, directory, hash slots, each aligned -- follows
/// them. The `n` keys are answered by position: `key_at(i)` is the i-th
/// key, asked for the fence samples alone, and `each(i)` is where the
/// i-th record starts in the record region, which begins at `HEADER`,
/// with the key's hash under `seed` (`Seed::hash`), asked
/// exactly once for each i in key order -- the directory and the hash
/// slots are filled in that one pass -- so a caller whose keys live in a
/// table it already keeps reads each entry once and copies nothing for
/// the trailer. The slots are filled asking ahead (`fill_hash`). Returns
/// (header, trailer, section total).
///
/// The layout is one `FlatIndex::parse` accepts because every region is
/// addressed by offset; it differs from `encode`'s only in order, and
/// `tests/segwriter.rs` holds the two to the same answers on every read.
pub fn stream_trailer<'a>(
    n: usize,
    recs_len: usize,
    key_at: &dyn Fn(usize) -> &'a [u8],
    each: &mut dyn FnMut(usize) -> (u32, u64),
    generation: u64,
    seed: Seed,
) -> Option<(Vec<u8>, Vec<u8>, usize)> {
    stream_trailer_in(Vec::new(), n, recs_len, key_at, each, generation, seed)
}

/// The buffer a trailer is composed in: what `stream_trailer_in` asks of
/// it. A trailer is the directory's four bytes a key and the hash slots
/// beside them, twenty to forty bytes a key held from the finish's fill
/// to its write, so the caller says where that lives.
pub trait TrailerBuf: std::ops::DerefMut<Target = [u8]> {
    /// `n` bytes long, the new ones `v`.
    fn resize(&mut self, n: usize, v: u8);
    /// `s` at the buffer's end.
    fn extend_from_slice(&mut self, s: &[u8]);
}

impl TrailerBuf for Vec<u8> {
    fn resize(&mut self, n: usize, v: u8) {
        Vec::resize(self, n, v)
    }
    fn extend_from_slice(&mut self, s: &[u8]) {
        Vec::extend_from_slice(self, s)
    }
}

/// The length of the section `stream_trailer_in` composes for `n` keys
/// over `recs_len` bytes of records, the keys it samples into the fence
/// coming to `fence_blob` bytes (`fence_blob_len`): the header, the
/// records, the fence, the directory and the hash slots with the padding
/// between them, as the composer lays them out, which holds itself to
/// this answer. For a caller that has to know a finished segment's length
/// before it composes the trailer (`SegmentWriter::finished_len_bound`).
pub fn stream_section_len(n: usize, recs_len: usize, fence_blob: usize) -> Option<usize> {
    if recs_len > MAX_RECS {
        return None;
    }
    let cap = hash_cap_for(n)?;
    let mut at = align_up(HEADER + recs_len, 4);
    let fence_n = n.div_ceil(fence_stride(n));
    if fence_n > 0 {
        at = at.checked_add((fence_n + 1) * 4)?.checked_add(fence_blob)?;
    }
    at = align_up(align_up(at, 4).checked_add(n.checked_mul(4)?)?, 8);
    at.checked_add(cap.checked_mul(SLOT)?)
}

/// The bytes of the keys a section of `n` keys samples into its fence,
/// every `fence_stride(n)`th from the first, `key_len` answering a key's
/// length by its rank: what `stream_section_len` is told of them.
pub fn fence_blob_len(n: usize, key_len: impl Fn(usize) -> usize) -> usize {
    let stride = fence_stride(n);
    (0..n.div_ceil(stride)).map(|i| key_len(i * stride)).sum()
}

/// `stream_trailer` into the caller's buffer `t`, handed over empty and
/// handed back holding the trailer: the same bytes whatever the buffer.
///
/// Generic over the two callbacks, so a finish's pass over its keys is one
/// loop with the source's reads in it, not a call through a pointer a key.
pub fn stream_trailer_in<'a, B: TrailerBuf>(
    mut t: B,
    n: usize,
    recs_len: usize,
    key_at: impl Fn(usize) -> &'a [u8],
    mut each: impl FnMut(usize) -> (u32, u64),
    generation: u64,
    seed: Seed,
) -> Option<(Vec<u8>, B, usize)> {
    debug_assert!(t.is_empty(), "a trailer composed into an empty buffer");
    if recs_len > MAX_RECS {
        return None;
    }
    let recs_off = HEADER;
    let cap = hash_cap_for(n)?;
    let mask = cap - 1;

    let mut at = recs_off + recs_len; // absolute section offset of t's end
    fn pad_to<B: TrailerBuf>(t: &mut B, at: &mut usize, align: usize) {
        let want = align_up(*at, align);
        t.resize(t.len() + (want - *at), 0);
        *at = want;
    }
    // Fences.
    pad_to(&mut t, &mut at, 4);
    let stride = fence_stride(n);
    let fence_n = n.div_ceil(stride);
    let fence_offs_off = at;
    let mut fence_blob = 0usize;
    if fence_n > 0 {
        let offs_len = (fence_n + 1) * 4;
        let mut blob: Vec<u8> = Vec::new();
        let mut offs: Vec<u8> = Vec::with_capacity(offs_len);
        for i in 0..fence_n {
            offs.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            blob.extend_from_slice(key_at(i * stride));
        }
        offs.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        t.extend_from_slice(&offs);
        t.extend_from_slice(&blob);
        at += offs_len + blob.len();
        fence_blob = blob.len();
    }
    // Directory, then the hash slots, 8-aligned: both regions laid out
    // first and filled in one pass, each key's offset into its directory
    // word and its slot, the slots as `encode` fills its own, byte for
    // byte.
    pad_to(&mut t, &mut at, 4);
    let dir_off = at;
    let dir_start = t.len();
    t.resize(dir_start + n * 4, 0);
    at += n * 4;
    pad_to(&mut t, &mut at, 8);
    let hash_off = at;
    let hash_start = t.len();
    t.resize(hash_start + cap * SLOT, 0);
    {
        let (dir, slots) = t[dir_start..].split_at_mut(hash_start - dir_start);
        fill_hash(
            &mut slots[..cap * SLOT],
            mask,
            n,
            |i| {
                let (off, h) = each(i);
                dir[i * 4..i * 4 + 4].copy_from_slice(&off.to_le_bytes());
                (h, off)
            },
            // Asking ahead, as a value the compiler is not shown: told it
            // is constant, the fill's loop kept one value more in flight
            // than registers hold beside this function's own, a move out
            // and back a key, which the switch taken at run time kept out.
            std::hint::black_box(true),
        );
    }
    at += cap * SLOT;
    let total = at;
    debug_assert_eq!(
        Some(total),
        stream_section_len(n, recs_len, fence_blob),
        "the section is the length `stream_section_len` says"
    );

    let mut h = vec![0u8; HEADER];
    h[0..4].copy_from_slice(&MAGIC.to_ne_bytes());
    h[4..8].copy_from_slice(&VERSION.to_le_bytes());
    for (i, v) in [
        generation,
        0u64,
        0u64,
        0u64,
        0u64,
        0u64,
        n as u64,
        cap as u64,
        hash_off as u64,
        dir_off as u64,
        recs_off as u64,
        recs_len as u64,
        recs_len as u64,
        recs_len as u64,
        fence_offs_off as u64,
        fence_n as u64,
        stride as u64,
        0u64,
        0u64,
    ]
    .iter()
    .enumerate()
    {
        h[8 + i * 8..16 + i * 8].copy_from_slice(&v.to_le_bytes());
    }
    for (i, w) in seed.words().iter().enumerate() {
        h[W_SEED + i * 8..W_SEED + i * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }
    Some((h, t, total))
}

/// Measure the section before writing it, so the whole thing can be built into
/// one allocation of the right size rather than grown.
/// `insert_slack` is how many keys beyond the current set the directory should
/// have room for. Zero reproduces the single-buffer layout byte for byte.
pub fn plan(all: &[(&[u8], &crate::index::Extents)], insert_slack: usize) -> Option<Plan> {
    plan_inline(all, &[], insert_slack, true)
}

/// `plan`, with a tail of inline-run bytes per key (`tails` is empty or one
/// entry per key) and a choice about the half-again record slack. The slack
/// exists so a store whose keys gain extents can publish updates in place;
/// an immutable segment never will, so its writer turns it off and saves the
/// bytes.
pub fn plan_inline(
    all: &[(&[u8], &crate::index::Extents)],
    tails: &[&[u8]],
    insert_slack: usize,
    record_slack: bool,
) -> Option<Plan> {
    let mut rec_offs = Vec::with_capacity(all.len());
    let mut at = 0usize;
    for (k, exts) in all {
        if k.len() > u16::MAX as usize {
            return None;
        }
        let n = exts.as_slice().len();
        if n >= COMPACT as usize {
            return None;
        }
        if at > MAX_RECS {
            return None;
        }
        rec_offs.push(at as u32);
        let tail = tails.get(rec_offs.len() - 1).map_or(0, |t| t.len());
        at = at.checked_add(record_len_exts(k.len(), exts.as_slice(), tail))?;
    }
    // The fence samples every `stride`-th key. `fence_n + 1` offsets, so an
    // entry's key is the span between its offset and the next.
    let stride = fence_stride(all.len());
    let fence_n = all.len().div_ceil(stride);
    let fence_blob_len: usize = (0..fence_n)
        .map(|i| all[i * stride].0.len())
        .try_fold(0usize, |a, b| a.checked_add(b))?;

    let l = section_layout(
        all.len(),
        at,
        fence_n,
        fence_blob_len,
        insert_slack,
        record_slack,
    )?;
    Some(Plan {
        hash_cap: l.hash_cap,
        dir_cap: l.dir_cap,
        recs_len: at,
        recs_cap: l.recs_cap,
        rec_offs,
        fence_n,
        fence_stride: stride,
        fence_offs_off: l.fence_offs_off,
        fence_blob_off: l.fence_blob_off,
        fence_blob_len,
        total: l.total,
        written: l.recs_off + at,
    })
}

/// Where a section's regions land and how long it is (`section_layout`).
pub struct SectionLayout {
    /// Slots in the hash, a power of two.
    pub hash_cap: usize,
    /// Entries reserved in each directory buffer.
    pub dir_cap: usize,
    /// Where the fence's offsets begin.
    pub fence_offs_off: usize,
    /// Where the fence's keys begin.
    pub fence_blob_off: usize,
    /// Where the record region begins.
    pub recs_off: usize,
    /// Bytes reserved for records, slack included.
    pub recs_cap: usize,
    /// The section's length.
    pub total: usize,
}

/// Where a section's regions land, from the four aggregates that decide them:
/// the key count, the record bytes, and the fence's entry count and blob
/// length. Nothing here needs the keys themselves.
///
/// Public and separate because the head reserve has to be sized before a key
/// is written, and a caller streaming its input cannot hand over slices of
/// everything. `plan_inline` calls this after counting; `reserve::Planner`
/// calls it after accumulating. Two copies of this arithmetic would be two
/// definitions of the section, and they would drift.
pub fn section_layout(
    keys: usize,
    rec_bytes: usize,
    fence_n: usize,
    fence_blob_len: usize,
    insert_slack: usize,
    record_slack: bool,
) -> Option<SectionLayout> {
    if rec_bytes > MAX_RECS {
        return None;
    }
    let cap = hash_cap_for(keys)?;

    // Half again, so a store whose keys gain extents can publish updates
    // without rewriting anything -- unless the caller says the section is
    // never edited in place.
    let slack = if record_slack {
        rec_bytes * SLACK_NUM / SLACK_DEN
    } else {
        0
    };
    let recs_cap = rec_bytes.checked_add(slack)?;
    if recs_cap > MAX_RECS {
        return None;
    }

    // One buffer when nothing asked for insert room, two when something did.
    let dir_cap = if insert_slack == 0 {
        0
    } else {
        keys.checked_add(insert_slack)?
    };
    let dir_bytes = if dir_cap == 0 {
        keys * 4
    } else {
        dir_cap.checked_mul(8)?
    };
    let fence_offs_off = HEADER + cap * SLOT + dir_bytes;
    let fence_offs_len = if fence_n == 0 { 0 } else { (fence_n + 1) * 4 };
    let fence_blob_off = fence_offs_off + fence_offs_len;
    // Records are 4-aligned within the section, and the blob is bytes, so the
    // record region is realigned after it.
    let recs_off = align_up(fence_blob_off + fence_blob_len, REC_ALIGN);
    Some(SectionLayout {
        hash_cap: cap,
        dir_cap,
        fence_offs_off,
        fence_blob_off,
        recs_off,
        recs_cap,
        total: recs_off + recs_cap,
    })
}

/// `work` of each of `parts` in turn: the browser's build starts no thread.
#[cfg(target_family = "wasm")]
fn on_threads<T: Send>(parts: Vec<T>, work: impl Fn(T) + Sync) {
    parts.into_iter().for_each(work);
}

/// `work` of each of `parts`, each on a thread of its own, or on this one
/// where the system refuses the thread: the threads are for speed alone.
#[cfg(not(target_family = "wasm"))]
fn on_threads<T: Send>(parts: Vec<T>, work: impl Fn(T) + Sync) {
    let parts: Vec<_> = parts
        .into_iter()
        .map(|p| std::sync::Mutex::new(Some(p)))
        .collect();
    let run = |i: usize| {
        let part = parts[i].lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(p) = part {
            work(p);
        }
    };
    let run = &run;
    std::thread::scope(|sc| {
        for i in 0..parts.len() {
            let builder = crate::db::blocks::ThreadStart::new("supdb-hash");
            #[cfg(test)]
            let builder = refused_thread::builder(builder, i);
            if builder.spawn_scoped(sc, move || run(i)).is_err() {
                run(i);
            }
        }
    });
}

/// A test's: the shares of `on_threads` past `KEEP` whose threads the
/// system refuses, asked for on a stack no address space holds, and how
/// many were.
#[cfg(test)]
mod refused_thread {
    use std::cell::Cell;
    thread_local! {
        pub(super) static KEEP: Cell<usize> = const { Cell::new(usize::MAX) };
        pub(super) static REFUSED: Cell<usize> = const { Cell::new(0) };
    }
    pub(super) fn builder(
        b: crate::db::blocks::ThreadStart,
        share: usize,
    ) -> crate::db::blocks::ThreadStart {
        if share < KEEP.get() {
            return b;
        }
        REFUSED.set(REFUSED.get() + 1);
        b.refused()
    }
}

/// Serialize the index. `all` must be sorted by key.
///
/// `seed` keys the hash (`Seed::hash`), and goes into the header, from
/// which a reader takes the same hash -- a hash mismatch between the two
/// would present as keys that exist and cannot be found.
/// `insert_slack` reserves directory room, and a second buffer to publish into,
/// so a later checkpoint can add keys without rewriting the section. Zero
/// reproduces the single-buffer layout byte for byte.
pub fn encode(
    all: &[(&[u8], &crate::index::Extents)],
    generation: u64,
    prev: Option<(u64, u64, u64, u64, u64)>,
    seed: Seed,
    insert_slack: usize,
    parallel: bool,
) -> Option<(Vec<u8>, usize)> {
    encode_inline(
        all,
        &[],
        generation,
        prev,
        seed,
        insert_slack,
        true,
        parallel,
    )
}

/// `encode`, with each key's inline runs (`tails`, empty or one per key,
/// laid down after that key's extents) and the record slack under the
/// caller's control. See `plan_inline`.
#[allow(clippy::too_many_arguments)]
pub fn encode_inline(
    all: &[(&[u8], &crate::index::Extents)],
    tails: &[&[u8]],
    generation: u64,
    prev: Option<(u64, u64, u64, u64, u64)>,
    seed: Seed,
    insert_slack: usize,
    record_slack: bool,
    parallel: bool,
) -> Option<(Vec<u8>, usize)> {
    let p = plan_inline(all, tails, insert_slack, record_slack)?;
    // Only the part with anything in it. The header still describes the full
    // reserved region, so a reader maps the slack and an in-place update
    // writes into it; it simply is not built here and not written.
    let mut out = vec![0u8; p.written];

    let hash_off = HEADER;
    let dir_off = hash_off + p.hash_cap * SLOT;
    let recs_off = p.total - p.recs_cap;

    // Native-endian, and the only field here written that way: this section
    // is the one a lookup addresses in place, handing back `&[Ext]` borrowed
    // from the mapping, so it is meaningful only on the byte order that wrote
    // it. On a little-endian machine these bytes are what `to_le_bytes`
    // produced, so no file already written changes. `is_flat` then rejects a
    // section of the other order instead of reinterpreting its extents.
    out[0..4].copy_from_slice(&MAGIC.to_ne_bytes());
    out[4..8].copy_from_slice(&VERSION.to_le_bytes());
    let (pg, pt, po, ps, pu) = prev.unwrap_or((0, 0, 0, 0, 0));
    for (i, v) in [
        generation,
        pg,
        pt,
        po,
        ps,
        pu,
        all.len() as u64,
        p.hash_cap as u64,
        hash_off as u64,
        dir_off as u64,
        recs_off as u64,
        p.recs_len as u64,
        p.recs_cap as u64,
        // Bump cursor: where the next in-place update writes its record.
        p.recs_len as u64,
        p.fence_offs_off as u64,
        p.fence_n as u64,
        p.fence_stride as u64,
        // Entries reserved per directory buffer, 0 when there is one buffer.
        p.dir_cap as u64,
        // The publish word: which directory is live, and how many keys it
        // holds. Packed into one u64 so an insertion, which changes both,
        // becomes a single aligned store rather than two writes a reader could
        // catch between. Zero means "the header's dir_off and nkeys stand",
        // which is the single-buffer layout.
        if p.dir_cap == 0 {
            0
        } else {
            ((dir_off as u64) << 32) | all.len() as u64
        },
    ]
    .iter()
    .enumerate()
    {
        let at = 8 + i * 8;
        out[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    for (i, w) in seed.words().iter().enumerate() {
        out[W_SEED + i * 8..W_SEED + i * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }

    // Records, then the rank directory, then the hash over them.
    //
    // A key's record goes at `rec_offs[i]`, which is a prefix sum, so a range
    // of keys writes a *contiguous* range of record bytes; its directory entry
    // goes at `i * 4`. Both regions are disjoint per key and the two regions
    // are disjoint from each other, so this loop splits cleanly across threads
    // with no synchronisation and no atomics -- the offsets were already
    // computed by `plan`.
    let _t_enc = std::time::Instant::now();
    let write_records = |recs: &mut [u8], dir: &mut [u8], from: usize, upto: usize| {
        // `from == upto` on an empty index, and there is no first record to
        // take a base from.
        if from >= upto {
            return;
        }
        let rec_base = p.rec_offs[from] as usize;
        for (i, (k, exts)) in all.iter().enumerate().take(upto).skip(from) {
            let (k, exts) = (*k, *exts);
            let base = p.rec_offs[i] as usize - rec_base;
            let slice = exts.as_slice();
            recs[base..base + 2].copy_from_slice(&(k.len() as u16).to_le_bytes());
            recs[base + 4..base + 4 + k.len()].copy_from_slice(k);
            let mut e_at = base + align_up(4 + k.len(), REC_ALIGN);
            if compacts(slice) {
                recs[base + 2..base + 4].copy_from_slice(&COMPACT.to_le_bytes());
                recs[e_at..e_at + 4].copy_from_slice(&compact_header(&slice[0]));
                e_at += 4;
                if let Some(tail) = tails.get(i) {
                    recs[e_at..e_at + tail.len()].copy_from_slice(tail);
                }
                let d = (i - from) * 4;
                dir[d..d + 4].copy_from_slice(&p.rec_offs[i].to_le_bytes());
                continue;
            }
            recs[base + 2..base + 4].copy_from_slice(&(slice.len() as u16).to_le_bytes());
            for e in slice {
                recs[e_at..e_at + 4].copy_from_slice(&e.block.to_le_bytes());
                recs[e_at + 4..e_at + 8].copy_from_slice(&e.off.to_le_bytes());
                recs[e_at + 8..e_at + 12].copy_from_slice(&e.len.to_le_bytes());
                recs[e_at + 12..e_at + 16].copy_from_slice(&e.last.to_le_bytes());
                recs[e_at + 16..e_at + 20].copy_from_slice(&e.count.to_le_bytes());
                e_at += EXT_BYTES;
            }
            if let Some(tail) = tails.get(i) {
                recs[e_at..e_at + tail.len()].copy_from_slice(tail);
            }
            let d = (i - from) * 4;
            dir[d..d + 4].copy_from_slice(&p.rec_offs[i].to_le_bytes());
        }
    };

    let threads = if parallel {
        std::thread::available_parallelism()
            .map(|t| t.get())
            .unwrap_or(1)
            .min(8)
    } else {
        1
    };
    if threads < 2 || all.len() < 64 * 1024 {
        let (head, recs) = out.split_at_mut(recs_off);
        let dir = &mut head[dir_off..dir_off + all.len() * 4];
        write_records(recs, dir, 0, all.len());
    } else {
        let per = all.len().div_ceil(threads);
        let (head, mut recs) = out.split_at_mut(recs_off);
        let mut dir = &mut head[dir_off..dir_off + all.len() * 4];
        let mut parts: Vec<(&mut [u8], &mut [u8], usize, usize)> = Vec::with_capacity(threads);
        let mut from = 0usize;
        while from < all.len() {
            let upto = (from + per).min(all.len());
            // The record bytes this range owns run to the next range's first
            // record, or to the end of what was written for the last range.
            let rec_end = if upto == all.len() {
                recs.len()
            } else {
                p.rec_offs[upto] as usize - p.rec_offs[from] as usize
            };
            let (r, rrest) = recs.split_at_mut(rec_end);
            let (d, drest) = dir.split_at_mut((upto - from) * 4);
            parts.push((r, d, from, upto));
            recs = rrest;
            dir = drest;
            from = upto;
        }
        on_threads(parts, |(r, d, a, b)| write_records(r, d, a, b));
    }

    // The timing hook is not in the wasm build.
    #[cfg(not(target_family = "wasm"))]
    enc_phase("recs", _t_enc);
    let _t_enc = std::time::Instant::now();
    // The fence: every stride-th key copied out, with one more offset than
    // entries so an entry's key is the span to the next.
    let mut blob_at = p.fence_blob_off;
    for i in 0..p.fence_n {
        let k = all[i * p.fence_stride].0;
        let o = p.fence_offs_off + i * 4;
        out[o..o + 4].copy_from_slice(&((blob_at - p.fence_blob_off) as u32).to_le_bytes());
        out[blob_at..blob_at + k.len()].copy_from_slice(k);
        blob_at += k.len();
    }
    if p.fence_n > 0 {
        let o = p.fence_offs_off + p.fence_n * 4;
        out[o..o + 4].copy_from_slice(&(p.fence_blob_len as u32).to_le_bytes());
    }

    // The timing hook is not in the wasm build.
    #[cfg(not(target_family = "wasm"))]
    enc_phase("fence", _t_enc);
    let _t_enc = std::time::Instant::now();
    let mask = p.hash_cap - 1;
    // The hash is two thirds of the encode: the probe writes land at random
    // slots in a table that is 16MB at a million keys, so it is miss-bound
    // rather than compute-bound, which is the shape more memory-level
    // parallelism helps most.
    //
    // Claiming a slot with compare-exchange makes it safe to do from several
    // threads -- each key ends up owning exactly one slot. It does change
    // where colliding keys land: the sequential loop always gives the earlier
    // key the earlier slot, and here it goes to whichever thread arrived
    // first. Every lookup still finds every key.
    //
    // The order of the index section's slots then depends on how the threads
    // ran, and nothing relies on it: two sequential builds of one input
    // differ already, by the superblock's timestamp.
    let aligned = (out.as_ptr() as usize + hash_off).is_multiple_of(8);
    if !parallel || threads < 2 || all.len() < 64 * 1024 || !aligned {
        let n = all.len();
        // The plain fill: the lookahead is priced on the streamed finish
        // (`stream_trailer`) and on nothing this path writes.
        fill_hash(
            &mut out[hash_off..hash_off + p.hash_cap * SLOT],
            mask,
            n,
            |i| (seed.hash(all[i].0), p.rec_offs[i]),
            false,
        );
    } else {
        use std::sync::atomic::{AtomicU64, Ordering};
        /// The slot array, shared across the scope. Every write is a
        /// compare-exchange on one `AtomicU64`, and the region is checked
        /// 8-aligned above, so this is a shared `&[AtomicU64]` in all but
        /// spelling.
        struct Slots(*mut AtomicU64, usize);
        // SAFETY: the pointer addresses `hash_cap` slots inside `out`, which
        // outlives the scope; every access below is an atomic on one slot.
        unsafe impl Sync for Slots {}
        let slots = Slots(
            // SAFETY: `hash_off` is the slots' place inside `out`, sized above
            // to hold `hash_cap` of them behind it.
            unsafe { out.as_mut_ptr().add(hash_off) as *mut AtomicU64 },
            p.hash_cap,
        );
        let per = all.len().div_ceil(threads);
        let parts = (0..threads)
            .map(|t| (t * per, ((t + 1) * per).min(all.len())))
            .filter(|&(from, upto)| from < upto)
            .collect();
        let slots = &slots;
        let rec_offs = &p.rec_offs;
        on_threads(parts, |(from, upto): (usize, usize)| {
            for (i, (k, _)) in all.iter().enumerate().take(upto).skip(from) {
                let h = seed.hash(k);
                let tag = ((h >> 56) | 1) & 0xff;
                let packed = (tag << 56) | rec_offs[i] as u64;
                let mut s = first_slot(h, mask);
                loop {
                    debug_assert!(s < slots.1);
                    // SAFETY: `s` is masked to the table size.
                    let cell = unsafe { &*slots.0.add(s) };
                    if cell
                        .compare_exchange(0, packed, Ordering::Relaxed, Ordering::Relaxed)
                        .is_ok()
                    {
                        break;
                    }
                    s = (s + 1) & mask;
                    crate::flatindex::count_step(crate::flatindex::Steps::Fill);
                }
            }
        });
    }
    Some((out, p.total))
}

/// A validated view of a mapped index: where the three regions are, and
/// nothing copied out of them.
///
/// Deliberately holds offsets rather than borrows. `Reader` owns the mapping,
/// so an index that borrowed from it would make `Reader` self-referential;
/// and re-parsing the header on every lookup to dodge that would put fifteen
/// header reads on a path whose whole purpose is to be short. The section is
/// passed back in at each call instead.
#[derive(Clone)]
pub struct FlatIndex {
    hash: (usize, usize),
    /// How the section's keys hash: by its version, and under its seed.
    key_hash: KeyHash,
    dir: (usize, usize),
    recs: (usize, usize),
    hash_cap: usize,
    mask: usize,
    nkeys: usize,
    /// The record region's bytes over its keys, at least one: what a hint
    /// that estimates a span of records from a count of ranks scales by
    /// (`Blob::prefetch_ranks_est`). Taken once here and never divided
    /// for on a scan.
    mean_record_len: usize,
    /// The bytes past a record's first that a point read asks for ahead
    /// of its header (`ask_record`): the mean record length less one,
    /// at most `ASK_RECORD_MAX` less one. Taken once here.
    ask_span: usize,
    /// Absolute offset of the record region within the section, and how much
    /// of it is reserved. `bump` is where the next in-place update lands.
    recs_off: usize,
    recs_cap: usize,
    bump: usize,
    /// Fence offsets, fence blob, entry count and stride. Zero entries means
    /// no fence, and `seek` falls back to searching the records.
    fence_offs: (usize, usize),
    fence_blob: (usize, usize),
    fence_n: usize,
    fence_stride: usize,
    /// The section's generation, counted by its writer.
    pub generation: u64,
    /// The checkpoint before this one, where the header names one: its
    /// generation and time, and where its section lies, stored and
    /// uncompressed.
    pub prev: Option<(u64, u64, u64, u64, u64)>,
    /// The checksum row, when the section carries one: its offset (the
    /// covered length) and piece shift. `Blob::open` verifies it.
    pub crc_off: usize,
    /// The bytes a checksum of the row covers, as a shift.
    pub piece_shift: u32,
}

/// The secret a keyed hash is taken under (`Seed::hash`): two words drawn
/// where it is made, and two more spread from them. A segment carries the
/// two it was written under in its key section's header (`W_SEED`), and a
/// store's tables the ones its open drew, so a key whose slot an outsider
/// could compute is one nobody outside can.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Seed {
    /// The two words drawn, as a header holds them.
    w: [u64; 2],
    /// The four secrets the hashes take, each spread from the words, so
    /// that two words chosen by hand (`SUPDB_HASH_SEED`, a test's) key the
    /// hashes as a draw does.
    s: [u64; 4],
}

/// The folded 128-bit product: the halves of `a * b` exclusive-or'd.
#[inline(always)]
fn fold_mul(a: u64, b: u64) -> u64 {
    let m = u128::from(a) * u128::from(b);
    (m as u64) ^ ((m >> 64) as u64)
}

/// splitmix64's step, spreading a seed's two words to four.
const fn splitmix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Seed {
    /// The seed of two words, as a header holds them (`Seed::words`).
    pub const fn from_words(w: [u64; 2]) -> Seed {
        Seed {
            w,
            s: [
                splitmix(w[0]),
                splitmix(w[1] ^ 0xBB67_AE85_84CA_A73B),
                splitmix(w[0] ^ w[1].rotate_left(32)),
                splitmix(w[1] ^ 0x6A09_E667_F3BC_C909),
            ],
        }
    }

    /// The two words a header holds.
    pub fn words(&self) -> [u64; 2] {
        self.w
    }

    /// A seed nobody can predict: two words of the standard library's
    /// keyed hasher, whose keys it draws from the operating system. A
    /// store's seed is pinned by its options instead (`Options::hash_seed`,
    /// `SegmentOptions::seed`).
    pub fn draw() -> Seed {
        use std::hash::{BuildHasher, Hasher};
        let word = |i: u64| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            h.finish()
        };
        Seed::from_words([word(0), word(1)])
    }

    /// `key`'s hash under this seed: the key's words, each moved by a
    /// secret, multiplied and folded, and the fold multiplied again by the
    /// length under the other two. A sixteen-byte key is two loads and two
    /// multiplies; a longer one folds its sixteen-byte pieces into the
    /// second word as it goes; a shorter one is read in two overlapping
    /// words that between them hold every byte, the length telling apart
    /// what they would otherwise share.
    #[inline(always)]
    pub fn hash(&self, key: &[u8]) -> u64 {
        let s = &self.s;
        let len = key.len();
        let rd = |i: usize| u64::from_le_bytes(key[i..i + 8].try_into().expect("eight bytes"));
        let rd4 = |i: usize| {
            u64::from(u32::from_le_bytes(
                key[i..i + 4].try_into().expect("four bytes"),
            ))
        };
        let (a, b) = if len == 16 {
            (rd(0), rd(8))
        } else if len > 16 {
            let mut acc = 0u64;
            let mut i = 0;
            while len - i > 16 {
                acc = fold_mul(rd(i) ^ s[0], rd(i + 8) ^ s[1] ^ acc);
                i += 16;
            }
            (rd(len - 16), rd(len - 8) ^ acc)
        } else if len >= 8 {
            (rd(0), rd(len - 8))
        } else if len >= 4 {
            (rd4(0), rd4(len - 4))
        } else if len > 0 {
            let w =
                u64::from(key[0]) | u64::from(key[len / 2]) << 8 | u64::from(key[len - 1]) << 16;
            (w, 0)
        } else {
            (0, 0)
        };
        fold_mul(fold_mul(a ^ s[0], b ^ s[1]) ^ s[2], len as u64 ^ s[3])
    }
}

impl Seed {
    /// `key`'s hash in a live table under this seed: for a sixteen-byte
    /// key, the fold of its two words each moved by a secret, then spread
    /// by two rotations of itself; for any other, `Seed::hash`. One multiply
    /// where `hash` takes two, for a structure whose seed is never written
    /// anywhere: the fold alone follows the draw on a run of numbers, and
    /// the rotations take its low half into the bits a table's slot is cut
    /// from (`db::slot_of`), which holds the walk over numbered keys to a
    /// random function's at every draw (`db::put_index`).
    #[inline(always)]
    pub fn table_hash(&self, key: &[u8]) -> u64 {
        if let Ok(k) = <&[u8; 16]>::try_from(key) {
            let a = u64::from_le_bytes(k[..8].try_into().expect("eight bytes"));
            let b = u64::from_le_bytes(k[8..].try_into().expect("eight bytes"));
            let x = fold_mul(a ^ self.s[0], b ^ self.s[1]);
            return x ^ x.rotate_left(29) ^ x.rotate_left(47);
        }
        self.hash(key)
    }
}

/// The hash a section's keys are found by: a version-3 section's FNV-1a,
/// or a version-4 section's keyed hash under the seed it carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyHash {
    /// FNV-1a, a version-3 section's.
    Fnv,
    /// The keyed hash under a seed, a version-4 section's.
    Seeded(Seed),
}

impl KeyHash {
    /// `key`'s hash in a section of this kind.
    #[inline(always)]
    pub fn hash(&self, key: &[u8]) -> IndexHash {
        IndexHash(match self {
            KeyHash::Fnv => key_hash(key),
            KeyHash::Seeded(s) => s.hash(key),
        })
    }

    /// The seed, where the hash is keyed.
    pub fn seed(&self) -> Option<Seed> {
        match self {
            KeyHash::Fnv => None,
            KeyHash::Seeded(s) => Some(*s),
        }
    }
}

/// A key's hash in one file's key index, as the reads that take it want it
/// (`Blob::read_all_hashed`). `KeyHash::hash` alone makes one, since a hash
/// taken any other way, `key_hash` of a file with a seed among them, finds
/// no key. It is of the file whose `Blob::key_hash` took it, and in another
/// file it finds none.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct IndexHash(u64);

impl IndexHash {
    /// The hash as the index's slots use it: the tag from the top byte, the
    /// first slot from the rest.
    #[inline(always)]
    pub fn bits(self) -> u64 {
        self.0
    }
}

/// The hash the flat index of a segment from before seeds is built with
/// (`Seed`), still read.
///
/// It lives here, beside `Seed`, because the segment writer does not compile
/// for wasm while the reader, which does, has to agree with it about the hash
/// exactly: a writer and a reader that disagreed about it would present as
/// keys that exist and cannot be found.
///
/// FNV-1a. Not a fast hash, deliberately: FxHash was tried for the store's
/// internal maps and made the write path ten times slower, because the keys
/// were structured and near-identical and multiply-rotate hashing clusters on
/// exactly that shape.
#[inline]
pub fn key_hash(key: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    // A sixteen-byte key, the suite's, by a loop of a constant count: the
    // same bytes in the same order, three instructions each where the
    // loop over a slice's length was five and a dispatch on the length,
    // 75 instructions of a point read against 52.
    if let Ok(k) = <&[u8; 16]>::try_from(key) {
        for &b in k {
            h ^= b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        return h;
    }
    for &b in key {
        h ^= b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

/// Each value of a fixed run of `records` values (`CompactFixed`), in
/// order, and how many: what `index::each_value` hands over for the
/// extent `compact_ext` makes of the same header. `records` divides the
/// run's length and is not zero, which `compact_fixed_tomb_at` holds.
#[inline(always)]
pub(crate) fn each_fixed(run: &[u8], records: usize, f: &mut impl FnMut(&[u8])) -> u64 {
    if records == 1 {
        f(run);
    } else {
        for v in run.chunks_exact(run.len() / records) {
            f(v);
        }
    }
    records as u64
}

/// Whether two keys are the same bytes. Keys of eight to sixteen bytes,
/// the suite's and most stores', compare as two words each, the first
/// eight bytes and the last eight, which overlap where the key is short of
/// sixteen: the library's compare is a call and a dispatch on the length,
/// twenty instructions of a point read for sixteen bytes.
#[inline(always)]
pub(crate) fn key_eq(a: &[u8], b: &[u8]) -> bool {
    let n = a.len();
    if n != b.len() {
        return false;
    }
    if !(8..=16).contains(&n) {
        return a == b;
    }
    let w = |k: &[u8], at: usize| {
        let mut x = [0u8; 8];
        x.copy_from_slice(&k[at..at + 8]);
        u64::from_ne_bytes(x)
    };
    (w(a, 0) ^ w(b, 0)) | (w(a, n - 8) ^ w(b, n - 8)) == 0
}

/// True if `sec` looks like this format rather than the varint one.
pub fn is_flat(sec: &[u8]) -> bool {
    rd_ne_u32(sec, 0) == Some(MAGIC) && matches!(rd_u32(sec, 4), Some(VERSION | VERSION_FNV))
}

/// How a section hashes its keys: its version's hash, and a version-4
/// section's seed, from its header.
fn key_hash_of(sec: &[u8]) -> Option<KeyHash> {
    Some(if rd_u32(sec, 4)? == VERSION {
        KeyHash::Seeded(Seed::from_words([
            rd_u64(sec, W_SEED)?,
            rd_u64(sec, W_SEED + 8)?,
        ]))
    } else {
        KeyHash::Fnv
    })
}

impl FlatIndex {
    /// How this section's keys hash (`KeyHash`).
    #[inline(always)]
    pub fn key_hash(&self) -> KeyHash {
        self.key_hash
    }

    /// Validate the header and take borrows of the three regions.
    ///
    /// Only the header is checked here -- that is the entire point, an open
    /// that does work proportional to the key count is the thing being
    /// removed. Per-record bounds are checked at the point of use instead, so
    /// a damaged record costs that one lookup rather than the open.
    pub fn parse(sec: &[u8]) -> Option<FlatIndex> {
        FlatIndex::parse_in(sec)
    }

    /// The bytes of the section `parse` read: the header, and the fence's
    /// last offset word where the section has a fence (an empty range
    /// where it has none). What a reader that verifies its pieces as they
    /// are read verifies at its open (`blob::Blob::open_checked_as_read`).
    pub(crate) fn parsed_ranges(&self, len: usize) -> [(usize, usize); 2] {
        let fence = if self.fence_n > 0 {
            (self.fence_offs.1 - 4, self.fence_offs.1)
        } else {
            (0, 0)
        };
        [(0, HEADER.min(len)), fence]
    }

    /// `parse` over a section however its reader holds it: the header's
    /// words, the section's length, and the one word of the fence's
    /// offsets that says how long its keys are.
    pub fn parse_in<'a, S: Sect<'a>>(sec: S) -> Option<FlatIndex> {
        let len = sec.size();
        let head = sec.range(0, HEADER.min(len))?;
        FlatIndex::parse_head(head, len, |at| sec.u32_at(at))
    }

    /// `sec` is the section's header, `len` the section's length, and
    /// `word` a little-endian word of the section by its offset.
    fn parse_head(
        sec: &[u8],
        len: usize,
        word: impl Fn(usize) -> Option<u32>,
    ) -> Option<FlatIndex> {
        if !is_flat(sec) {
            return None;
        }
        let generation = rd_u64(sec, 8)?;
        let prev_gen = rd_u64(sec, 16)?;
        let prev_ts = rd_u64(sec, 24)?;
        let prev_off = rd_u64(sec, 32)?;
        let prev_stored = rd_u64(sec, 40)?;
        let prev_unc = rd_u64(sec, 48)?;
        let nkeys = rd_usize(sec, 56)?;
        let hash_cap = rd_usize(sec, 64)?;
        let hash_off = rd_usize(sec, 72)?;
        let dir_off = rd_usize(sec, 80)?;
        let recs_off = rd_usize(sec, 88)?;
        let recs_len = rd_usize(sec, 96)?;
        let recs_cap = rd_usize(sec, 104)?.max(recs_len);
        // Where the next in-place update lands, which no reader asks: any
        // number, and one past what a 32-bit host counts is no refusal there.
        let bump = (rd_u64(sec, 112)?.min(recs_cap as u64) as usize).max(recs_len);
        let fence_offs_off = rd_usize(sec, 120)?;
        let fence_n = rd_usize(sec, 128)?;
        let fence_stride = rd_usize(sec, 136)?;
        let dir_cap = rd_usize(sec, 144)?;
        let dir_state = rd_u64(sec, 152)?;

        if hash_cap == 0 || !hash_cap.is_power_of_two() {
            return None;
        }
        // `dir_state` is what an in-place insertion publishes, so it is the
        // authority when present -- and it comes out of a file a corruption
        // experiment damages on purpose, so it is checked rather than trusted.
        // The live directory has to be one of the two reserved buffers and no
        // longer than one of them holds.
        let (dir_off, nkeys) = if dir_cap == 0 {
            (dir_off, nkeys)
        } else {
            let live_off = (dir_state >> 32) as usize;
            let live_n = (dir_state & 0xffff_ffff) as usize;
            let second = dir_off.checked_add(dir_cap.checked_mul(4)?)?;
            if (live_off != dir_off && live_off != second) || live_n > dir_cap {
                return None;
            }
            (live_off, live_n)
        };
        let regions = regions_apart(sec, len)?;
        let [(_, hash_end), (_, dir_end), (_, recs_end)] = regions;
        if nkeys > hash_cap {
            return None;
        }

        // A fence said to end past the row and in the section is refused
        // before it is dropped for what it overlaps, as a reader by ranges
        // refuses it, which drops none.
        let past_row = |row: usize| {
            let last = fence_n.checked_mul(4).filter(|&n| n > 0)?;
            let at = fence_offs_off.checked_add(last)?;
            let end = at.checked_add(4)?.checked_add(word(at)? as usize)?;
            Some(end > row && end <= len)
        };

        // The fence is an optimisation, so a fence that does not check out is
        // dropped rather than failing the open: the records are still the
        // authority and searching them is still correct, just slower. What is
        // not acceptable is trusting an offset out of a damaged file.
        let (fence_offs, fence_blob, fence_n, fence_stride) = (|| {
            if fence_n == 0 || fence_stride == 0 || fence_n > nkeys {
                return None;
            }
            if fence_n != nkeys.div_ceil(fence_stride) {
                return None;
            }
            let offs_end = fence_offs_off.checked_add(fence_n.checked_add(1)?.checked_mul(4)?)?;
            if fence_offs_off < HEADER || offs_end > len {
                return None;
            }
            // The last offset is the blob length, and the blob sits directly
            // after the offsets.
            let blob_len = word(fence_offs_off.checked_add(fence_n * 4)?)? as usize;
            let blob_end = offs_end.checked_add(blob_len)?;
            if blob_end > len {
                return None;
            }
            // The fence region may not overlap the others either.
            for (a, b) in regions {
                if fence_offs_off < b && a < blob_end && a != b && fence_offs_off != blob_end {
                    return None;
                }
            }
            Some((
                (fence_offs_off, offs_end),
                (offs_end, blob_end),
                fence_n,
                fence_stride,
            ))
        })()
        .unwrap_or(((0, 0), (0, 0), 0, 0));
        // A row that does not fit is a damaged header word, not a missing
        // row; refuse rather than read unverified.
        // The row's exact length depends on the section's object offset,
        // which the section does not know; the reader checks that when it
        // verifies. Here: the row starts inside the section, past the header.
        let (crc_off, piece_shift) = match checksum_words(sec).ok()? {
            Some((off, shift)) => {
                // The fence's keys too are bytes the row covers.
                if off < HEADER || off > len || past_row(off) == Some(true) {
                    return None;
                }
                (off, shift)
            }
            None => (0, 0),
        };
        Some(FlatIndex {
            hash: (hash_off, hash_end),
            key_hash: key_hash_of(sec)?,
            dir: (dir_off, dir_end),
            recs: (recs_off, recs_end),
            hash_cap,
            mask: hash_cap - 1,
            nkeys,
            mean_record_len: (recs_len / nkeys.max(1)).max(1),
            ask_span: (recs_len / nkeys.max(1)).clamp(1, ASK_RECORD_MAX) - 1,
            recs_off,
            recs_cap,
            bump,
            fence_offs,
            fence_blob,
            fence_n,
            fence_stride,
            generation,
            crc_off,
            piece_shift,
            prev: if prev_off > 0 {
                Some((prev_gen, prev_ts, prev_off, prev_stored, prev_unc))
            } else {
                None
            },
        })
    }

    /// Distinct keys.
    pub fn len(&self) -> usize {
        self.nkeys
    }

    /// The key and extents of the record at `off` within the record region.
    #[inline]
    fn record<'a, S: Sect<'a>>(&self, sec: S, off: usize) -> Option<(&'a [u8], Exts<'a>)> {
        self.record_full(sec, off).map(|(k, e, _)| (k, e))
    }

    /// `record`, plus the record's tail: the bytes of its inline runs, sized
    /// from the extents that name `Ext::INLINE`. Empty for a record without
    /// one.
    fn record_full<'a, S: Sect<'a>>(
        &self,
        sec: S,
        off: usize,
    ) -> Option<(&'a [u8], Exts<'a>, &'a [u8])> {
        // Records are laid out 4-aligned within the section and the section is
        // written at an 8-aligned file offset, so the extent borrow inside
        // `parse_record` is aligned by construction. It checks anyway, and the
        // check is what makes a section lent anywhere else a miss.
        let recs = sec.part(self.recs.0, self.recs.1)?;
        recs.record(off).map(|(k, e, t, _)| (k, e, t))
    }

    /// Extents for `key`, borrowed from the mapping. No allocation, no decode.
    pub fn lookup<'a, S: Sect<'a>>(&self, sec: S, key: &[u8]) -> Option<Exts<'a>> {
        self.lookup_full(sec, key).map(|(e, _)| e)
    }

    /// `lookup_full` with the extents and tail handed to `f` rather than
    /// returned: a compact record's extent is rebuilt on this frame and
    /// lent, as `with_record_at` lends it to a scan, where `lookup_full`
    /// returns it by value through every layer above. The point read is
    /// the most frequent call this index takes.
    #[inline]
    pub fn with_lookup<'a, R, S: Sect<'a>>(
        &self,
        sec: S,
        key: &[u8],
        f: impl FnOnce(&[Ext], &'a [u8]) -> R,
    ) -> Option<R> {
        self.with_lookup_hashed(sec, key, self.key_hash.hash(key), f)
    }

    /// The address of the hash region's first slot in `sec`, the section
    /// this index was parsed from, and the mask a hash takes a slot by:
    /// what `slot_pos` computes from at every ask, taken once by a
    /// segment for its reads' asks (`Seg::prefetch_slot`). `None` for an
    /// index whose hash region is not inside the section.
    pub fn slot_table(&self, sec: &[u8]) -> Option<(usize, usize)> {
        (self.hash.1 <= sec.len()).then(|| (sec.as_ptr() as usize + self.hash.0, self.mask))
    }

    /// Where in the section the first slot a lookup of hash `h` reads
    /// lies, for a hint to fetch its line ahead of the lookup; `None` for
    /// an index whose hash region is not inside the section.
    #[inline]
    pub fn slot_pos(&self, sec_len: usize, h: u64) -> Option<usize> {
        let at = self.hash.0 + (first_slot(h, self.mask)) * SLOT;
        (self.hash.1 <= sec_len && at + SLOT <= self.hash.1).then_some(at)
    }

    /// A hint to fetch the lines of the record at `off` in `recs` past
    /// the line it starts on, out to the region's mean record length and
    /// at most `ASK_RECORD_MAX` bytes; nothing is read, and an address the
    /// hint names stays inside `recs`. A record shorter than the mean asks
    /// for a line of the next record at most, and one longer is read past
    /// the hint as before.
    #[inline(always)]
    pub(crate) fn ask_record(&self, recs: &[u8], off: usize) {
        #[cfg(debug_assertions)]
        RECORDS_ASKED.with(|c| c.set(c.get() + 1));
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
            // A slot names an offset under 2^56, so neither sum wraps; an
            // empty region's `last` does, and a slot into one fails the
            // record's read after the hint.
            let end = (off + self.ask_span).min(recs.len().wrapping_sub(1));
            let p = recs.as_ptr();
            let mut a = off + 64;
            // SAFETY: a prefetch is a hint that faults on no address; the
            // ones named are inside `recs` wherever it holds the record.
            unsafe {
                while a < end {
                    _mm_prefetch(p.wrapping_add(a) as *const i8, _MM_HINT_T0);
                    a += 64;
                }
                _mm_prefetch(p.wrapping_add(end) as *const i8, _MM_HINT_T0);
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = (recs, off, self.ask_span);
    }

    /// `with_lookup` for a key whose hash the caller has already taken, as
    /// a point read over several sources takes it once for all of them.
    #[inline]
    pub fn with_lookup_hashed<'a, R, S: Sect<'a>>(
        &self,
        sec: S,
        key: &[u8],
        h: IndexHash,
        f: impl FnOnce(&[Ext], &'a [u8]) -> R,
    ) -> Option<R> {
        self.with_lookup_or(sec, key, h, f, || None)
    }

    /// `with_lookup_hashed`, with `unread` asked at a slot of the key's tag
    /// whose record does not read, which may be the key's: `Some` is the
    /// answer, and `None` goes on to the next slot. A slot that does not read
    /// itself, as one a source by the piece declines, ends the probe with its
    /// answer, since what lies past it is not known.
    #[inline]
    pub(crate) fn with_lookup_or<'a, R, S: Sect<'a>>(
        &self,
        sec: S,
        key: &[u8],
        h: IndexHash,
        f: impl FnOnce(&[Ext], &'a [u8]) -> R,
        unread: impl Fn() -> Option<R>,
    ) -> Option<R> {
        let hash = sec.part(self.hash.0, self.hash.1)?;
        let recs = sec.part(self.recs.0, self.recs.1)?;
        let h = h.bits();
        let tag = ((h >> 56) | 1) & 0xff;
        let mut s = first_slot(h, self.mask);
        for _ in 0..self.hash_cap {
            let Some(packed) = hash.u64_at(s * SLOT) else {
                return unread();
            };
            if packed == 0 {
                return None;
            }
            if packed >> 56 == tag {
                match slot_rec(packed).and_then(|off| recs.record_of(off, key)) {
                    Some(Some((_, exts, tail, _))) => {
                        return Some(match exts {
                            Exts::One(e) => f(std::slice::from_ref(&e), tail),
                            Exts::Borrowed(exts) => f(exts, tail),
                        });
                    }
                    Some(None) => {}
                    None => {
                        if let Some(r) = unread() {
                            return Some(r);
                        }
                    }
                }
            }
            s = (s + 1) & self.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Lookup);
        }
        None
    }

    /// A key's record where it is the common one, the compact record with
    /// a fixed run (`compact_fixed_tomb_at`): its run where it lies, the
    /// count of values in it and its tombstone flag. `Some(None)` for a
    /// key the index does not hold. `None` where a record the probe has to
    /// judge is any other shape, which `with_lookup_hashed` reads.
    ///
    /// The same record `with_lookup_hashed` finds, without the extent it
    /// rebuilds from the record's header for `Blob::read_exts` to walk the
    /// run by: that path was 354 of a point read's 959 instructions over a
    /// store just loaded, by callgrind at a hundred thousand keys
    /// (`bench/examples/point_ops.rs`), for one slot, one key compare and
    /// one slice.
    ///
    /// The record's lines past its first are asked for the moment its slot
    /// names it, out to the region's mean record length (`ask_record`):
    /// the value's place is the header's arithmetic, so without the ask the
    /// value's lines are a third miss behind the slot's and the header's,
    /// and the clean read pass read a fifth to a third faster with it.
    #[inline(always)]
    pub(crate) fn find_fixed_hashed<'a>(
        &self,
        sec: &'a [u8],
        key: &[u8],
        h: IndexHash,
    ) -> Option<Option<CompactFixed<'a>>> {
        let hash = sec.get(self.hash.0..self.hash.1)?;
        let recs = sec.get(self.recs.0..self.recs.1)?;
        let h = h.bits();
        let tag = ((h >> 56) | 1) & 0xff;
        let mut s = first_slot(h, self.mask);
        for _ in 0..self.hash_cap {
            let packed = rd_u64(hash, s * SLOT)?;
            if packed == 0 {
                return Some(None);
            }
            if packed >> 56 == tag {
                let off = slot_rec(packed)?;
                self.ask_record(recs, off);
                let c = compact_fixed_tomb_at(recs, off)?;
                if key_eq(c.key, key) {
                    return Some(Some(c));
                }
            }
            s = (s + 1) & self.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Lookup);
        }
        Some(None)
    }

    /// A point read's values where the key's record is the common one
    /// (`find_fixed_hashed`): each value handed to `f` from the record
    /// where it lies, and the count; `Some(0)` for a key the index does
    /// not hold, and `None`, with nothing handed to `f`, for a record of
    /// any other shape. The same values as `with_lookup_hashed` and
    /// `Blob::read_exts` hand over for such a record. A run's tombstone
    /// flag is read past, as `Blob::read_exts` reads past it: which
    /// sources' values are live is the caller's to say.
    #[inline]
    pub fn read_fixed_hashed(
        &self,
        sec: &[u8],
        key: &[u8],
        h: IndexHash,
        f: &mut impl FnMut(&[u8]),
    ) -> Option<u64> {
        Some(match self.find_fixed_hashed(sec, key, h)? {
            Some(c) => each_fixed(c.run, c.records, f),
            None => 0,
        })
    }

    /// `lookup`, with the record's tail of inline runs.
    pub fn lookup_full<'a, S: Sect<'a>>(&self, sec: S, key: &[u8]) -> Option<(Exts<'a>, &'a [u8])> {
        self.lookup_full_hashed(sec, key, self.key_hash.hash(key))
    }

    /// `lookup_full` for a key whose hash the caller has already taken.
    pub fn lookup_full_hashed<'a, S: Sect<'a>>(
        &self,
        sec: S,
        key: &[u8],
        h: IndexHash,
    ) -> Option<(Exts<'a>, &'a [u8])> {
        let hash = sec.part(self.hash.0, self.hash.1)?;
        let recs = sec.part(self.recs.0, self.recs.1)?;
        let h = h.bits();
        let tag = ((h >> 56) | 1) & 0xff;
        let mut s = first_slot(h, self.mask);
        // Bounded by the table size: a full table would otherwise spin here,
        // and a writer's table is never full, but the bound comes out of a
        // file so it is enforced rather than trusted.
        for _ in 0..self.hash_cap {
            let packed = hash.u64_at(s * SLOT)?;
            if packed == 0 {
                return None;
            }
            if packed >> 56 == tag {
                let rec = slot_rec(packed).and_then(|off| recs.record_of(off, key));
                if let Some(Some((_, exts, tail, _))) = rec {
                    return Some((exts, tail));
                }
            }
            s = (s + 1) & self.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Lookup);
        }
        None
    }

    /// The word that publishes a directory: which buffer, and how many keys.
    pub fn dir_state(at: usize, nkeys: usize) -> u64 {
        ((at as u64) << 32) | nkeys as u64
    }

    /// Byte offset of the publish word within the section.
    pub const DIR_STATE_AT: usize = 152;

    /// The record at `rank` in key order, for a caller that asks the extents
    /// alone.
    pub fn at<'a, S: Sect<'a>>(&self, sec: S, rank: usize) -> Option<(&'a [u8], Exts<'a>)> {
        if rank >= self.nkeys {
            return None;
        }
        let (recs, dir) = self.regions(sec)?;
        self.at_full_in(recs, dir, rank).map(|(k, e, _)| (k, e))
    }

    /// The extents and tail of the record at `rank`, handed to `f` rather
    /// than returned: a compact record's extent is rebuilt on this frame
    /// and lent, where `at_full` returns it by value through every layer
    /// above. Returned, the rebuilt extent left the buffered arm's scans
    /// over one level-0 piece at 0.88x of the same scans over full
    /// records, with the instructions level.
    #[inline]
    pub fn with_record_at<'a, R, S: Sect<'a>>(
        &self,
        sec: S,
        rank: usize,
        f: impl FnOnce(&[Ext], &'a [u8]) -> R,
    ) -> Option<R> {
        if rank >= self.nkeys {
            return None;
        }
        let recs = sec.part(self.recs.0, self.recs.1)?;
        let dir = sec.part(self.dir.0, self.dir.1)?;
        let off = dir.u32_at(rank * 4)? as usize;
        let (_, exts, tail, len) = recs.record(off)?;
        self.ends_before_the_next(dir, rank, off + len)?;
        Some(match exts {
            Exts::One(e) => f(std::slice::from_ref(&e), tail),
            Exts::Borrowed(exts) => f(exts, tail),
        })
    }

    /// The key at `rank` alone; see `record_key`.
    #[inline]
    pub fn key_at<'a, S: Sect<'a>>(&self, sec: S, rank: usize) -> Option<&'a [u8]> {
        if rank >= self.nkeys {
            return None;
        }
        let recs = sec.part(self.recs.0, self.recs.1)?;
        let dir = sec.part(self.dir.0, self.dir.1)?;
        let off = dir.u32_at(rank * 4)? as usize;
        recs.key(off)
    }

    /// `at`, with the record's tail of inline runs.
    pub fn at_full<'a, S: Sect<'a>>(
        &self,
        sec: S,
        rank: usize,
    ) -> Option<(&'a [u8], Exts<'a>, &'a [u8])> {
        let (recs, dir) = self.regions(sec)?;
        self.at_full_in(recs, dir, rank)
    }

    /// The record region and the directory, sliced once.
    ///
    /// A walk resolves rank after rank, and `at_full` re-slices both regions
    /// and re-checks both bounds every time. Measured on a segment whose
    /// records average 140 bytes, resolving a rank costs 9.6ns against the
    /// 1.6ns a mapped stride walk of the same bytes takes, and the record
    /// read is not most of it. A caller walking a range slices here once and
    /// calls `at_full_in`; a caller resolving one rank keeps `at_full`.
    pub fn regions<'a, S: Sect<'a>>(&self, sec: S) -> Option<(S, S)> {
        Some((
            sec.part(self.recs.0, self.recs.1)?,
            sec.part(self.dir.0, self.dir.1)?,
        ))
    }

    /// The hash region's bytes: the slots a point read probes one page of,
    /// the first of the two populations the raw form's fault model takes
    /// (`db::Seg::foot`).
    pub fn hash_bytes(&self) -> usize {
        self.hash.1.saturating_sub(self.hash.0)
    }

    /// The record region's bytes, the second of the two.
    pub fn record_bytes(&self) -> usize {
        self.recs.1.saturating_sub(self.recs.0)
    }

    /// Where the hash region and the record region lie in the section, as
    /// offsets: the two populations a raw point read touches a page of each,
    /// for an ask of their pages ahead of reads sent to the raw form
    /// (`db::Seg`).
    pub fn population_spans(&self) -> ((usize, usize), (usize, usize)) {
        (self.hash, self.recs)
    }

    /// Where the records at `rank` and `n` ranks on lie by the directory:
    /// the first's offset and the last's, for a hint of what a walk
    /// between them streams. Records ascend with rank in a segment; where
    /// a store's index has republished one into the slack the span is
    /// clipped to the first, since this is a hint and not a read.
    pub fn record_span<'a, S: Sect<'a>>(
        &self,
        dir: S,
        rank: usize,
        n: usize,
    ) -> Option<(usize, usize)> {
        if rank >= self.nkeys {
            return None;
        }
        // A caller's span can be a scan's whole limit, `usize::MAX`
        // included: the sum saturates rather than wraps.
        let last = rank.saturating_add(n).min(self.nkeys - 1);
        let a = dir.u32_at(rank * 4)? as usize;
        let b = dir.u32_at(last * 4)? as usize;
        Some((a, b.max(a)))
    }

    /// The byte range of the directory words for the ranks `rank` to
    /// `n` on, `rank..min(rank + n, nkeys)`, within the directory; `None`
    /// past the last rank. A seek's stride window is known before its
    /// heads are read, and the directory words of the window asked for
    /// then are one fill the scan's first record read no longer waits
    /// for behind the stride's (`Blob::prefetch_dir`). The word's width
    /// is this file's alone, the arithmetic `at_full_in` reads by.
    pub fn dir_span(&self, rank: usize, n: usize) -> Option<(usize, usize)> {
        if rank >= self.nkeys {
            return None;
        }
        // A window can be a scan's whole limit: the sum saturates.
        let end = rank.saturating_add(n).min(self.nkeys);
        Some((rank * 4, end * 4))
    }

    /// Where the record at `rank` lies by the directory: the one word, for
    /// a hint that estimates the span past it rather than reading a second
    /// word for it. `None` past the last rank or off the directory.
    pub fn record_off<'a, S: Sect<'a>>(&self, dir: S, rank: usize) -> Option<usize> {
        if rank >= self.nkeys {
            return None;
        }
        Some(dir.u32_at(rank * 4)? as usize)
    }

    /// The record region's bytes over its keys, at least one.
    pub fn mean_record_len(&self) -> usize {
        self.mean_record_len
    }

    /// `at_full` against regions `regions` already sliced. The directory is
    /// the authority for where a record lies, and the next one begins at its
    /// end or past it.
    #[inline]
    pub fn at_full_in<'a, S: Sect<'a>>(
        &self,
        recs: S,
        dir: S,
        rank: usize,
    ) -> Option<(&'a [u8], Exts<'a>, &'a [u8])> {
        if rank >= self.nkeys {
            return None;
        }
        let off = dir.u32_at(rank * 4)? as usize;
        let (key, exts, tail, len) = recs.record(off)?;
        self.ends_before_the_next(dir, rank, off + len)?;
        Some((key, exts, tail))
    }

    /// The value at `rank` where its record is a compact one of one fixed
    /// value, the common one, and whether a delete stands before it: known by
    /// one compare, with none of what the others are asked, against the regions
    /// `at_full_in` takes. `None` is any other record, and one that does not
    /// read, which `at_full_in` tells apart.
    #[cfg(not(target_family = "wasm"))]
    #[inline(always)]
    pub(crate) fn one_value_in<'a>(
        &self,
        recs: &'a [u8],
        dir: &'a [u8],
        rank: usize,
    ) -> Option<(&'a [u8], bool)> {
        if rank >= self.nkeys {
            return None;
        }
        let off = dir.u32_at(rank * 4)? as usize;
        // Each pair of halves out of one load.
        let head = recs.u32_at(off)?;
        if (head >> 16) as u16 != COMPACT {
            return None;
        }
        let e_at = off + align_up(4 + (head & 0xffff) as usize, REC_ALIGN);
        let of = recs.u32_at(e_at)?;
        let (len, says) = ((of & 0xffff) as usize, (of >> 16) as u16);
        if says & !C_TOMB != C_FIXED | 1 || len == 0 {
            return None;
        }
        self.ends_before_the_next(dir, rank, e_at + align_up(4 + len, REC_ALIGN))?;
        Some((recs.get(e_at + 4..e_at + 4 + len)?, says & C_TOMB != 0))
    }

    /// The run of the record at `rank` where it holds one value alone and that
    /// in a block, the common record of a store whose values are past what a
    /// record holds inline: known by its header and the run itself, with none
    /// of what a record of several runs is asked, against the regions
    /// `at_full_in` takes. `None` is any other record, and one that does not
    /// read, which `at_full_in` tells apart.
    #[cfg(not(target_family = "wasm"))]
    #[inline(always)]
    pub(crate) fn one_run_in<'a>(
        &self,
        recs: &'a [u8],
        dir: &'a [u8],
        rank: usize,
    ) -> Option<&'a Ext> {
        if rank >= self.nkeys {
            return None;
        }
        let off = dir.u32_at(rank * 4)? as usize;
        // Both halves out of one load.
        let head = recs.u32_at(off)?;
        if head >> 16 != 1 {
            return None;
        }
        let e_at = off + align_up(4 + (head & 0xffff) as usize, REC_ALIGN);
        let bytes = recs.get(e_at..e_at + EXT_BYTES)?;
        if !(bytes.as_ptr() as usize).is_multiple_of(std::mem::align_of::<Ext>()) {
            return None;
        }
        // SAFETY: `bytes` holds an extent's bytes, aligned as checked, and an
        // `Ext` is plain integers, any bytes of which are a value.
        let e = unsafe { &*(bytes.as_ptr() as *const Ext) };
        if e.count & !Ext::TOMBSTONE != Ext::FIXED | 1 || e.len == 0 || e.is_inline() {
            return None;
        }
        self.ends_before_the_next(dir, rank, e_at + EXT_BYTES)?;
        Some(e)
    }

    /// Whether the record at `rank` ends, at `end`, where the next one begins
    /// or before: a walk that goes from each to the next is handed no bytes
    /// twice, however many ranks name them.
    #[inline(always)]
    fn ends_before_the_next<'a, S: Sect<'a>>(&self, dir: S, rank: usize, end: usize) -> Option<()> {
        if rank + 1 < self.nkeys && end > dir.u32_at(rank * 4 + 4)? as usize {
            return None;
        }
        Some(())
    }

    /// Whether the directory names each record past the one before it, as an
    /// open that verifies a section holds it to. Where each record ends is
    /// asked by the walks (`blob::walk_fixed`, `ends_before_the_next`).
    pub(crate) fn ascends(&self, sec: &[u8]) -> bool {
        let Some(dir) = sec.get(self.dir.0..self.dir.1) else {
            return false;
        };
        words_ascend(dir.as_chunks::<4>().0)
    }

    /// Where in the section a key's hash slot lives, if the key is present.
    ///
    /// The one thing an incremental update needs: the address of the word to
    /// store into. Returns the slot's byte offset within the section.
    pub fn slot_of(&self, sec: &[u8], key: &[u8]) -> Option<usize> {
        let hash = sec.get(self.hash.0..self.hash.1)?;
        let h = self.key_hash.hash(key).bits();
        let tag = ((h >> 56) | 1) & 0xff;
        let mut s = first_slot(h, self.mask);
        for _ in 0..self.hash_cap {
            let at = s * SLOT;
            let packed = rd_u64(hash, at)?;
            if packed == 0 {
                return None;
            }
            if packed >> 56 == tag {
                if let Some((k, _)) = slot_rec(packed).and_then(|off| self.record(sec, off)) {
                    if k == key {
                        return Some(self.hash.0 + at);
                    }
                }
            }
            s = (s + 1) & self.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Lookup);
        }
        None
    }

    /// Where in the record region the next in-place update lands.
    pub fn bump(&self) -> usize {
        self.bump
    }

    /// Serialize one record, for writing into the slack.
    ///
    /// Returned separately from the store that publishes it, because the two
    /// have to happen in that order and nothing else may see the record in
    /// between: the bytes go down first, the slot that points at them second.
    pub fn encode_record(key: &[u8], exts: &[Ext]) -> Option<Vec<u8>> {
        if key.len() > u16::MAX as usize || exts.len() > u16::MAX as usize {
            return None;
        }
        let mut out = vec![0u8; record_len(key.len(), exts.len())];
        out[0..2].copy_from_slice(&(key.len() as u16).to_le_bytes());
        out[2..4].copy_from_slice(&(exts.len() as u16).to_le_bytes());
        out[4..4 + key.len()].copy_from_slice(key);
        let mut at = align_up(4 + key.len(), REC_ALIGN);
        for e in exts {
            out[at..at + 4].copy_from_slice(&e.block.to_le_bytes());
            out[at + 4..at + 8].copy_from_slice(&e.off.to_le_bytes());
            out[at + 8..at + 12].copy_from_slice(&e.len.to_le_bytes());
            out[at + 12..at + 16].copy_from_slice(&e.last.to_le_bytes());
            out[at + 16..at + 20].copy_from_slice(&e.count.to_le_bytes());
            at += EXT_BYTES;
        }
        Some(out)
    }

    /// Reserve room for a record in the slack. Returns its section offset and
    /// its offset relative to the record region, or None if the slack is out.
    ///
    /// Bumping the cursor is the writer's business -- there is one writer, so
    /// no contention -- but the *published* cursor in the header must only
    /// move after the records below it are written, or a crash mid-checkpoint
    /// leaves the header claiming bytes that were never filled in.
    pub fn reserve(&mut self, len: usize) -> Option<(usize, u32)> {
        let end = self.bump.checked_add(align_up(len, REC_ALIGN))?;
        if end > self.recs_cap {
            return None;
        }
        let rel = self.bump as u32;
        let at = self.recs_off + self.bump;
        self.bump = end;
        Some((at, rel))
    }

    /// The header word holding the bump cursor, so the writer can publish it.
    pub const BUMP_AT: usize = 112;

    /// The fence key at entry `i`, borrowed from the blob.
    fn fence_key<'a, S: Sect<'a>>(&self, sec: S, i: usize) -> Option<&'a [u8]> {
        if i >= self.fence_n {
            return None;
        }
        let offs = sec.part(self.fence_offs.0, self.fence_offs.1)?;
        let a = offs.u32_at(i * 4)? as usize;
        let b = offs.u32_at((i + 1) * 4)? as usize;
        if a > b {
            return None;
        }
        let blob = sec.part(self.fence_blob.0, self.fence_blob.1)?;
        blob.range(a, b)
    }

    /// The rank range a key can lie in, according to the fence.
    ///
    /// Entry `i` is the key at rank `i * stride`, so finding the last entry not
    /// greater than the target bounds the answer to one stride. The narrowing
    /// is a binary search over a few hundred kilobytes of contiguous keys
    /// rather than over tens of megabytes of scattered records.
    fn fence_window<'a, S: Sect<'a>>(&self, sec: S, key: &[u8]) -> (usize, usize) {
        if self.fence_n == 0 || self.fence_stride == 0 {
            return (0, self.nkeys);
        }
        let (mut lo, mut hi) = (0usize, self.fence_n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.fence_key(sec, mid).map(|k| k.cmp(key)) {
                Some(std::cmp::Ordering::Less) => lo = mid + 1,
                // A fence entry that will not read sorts as "not less", the
                // same rule the record search uses. That alone does not make
                // the fence safe -- see `seek_with`, which checks the answer.
                _ => hi = mid,
            }
        }
        // `lo` is the first entry >= key, so the answer is at or after the
        // entry before it and strictly before `lo`'s own stride boundary.
        let start = lo.saturating_sub(1) * self.fence_stride;
        let end = (lo * self.fence_stride).min(self.nkeys).max(start);
        (start, end)
    }

    /// Position of the first key at or after `key`, the key count where there
    /// is none. `fence` selects the arm, so both can be run over one file.
    pub fn seek_with<'a, S: Sect<'a>>(&self, sec: S, key: &[u8], fence: bool) -> usize {
        if fence && self.fence_n > 0 {
            let (lo, hi) = self.fence_window(sec, key);
            let r = self.search(sec, key, lo, hi);
            // The fence is a hint, and a hint out of a file a corruption
            // experiment damages has to be checked against the authority. A
            // fence entry that will not read widens the window harmlessly, but
            // one whose *bytes* were flipped still compares -- just wrongly --
            // and can move the window past the answer. Two record probes catch
            // that, against the twenty the fence saved, and a fence that fails
            // them costs a full search rather than a wrong answer.
            if self.brackets(sec, key, r) {
                return r;
            }
        }
        self.search(sec, key, 0, self.nkeys)
    }

    /// Is `r` the first rank whose key is not less than `key`?
    fn brackets<'a, S: Sect<'a>>(&self, sec: S, key: &[u8], r: usize) -> bool {
        if r > self.nkeys {
            return false;
        }
        if r > 0 {
            match self.key_at(sec, r - 1).map(|k| k.cmp(key)) {
                Some(std::cmp::Ordering::Less) => {}
                _ => return false,
            }
        }
        if r < self.nkeys {
            match self.key_at(sec, r).map(|k| k.cmp(key)) {
                Some(std::cmp::Ordering::Less) => return false,
                None => return false,
                _ => {}
            }
        }
        true
    }

    fn search<'a, S: Sect<'a>>(&self, sec: S, key: &[u8], lo: usize, hi: usize) -> usize {
        // The two regions once, before the loop, and `key_at`'s body over
        // them in it: resolved at every probe, the section's base was one
        // more value the loop kept across each compare's call. A region
        // that will not resolve is a key that will not read at every
        // probe, which narrows `hi` to `lo`: the answer is `lo`. (The
        // parse holds every region inside the section, so this is the
        // answer `key_at`'s loop gave on a path nothing reaches.)
        let (Some(recs), Some(dir)) = (
            sec.part(self.recs.0, self.recs.1),
            sec.part(self.dir.0, self.dir.1),
        ) else {
            return lo;
        };
        // Every caller's window ends at or before the last key (`seek_with`,
        // `fence_window`), so a probe never asks past it; `u32_at` and `key`
        // bound each probe to the section all the same.
        debug_assert!(lo <= hi && hi <= self.nkeys, "a search past the keys");
        // The window as where it starts and how many keys it holds: the
        // fewer values the loop keeps across each compare's call, the fewer
        // it reloads after it.
        let mut base = lo;
        let mut len = hi - lo;
        while len > 0 {
            let half = len / 2;
            let mid = base + half;
            // A record that will not decode sorts as "not less", which
            // keeps the search terminating on damaged input.
            let less = dir
                .u32_at(mid * 4)
                .and_then(|off| recs.key(off as usize))
                .is_some_and(|k| k < key);
            if less {
                base = mid + 1;
                len -= half + 1;
            } else {
                len = half;
            }
        }
        base
    }
}

#[cfg(test)]
mod verify_tests {
    use super::*;

    /// The row's pieces verified four at a time name the first piece that
    /// differs, wherever it falls among the four, through a section held
    /// whole and through one asked for by the piece; a section whose first
    /// piece is short of the object's page, as one written at an offset
    /// is, and whose count of pieces is no multiple of four, verifies whole.
    #[test]
    fn a_damaged_piece_is_named_wherever_it_falls_among_the_four() {
        let base = 1234u64;
        let piece = 1usize << PIECE_SHIFT;
        let len = piece * 10 + 777;
        let mut body: Vec<u8> = (0..len as u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        set_checksum_words(&mut body, len);
        let row = checksum_row(&body, PIECE_SHIFT, base);
        let mut sec = body.clone();
        sec.extend_from_slice(&row);
        let n = row.len() / 4;
        assert_eq!(n, 11, "eleven pieces, the first short of a page");
        assert_eq!(verify_pieces(&sec, len, PIECE_SHIFT, base), Ok(()));
        assert_eq!(verify_pieces_in(&sec[..], len, PIECE_SHIFT, base), Ok(()));
        let starts: Vec<(usize, usize)> = pieces(len, PIECE_SHIFT, base).collect();
        for (k, &(a, b)) in starts.iter().enumerate() {
            // Past the header words, which name the row.
            let at = if k == 0 { b - 1 } else { (a + b) / 2 };
            let mut bad = sec.clone();
            bad[at] ^= 0x10;
            assert_eq!(
                verify_pieces(&bad, len, PIECE_SHIFT, base),
                Err(k),
                "piece {k}"
            );
            assert_eq!(
                verify_pieces_in(&bad[..], len, PIECE_SHIFT, base),
                Err(k),
                "piece {k}, by the piece"
            );
            // Two pieces damaged: the first is named.
            if k + 2 < n {
                let (c, d) = starts[k + 2];
                bad[(c + d) / 2] ^= 0x01;
                assert_eq!(
                    verify_pieces(&bad, len, PIECE_SHIFT, base),
                    Err(k),
                    "pieces {k} and {}",
                    k + 2
                );
            }
        }
    }
}

#[cfg(test)]
mod fill_tests {
    use super::*;

    /// The lookahead fill places every key where the plain fill does, so
    /// the slots are the same bytes either way, and each key is asked for
    /// once, in order, by both: the streamed finish fills asking ahead and
    /// `encode` plainly.
    #[test]
    fn the_lookahead_fill_writes_the_plain_fills_bytes() {
        for n in [0usize, 1, 7, 16, 17, 33, 5000] {
            let keys: Vec<Vec<u8>> = (0..n).map(|i| format!("key-{i:08}").into_bytes()).collect();
            let cap = hash_cap_for(n).expect("a table within the limits");
            let mut outs = Vec::new();
            for lookahead in [false, true] {
                let mut asked = Vec::new();
                let mut t = vec![0u8; cap * SLOT];
                fill_hash(
                    &mut t,
                    cap - 1,
                    n,
                    |i| {
                        asked.push(i);
                        (key_hash(&keys[i]), (i * 20) as u32)
                    },
                    lookahead,
                );
                assert_eq!(
                    asked,
                    (0..n).collect::<Vec<_>>(),
                    "{n} keys, each asked once in order"
                );
                outs.push(t);
            }
            assert_eq!(outs[0], outs[1], "{n} keys");
        }
    }

    /// `stream_section_len` is the length of the section the composer
    /// lays out, told only the key count, the records' bytes and the
    /// fence keys' bytes: at the counts where the fence stride, the
    /// hash's capacity and the padding change, with keys of every
    /// length from none to forty bytes and records that leave every
    /// alignment.
    #[test]
    fn the_sections_length_is_the_composers() {
        // Miri stops short of the two largest, which it would take more
        // than half an hour to compose.
        let sizes: &[usize] = &[
            0, 1, 2, 3, 15, 16, 17, 47, 48, 49, 255, 256, 257, 4097, 20_000,
        ];
        for &n in &sizes[..sizes.len() - if cfg!(miri) { 2 } else { 0 }] {
            for (spread, recs_pad) in [(1usize, 0usize), (41, 1), (13, 3), (7, 6)] {
                let keys: Vec<Vec<u8>> = (0..n)
                    .map(|i| (0..(i * 7 + n) % spread).map(|b| b as u8).collect())
                    .collect();
                let recs_len = n * 20 + recs_pad;
                // A hash a rank and not a key: most of these keys are one
                // another's equals, no length asks what the hashes are, and
                // equal ones are searched past one by one.
                let hash = |i: usize| key_hash(&(i as u64).to_le_bytes());
                let (_, trailer, total) = stream_trailer(
                    n,
                    recs_len,
                    &|i| &keys[i][..],
                    &mut |i| ((i * 20) as u32, hash(i)),
                    1,
                    Seed::from_words([1, 2]),
                )
                .expect("a section within the limits");
                let fence = fence_blob_len(n, |i| keys[i].len());
                assert_eq!(
                    stream_section_len(n, recs_len, fence),
                    Some(total),
                    "{n} keys over {recs_len} bytes of records, fence keys of {fence} bytes"
                );
                assert_eq!(total, HEADER + recs_len + trailer.len(), "{n} keys");
            }
        }
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;

    /// The lean encoder writes `record_into`'s bytes over a slice of any
    /// prior contents -- every key length either side of the four-byte
    /// pad, every tail length either side of it, compact and full, no
    /// extent, one and several -- and reports the same tail offset.
    #[test]
    fn the_lean_record_is_record_intos_bytes() {
        let ext = |len: u32, block: u32, count: u32| Ext {
            block,
            off: 0,
            len,
            last: 0,
            count,
        };
        let mut cases = 0;
        for klen in [0usize, 1, 2, 3, 4, 5, 7, 8, 12, 15, 16, 17, 20, 31, 64] {
            let key: Vec<u8> = (0..klen).map(|i| 0x41 + i as u8).collect();
            for tlen in [0usize, 1, 2, 3, 4, 5, 99, 100, 101, 102, 103, 4096] {
                let tail: Vec<u8> = (0..tlen).map(|i| (i * 7 + 3) as u8).collect();
                let one = [ext(tlen as u32, Ext::INLINE, 1 | Ext::FIXED)];
                let two = [ext(tlen as u32, Ext::INLINE, 1), ext(9, 4, 2)];
                let exts: [&[Ext]; 3] = [&[], &one, &two];
                for e in exts {
                    for compact in [false, true] {
                        let Some(len) = record_len_for(klen, e, tlen, compact) else {
                            continue;
                        };
                        for junk in [0x00u8, 0xa5, 0xff] {
                            let mut a = vec![junk; len];
                            let mut b = vec![junk ^ 0x5a; len];
                            let ta = record_into(&mut a, &key, e, &tail, compact);
                            let tb = record_into_lean(&mut b, &key, e, &tail, compact);
                            assert_eq!(
                                (ta, &a),
                                (tb, &b),
                                "key {klen}, tail {tlen}, {} extents, compact {compact}",
                                e.len()
                            );
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert!(cases > 1000, "{cases} cases");
    }

    /// A source of 24-byte pieces that lends what it is asked for and
    /// nothing past it, and counts its asks.
    struct Small {
        bytes: Aligned,
        asks: std::sync::atomic::AtomicU64,
    }

    impl crate::bytes::Bytes for Small {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
            unreachable!("a source that lends")
        }
        fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
            let asks = 1 + self.asks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert!(asks < 1 << 20, "a reader asks without end");
            self.bytes
                .get(off as usize..(off as usize).checked_add(len)?)
        }
        fn piece_end(&self, off: u64) -> u64 {
            ((off / 24 + 1) * 24).min(self.len())
        }
    }

    fn small(bytes: &[u8]) -> Small {
        Small {
            bytes: as_in_file(bytes),
            asks: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// A record read by the piece is the record a slice reads, by its key,
    /// whole and as its image: every shape, at every place a record can
    /// start in a piece, with the section ending where the record does.
    #[test]
    fn a_record_by_the_piece_is_the_records_own_bytes_wherever_it_starts() {
        let ext = |off: u32, len: u32, block: u32, count: u32| Ext {
            block,
            off,
            len,
            last: 0,
            count,
        };
        for klen in [0usize, 1, 4, 19, 64] {
            let key: Vec<u8> = (0..klen).map(|i| 0x41 + i as u8).collect();
            for tlen in [0usize, 1, 23, 24, 101, 4096] {
                let tail: Vec<u8> = (0..tlen).map(|i| (i * 7 + 3) as u8).collect();
                let t = tlen as u32;
                let one = [ext(0, t, Ext::INLINE, 1 | Ext::FIXED)];
                // The longest reach is the first extent's, not the last's.
                let three = [
                    ext(t / 2, t - t / 2, Ext::INLINE, 1),
                    ext(9, 4, 2, 1),
                    ext(0, t / 2, Ext::INLINE, 1),
                ];
                let shapes: [&[Ext]; 3] = [&[], &one, &three];
                for (e, compact) in shapes.into_iter().flat_map(|e| [(e, false), (e, true)]) {
                    let tail = if e.is_empty() { &[][..] } else { &tail[..] };
                    for lead in (0..48).step_by(4) {
                        let mut b = vec![0xeeu8; lead];
                        stream_record_as(&mut b, &key, e, tail, compact).unwrap();
                        let src = small(&b);
                        let whole = &src.bytes[..];
                        let sec = Pieces::new(&src, 0, whole.len());
                        let what = format!(
                            "key {klen}, tail {tlen}, {} extents, compact {compact}, at {lead}",
                            e.len()
                        );
                        let (k, x, t, n) = sec.record(lead).expect(&what);
                        let (wk, wx, wt, wn) = parse_record(whole, lead).expect(&what);
                        assert_eq!((k, t, n), (wk, wt, wn), "{what}");
                        assert!(x.iter().eq(wx.iter()), "{what}");
                        assert_eq!(sec.key(lead), Some(&key[..]), "{what}");
                        assert_eq!(sec.image(lead), Some(&whole[lead..]), "{what}");
                        // A section that ends inside the record's last word
                        // holds no record, whatever its source goes on with.
                        let short = Pieces::new(&src, 0, whole.len() - 4);
                        assert_eq!(short.image(lead), None, "{what}, cut");
                    }
                }
            }
        }
    }

    /// A record whose own words reach past its section, or are no record's,
    /// is none by the piece as it is none in a slice, and it is found out
    /// without the section asked for: the section goes on for a megabyte.
    #[test]
    fn a_damaged_record_by_the_piece_is_none_and_asks_for_little() {
        let inline = |off: u32, len: u32| Ext {
            block: Ext::INLINE,
            off,
            len,
            last: 0,
            count: 1,
        };
        let mut damaged = Vec::new();
        for e in [
            inline(0, 2 << 20),
            inline(u32::MAX, u32::MAX),
            inline(1 << 20, 0),
        ] {
            let mut b = Vec::new();
            stream_record_as(&mut b, b"key", &[e], &[], false);
            if b.is_empty() {
                b.extend_from_slice(&[3, 0, 1, 0]);
                b.extend_from_slice(b"key\0");
                for w in [e.block, e.off, e.len, e.last, e.count] {
                    b.extend_from_slice(&w.to_le_bytes());
                }
            }
            damaged.push(b);
        }
        // The compact bit beside another count.
        damaged.push([&[3, 0][..], &(COMPACT | 1).to_le_bytes(), b"key\0"].concat());
        for (i, mut b) in damaged.into_iter().enumerate() {
            b.resize(1 << 20, 0);
            let src = small(&b);
            let sec = Pieces::new(&src, 0, b.len());
            assert!(parse_record(&src.bytes, 0).is_none(), "record {i}");
            assert!(sec.record(0).is_none(), "record {i}");
            assert!(sec.image(0).is_none(), "record {i}");
            let asks = src.asks.load(std::sync::atomic::Ordering::Relaxed);
            assert!(asks <= 8, "record {i}: {asks} asks");
        }
    }
}

#[cfg(test)]
mod cap_tests {
    use super::*;

    #[test]
    fn the_hash_never_fills_past_three_quarters() {
        // Neither probe loop has a termination guard, so a table that can
        // reach full does not get slow, it hangs. The bound is what keeps an
        // empty slot in it. Powers of two and the counts either side of them
        // are the cases that a "round up to the next power of two" rule gets
        // wrong: `cap >= keys` puts 524,288 keys in 524,288 slots.
        let mut counts: Vec<usize> = vec![0, 1, 2, 15, 16, 17, 290_000, 30_000_000];
        for p in 4..25 {
            let n = 1usize << p;
            counts.extend([n - 1, n, n + 1]);
        }
        for n in counts {
            let cap = hash_cap_for(n).expect("capacity");
            assert!(
                cap.is_power_of_two(),
                "{n} keys: {cap} is not a power of two"
            );
            assert!(cap >= 16, "{n} keys: {cap} is below the floor");
            assert!(
                cap > n,
                "{n} keys in {cap} slots: a full table spins in the probe loop"
            );
            assert!(
                n * HASH_LOAD_DEN <= cap * HASH_LOAD_NUM,
                "{n} keys in {cap} slots is {:.1}% load, past the bound",
                n as f64 / cap as f64 * 100.0
            );
        }
    }

    #[test]
    fn the_rule_is_tight_enough_to_be_worth_having() {
        // The old rule asked for two slots a key and the rounding made it
        // 3.62 at the size the suite runs. Guard the other direction too, or
        // a future loosening buys back the bytes silently.
        let cap = hash_cap_for(290_000).expect("capacity");
        assert_eq!(cap, 524_288, "290,000 keys should take 524,288 slots");
        assert!(
            cap * SLOT / 290_000 < 16,
            "{} bytes a key of hash is more than the rule intends",
            cap * SLOT / 290_000
        );
    }
}

#[cfg(test)]
mod compact_tests {
    use super::*;
    use crate::index::encode_run;
    use crate::index::Extents;

    /// The extent a segment writer makes for one key's values, as
    /// `SegmentWriter::end_with` makes it.
    fn ext_for(lens: &[u32], tombstone: bool) -> (Ext, Vec<u8>) {
        let mut values = Vec::new();
        for (i, &l) in lens.iter().enumerate() {
            values.extend((0..l).map(|j| (i as u32 * 7 + j) as u8));
        }
        let mut run = Vec::new();
        let (last, flag) = encode_run(&values, lens, &mut run);
        let count = lens.len() as u32 | flag | if tombstone { Ext::TOMBSTONE } else { 0 };
        let e = Ext {
            block: Ext::INLINE,
            off: 0,
            len: run.len() as u32,
            last,
            count,
        };
        (e, run)
    }

    /// The common record read by one compare is the one `at_full_in` reads, a
    /// delete before its value or none: of every shape a writer makes, that
    /// shape alone, and of the same section with any byte of its records or
    /// its directory changed, nothing that `at_full_in` does not answer.
    #[test]
    fn the_one_value_of_a_record_is_what_the_whole_read_says() {
        let shapes: Vec<(Vec<u32>, bool)> = vec![
            (vec![5], false),
            (vec![4], false),
            (vec![6], true),
            (vec![4, 4], false),
            (vec![3, 9], true),
            (vec![0], false),
            (vec![0], true),
            (vec![], true),
            (vec![COMPACT_RUN as u32], false),
            (vec![7], true),
        ];
        let made: Vec<_> = shapes.iter().map(|(lens, t)| ext_for(lens, *t)).collect();
        let keys: Vec<_> = (0..shapes.len()).map(|i| format!("key{i}")).collect();
        let exts: Vec<_> = made.iter().map(|(e, _)| Extents::One(*e)).collect();
        let all: Vec<_> = keys.iter().map(|k| k.as_bytes()).zip(&exts).collect();
        let tails: Vec<_> = made.iter().map(|(_, run)| &run[..]).collect();
        let seed = Seed::from_words([1, 2]);
        let (sec, _) = encode_inline(&all, &tails, 1, None, seed, 8, false, false).unwrap();
        let wrote = sec.len();
        let sec = as_in_file(&sec);
        let ix = FlatIndex::parse(&sec).unwrap();
        let (recs, dir) = ix.regions(&sec[..]).unwrap();
        for (rank, (lens, tomb)) in shapes.iter().enumerate() {
            let common = lens.len() == 1 && (1..COMPACT_RUN as u32).contains(&lens[0]);
            let want = common.then_some((tails[rank], *tomb));
            assert_eq!(ix.one_value_in(recs, dir, rank), want, "{lens:?} {tomb}");
        }
        assert_eq!(ix.one_value_in(recs, dir, shapes.len()), None);

        let (mut answered, mut refused) = (0, 0);
        let regions = [ix.dir, ix.recs].map(|(at, len)| at..at + len);
        let ats = regions.into_iter().flatten().filter(|&at| at < wrote);
        // Under Miri a byte in 31, and two of its changes.
        let (step, flips): (_, &[u8]) = match cfg!(miri) {
            true => (31, &[1, 0x80]),
            false => (1, &[1, 2, 4, 0x40, 0x80, 0xff]),
        };
        for at in ats.step_by(step) {
            for &flip in flips {
                let mut sec = sec.to_vec();
                sec[at] ^= flip;
                let sec = as_in_file(&sec);
                let Some(ix) = FlatIndex::parse(&sec) else {
                    continue;
                };
                let (recs, dir) = ix.regions(&sec[..]).unwrap();
                for rank in 0..shapes.len() {
                    let whole = ix.at_full_in(recs, dir, rank);
                    let Some((v, cuts)) = ix.one_value_in(recs, dir, rank) else {
                        refused += u32::from(whole.is_none());
                        continue;
                    };
                    let what = format!("byte {at} by {flip:#x}, rank {rank}");
                    let (_, exts, tail) = whole.unwrap_or_else(|| panic!("{what}"));
                    assert_eq!(exts.len(), 1, "{what}");
                    assert_eq!(exts[0].is_tombstone(), cuts, "{what}");
                    let mut said = Vec::new();
                    let n = crate::index::each_value(tail, &exts[0], &mut |v| {
                        said.push(v.to_vec());
                    });
                    assert_eq!((n, &said[..]), (Ok(1), &[v.to_vec()][..]), "{what}");
                    answered += 1;
                }
            }
        }
        let few = if cfg!(miri) { 5 } else { 100 };
        assert!(answered > 1_000 && refused > few, "{answered} {refused}");
    }

    /// The one run of a record in a block is known by each thing that makes it
    /// one: a record that differs from it in one of them alone is left to the
    /// whole read, those no writer makes with them.
    #[test]
    fn the_one_run_of_a_record_is_told_from_every_other() {
        let one = Ext {
            block: 3,
            off: 16,
            len: 304,
            last: 0,
            count: Ext::FIXED | 1,
        };
        let sec = {
            let of = Extents::One(one);
            let keys: [(&[u8], &Extents); 2] = [(b"abcd", &of), (b"efgh", &of)];
            let seed = Seed::from_words([1, 2]);
            let (sec, _) =
                encode_inline(&keys, &[&[], &[]], 1, None, seed, 8, false, false).unwrap();
            as_in_file(&sec)
        };
        let ix = FlatIndex::parse(&sec).unwrap();
        assert_eq!(ix.nkeys, 2);

        // Its record laid at `at` with `runs` in its header: that, a key of
        // four bytes and the run.
        let took = |at: usize, next: usize, runs: u32, e: Ext, rank: usize| {
            let mut recs = vec![0u8; 64];
            let fields = [4 | runs << 16, 0, e.block, e.off, e.len, e.last, e.count];
            for (i, w) in fields.iter().enumerate() {
                recs[at + i * 4..][..4].copy_from_slice(&w.to_le_bytes());
            }
            let recs = as_in_file(&recs);
            // One more than the index has keys, as a directory with room has.
            let dir = [at, next, at].map(|o| (o as u32).to_le_bytes()).concat();
            ix.one_run_in(&recs[..], &dir[..], rank).copied()
        };
        let end = 8 + 4 + 4 + EXT_BYTES;
        assert_eq!(took(8, end, 1, one, 0), Some(one));
        let cut = Ext {
            count: one.count | Ext::TOMBSTONE,
            ..one
        };
        assert_eq!(took(8, end, 1, cut, 0), Some(cut), "a delete before it");

        assert_eq!(took(8, end, 1, one, 2), None, "past the last key");
        assert_eq!(took(8, end - 1, 1, one, 0), None, "into the next record");
        assert_eq!(took(8, end, 2, one, 0), None, "of two runs");
        assert_eq!(took(9, end + 1, 1, one, 0), None, "at no run's alignment");
        let others = [
            ("no length", Ext { len: 0, ..one }),
            (
                "inline",
                Ext {
                    block: Ext::INLINE,
                    ..one
                },
            ),
            (
                "two values",
                Ext {
                    count: Ext::FIXED | 2,
                    ..one
                },
            ),
            ("not of one width", Ext { count: 1, ..one }),
        ];
        for (what, e) in others {
            assert_eq!(took(8, end, 1, e, 0), None, "{what}");
        }
    }

    /// Every run shape a writer makes comes back from a compact record as
    /// the extent it was written from, at the length the planner sized it
    /// by: one value, many of one width, many of mixed widths (whose last
    /// record is found by walking the prefixes), a zero-length value, an
    /// empty tombstone run, and runs either side of the compact bound.
    #[test]
    fn a_compact_record_gives_back_the_extent_it_was_written_from() {
        let big = COMPACT_RUN as u32;
        let shapes: Vec<(Vec<u32>, bool)> = vec![
            (vec![100], false),
            (vec![8; 12], false),
            (vec![3, 17, 1, 200], false),
            (vec![0], false),
            (vec![5, 0, 5], false),
            (vec![], true),
            (vec![4, 4], true),
            (vec![big - 1], false),
            (vec![big - 3], false),
            (vec![big], false),
            (vec![300; 60], false),
        ];
        for key in [&b"k"[..], b"key-0000012345", &[7u8; 250]] {
            for (lens, tomb) in &shapes {
                let (e, run) = ext_for(lens, *tomb);
                let mut out = Vec::new();
                let wrote = stream_record(&mut out, key, &[e], &run).expect("a record");
                assert_eq!(wrote, out.len());
                let out = as_in_file(&out);
                assert_eq!(
                    wrote,
                    segment_record_len(key.len(), run.len(), true, true),
                    "the planner's length for {lens:?}"
                );
                assert_eq!(wrote, record_len_exts(key.len(), &[e], run.len()));
                let compact = (run.len()) < COMPACT_RUN;
                assert_eq!(rd_u16(&out, 2) == Some(COMPACT), compact, "{lens:?}");
                let (k, exts, tail, len) = parse_record(&out, 0).expect("it parses");
                assert_eq!(k, key);
                assert_eq!(record_key(&out, 0), Some(k), "the key read alone");
                assert_eq!(&*exts, &[e][..], "{lens:?} tomb {tomb}");
                assert_eq!(tail, &run[..]);
                assert_eq!(len, wrote);
            }
        }
    }

    /// A compact record costs sixteen bytes less than the record it
    /// replaces for the suite's key and value, and a run in a block, or two
    /// extents, keeps the full form.
    #[test]
    fn only_one_inline_run_from_the_tail_is_compact() {
        let (e, run) = ext_for(&[100], false);
        assert_eq!(segment_record_len(16, 100, true, true), 124);
        assert_eq!(segment_record_len(16, 100, true, false), 140);
        assert_eq!(record_len_tail(16, 1, 100), 140);
        let in_block = Ext { block: 3, ..e };
        assert!(!compacts(&[in_block]));
        assert!(!compacts(&[e, e]));
        assert!(!compacts(&[Ext { off: 4, ..e }]));
        assert!(compacts(&[e]));
        let mut out = Vec::new();
        stream_record(&mut out, b"key", &[in_block], &[]).unwrap();
        assert_eq!(rd_u16(&out, 2), Some(1));
        let _ = run;
    }

    /// A header the run contradicts is damage and parses to nothing rather
    /// than to an extent: a count past the run, a fixed width that does not
    /// divide it, prefixes that walk past it, and a count word beside the
    /// compact bit.
    #[test]
    fn a_compact_header_the_run_contradicts_does_not_parse() {
        let (e, run) = ext_for(&[3, 17, 1, 200], false);
        let mut good = Vec::new();
        stream_record(&mut good, b"key", &[e], &run).unwrap();
        let h_at = align_up(4 + 3, REC_ALIGN);
        let set = |c: u16| {
            let mut b = good.clone();
            b[h_at + 2..h_at + 4].copy_from_slice(&c.to_le_bytes());
            b
        };
        // More records than the prefixes hold.
        assert!(parse_record(&set(40), 0).is_none());
        // Claimed fixed, and 221 bytes are not four equal widths.
        assert!(parse_record(&set(4 | C_FIXED), 0).is_none());
        // The key read alone does not look at the run, and keeps its key.
        assert_eq!(record_key(&set(40), 0), Some(&b"key"[..]));
        let mut bad = good.clone();
        bad[2..4].copy_from_slice(&(COMPACT | 1).to_le_bytes());
        assert!(parse_record(&bad, 0).is_none());
        assert!(
            record_key(&bad, 0).is_none(),
            "the count word is its to refuse"
        );
        assert!(parse_record(&good, 0).is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Extents;

    /// The walk of the common record reads one at any place as `parse_record`
    /// does, a multiple of four or not.
    #[test]
    fn a_compact_record_reads_alike_wherever_it_lies() {
        // Rounded from the region's start its header would be a byte earlier
        // or later, and says another run there.
        let mut rec = vec![0u8; 400];
        rec[..12].copy_from_slice(&[2, 0, 0, 0x80, b'k', b'k', 0, 1, 0, 1, 64, 0x40]);
        for at in 0..8 {
            let mut buf = vec![0u8; at];
            buf.extend_from_slice(&rec);
            let f = compact_fixed_tomb_at(&buf, at).unwrap();
            let (key, exts, tail, len) = parse_record(&buf, at).unwrap();
            assert_eq!((f.key, f.run, f.next), (key, &tail[..256], at + len));
            assert_eq!(
                (f.records as u32, 1),
                (exts[0].records(), exts.len()),
                "{at}"
            );
        }
    }

    /// The encoder borrows keys out of the shard arenas rather than copying
    /// them; a test that owns its corpus lends it the same way.
    fn refs(all: &[(Vec<u8>, Extents)]) -> Vec<(&[u8], &Extents)> {
        all.iter().map(|(k, e)| (k.as_slice(), e)).collect()
    }

    /// `encode` returns only the bytes with anything in them; the file holds
    /// the rest as a hole that reads back as zeroes. A test reading the section
    /// has to see what a reader sees, so it fills the hole in.
    fn padded(x: (Vec<u8>, usize)) -> Aligned {
        let (mut v, reserve) = x;
        v.resize(reserve, 0);
        as_in_file(&v)
    }

    /// The seed the tests' sections are keyed by.
    const H: Seed = Seed::from_words([1, 2]);

    fn ext(n: u32) -> Ext {
        Ext {
            block: n,
            off: n * 2,
            len: n * 3,
            last: n * 4,
            count: n + 1,
        }
    }

    fn corpus(n: usize) -> Vec<(Vec<u8>, Extents)> {
        let mut v: Vec<(Vec<u8>, Extents)> = (0..n)
            .map(|i| {
                let k = format!("key{i:012}").into_bytes();
                let mut e = Extents::None;
                // Every eleventh key carries several extents, so the
                // multi-extent path is exercised rather than assumed.
                for j in 0..(if i % 11 == 0 { 3 } else { 1 }) {
                    e.push(ext(i as u32 + j));
                }
                (k, e)
            })
            .collect();
        v.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        v
    }

    #[test]
    fn every_key_is_found_with_its_extents() {
        let all = corpus(if cfg!(miri) { 300 } else { 5000 });
        let sec = padded(encode(&refs(&all), 7, None, H, 0, false).expect("encode"));
        let ix = FlatIndex::parse(&sec).expect("parse");
        assert_eq!(ix.len(), all.len());
        assert_eq!(ix.generation, 7);
        for (k, e) in &all {
            let got = ix.lookup(&sec[..], k).expect("present");
            assert_eq!(got, e.as_slice(), "extents differ for {k:?}");
        }
    }

    /// An encoder whose threads the system refuses, some or all, fills their
    /// shares itself: the records and the directory are the one-thread
    /// encoder's bytes, and every key is found.
    #[test]
    fn an_encoder_refused_its_threads_encodes_alone() {
        // Under Miri there is one processor, and the section is the caller's.
        let all = corpus(if cfg!(miri) { 300 } else { 70_000 });
        let alone = padded(encode(&refs(&all), 7, None, H, 0, false).expect("encode"));
        let threads = std::thread::available_parallelism()
            .map_or(1, |t| t.get())
            .min(8);
        for keep in [0, 1] {
            refused_thread::REFUSED.set(0);
            refused_thread::KEEP.set(keep);
            let got = encode(&refs(&all), 7, None, H, 0, true);
            refused_thread::KEEP.set(usize::MAX);
            if threads >= 2 {
                // The records' shares and the slots'.
                assert_eq!(refused_thread::REFUSED.get(), 2 * (threads - keep));
            }
            let sec = padded(got.expect("encode"));
            let ix = FlatIndex::parse(&sec).expect("parse");
            assert_eq!(sec.len(), alone.len());
            // The slots' order is the threads' own; all else is the bytes.
            let rest = HEADER + ix.hash_cap * SLOT;
            assert!(sec[rest..] == alone[rest..], "{keep} threads kept");
            for (k, e) in &all {
                assert_eq!(
                    ix.lookup(&sec[..], k).expect("present"),
                    e.as_slice(),
                    "{k:?}"
                );
            }
        }
    }

    #[test]
    fn absent_keys_are_absent() {
        let all = corpus(2000);
        let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        let ix = FlatIndex::parse(&sec).unwrap();
        for i in 0..2000 {
            let k = format!("absent{i:012}").into_bytes();
            assert!(ix.lookup(&sec[..], &k).is_none());
        }
    }

    /// `dir_span` names exactly the directory bytes `at_full_in` reads
    /// for the ranks of the window, clipped at the key count, and nothing
    /// for a rank past it; a window of a scan's whole limit saturates
    /// rather than wraps. The mean record length is the record region's
    /// bytes over its keys and never zero, so a span scaled by it is
    /// never empty by arithmetic.
    #[test]
    fn a_directory_span_is_the_words_the_ranks_read_by() {
        let all = corpus(1000);
        let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        let ix = FlatIndex::parse(&sec).unwrap();
        let (recs, dir) = ix.regions(&sec[..]).unwrap();
        let nkeys = ix.len();
        assert_eq!(nkeys, all.len());
        for r in [0usize, nkeys / 2, nkeys - 1] {
            for n in [0usize, 1, 64, usize::MAX] {
                let (a, b) = ix.dir_span(r, n).expect("a rank in range");
                let end = r.saturating_add(n).min(nkeys);
                assert_eq!((a, b), (r * 4, end * 4), "rank {r} n {n}");
                assert!(b <= dir.len(), "inside the directory");
                // The bytes between are the words of the ranks `r..end`,
                // and each word is what `at_full_in` resolves the rank by.
                for (i, w) in dir[a..b].as_chunks::<4>().0.iter().enumerate() {
                    let off = u32::from_le_bytes(*w) as usize;
                    assert_eq!(ix.record_off(dir, r + i), Some(off));
                    let (k, _, _) = ix.at_full_in(recs, dir, r + i).expect("resolves");
                    assert_eq!(k, all[r + i].0.as_slice(), "rank {}", r + i);
                }
            }
        }
        assert_eq!(ix.dir_span(nkeys, 1), None);
        assert_eq!(ix.dir_span(usize::MAX, usize::MAX), None);
        assert_eq!(ix.record_off(dir, nkeys), None);
        let recs_len = rd_u64(&sec, 96).unwrap() as usize;
        assert_eq!(ix.mean_record_len(), (recs_len / nkeys).max(1));
        assert!(ix.mean_record_len() >= 1);
    }

    #[test]
    fn rank_order_matches_key_order() {
        let all = corpus(if cfg!(miri) { 200 } else { 1000 });
        let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        let ix = FlatIndex::parse(&sec).unwrap();
        for (i, (k, e)) in all.iter().enumerate() {
            let (gk, ge) = ix.at(&sec[..], i).expect("rank present");
            assert_eq!(gk, k.as_slice());
            assert_eq!(ge, e.as_slice());
            assert_eq!(ix.key_at(&sec[..], i), Some(k.as_slice()));
            let lent = ix.with_record_at(&sec[..], i, |exts, _| exts.to_vec());
            assert_eq!(lent.as_deref(), Some(e.as_slice()));
        }
        assert!(ix.at(&sec[..], all.len()).is_none());
        assert!(ix.key_at(&sec[..], all.len()).is_none());
        assert!(ix.with_record_at(&sec[..], all.len(), |_, _| ()).is_none());
    }

    /// The fence is an optimisation, so the only thing that makes it safe is
    /// that it cannot change an answer. Both arms are held to the same one for
    /// every present key, every gap between keys, and both ends.
    #[test]
    fn the_fence_never_changes_where_a_seek_lands() {
        for n in [0usize, 1, 17, 64, 65, if cfg!(miri) { 300 } else { 5000 }] {
            let all = corpus(n);
            let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
            let ix = FlatIndex::parse(&sec).expect("parse");
            let mut probes: Vec<Vec<u8>> = Vec::new();
            for (k, _) in &all {
                probes.push(k.clone());
                let mut before = k.clone();
                before.pop();
                probes.push(before);
                let mut after = k.clone();
                after.push(0xff);
                probes.push(after);
            }
            probes.push(Vec::new());
            probes.push(vec![0xff; 32]);
            for p in &probes {
                assert_eq!(
                    ix.seek_with(&sec[..], p, true),
                    ix.seek_with(&sec[..], p, false),
                    "n={n} disagreed on {p:?}"
                );
            }
        }
    }

    /// Damage anywhere in the fence must not change an answer.
    ///
    /// The first version of this test damaged the whole section and required
    /// the two arms to agree, which is not a property anyone can have: a
    /// flipped byte in the *records* leaves the array unsorted, and then both
    /// arms binary-search a broken order and land in different wrong places.
    /// The records are the authority, so what has to hold is that consulting
    /// the fence never changes what the authority says -- which is why
    /// `seek_with` checks the fence's conclusion against two records rather
    /// than trusting it.
    #[test]
    fn a_damaged_fence_never_changes_an_answer() {
        let all = corpus(2000);
        let clean = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        // Header fields: the fence offsets start at 120, the records at 88.
        let fence_from = rd_u64(&clean, 120).unwrap() as usize;
        let fence_to = rd_u64(&clean, 88).unwrap() as usize;
        assert!(fence_from > 0 && fence_from < fence_to);
        let truth: Vec<usize> = all
            .iter()
            .step_by(53)
            .map(|(k, _)| {
                let ix = FlatIndex::parse(&clean).unwrap();
                ix.seek_with(&clean[..], k, false)
            })
            .collect();
        let mut damaged = 0usize;
        for i in (fence_from..fence_to).step_by(7) {
            let mut sec = clean.clone();
            sec[i] ^= 0xff;
            let Some(ix) = FlatIndex::parse(&sec) else {
                continue;
            };
            damaged += 1;
            for ((k, _), want) in all.iter().step_by(53).zip(&truth) {
                assert_eq!(
                    ix.seek_with(&sec[..], k, true),
                    *want,
                    "byte {i} of the fence changed a seek"
                );
            }
        }
        assert!(damaged > 100, "only {damaged} damaged sections were parsed");
    }

    #[test]
    fn seek_finds_the_first_key_at_or_after() {
        let all = corpus(500);
        let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        let ix = FlatIndex::parse(&sec).unwrap();
        for (i, (k, _)) in all.iter().enumerate() {
            assert_eq!(ix.seek_with(&sec[..], k, true), i);
        }
        assert_eq!(ix.seek_with(&sec[..], b"\x00", true), 0);
        assert_eq!(ix.seek_with(&sec[..], b"\xff", true), all.len());
    }

    /// The search's window ends at or before the last key for every index
    /// the parse takes (its fence count is the keys over the stride, so the
    /// last window starts inside them and `fence_window` clamps its end):
    /// a seek of every key, and of keys between and past them, over key
    /// counts that are and are not a multiple of the stride, each in the
    /// checked profile, where a window past the keys is refused.
    #[test]
    fn every_seek_searches_inside_the_keys() {
        for n in [
            1usize, 2, 3, 15, 16, 17, 63, 64, 65, 255, 257, 500, 999, 1025,
        ] {
            // The larger ones take Miri past its minutes.
            if cfg!(miri) && n > 257 {
                continue;
            }
            let all = corpus(n);
            let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
            let ix = FlatIndex::parse(&sec).unwrap();
            for (i, (k, _)) in all.iter().enumerate() {
                assert_eq!(ix.seek_with(&sec[..], k, true), i, "{n} keys, key {i}");
                let mut past = k.clone();
                past.push(0);
                assert_eq!(
                    ix.seek_with(&sec[..], &past, true),
                    i + 1,
                    "{n} keys, past key {i}"
                );
            }
            assert_eq!(
                ix.seek_with(&sec[..], b"\xff", true),
                n,
                "{n} keys, past the last"
            );
        }
    }

    /// A window past the keys is a caller's mistake the checked profile
    /// refuses, never a read past the directory's keys.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a search past the keys")]
    fn a_search_past_the_keys_is_refused() {
        let all = corpus(100);
        let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        let ix = FlatIndex::parse(&sec).unwrap();
        let _ = ix.search(&sec[..], b"\xff", 0, ix.len() + 1);
    }

    /// The reason this module exists rather than a struct with a `decode`:
    /// a damaged section must cost the caller an answer, never the process.
    #[test]
    fn damage_never_panics() {
        // Under Miri a section of twenty keys: every byte of its header,
        // records, hash, directory and fence is still damaged in turn.
        let all = corpus(if cfg!(miri) { 20 } else { 300 });
        let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        let mut d = sec.clone();
        for i in 0..sec.len() {
            for bit in [0x01u8, 0x80] {
                d[i] ^= bit;
                let parsed = FlatIndex::parse(&d);
                d[i] ^= bit;
                if let Some(ix) = parsed {
                    for (k, _) in all.iter().take(40) {
                        let _ = ix.lookup(&sec[..], k);
                    }
                    for r in 0..ix.len().min(40) {
                        let _ = ix.at(&sec[..], r);
                    }
                    let _ = ix.seek_with(&sec[..], b"key000000000100", true);
                }
            }
        }
    }

    #[test]
    fn truncation_never_panics() {
        let all = corpus(if cfg!(miri) { 20 } else { 200 });
        let sec = padded(encode(&refs(&all), 1, None, H, 0, false).unwrap());
        for cut in 0..sec.len() {
            if let Some(ix) = FlatIndex::parse(&sec[..cut]) {
                for (k, _) in all.iter().take(20) {
                    let _ = ix.lookup(&sec[..], k);
                }
                for r in 0..ix.len().min(20) {
                    let _ = ix.at(&sec[..], r);
                }
            }
        }
    }

    #[test]
    fn an_empty_index_round_trips() {
        let sec = padded(encode(&refs(&[]), 3, None, H, 0, false).unwrap());
        let ix = FlatIndex::parse(&sec).unwrap();
        assert_eq!(ix.len(), 0);
        assert!(ix.lookup(&sec[..], b"anything").is_none());
        assert_eq!(ix.seek_with(&sec[..], b"anything", true), 0);
    }

    #[test]
    fn the_previous_index_is_carried() {
        let all = corpus(10);
        let sec =
            padded(encode(&refs(&all), 9, Some((8, 1234, 4096, 100, 200)), H, 0, false).unwrap());
        let ix = FlatIndex::parse(&sec).unwrap();
        assert_eq!(ix.prev, Some((8, 1234, 4096, 100, 200)));
    }
}

// ------------------------------------------------------------ block table --

/// "SBLK", little-endian.
pub(crate) const BLK_MAGIC: u32 = 0x4B4C_4253;
/// Header, padded so the first entry lands 8-aligned.
const BLK_HEADER: usize = 16;

/// A block table entry as it sits in the file.
///
/// Deliberately *not* `BlockLoc`. `BlockLoc` carries two `bool`s, and a `bool`
/// has exactly two valid bit patterns -- borrowing an array of them out of a
/// file that a corruption experiment deliberately damages would be undefined
/// behaviour, not a wrong answer. Every field here is an integer, so every bit
/// pattern is valid and a damaged entry yields nonsense the existing bounds
/// checks reject rather than something the compiler may assume cannot happen.
#[derive(Clone, Copy)]
#[repr(C)]
struct BlockRec {
    off: u64,
    stored: u32,
    uncompressed: u32,
    cap: u32,
    crc: u32,
    /// bit 0 zero and ignored, bit 1 chunked, bit 2 per-chunk checksums present, bit 3
    /// the entry's own checksum (`ENTRY_SUM`).
    flags: u8,
    _pad: [u8; 7],
}

/// A directory kept twice takes the bytes of both its buffers, whichever of
/// them is live.
#[cfg(test)]
#[test]
fn both_buffers_of_a_directory_kept_twice_are_held_apart() {
    let header = |hash_off: u64| {
        let mut h = vec![0u8; HEADER];
        // Four keys, eight slots, room for four keys in each buffer.
        for (at, v) in [
            (56, 4),
            (64, 8),
            (72, hash_off),
            (80, 192),
            (88, 300),
            (96, 40),
            (104, 40),
            (144, 4),
        ] {
            h[at..at + 8].copy_from_slice(&u64::to_le_bytes(v));
        }
        h
    };
    assert!(regions_apart(&header(224), 340).is_some());
    assert!(regions_apart(&header(224), 339).is_none());
    assert!(
        regions_apart(&header(208), 340).is_none(),
        "over the second"
    );
}

/// The flag of an entry whose row's first word is the CRC-32C of the entry's
/// own bytes, this flag among them. Every block without checksums a chunk
/// has it, since its row holds nothing else. A reader from before the flag
/// ignores both, and an entry without it says nothing of itself.
const ENTRY_SUM: u8 = 8;

/// docs/layout.md 6.12 gives the bits of an entry's flags their numbers.
#[cfg(test)]
#[test]
fn the_document_numbers_an_entrys_checksum_bit() {
    let doc = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/layout.md");
    let doc = std::fs::read_to_string(doc).unwrap();
    let said = format!(
        "Bit {}: the row holds the entry's checksum.",
        ENTRY_SUM.trailing_zeros()
    );
    assert!(ENTRY_SUM.is_power_of_two() && doc.contains(&said), "{said}");
}

const BLK_ENTRY: usize = std::mem::size_of::<BlockRec>();
/// Where an entry's flags lie in it.
const FLAGS_AT: usize = std::mem::offset_of!(BlockRec, flags);
/// Bytes of per-chunk checksums stored per block.
const CRC_ROW: usize = crate::block::MAX_CHUNK_CRCS * 4;

impl BlockRec {
    #[inline]
    fn to_loc(self) -> crate::block::BlockLoc {
        crate::block::BlockLoc {
            off: self.off,
            stored: self.stored,
            uncompressed: self.uncompressed,
            cap: self.cap,
            crc: self.crc,
            chunked: self.flags & 2 != 0,
            chunk_crc: self.flags & 4 != 0,
        }
    }
    #[inline]
    fn of(b: &crate::block::BlockLoc) -> BlockRec {
        BlockRec {
            off: b.off,
            stored: b.stored,
            uncompressed: b.uncompressed,
            cap: b.cap,
            crc: b.crc,
            flags: ((b.chunked as u8) << 1) | ((b.chunk_crc as u8) << 2),
            _pad: [0; 7],
        }
    }
}

/// The bytes `encode_blocks` writes for `blocks` blocks: a header, one entry
/// each, and one chunk-checksum row each. Public because the head reserve has
/// to be sized before a single block exists, and a second copy of this sum
/// would be a second definition of the block table.
pub fn block_table_len(blocks: usize) -> usize {
    BLK_HEADER + blocks * BLK_ENTRY + blocks * CRC_ROW
}

/// Serialize the block table as a flat array.
///
/// The varint encoding it replaces was five varints and a flag byte per block,
/// decoded into a `Vec` on every reader open. Callgrind measured that decode at
/// 34% of all instructions in a checkpoint-heavy workload: it is O(block
/// count), block count grows with overwrite churn, and every open paid it
/// again. Same treatment the key index already gets, for the same reason.
///
/// The block table, followed by a fixed row of per-chunk checksums per block.
///
/// The checksums sit here rather than inside the blocks because a plain block
/// is sliced straight out of the mapping and has to stay byte-for-byte what
/// the extent offsets say it is. The row is fixed width so a block's
/// checksums are at a computed offset with nothing to store per block. A block
/// that has none has its `chunk_crc` flag clear, and in its row the checksum
/// of its entry (`ENTRY_SUM`): such a block may be compressed, and how its
/// bytes are read is decided by the entry's lengths, which the checksum of
/// the bytes does not cover.
pub fn encode_blocks(
    blocks: &[crate::block::BlockLoc],
    chunk_crcs: &[[u32; crate::block::MAX_CHUNK_CRCS]],
) -> Vec<u8> {
    let crcs_off = BLK_HEADER + blocks.len() * BLK_ENTRY;
    let mut out = vec![0u8; block_table_len(blocks.len())];
    // Native-endian for the same reason as the index section's: `BlockRec` is
    // reinterpreted in place rather than decoded.
    out[0..4].copy_from_slice(&BLK_MAGIC.to_ne_bytes());
    out[4..8].copy_from_slice(&(BLK_ENTRY as u32).to_le_bytes());
    out[8..16].copy_from_slice(&(blocks.len() as u64).to_le_bytes());
    for (i, b) in blocks.iter().enumerate() {
        let mut r = BlockRec::of(b);
        if !b.chunk_crc {
            r.flags |= ENTRY_SUM;
        }
        // SAFETY: BlockRec is repr(C), Copy and all-integer, so its bytes are
        // its representation and its padding is explicit.
        let src =
            unsafe { std::slice::from_raw_parts(&r as *const BlockRec as *const u8, BLK_ENTRY) };
        let at = BLK_HEADER + i * BLK_ENTRY;
        out[at..at + BLK_ENTRY].copy_from_slice(src);
        if !b.chunk_crc {
            let sum = crate::block::crc32(src);
            let at = crcs_off + i * CRC_ROW;
            out[at..at + 4].copy_from_slice(&sum.to_le_bytes());
        } else if let Some(row) = chunk_crcs.get(i) {
            for (j, c) in row.iter().enumerate() {
                let at = crcs_off + i * CRC_ROW + j * 4;
                out[at..at + 4].copy_from_slice(&c.to_le_bytes());
            }
        }
    }
    out
}

/// A validated view of a mapped block table: where the entries are, and
/// nothing copied out of them.
///
/// Offsets rather than a borrow, so `Reader` -- which owns the mapping -- does
/// not become self-referential. Same shape as `FlatIndex`.
#[derive(Clone, Copy)]
pub struct MappedBlocks {
    off: usize,
    n: usize,
}

impl MappedBlocks {
    /// `None` for the varint format, for an entry size this build disagrees
    /// with, and for bytes the mapping did not land aligned -- each a reason to
    /// fall back to the decoder rather than to fail.
    pub fn parse(sec: &[u8]) -> Option<MappedBlocks> {
        if rd_u32(sec, 0)? != BLK_MAGIC || rd_u32(sec, 4)? as usize != BLK_ENTRY {
            return None;
        }
        let n = rd_usize(sec, 8)?;
        let bytes = sec.get(BLK_HEADER..BLK_HEADER.checked_add(n.checked_mul(BLK_ENTRY)?)?)?;
        if !(bytes.as_ptr() as usize).is_multiple_of(std::mem::align_of::<BlockRec>()) {
            return None;
        }
        Some(MappedBlocks { off: BLK_HEADER, n })
    }

    /// `parse` over a section held by the piece: the header's words and
    /// the section's length say the same, and the entries' alignment,
    /// which `parse` checks once, is checked where an entry is read
    /// (`get`), since asking for the entries here would be asking for the
    /// table whole.
    pub fn parse_in<'a, S: Sect<'a>>(sec: S) -> Option<MappedBlocks> {
        if sec.u32_at(0)? != BLK_MAGIC || sec.u32_at(4)? as usize != BLK_ENTRY {
            return None;
        }
        let n = usize::try_from(sec.u64_at(8)?).ok()?;
        let end = BLK_HEADER.checked_add(n.checked_mul(BLK_ENTRY)?)?;
        (end <= sec.size()).then_some(MappedBlocks { off: BLK_HEADER, n })
    }

    /// How many blocks the table names.
    pub fn len(&self) -> usize {
        self.n
    }

    /// The stored checksum of chunk `j` of block `i`.
    ///
    /// `None` when the block has no per-chunk checksums, when the section is
    /// too short to hold the row, or when the chunk is out of range -- each a
    /// reason to fall back to the whole-block checksum rather than to accept
    /// an unverified read.
    #[inline]
    pub fn chunk_crc<'a, S: Sect<'a>>(&self, sec: S, i: usize, j: usize) -> Option<u32> {
        if i >= self.n || j >= crate::block::MAX_CHUNK_CRCS {
            return None;
        }
        let base = self.off.checked_add(self.n.checked_mul(BLK_ENTRY)?)?;
        let at = base
            .checked_add(i.checked_mul(CRC_ROW)?)?
            .checked_add(j * 4)?;
        sec.u32_at(at)
    }

    /// Whether the entry at `i` is the one its checksum was taken over
    /// (`ENTRY_SUM`): so for an entry with none, and not for one that is
    /// not there.
    pub fn entry_holds<'a, S: Sect<'a>>(&self, sec: S, i: usize) -> bool {
        if i >= self.n {
            return false;
        }
        let at = self.off + i * BLK_ENTRY;
        let Some(entry) = sec.range(at, at + BLK_ENTRY) else {
            return false;
        };
        entry[FLAGS_AT] & ENTRY_SUM == 0
            || self.chunk_crc(sec, i, 0) == Some(crate::block::crc32(entry))
    }

    /// `entry_holds`, of an entry that says it has a checksum: what is asked
    /// of one this release wrote, whose every entry has its own or its
    /// chunks'.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn entry_vouched<'a, S: Sect<'a>>(&self, sec: S, i: usize) -> bool {
        let flags = sec
            .range(0, sec.size())
            .and_then(|s| s.get(self.off + i * BLK_ENTRY + FLAGS_AT));
        flags.is_some_and(|f| f & ENTRY_SUM != 0) && self.entry_holds(sec, i)
    }

    /// The entry at `i`, read out of `sec`.
    ///
    /// Bounds are re-checked against the slice rather than trusted from
    /// `parse`: the section comes from a mapping a corruption experiment
    /// damages, and a shorter slice must be rejected rather than indexed.
    pub fn get<'a, S: Sect<'a>>(&self, sec: S, i: usize) -> Option<crate::block::BlockLoc> {
        if i >= self.n {
            return None;
        }
        let at = self.off.checked_add(i.checked_mul(BLK_ENTRY)?)?;
        let bytes = sec.range(at, at.checked_add(BLK_ENTRY)?)?;
        if !(bytes.as_ptr() as usize).is_multiple_of(std::mem::align_of::<BlockRec>()) {
            return None;
        }
        // SAFETY: length and alignment checked here; BlockRec is repr(C), Copy
        // and all-integer, so every bit pattern of these bytes is a valid value.
        let r = unsafe { *(bytes.as_ptr() as *const BlockRec) };
        Some(r.to_loc())
    }
}

#[cfg(test)]
mod block_tests {
    /// Per-chunk checksums must come back out where they went in.
    ///
    /// Zeroed on the way, the flag that says a block has them would still be
    /// set, and every reader would verify live data against zero.
    #[test]
    fn chunk_checksums_round_trip() {
        let blocks: Vec<crate::block::BlockLoc> = (0..40)
            .map(|i| crate::block::BlockLoc {
                off: 4096 * (i as u64 + 1),
                stored: 1000,
                uncompressed: 1000,
                cap: 4096,
                chunked: false,
                chunk_crc: true,
                crc: 7 + i,
            })
            .collect();
        let rows = crc_rows(blocks.len());
        let sec = as_in_file(&encode_blocks(&blocks, &rows));
        let meta = MappedBlocks::parse(&sec).expect("parse");
        assert_eq!(meta.len(), blocks.len());
        for (i, row) in rows.iter().enumerate() {
            assert!(
                meta.get(&sec[..], i).expect("block").chunk_crc,
                "flag lost at {i}"
            );
            for (j, want) in row.iter().enumerate() {
                assert_eq!(
                    meta.chunk_crc(&sec[..], i, j),
                    Some(*want),
                    "block {i} chunk {j}"
                );
            }
        }
    }

    /// One distinguishable checksum row per block, so a test can tell a row
    /// read from the right block from one read from its neighbour.
    fn crc_rows(n: usize) -> Vec<[u32; crate::block::MAX_CHUNK_CRCS]> {
        (0..n)
            .map(|i| {
                let mut row = [0u32; crate::block::MAX_CHUNK_CRCS];
                for (j, c) in row.iter_mut().enumerate() {
                    *c = (i as u32) << 8 | j as u32;
                }
                row
            })
            .collect()
    }

    use super::*;
    use crate::block::BlockLoc;

    fn corpus(n: usize) -> Vec<BlockLoc> {
        (0..n)
            .map(|i| BlockLoc {
                chunk_crc: i % 3 == 0,
                off: (i as u64) * 4096 + 7,
                stored: i as u32 * 3,
                uncompressed: i as u32 * 5,
                cap: i as u32 * 7,
                crc: i as u32 * 11,
                chunked: i % 5 == 0,
            })
            .collect()
    }

    #[test]
    fn every_block_round_trips() {
        let blocks = corpus(5000);
        let sec = as_in_file(&encode_blocks(&blocks, &crc_rows(blocks.len())));
        let m = MappedBlocks::parse(&sec).expect("parse");
        assert_eq!(m.len(), blocks.len());
        for (i, b) in blocks.iter().enumerate() {
            let g = m.get(&sec[..], i).expect("present");
            assert_eq!(
                (g.off, g.stored, g.uncompressed, g.cap, g.crc, g.chunked),
                (b.off, b.stored, b.uncompressed, b.cap, b.crc, b.chunked),
                "block {i}"
            );
        }
        assert!(m.get(&sec[..], blocks.len()).is_none());
    }

    /// An entry is vouched for by its own checksum and by nothing less: one
    /// that no longer says it has one holds, as an older release's does, and
    /// is not vouched for.
    #[test]
    fn an_entry_that_lost_its_flag_is_not_vouched_for() {
        let blocks = corpus(4);
        let mut sec = as_in_file(&encode_blocks(&blocks, &crc_rows(4)));
        let m = MappedBlocks::parse(&sec).expect("parse");
        assert!(!blocks[1].chunk_crc, "premise: a checksum of its own");
        assert!(m.entry_vouched(&sec[..], 1));
        sec[BLK_HEADER + BLK_ENTRY + FLAGS_AT] &= !ENTRY_SUM;
        assert!(m.entry_holds(&sec[..], 1) && !m.entry_vouched(&sec[..], 1));
        sec[BLK_HEADER + BLK_ENTRY + FLAGS_AT] |= ENTRY_SUM;
        sec[BLK_HEADER + BLK_ENTRY] ^= 1;
        assert!(!m.entry_vouched(&sec[..], 1), "its bytes changed");
        assert!(!m.entry_vouched(&sec[..], 4), "past the table");
    }

    /// Why `BlockRec` exists rather than mapping `BlockLoc` directly: a damaged
    /// flag byte must produce a wrong answer, never a `bool` holding a value
    /// the compiler is entitled to assume impossible.
    #[test]
    fn damage_never_produces_an_invalid_bool() {
        // Under Miri, which interprets every byte compare, a table of six
        // blocks: every byte of the header, of an entry and of a row is
        // still damaged in turn.
        let blocks = corpus(if cfg!(miri) { 6 } else { 200 });
        let mut d = as_in_file(&encode_blocks(&blocks, &crc_rows(blocks.len())));
        for i in 0..d.len() {
            d[i] ^= 0xff;
            if let Some(m) = MappedBlocks::parse(&d) {
                for j in 0..m.len().min(200) {
                    if let Some(b) = m.get(&d[..], j) {
                        std::hint::black_box((b.chunk_crc, b.chunked, b.off));
                    }
                }
            }
            d[i] ^= 0xff;
        }
    }

    #[test]
    fn truncation_is_rejected_not_misread() {
        // Every cut of a smaller table under Miri, as above.
        let blocks = corpus(if cfg!(miri) { 6 } else { 100 });
        let sec = as_in_file(&encode_blocks(&blocks, &crc_rows(blocks.len())));
        for cut in 0..sec.len() {
            if let Some(m) = MappedBlocks::parse(&sec[..cut]) {
                for j in 0..m.len() {
                    let _ = m.get(&sec[..cut], j);
                }
            }
        }
    }

    /// The damage a failed piece leaves is kept before the piece is refused
    /// to another thread's read, which hashes nothing and answers from what
    /// is kept.
    #[test]
    fn a_failed_piece_is_refused_only_once_its_damage_is_kept() {
        let (bad, failed) = (
            std::sync::atomic::AtomicU64::new(0),
            std::sync::atomic::AtomicU64::new(0),
        );
        let mut kept = false;
        refuse_piece(&bad, &failed, 5, || {
            assert!(!piece_refused(&bad, 5), "refused with no damage kept");
            kept = true;
        });
        assert!(kept && piece_refused(&bad, 5) && !piece_refused(&bad, 4));
        assert_eq!(failed.load(std::sync::atomic::Ordering::Relaxed), 6);
    }
}
