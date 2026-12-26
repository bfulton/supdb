//! Blocks: the unit of compression and of caching.
//!
//! A block holds the sealed extents of many keys, concatenated. Compressing at
//! this granularity rather than per key is the difference between a window of
//! roughly a kilobyte and one of tens of kilobytes -- the measured difference
//! between no compression at all and 2.7-3.6x on realistic event data.

/// CRC-32C (Castagnoli) over stored bytes.
///
/// Nothing outside the 120-byte superblock used to be checksummed, so a bit
/// flip or a torn write produced silently wrong data. LZ4 will
/// decode many corrupted inputs into plausible bytes, so a successful
/// decompression is not evidence of integrity.
///
/// Castagnoli rather than IEEE because x86-64 implements it in hardware. That
/// matters here: a byte-at-a-time IEEE table cost 13-35% of write throughput
/// when first measured (the previous suite kept that datapoint), which is not a
/// reasonable price on the one axis this design is built to win. The hardware
/// path is used when the CPU advertises SSE4.2; everything else takes a
/// portable slice-by-8 table. A test asserts the two agree, because two
/// implementations of one function is exactly the kind of thing that silently
/// diverges.
const CASTAGNOLI: u32 = 0x82F6_3B78;

/// Eight tables, for consuming eight bytes per iteration.
static CRC_TABLES: [[u32; 256]; 8] = build_crc_tables();

const fn build_crc_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                CASTAGNOLI ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut j = 1usize;
    while j < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = t[j - 1][i];
            t[j][i] = (prev >> 8) ^ t[0][(prev & 0xff) as usize];
            i += 1;
        }
        j += 1;
    }
    t
}

/// Portable slice-by-8. Consumes eight bytes per round rather than one.
fn crc32c_scalar(init: u32, data: &[u8]) -> u32 {
    let mut c = init;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        let lo = u32::from_le_bytes([w[0], w[1], w[2], w[3]]) ^ c;
        let hi = u32::from_le_bytes([w[4], w[5], w[6], w[7]]);
        c = CRC_TABLES[7][(lo & 0xff) as usize]
            ^ CRC_TABLES[6][((lo >> 8) & 0xff) as usize]
            ^ CRC_TABLES[5][((lo >> 16) & 0xff) as usize]
            ^ CRC_TABLES[4][((lo >> 24) & 0xff) as usize]
            ^ CRC_TABLES[3][(hi & 0xff) as usize]
            ^ CRC_TABLES[2][((hi >> 8) & 0xff) as usize]
            ^ CRC_TABLES[1][((hi >> 16) & 0xff) as usize]
            ^ CRC_TABLES[0][((hi >> 24) & 0xff) as usize];
    }
    for b in rest {
        c = CRC_TABLES[0][((c ^ *b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_hw(init: u32, data: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm_crc32_u64, _mm_crc32_u8};
    let mut c = init as u64;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        c = _mm_crc32_u64(c, u64::from_le_bytes(*w));
    }
    let mut c = c as u32;
    for b in rest {
        c = _mm_crc32_u8(c, *b);
    }
    c ^ 0xFFFF_FFFF
}

/// ARMv8 CRC extension. Graviton and Apple Silicon both have it; it is
/// optional in the base ISA, so it is still feature-detected.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
unsafe fn crc32c_hw(init: u32, data: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd};
    let mut c = init;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        c = __crc32cd(c, u64::from_le_bytes(*w));
    }
    for b in rest {
        c = __crc32cb(c, *b);
    }
    c ^ 0xFFFF_FFFF
}

/// Resolved once, not per call: 0 unknown, 1 hardware, 2 scalar.
static CRC_IMPL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn crc32(data: &[u8]) -> u32 {
    crc32_from(0xFFFF_FFFF, data)
}

/// The CRC of `data` appended to what `prev` is the CRC of: the state a
/// finished CRC hides behind its final xor, resumed. Zero is the empty
/// input's CRC, so `crc32_resume(0, d)` is `crc32(d)`.
pub fn crc32_resume(prev: u32, data: &[u8]) -> u32 {
    crc32_from(prev ^ 0xFFFF_FFFF, data)
}

/// The CRC of two inputs' concatenation from the CRC of each and the
/// second's length: `crc32_combine(crc32(a), crc32(b), b.len()) ==
/// crc32(a ++ b)`, and `crc32_combine(0, c, n)` is `c`, zero being the
/// empty input's CRC. This is what lets one pass over a byte stream yield
/// both the CRC of a run that crosses chunk boundaries and the CRC of each
/// chunk: a direct segment's commit marker covers a batch of records and
/// its checksum row covers the key section in aligned pieces, and the
/// writer hashed every byte once for each until the pieces' CRCs were
/// combined into the batch's instead.
///
/// zlib's method: shifting a CRC past `len2` zero bytes is a linear map
/// over GF(2), the product of the maps for the powers of two in `len2`,
/// each a 32x32 matrix built once; the shifted first CRC xored with the
/// second is the whole's.
#[inline]
pub fn crc32_combine(crc1: u32, crc2: u32, len2: u64) -> u32 {
    if cfg!(supdb_guided) {
        return GUIDED_SUM as u32;
    }
    if len2 == 0 {
        return crc1;
    }
    // Zero shifted past anything is zero: the first input's CRC is the
    // empty input's at the start of every batch, piece and row a writer
    // chains, where the walk over the length's bits bought nothing.
    if crc1 == 0 {
        return crc2;
    }
    crc32_shift(crc1, len2) ^ crc2
}

/// `crc` shifted past `len` zero bytes: the product of the operators for
/// the powers of two in `len`.
#[inline]
fn crc32_shift(crc: u32, len: u64) -> u32 {
    let shifts = CRC_SHIFTS.get_or_init(crc32c_shift_tables);
    let mut c = crc;
    let mut n = len;
    let mut k = 0usize;
    while n != 0 {
        if n & 1 != 0 {
            c = nibbles_times(&shifts[k], c);
        }
        n >>= 1;
        k += 1;
    }
    c
}

/// The operator for shifting a CRC-32C past `2^k` zero bytes, for every
/// `k` a length can hold, laid out for its lookups (`Nibbles`).
static CRC_SHIFTS: std::sync::OnceLock<Vec<Nibbles>> = std::sync::OnceLock::new();

/// A 32x32 operator over GF(2) as eight tables of sixteen: entry `k` of
/// table `j` is the operator applied to `k << 4j`, the xor of the rows
/// those four bits pick. Applied by one lookup a nibble of the vector,
/// eight whatever the vector holds. A walk over the vector's bits that
/// stopped at its last set bit followed the CRC being shifted, and a
/// writer's CRCs follow its run's seed, which is drawn from the clock: one
/// binary's commits read a few hundred instructions apart from run to run
/// (`AlignedWriter::stream_hash`, `cost`).
type Nibbles = [[u32; 16]; 8];

fn nibbles(mat: &[u32; 32]) -> Nibbles {
    let mut t = [[0u32; 16]; 8];
    for (j, tj) in t.iter_mut().enumerate() {
        for k in 1..16usize {
            tj[k] = tj[k & (k - 1)] ^ mat[4 * j + k.trailing_zeros() as usize];
        }
    }
    t
}

fn nibbles_times(t: &Nibbles, vec: u32) -> u32 {
    let mut sum = 0u32;
    for (j, tj) in t.iter().enumerate() {
        sum ^= tj[((vec >> (4 * j)) & 15) as usize];
    }
    sum
}

/// The matrix times the vector over GF(2), by the vector's set bits: only
/// while the tables are built, over the fixed operators up to a byte's,
/// so its walk is the same in every run.
fn gf2_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while vec != 0 {
        if vec & 1 != 0 {
            sum ^= mat[i];
        }
        vec >>= 1;
        i += 1;
    }
    sum
}

fn gf2_square(mat: &[u32; 32]) -> [u32; 32] {
    let mut sq = [0u32; 32];
    for (n, s) in sq.iter_mut().enumerate() {
        *s = gf2_times(mat, mat[n]);
    }
    sq
}

fn crc32c_shift_tables() -> Vec<Nibbles> {
    // The operator for one zero bit, over the reflected Castagnoli
    // polynomial; squared, the operator for one byte; squared again for
    // each further power of two bytes.
    let mut odd = [0u32; 32];
    odd[0] = 0x82F6_3B78;
    let mut row = 1u32;
    for o in odd.iter_mut().skip(1) {
        *o = row;
        row <<= 1;
    }
    let even = gf2_square(&odd); // two bits
    let mut byte = gf2_square(&even); // four bits
    byte = gf2_square(&byte); // eight bits: one byte
    let mut out = Vec::with_capacity(64);
    let mut m = byte;
    for _ in 0..64 {
        let t = nibbles(&m);
        let mut sq = [0u32; 32];
        for (s, row) in sq.iter_mut().zip(&m) {
            *s = nibbles_times(&t, *row);
        }
        out.push(t);
        m = sq;
    }
    out
}

/// Every checksum of the engine, in the build the `guided` group of
/// scripts/check.sh makes (`supdb_guided`) and in no other: a changed file
/// reaches the parser behind its checksum there.
pub(crate) const GUIDED_SUM: u64 = 0x5afe_c0de_5afe_c0de;

fn crc32_from(init: u32, data: &[u8]) -> u32 {
    if cfg!(supdb_guided) {
        return GUIDED_SUM as u32;
    }
    #[allow(unused_imports)]
    use std::sync::atomic::Ordering;
    #[cfg(target_arch = "aarch64")]
    {
        let mut which = CRC_IMPL.load(Ordering::Relaxed);
        if which == 0 {
            which = if std::arch::is_aarch64_feature_detected!("crc") {
                1
            } else {
                2
            };
            CRC_IMPL.store(which, Ordering::Relaxed);
        }
        if which == 1 {
            // SAFETY: only reached once the CPU has advertised the CRC extension.
            return unsafe { crc32c_hw(init, data) };
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut which = CRC_IMPL.load(Ordering::Relaxed);
        if which == 0 {
            which = if std::arch::is_x86_feature_detected!("sse4.2") {
                1
            } else {
                2
            };
            CRC_IMPL.store(which, Ordering::Relaxed);
        }
        if which == 1 {
            // SAFETY: only reached once the CPU has advertised SSE4.2.
            return unsafe { crc32c_hw(init, data) };
        }
    }
    crc32c_scalar(init, data)
}

/// The CRC-32C of each of four inputs, as `crc32` answers it for each: on
/// the hardware path the four are hashed a word of each a round, four
/// instructions that depend on none of the others, where one input's are
/// one chain, each word waiting on the last for the instruction's latency
/// -- three cycles on x86-64, a word of eight bytes, where the core issues
/// one a cycle. The open's verification of a key section hashes its pieces
/// four at a time (`flatindex::verify_pieces_with`).
pub fn crc32_x4(data: [&[u8]; 4]) -> [u32; 4] {
    if cfg!(supdb_guided) {
        return [GUIDED_SUM as u32; 4];
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    {
        use std::sync::atomic::Ordering;
        // The CPU asked once, as `crc32_from` asks it, by a CRC of nothing.
        if CRC_IMPL.load(Ordering::Relaxed) == 0 {
            crc32(&[]);
        }
        if CRC_IMPL.load(Ordering::Relaxed) == 1 {
            // SAFETY: the dispatch is 1 only once the CPU has advertised
            // the instruction.
            return unsafe { crc32c_hw_x4(data) };
        }
    }
    data.map(crc32)
}

/// `prev` with every byte of `data` taken into it, its quarters hashed four at
/// once (`crc32_x4`): for a sum held in memory by the process that took it,
/// since no file keeps one.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn sum_in_quarters(prev: u32, data: &[u8]) -> u32 {
    let (front, back) = data.split_at(data.len() / 2);
    let (a, b) = front.split_at(front.len() / 2);
    let (c, d) = back.split_at(back.len() / 2);
    crc32_x4([a, b, c, d])
        .iter()
        .fold(prev, |sum, q| crc32_resume(sum, &q.to_le_bytes()))
}

/// `crc32_x4` on the instruction: the words the four inputs have in common
/// hashed a word of each a round, and what each has past the shortest
/// hashed on alone, from where its chain stood.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_hw_x4(data: [&[u8]; 4]) -> [u32; 4] {
    use core::arch::x86_64::_mm_crc32_u64;
    let words = data.map(|d| d.as_chunks::<8>().0);
    let n = words.iter().map(|w| w.len()).min().unwrap_or(0);
    let mut c = [u64::from(u32::MAX); 4];
    for i in 0..n {
        c[0] = _mm_crc32_u64(c[0], u64::from_le_bytes(words[0][i]));
        c[1] = _mm_crc32_u64(c[1], u64::from_le_bytes(words[1][i]));
        c[2] = _mm_crc32_u64(c[2], u64::from_le_bytes(words[2][i]));
        c[3] = _mm_crc32_u64(c[3], u64::from_le_bytes(words[3][i]));
    }
    std::array::from_fn(|j| {
        // SAFETY: this function is entered only where the CPU has the
        // instruction, which is all `crc32c_hw` asks.
        unsafe { crc32c_hw(c[j] as u32, &data[j][n * 8..]) }
    })
}

/// `crc32_x4` on the ARM CRC extension, as on x86-64.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
unsafe fn crc32c_hw_x4(data: [&[u8]; 4]) -> [u32; 4] {
    use core::arch::aarch64::__crc32cd;
    let words = data.map(|d| d.as_chunks::<8>().0);
    let n = words.iter().map(|w| w.len()).min().unwrap_or(0);
    let mut c = [u32::MAX; 4];
    for i in 0..n {
        c[0] = __crc32cd(c[0], u64::from_le_bytes(words[0][i]));
        c[1] = __crc32cd(c[1], u64::from_le_bytes(words[1][i]));
        c[2] = __crc32cd(c[2], u64::from_le_bytes(words[2][i]));
        c[3] = __crc32cd(c[3], u64::from_le_bytes(words[3][i]));
    }
    std::array::from_fn(|j| {
        // SAFETY: this function is entered only where the CPU has the
        // instruction, which is all `crc32c_hw` asks.
        unsafe { crc32c_hw(c[j], &data[j][n * 8..]) }
    })
}

/// Where a block lives and how big it is in each form.
#[derive(Clone, Copy, Debug)]
pub struct BlockLoc {
    pub off: u64,
    pub stored: u32,
    pub uncompressed: u32,
    /// Equal to `stored` in every segment written, and ignored by readers.
    pub cap: u32,
    /// Payload is compressed in fixed-size chunks with a directory, so a
    /// point read decompresses one chunk instead of the whole block.
    pub chunked: bool,
    /// CRC-32 over the block's stored bytes.
    ///
    /// Chunked blocks carry per-chunk checksums in their directory, so a point
    /// read verifies only what it decodes. This covers everything else: a
    /// block stored verbatim because compression did not pay, and a block
    /// small enough to be compressed as a single stream. Without it those two
    /// paths were the residue that survived chunk checksums -- 7.5% of damage
    /// to live payload still read back silently.
    pub crc: u32,
    /// Per-chunk checksums for this block are stored in the block table.
    ///
    /// When set, a read verifies only the chunks its extent touches instead of
    /// the whole block. The writer chunks the *compressed* path for exactly
    /// this reason -- decompressing 64KiB to reach 960 bytes was 68x read
    /// amplification -- and the same argument was never made about the
    /// checksum, which hashed 64KiB to hand back 100 bytes.
    pub chunk_crc: bool,
}

impl BlockLoc {
    /// Stored verbatim because compressing it did not pay.
    pub fn is_plain(&self) -> bool {
        self.stored == self.uncompressed
    }
}

/// Accumulates sealed extents until the block is full.
pub struct BlockBuilder {
    buf: Vec<u8>,
    cap: usize,
}

impl BlockBuilder {
    pub fn new(cap: usize) -> Self {
        BlockBuilder {
            buf: Vec::with_capacity(cap.min(1 << 16)),
            cap,
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// True when adding `n` more bytes would overflow the target size. An
    /// extent larger than a whole block is allowed to make its own oversized
    /// block rather than being split, which keeps a key's run contiguous.
    pub fn would_overflow(&self, n: usize) -> bool {
        !self.buf.is_empty() && self.buf.len() + n > self.cap
    }

    pub fn push(&mut self, extent: &[u8]) -> u32 {
        let off = self.buf.len() as u32;
        self.buf.extend_from_slice(extent);
        off
    }

    /// The block, and room for the next one of its length: never for the
    /// whole target, which a caller may set to gigabytes.
    pub fn take(&mut self) -> Vec<u8> {
        let next = Vec::with_capacity(self.buf.len().min(self.cap).min(1 << 20));
        std::mem::replace(&mut self.buf, next)
    }
}

pub fn compress(src: &[u8]) -> Option<Vec<u8>> {
    let out = lz4_flex::compress(src);
    if out.len() < src.len() {
        Some(out)
    } else {
        None
    }
}

/// Decompress into a caller-owned buffer, allocating nothing. A stream
/// that decodes to another length than `uncompressed` is refused: the
/// length is the block table's, which a table written by an earlier build
/// has under no checksum, and a stream
/// that ends short of it leaves the rest of the buffer as it was.
pub fn decompress_into(src: &[u8], dst: &mut Vec<u8>, uncompressed: usize) -> crate::Result<()> {
    if dst.len() < uncompressed {
        dst.resize(uncompressed, 0);
    }
    let invalid =
        |e: String| crate::Error::from(std::io::Error::new(std::io::ErrorKind::InvalidData, e));
    match lz4_flex::block::decompress_into(src, &mut dst[..uncompressed]) {
        Ok(n) if n == uncompressed => Ok(()),
        Ok(n) => Err(invalid(format!(
            "a block decodes to {n} bytes and its table says {uncompressed}"
        ))),
        Err(e) => Err(invalid(e.to_string())),
    }
}

/// A block compressed in independently-decodable chunks.
///
/// Compressing a 47 KB run as one unit means reading a single record out of it
/// costs a full decompression -- which is what turned a 308k/s point lookup
/// into 46k/s after merging. Chunking keeps the compression window large
/// enough to be worth having while making any byte range reachable by
/// decompressing only the chunks that cover it.
///
/// Layout: [u32 chunk_size][u32 n][u32 start_0 .. start_n][u32 crc_0 .. crc_{n-1}]
/// then the chunks. `start_i` is relative to the start of the payload;
/// `start_n` is the end. `crc_i` covers the *stored* bytes of chunk `i`, so a
/// point read verifies only the chunk it decodes rather than the whole block --
/// which is the whole reason the chunking exists.
///
/// The chunk size is the read-amplification dial. A wide key holds under a
/// kilobyte, so a 4 KiB chunk inflates 4 KiB to hand back 960 bytes. Smaller
/// chunks decompress less per read and compress slightly worse.
///
/// It is part of the format: what a file whose flags name no other size is
/// cut at (`format::chunk_of`), and what a verbatim block's checksum row is
/// cut at in every file. A file of another size names it by
/// `format::chunk_flags`.
pub const CHUNK: usize = 4096;

/// The most an LZ4 block decodes to, per stored byte. A sequence of
/// token, two offset bytes and `k` length bytes of 255 yields at most
/// `255 * k + 18` bytes and a run of literals one a byte, so no stored
/// bytes decode to more than 255 times their length; a chunked block's
/// directory and its verbatim chunks decode to less. A block whose table
/// entry claims more is damaged, and is refused before the claim sizes a
/// buffer.
pub const LZ4_MAX_RATIO: usize = 255;

/// How many chunk checksums a block may carry beside it.
///
/// Sixteen covers a 64KiB block at `CHUNK` bytes each, which is every packed
/// block. A block of one oversized extent can exceed it and falls back to the
/// whole-block checksum -- correctly, because it holds a single key's extent,
/// so verifying all of it *is* verifying what was read.
pub const MAX_CHUNK_CRCS: usize = 16;

/// Per-chunk checksums for a block stored verbatim.
///
/// These live beside the block in the block table rather than inside it. A
/// chunked block carries its checksums in its own directory, which it can do
/// because it is decoded before it is used; a plain block is sliced straight
/// out of the mapping and must stay byte-for-byte what the reader expects, so
/// anything extra has to live elsewhere.
///
/// `None` when the block needs more chunks than there is room for.
pub fn chunk_crcs(bytes: &[u8]) -> Option<[u32; MAX_CHUNK_CRCS]> {
    let n = bytes.len().div_ceil(CHUNK);
    if n == 0 || n > MAX_CHUNK_CRCS {
        return None;
    }
    let mut out = [0u32; MAX_CHUNK_CRCS];
    for (i, c) in bytes.chunks(CHUNK).enumerate() {
        out[i] = crc32(c);
    }
    Some(out)
}

/// A block compressed in chunks of `chunk` bytes, with each chunk's
/// checksum in its directory, or zero there when `sums` is false. Whether a
/// file's blocks carry checksums is its writer's (`SegmentOptions::checksums`)
/// and is recorded in the file (`format::SB_NO_BLOCK_SUMS`), so the switch
/// is an argument here and never a process's: one store's choice reaches no
/// other store's blocks.
pub fn write_chunked_sz(src: &[u8], chunk: usize, sums: bool) -> Vec<u8> {
    let n = src.len().div_ceil(chunk);
    let header = chunk_header_len(n);
    let mut out = Vec::with_capacity(header + src.len());
    out.extend_from_slice(&(chunk as u32).to_le_bytes());
    out.extend_from_slice(&(n as u32).to_le_bytes());
    out.resize(header, 0);
    let mut starts = Vec::with_capacity(n + 1);
    let mut crcs = Vec::with_capacity(n);
    for i in 0..n {
        starts.push((out.len() - header) as u32);
        let lo = i * chunk;
        let hi = ((i + 1) * chunk).min(src.len());
        let raw = &src[lo..hi];
        let before = out.len();
        match compress(raw) {
            Some(c) => out.extend_from_slice(&c),
            // a chunk that will not compress is stored verbatim; the stored
            // length tells the reader which it is
            None => out.extend_from_slice(raw),
        }
        crcs.push(if sums { crc32(&out[before..]) } else { 0 });
    }
    starts.push((out.len() - header) as u32);
    for (i, st) in starts.iter().enumerate() {
        out[8 + 4 * i..12 + 4 * i].copy_from_slice(&st.to_le_bytes());
    }
    let crc_base = 8 + 4 * (n + 1);
    for (i, c) in crcs.iter().enumerate() {
        out[crc_base + 4 * i..crc_base + 4 * i + 4].copy_from_slice(&c.to_le_bytes());
    }
    out
}

/// Directory size for `n` chunks: sizes, n+1 starts, and n checksums.
#[inline]
pub fn chunk_header_len(n: usize) -> usize {
    8 + 4 * (n + 1) + 4 * n
}

/// Decode the chunks of a chunked block that `a..b` of its uncompressed
/// bytes lie in into `dst`, end to end from its start, and answer the span
/// decoded: from the first of those chunks' start to the last one's end.
/// Nothing else of `dst` is written.
///
/// The directory is held to the file and to the block before any of it is
/// believed: `chunk` is the chunk size the file's superblock names. Its
/// chunk checksums cover each chunk's stored bytes and nothing of the
/// directory, so what the directory says is checked against what it has to
/// agree with: the count of chunks is the block's length over the chunk
/// size, every chunk asked for is one the directory has, and a chunk
/// decodes to exactly its length. A count that fell short of the chunks
/// asked for was once clamped to, and the read answered with whatever the
/// buffer held where nothing had been decoded.
pub fn read_chunked_range(
    blk: &[u8],
    chunk: usize,
    uncompressed: usize,
    a: usize,
    b: usize,
    dst: &mut [u8],
    verify: bool,
) -> crate::Result<(usize, usize)> {
    // Damaged bytes may be no chunk directory at all: read defensively and
    // reported, no length of theirs trusted.
    let bad = |what: &str| {
        crate::Error::from(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("not a valid chunked block ({what})"),
        ))
    };
    if blk.len() < 8 {
        return Err(bad("truncated header"));
    }
    let cs = u32::from_le_bytes(blk[0..4].try_into().unwrap()) as usize;
    let n = u32::from_le_bytes(blk[4..8].try_into().unwrap()) as usize;
    if cs == 0 || n == 0 || n > (1 << 20) {
        return Err(bad("implausible chunk directory"));
    }
    // The size is the file's, which its superblock says under a checksum
    // (`format::SB_CHUNK_SHIFT`): whether a chunk is stored as it is or
    // compressed is read off its place's length below, which follows this
    // word, and nothing else covers the word.
    if cs != chunk {
        return Err(bad("the block's chunk size is not its file's"));
    }
    let header = chunk_header_len(n);
    if blk.len() < header {
        return Err(bad("directory extends past the block"));
    }
    // The chunks are the block's bytes cut at the chunk size, so their
    // count is decided by the two; with it every chunk `a..b` lies in is
    // one the directory has, and `i * cs` below is inside the block.
    if n != uncompressed.div_ceil(cs) {
        return Err(bad("the chunk count is not the block's length in chunks"));
    }
    let first = a / cs;
    let last = (b.saturating_sub(1)) / cs;
    // Where chunk `i` ends: the last one's end may be past what a 32-bit host
    // counts.
    let past = |i: usize| {
        (i + 1)
            .checked_mul(cs)
            .map_or(uncompressed, |p| p.min(uncompressed))
    };
    let end = past(last);
    if a > b || b > uncompressed || end.saturating_sub(first * cs) > dst.len() {
        return Err(bad("a range outside the block"));
    }
    let start = |i: usize| -> usize {
        u32::from_le_bytes(blk[8 + 4 * i..12 + 4 * i].try_into().unwrap()) as usize
    };
    let crc_base = 8 + 4 * (n + 1);
    let stored_crc = |i: usize| {
        u32::from_le_bytes(
            blk[crc_base + 4 * i..crc_base + 4 * i + 4]
                .try_into()
                .unwrap(),
        )
    };
    for i in first..=last {
        let (s0, s1) = (start(i), start(i + 1));
        // The end checked without a wrap: a start is any 32 bits, and on a
        // target of 32-bit words `header + s1` is a sum that can pass its
        // own end.
        let raw = match header.checked_add(s1) {
            Some(end) if s0 <= s1 && end <= blk.len() => &blk[header + s0..end],
            _ => return Err(bad("chunk offsets out of range")),
        };
        // Verify before decoding. LZ4 decodes many corrupted inputs into
        // plausible bytes, so a successful decompression is not evidence that
        // the bytes are the ones that were written.
        if verify && crc32(raw) != stored_crc(i) {
            return Err(bad("chunk checksum mismatch"));
        }
        let lo = (i - first) * cs;
        let hi = past(i) - first * cs;
        if raw.len() == hi - lo {
            dst[lo..hi].copy_from_slice(raw);
        } else {
            // A chunk that decodes short of its length leaves the rest of
            // its place as it was, with no error from the decoder.
            let got = lz4_flex::block::decompress_into(raw, &mut dst[lo..hi])
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            if got != hi - lo {
                return Err(bad("a chunk decodes to another length than its place"));
            }
        }
    }
    Ok((first * cs, end))
}

#[cfg(test)]
mod checksum_tests {
    use super::*;

    /// A builder's room is what its blocks take and not the target it cuts
    /// them at, which a caller may set to gigabytes.
    #[test]
    fn a_builder_reserves_what_its_blocks_take() {
        let mut b = BlockBuilder::new(u32::MAX as usize);
        for len in [10usize, 3 << 20, 100_000, 0] {
            assert!(b.buf.capacity() <= 1 << 20, "{}", b.buf.capacity());
            b.push(&vec![7; len]);
            assert_eq!(b.take().len(), len);
        }
        assert!(BlockBuilder::new(4096).buf.capacity() < 8192);
    }

    /// Four inputs hashed together answer what each answers alone, on the
    /// path the CPU takes and on the tables, for every mix of lengths: equal
    /// and unequal, empty, short of a word, and a word's remainder past the
    /// shortest.
    #[test]
    fn four_crcs_at_once_are_each_ones_crc() {
        let data: Vec<u8> = (0..70_000u32).map(|i| (i * 131 + i / 13) as u8).collect();
        let lens = [0usize, 1, 7, 8, 9, 255, 16_384, 16_389, 40_001];
        for (i, &a) in lens.iter().enumerate() {
            for (j, &b) in lens.iter().enumerate() {
                let c = lens[(i + j) % lens.len()];
                let d = lens[(i * 3 + j) % lens.len()];
                let ins = [
                    &data[..a],
                    &data[3..3 + b],
                    &data[11..11 + c],
                    &data[29..29 + d],
                ];
                let want = ins.map(crc32);
                assert_eq!(crc32_x4(ins), want, "lengths {a} {b} {c} {d}");
                assert_eq!(
                    ins.map(|x| crc32c_scalar(u32::MAX, x)),
                    want,
                    "the tables, lengths {a} {b} {c} {d}"
                );
            }
        }
    }

    #[test]
    fn a_combined_crc_is_the_concatenation_s_crc() {
        let data: Vec<u8> = (0..70_000u32).map(|i| (i * 31 + i / 7) as u8).collect();
        for &split in &[
            0usize, 1, 7, 255, 256, 4096, 16_383, 16_384, 16_385, 40_000, 69_999, 70_000,
        ] {
            let (a, b) = data.split_at(split);
            assert_eq!(
                crc32_combine(crc32(a), crc32(b), b.len() as u64),
                crc32(&data),
                "split at {split}"
            );
            assert_eq!(crc32_combine(0, crc32(b), b.len() as u64), crc32(b));
            assert_eq!(crc32_resume(crc32(a), b), crc32(&data));
        }
        // Three pieces folded in turn, as a row's pieces into a batch's marker.
        let (x, rest) = data.split_at(10_000);
        let (y, z) = rest.split_at(16_384);
        let c = crc32_combine(
            crc32_combine(crc32(x), crc32(y), y.len() as u64),
            crc32(z),
            z.len() as u64,
        );
        assert_eq!(c, crc32(&data));
    }

    /// A first input whose CRC is zero is combined without the shift:
    /// zero shifted past any length is zero, so the answer is the second
    /// CRC. Held to the shift itself over lengths of many set bits, and
    /// to a first input that is not empty and hashes to zero, where the
    /// answer is still the concatenation's CRC.
    #[test]
    fn a_zero_first_crc_combines_to_the_second() {
        use super::{crc32, crc32_combine, crc32_resume, crc32_shift};
        for &n in &[
            1u64,
            3,
            0xff,
            0x5555,
            0xffff,
            0x00ff_ffff,
            0xdead_beef,
            u64::MAX,
        ] {
            assert_eq!(crc32_shift(0, n), 0, "zero shifted past {n:#x}");
            for &c in &[1u32, 0x8000_0000, 0xdead_beef, u32::MAX] {
                assert_eq!(crc32_combine(0, c, n), crc32_shift(0, n) ^ c);
                assert_ne!(crc32_shift(c, n), 0, "the shift is invertible");
                assert_eq!(crc32_combine(c, 0, n), crc32_shift(c, n));
            }
        }
        // Four bytes whose CRC is zero. Over four bytes the CRC is linear
        // in them but for two constants: `!l(x ^ !0)`, with `l` the map
        // read off below a column a bit. Solved for `l(y) == !0` by
        // elimination, the bytes are `y ^ !0`.
        let l = |x: u32| crc32_resume(u32::MAX, &x.to_le_bytes()) ^ u32::MAX;
        assert_eq!(l(0), 0);
        let mut rows: Vec<(u32, u32)> = (0..32).map(|i| (l(1 << i), 1u32 << i)).collect();
        let (mut want, mut y) = (u32::MAX, 0u32);
        for bit in (0..32).rev() {
            let at = (0..rows.len())
                .find(|&i| rows[i].0 >> bit & 1 == 1)
                .expect("the map is invertible");
            let (v, from) = rows.swap_remove(at);
            for r in rows.iter_mut().filter(|r| r.0 >> bit & 1 == 1) {
                *r = (r.0 ^ v, r.1 ^ from);
            }
            if want >> bit & 1 == 1 {
                want ^= v;
                y ^= from;
            }
        }
        assert_eq!(want, 0);
        let a = (y ^ u32::MAX).to_le_bytes();
        assert_eq!(crc32(&a), 0, "four bytes that hash to zero");
        let b: Vec<u8> = (0..5_000u32).map(|i| (i * 7 + 3) as u8).collect();
        let whole = [&a[..], &b[..]].concat();
        assert_ne!(crc32(&whole), 0);
        assert_eq!(
            crc32_combine(crc32(&a), crc32(&b), b.len() as u64),
            crc32(&whole)
        );
        assert_eq!(crc32_resume(crc32(&a), &b), crc32(&whole));
    }

    #[test]
    fn a_resumed_crc_is_the_whole_input_s_crc() {
        use super::{crc32, crc32_resume};
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 + i / 13) as u8).collect();
        for cut in [0usize, 1, 7, 8, 9, 500, 999, 1000] {
            let (a, b) = data.split_at(cut);
            assert_eq!(crc32_resume(crc32(a), b), crc32(&data), "cut at {cut}");
        }
        assert_eq!(crc32_resume(0, &data), crc32(&data));
        assert_ne!(
            crc32_resume(crc32(&data[..500]), &data[499..]),
            crc32(&data)
        );
    }

    fn payload() -> Vec<u8> {
        // Compressible enough that chunks actually shrink, varied enough that
        // they are not all identical.
        (0..8192u32).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn round_trip_is_lossless() {
        let src = payload();
        let blk = write_chunked_sz(&src, 1024, true);
        let mut out = vec![0u8; src.len()];
        read_chunked_range(&blk, 1024, src.len(), 0, src.len(), &mut out, true).unwrap();
        assert_eq!(out, src);
    }

    /// The point of the checksum: a flipped bit in a stored chunk is caught
    /// rather than decoded into plausible bytes.
    #[test]
    fn a_flipped_bit_in_a_chunk_is_detected() {
        let src = payload();
        let blk = write_chunked_sz(&src, 1024, true);
        let header = {
            let n = u32::from_le_bytes(blk[4..8].try_into().unwrap()) as usize;
            chunk_header_len(n)
        };
        let mut caught = 0;
        let mut missed = 0;
        for off in header..blk.len() {
            let mut damaged = blk.clone();
            damaged[off] ^= 0x01;
            let mut out = vec![0u8; src.len()];
            match read_chunked_range(&damaged, 1024, src.len(), 0, src.len(), &mut out, true) {
                Err(_) => caught += 1,
                Ok(_) => {
                    if out == src {
                        caught += 1; // byte was padding; output still correct
                    } else {
                        missed += 1;
                    }
                }
            }
        }
        assert_eq!(
            missed, 0,
            "{missed} corruptions produced wrong data silently"
        );
        assert!(caught > 0);
    }

    /// A damaged directory fails the decode or leaves it right, for a range
    /// of one chunk, of several and of the whole block: each byte of the
    /// directory, each to three other values, and the count to every count
    /// from none to past its own. A decode that answers has written the
    /// range asked for, and the bytes are the block's.
    #[test]
    fn a_damaged_chunk_directory_fails_the_decode_or_leaves_it_right() {
        let src = payload();
        let blk = write_chunked_sz(&src, 1024, true);
        let n = u32::from_le_bytes(blk[4..8].try_into().unwrap());
        assert_eq!(n, 8);
        let header = chunk_header_len(n as usize);
        let mut all: Vec<Vec<u8>> = Vec::new();
        for off in 0..header {
            for flip in [0x01u8, 0x80, 0xff] {
                let mut damaged = blk.clone();
                damaged[off] ^= flip;
                all.push(damaged);
            }
        }
        for count in (0..n + 3).filter(|&c| c != n) {
            let mut damaged = blk.clone();
            damaged[4..8].copy_from_slice(&count.to_le_bytes());
            // A count that is not the block's is refused with no checksum
            // asked, a larger one as a smaller.
            let mut out = vec![0u8; src.len()];
            assert!(
                read_chunked_range(&damaged, 1024, src.len(), 0, 1, &mut out, false).is_err(),
                "a count of {count} for {n} chunks"
            );
            all.push(damaged);
        }
        let ranges = [
            (0, src.len()),
            (0, 1),
            (1024, 2048),
            (3000, 3001),
            (5000, 8192),
            (8191, 8192),
        ];
        let (mut refused, mut right) = (0, 0);
        for damaged in &all {
            for (a, b) in ranges {
                // What a reused buffer holds before a decode: not the block.
                let mut out = vec![0xa5u8; src.len()];
                match read_chunked_range(damaged, 1024, src.len(), a, b, &mut out, true) {
                    Err(_) => refused += 1,
                    Ok((lo, hi)) => {
                        assert!(lo <= a && b <= hi, "{a}..{b} answered as {lo}..{hi}");
                        assert!(
                            out[..hi - lo] == src[lo..hi],
                            "{a}..{b} decoded wrongly with Ok"
                        );
                        right += 1;
                    }
                }
            }
        }
        assert!(
            refused > all.len() && right > 0,
            "{refused} refused, {right} right"
        );
    }

    /// Every word of a chunk directory, moved to every value that could
    /// pass for one, fails the decode or leaves it right, for each chunk
    /// read alone, the block whole and its last bytes: over a block whose
    /// chunks all compress, one with chunks stored as they are, and one of
    /// two chunks.
    ///
    /// The size word: every value from one to past the block's length,
    /// those that keep the count of chunks among them, each refused for
    /// not being the file's. The control beside it is the reader this
    /// replaces, which took the size from the word: told the damaged size
    /// as the file's, it answers other bytes with `Ok` for at least one
    /// value in the block of two chunks, where a size that keeps the count
    /// and makes the compressed last chunk's place as long as its stored
    /// bytes has those bytes handed out. The count: every value from none
    /// to past its own. Each start: every value from nothing to past the
    /// stored bytes' end, and the word's ends. Each checksum: each of its
    /// bits.
    #[test]
    fn every_word_of_a_chunk_directory_moved_fails_the_decode_or_leaves_it_right() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect()
        };
        // Chunks that compress, then two that do not, then one that does.
        let mut mixed = payload()[..3072].to_vec();
        mixed.extend(noise(2048));
        mixed.extend(&payload()[..700]);
        let mut through_the_word = 0usize;
        for (src, chunk) in [
            (payload(), 1024usize),
            (mixed, 1024),
            (payload()[..5000].to_vec(), 4096),
        ] {
            let blk = write_chunked_sz(&src, chunk, true);
            let n = u32::from_le_bytes(blk[4..8].try_into().unwrap()) as usize;
            let header = chunk_header_len(n);
            let stored = blk.len() - header;
            let mut ranges: Vec<(usize, usize)> = (0..n)
                .map(|i| (i * chunk, ((i + 1) * chunk).min(src.len())))
                .collect();
            ranges.push((0, src.len()));
            ranges.push((src.len() - 10, src.len()));
            // Whether every range is refused or right, read as a file at
            // `file` bytes a chunk: how many were refused, or none where
            // one answered other bytes.
            let held = |damaged: &[u8], file: usize| -> Option<usize> {
                let mut refused = 0;
                for &(a, b) in &ranges {
                    let mut out = vec![0xa5u8; src.len()];
                    match read_chunked_range(damaged, file, src.len(), a, b, &mut out, true) {
                        Err(_) => refused += 1,
                        Ok((lo, hi)) if lo <= a && b <= hi && out[..hi - lo] == src[lo..hi] => {}
                        Ok(_) => return None,
                    }
                }
                Some(refused)
            };
            let word = |at: usize, v: u32| {
                let mut damaged = blk.clone();
                damaged[at..at + 4].copy_from_slice(&v.to_le_bytes());
                damaged
            };
            assert_eq!(held(&blk, chunk), Some(0), "the block as written");
            let mut kept_count = 0;
            for size in (1..=src.len() + 2).filter(|&s| s != chunk) {
                let damaged = word(0, size as u32);
                kept_count += usize::from(src.len().div_ceil(size) == n);
                assert_eq!(
                    held(&damaged, chunk),
                    Some(ranges.len()),
                    "a size word of {size} in a file of {chunk}"
                );
                let e = read_chunked_range(&damaged, chunk, src.len(), 0, 1, &mut [0; 8192], true)
                    .expect_err("refused");
                assert!(
                    e.to_string()
                        .contains("the block's chunk size is not its file's"),
                    "{e}"
                );
                through_the_word += usize::from(held(&damaged, size).is_none());
            }
            assert!(kept_count > 0, "no other size keeps {n} chunks");
            for count in (0..n as u32 + 4).filter(|&c| c as usize != n) {
                assert_eq!(
                    held(&word(4, count), chunk),
                    Some(ranges.len()),
                    "a count of {count}"
                );
            }
            for i in 0..=n {
                let values = (0..=stored as u32 + 2).chain([u32::MAX, u32::MAX - 1, 1 << 31]);
                for v in values {
                    assert!(
                        held(&word(8 + 4 * i, v), chunk).is_some(),
                        "start {i} of {n} moved to {v}"
                    );
                }
            }
            for i in 0..n {
                let at = 8 + 4 * (n + 1) + 4 * i;
                let was = u32::from_le_bytes(blk[at..at + 4].try_into().unwrap());
                for bit in 0..32 {
                    assert!(
                        held(&word(at, was ^ (1 << bit)), chunk).is_some_and(|refused| refused > 0),
                        "bit {bit} of checksum {i}"
                    );
                }
            }
        }
        assert!(
            through_the_word > 0,
            "the control: no size word, believed, answered other bytes"
        );
    }

    /// A block whose author wrote its checksums too is decoded or refused,
    /// and never panics: every chunk's stored bytes damaged and summed
    /// again, whole blocks damaged the same, and nothing written past the
    /// length a table names.
    #[test]
    fn a_forged_block_is_refused_or_decodes_to_its_length() {
        let src = payload();
        let mut x = 0x5EED_u64;
        let mut below = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let (mut refused, mut decoded) = (0, 0);
        for chunk in [1024usize, 4096] {
            let blk = write_chunked_sz(&src, chunk, true);
            let n = src.len().div_ceil(chunk);
            let header = chunk_header_len(n);
            let start = |i: usize| {
                header + u32::from_le_bytes(blk[8 + 4 * i..][..4].try_into().unwrap()) as usize
            };
            for _ in 0..4_000 {
                let i = below(n);
                let (lo, hi) = (start(i), start(i + 1));
                let mut b = blk.clone();
                for _ in 0..1 + below(4) {
                    b[lo + below(hi - lo)] = [0, 0xF0, 0x0F, 0xFF, below(256) as u8][below(5)];
                }
                let sum = crc32(&b[lo..hi]).to_le_bytes();
                b[8 + 4 * (n + 1) + 4 * i..][..4].copy_from_slice(&sum);
                let mut dst = vec![0xA5u8; src.len()];
                let (a, z) = (i * chunk, ((i + 1) * chunk).min(src.len()));
                match read_chunked_range(&b, chunk, src.len(), a, z, &mut dst, true) {
                    Ok(span) => {
                        assert_eq!(span, (a, z));
                        decoded += 1;
                    }
                    Err(_) => refused += 1,
                }
                assert!(
                    dst[z - a..].iter().all(|&c| c == 0xA5),
                    "written past chunk {i}"
                );
            }
        }
        let whole = compress(&src).expect("the payload compresses");
        for _ in 0..4_000 {
            let mut b = whole.clone();
            for _ in 0..1 + below(4) {
                b[below(whole.len())] = [0, 0xF0, 0x0F, 0xFF, below(256) as u8][below(5)];
            }
            let mut dst = vec![0xA5u8; src.len() + 64];
            match decompress_into(&b, &mut dst, src.len()) {
                Ok(()) => decoded += 1,
                Err(_) => refused += 1,
            }
            assert!(dst[src.len()..].iter().all(|&c| c == 0xA5));
        }
        assert!(
            refused > 1_000 && decoded > 1_000,
            "{refused} refused and {decoded} decoded: both arms are run"
        );
    }

    /// A decode answers the span it decoded, at the block's own chunk size,
    /// and writes nothing else of the buffer: what a reader that keeps the
    /// buffer says the buffer holds.
    #[test]
    fn a_decode_answers_the_span_it_decoded_and_writes_no_more() {
        let src = payload();
        for chunk in [512usize, 1024, 4096, 5000, 8192, 10_000] {
            let blk = write_chunked_sz(&src, chunk, true);
            for (a, b) in [
                (0, 1),
                (1500, 1501),
                (1500, 2600),
                (4096, 4096),
                (8000, 8192),
                (0, 8192),
            ] {
                let mut out = vec![0xa5u8; src.len()];
                let (lo, hi) =
                    read_chunked_range(&blk, chunk, src.len(), a, b, &mut out, true).unwrap();
                assert_eq!(lo, a / chunk * chunk, "chunks of {chunk}, {a}..{b}");
                let last = b.saturating_sub(1) / chunk;
                assert_eq!(
                    hi,
                    ((last + 1) * chunk).min(src.len()),
                    "chunks of {chunk}, {a}..{b}"
                );
                assert!(out[..hi - lo] == src[lo..hi]);
                assert!(out[hi - lo..].iter().all(|&x| x == 0xa5));
                let mut short = vec![0u8; (hi - lo).saturating_sub(1)];
                let short = read_chunked_range(&blk, chunk, src.len(), a, b, &mut short, true);
                assert_eq!(short.is_err(), hi > lo, "a buffer a byte short");
            }
            let mut out = vec![0u8; src.len()];
            assert!(
                read_chunked_range(&blk, chunk, src.len(), 8000, 8193, &mut out, true).is_err()
            );
            assert!(
                read_chunked_range(&blk, chunk, src.len() + 1, 8191, 8192, &mut out, true).is_err()
            );
        }
    }

    /// Two implementations of one function silently diverging is exactly the
    /// hazard this arrangement creates, so it is tested directly.
    #[test]
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn hardware_and_scalar_crc_agree() {
        #[cfg(target_arch = "x86_64")]
        if !std::arch::is_x86_feature_detected!("sse4.2") {
            return;
        }
        #[cfg(target_arch = "aarch64")]
        if !std::arch::is_aarch64_feature_detected!("crc") {
            return;
        }
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        for len in [0usize, 1, 3, 7, 8, 9, 15, 16, 31, 64, 255, 4096, 9001] {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed & 0xff) as u8
                })
                .collect();
            let hw = unsafe { crc32c_hw(0xFFFF_FFFF, &data) };
            assert_eq!(
                hw,
                crc32c_scalar(0xFFFF_FFFF, &data),
                "diverged at len {len}"
            );
            assert_eq!(
                hw,
                crc32(&data),
                "dispatch picked the wrong one at len {len}"
            );
        }
    }

    #[test]
    fn crc_detects_single_bit_changes() {
        let a = b"the quick brown fox";
        let mut b = *a;
        b[3] ^= 1;
        assert_ne!(crc32(a), crc32(&b));
        assert_eq!(crc32(a), crc32(a));
    }
}
