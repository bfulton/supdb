//! The ordered index: eight bytes a key, so a scan's seek stops walking
//! records.
//!
//! A segment's key section is a hash table with the records in key order
//! behind a directory, and the ordered seek a scan starts with binary
//! searches those records. Measured, that is the whole of the scan deficit:
//! the seek costs about twenty dependent cache misses because every probe
//! lands on a record carrying its key, its extents and -- with inline runs
//! -- its values, so the search strides through 140 bytes to compare
//! sixteen. Its own bytes are what fix that, and not a denser fence: a
//! binary search costs log2(nkeys) probes however the levels are cut, and a
//! sweep of every stride from 32 down to 1 moved the seek only 1,171ns to
//! 899 while making the scans worse.
//!
//! So this file holds one `head` a key and nothing else: the eight bytes
//! after the segment's common prefix, big-endian, so a probe is one aligned
//! `u64` compare. The prefix is what makes eight bytes enough -- the suite's
//! keys are sixteen zero-padded digits whose first ten bytes are identical,
//! so a raw prefix separates nothing and a stripped one separates
//! everything. Where two keys do tie on their head, the segment resolves it:
//! it already holds every key, and duplicating them here cost 28 bytes a key
//! against 8 and 14% of the durable load at 300k keys against 0%.
//!
//! Entry `i` is the segment's rank `i` -- both are key ordered -- so a seek
//! here answers exactly what `Blob::seek` answers, and `tests/db.rs` holds
//! the two to it.
//!
//! When every key has one length, and that length is no more than the
//! prefix plus eight bytes, a head IS its key, and the header records the
//! length: a seek then never reads a record. Equal-length suffixes pad
//! identically, so distinct keys have distinct heads; a query no longer
//! than that length which ties a head is that key or a proper prefix of
//! it, so not below it; a longer query that ties one has that key as a
//! proper prefix, so is above it. The record read the tie search made was
//! 170 ns of a 390 ns seek at 300k keys, and the suite's keys, sixteen
//! digits behind a shared prefix, never needed it. Keys of two lengths can
//! share a head -- `k-1` and `k-1\0` pad to the same eight bytes -- and
//! keys longer than the prefix plus eight can tie on their first eight, so
//! either mix keeps the tie search. The word sits in a header slot older
//! files hold as zero and older readers never read, so the magic stays.
//!
//! It is consulted where `Db::scan` walks the partitions in bulk -- no
//! level-0 piece, the unsealed keys laid over the walk -- because that is
//! the only walk that starts with one seek per partition rather than a
//! merge. A store with a level-0 piece, one being written faster than it
//! seals, does not use it at all. That is worth knowing before attributing
//! a scan change to it. Nothing about the value bytes is duplicated: measured,
//! separating values from keys is a wash on a scan that reads them, and the
//! whole win is on the seek and on walks that do not.
//!
//! **Storing more than this does not make a scan faster, and it was tried.**
//! Two larger levels were built and measured in the engine over 300k keys,
//! six reps: one adding a reference a key and a value so the walk parses no
//! record, and one adding a contiguous copy of the keys and values. Against
//! this file's 1.56 file bytes a stored byte, 416,502 ops/s loading and a
//! 100-key scan at 2,340ns reading lengths and 1,966ns reading values:
//!
//! - references: 1.74 B/B, 385,575 ops/s, 1,237ns (1.89x) and 2,218ns (0.89x)
//! - a full copy: 2.74 B/B, 257,318 ops/s, 1,270ns (1.84x) and 2,166ns (0.91x)
//!
//! Both are FASTER only for a caller that never reads a value byte and
//! slower for one that does, and the copy is no faster than the references
//! for three times the disk. A separate lean record stream -- one sequential
//! stream holding exactly what a scan emits -- was measured too, at 0.99x on
//! one value a key and 1.22x on eight.
//!
//! The reason is general enough to save the next attempt. An over-store
//! cannot win by locality, because it does not replace the records: point
//! reads, counts, deletes and the browser reader all need them, so the
//! segment stays mapped and the seek still touches it, and the second
//! structure only adds to the working set it was meant to beat. A walk over
//! references touches the key references, the value references AND the
//! record bytes, where the record walk touches a directory and the records;
//! it is ahead only while the third stream stays cold, which is exactly when
//! the caller reads no values. The suite's own scan callback sums lengths
//! and reads none, so an option like that moves the figure and not the
//! engine. Anything that beats this has to REPLACE the record rather than
//! accompany it.
//!
//! **A replacement was then built, and it wins warm and loses cold.** A
//! columnar shape -- hash to rank, then separate key, run-bound and value
//! columns -- serves every operation without the records, so it is a
//! replacement rather than a companion. Over 1.5M keys at eight values,
//! half point reads and half 100-key scans, it is 1.84x the record segment
//! with everything resident. Under a memory cap it is 0.5x, because the two
//! shapes are fast for opposite reasons: warm, a scan pays to PARSE, and the
//! columns parse nothing; cold, a scan pays for the streams it TOUCHES, and
//! a record run co-locates the keys and values one window needs where the
//! columns spread them over six regions, each its own chance to miss.
//!
//! Carrying both and routing each operation to the better shape is worse
//! than either, and the way it fails is the part to remember. Each shape's
//! cliff sits at its own footprint, so two shapes move the cliff to their
//! sum: the record segment holds its rate down to a cap of 400 MB against a
//! 378 MB file, and the pair collapses by 400x at that cap. Skew does not
//! save it, because the failure is not in the hot set but in the tail --
//! with 99% of operations inside a tenth of the keys, a hot union of about
//! 77 MB inside a 600 MB cap, the pair still reads 8.9 GB off the device in
//! eight seconds, its footprint twelve times over, while either shape alone
//! reads its file once and then nothing. Nor is a little mixing safe: with
//! the workload entirely scans the record file is never touched, no union
//! forms and the second shape is exactly free, and one point read in two
//! hundred costs 7x. So a second shape may be selected per WORKLOAD and
//! never per operation, extra storage is free only while the union of what
//! a workload touches stays resident, and the thing worth building is
//! neither of these two but one shape that parses like the columns and
//! touches like the records.
//!
//! **That shape was then built, and it dominates both.** Cut the key order
//! into chunks of a few dozen keys and lay every column one scan window
//! needs inside the chunk, contiguously, addressed by `u16` offsets
//! relative to the chunk: nothing parses, and chunks sit in key order so a
//! walk across them is a walk across adjacent bytes. Relative offsets are
//! also what make it the SMALLEST of the three -- two bytes where the flat
//! columns need four -- at 353 MB against the records' 378 and the flat
//! columns' 393 on the same 1.5M keys at eight values.
//!
//! On the mixed workload it is about 1.4x the records warm and 1.2x to 1.8x
//! under a memory cap, and it beats the flat columns everywhere, by 1.1x
//! warm and up to 3.6x capped. The decomposition says why, and it is the
//! whole point: warm, the win is entirely the scan (about 1.7x) and a point
//! read is a shade SLOWER than a record's, because a hash probe and a chunk
//! indirection cost more than a directory probe into an inline run. Cold it
//! wins both, on the fewest faults an operation of the three -- fewer even
//! than the records, whose walk still reads a directory beside them. It is
//! a replacement rather than a companion, so the residency trap above does
//! not apply to it at all.
//!
//! The one axis it lost was the point read, and the fix was to move the
//! offsets rather than to remove them. Splitting a chunk into columns puts
//! a key's key-offset, run-bound, value-offset and bytes in four regions,
//! so a point read takes four scattered lines where a record takes one
//! span: measured, 0.64x the record's rate. Inlining a length before each
//! value gives the point read its one span and gets it back to about parity
//! -- and costs a sixth of the scan, because a length is a SERIAL chain
//! where an offset is not: value j+1 cannot be located until value j's
//! length has been read, while an array of offsets is loads the processor
//! issues at once.
//!
//! Keeping the offsets but putting them INSIDE the entry -- `u16` ends,
//! relative to the entry, ahead of the key and its values -- has both:
//! every value's position is still an independent load, and a point read is
//! still one span. Against the record segment it is then about 1.04x on
//! point reads, 1.3x on scans, 1.2x on the mixed workload warm and 1.4x
//! under a cap, in a file smaller than the records. It beats the split
//! layout on the mixed workload at both ends and trails it only on scans
//! alone, which is the trade to make: the entry-relative offsets cost the
//! same bytes as the chunk-wide arrays they replace, and make the entry
//! relocatable as well.
//!
//! What is measured here is shape against shape with damage detection off
//! on every arm and no compression anywhere. Both are unpriced, and neither
//! is free: a chunk's bytes are lent to the caller, and a decompressed
//! chunk has no bytes to lend.
//!
//! It is not free on the write path, and the suite is where that shows. Its
//! eight bytes a key are eight bytes a key the seal writes and syncs, and a
//! durable load is device bound, so the load axis pays them at any size
//! where no rewrite is being eliminated at the same time. Removing its
//! fsync does not get them back -- measured, that is not where the cost is;
//! the bytes are. Price a change to this file on `load` as well as `scan`.
//!
//! It is a companion file rather than a region of the segment because that
//! leaves the segment format, and the browser reader over it, untouched. It
//! is written before its segment is renamed into place and is required to
//! exist, so a segment a reader can see always has one. There is no fallback
//! to the old seek: a companion missing or failing its checksum fails the
//! open, which is what every other structure in this format does with
//! damage. A fallback would be the slow path taken silently, and a check
//! that reports a verdict it has not earned is how every gate here has
//! broken.

use crate::block::crc32;
use crate::bytes::{Bytes, MmapBytes};
use std::io::{Error, ErrorKind, Result};
use std::path::Path;

/// The token `MmapBytes::lend_whole_map` takes from the ordered index, made
/// in this module alone (its constructor is `pub(in crate::ordindex)`): a
/// whole borrow of a mapping as it lies is written here, where the index takes its
/// checksum over a mapped file and reads its heads where they lie, and asks
/// a paged mapping by the piece; the compiler refuses it in any other
/// module (`docs/design.md`, *Under a key*).
pub(crate) mod lend_seal {
    pub struct Token(());

    impl Token {
        #[inline(always)]
        pub(in crate::ordindex) fn new() -> Token {
            Token(())
        }
    }
}

/// The token by a name of its own, for the seam.
pub(crate) use lend_seal::Token as OrdLendToken;

/// "SUPDORD2", little-endian. The trailing digit is the version, and it
/// moves whenever an older reader would misread rather than refuse, and
/// where a file of the old version must not be taken by this reader: the
/// second binds the index to its segment's content (`SOURCE_AT`), so an
/// index of the first, bound to nothing, fails its open and is rebuilt
/// once, as an old release fails a new one's and rebuilds it.
pub(crate) const MAGIC: u64 = 0x3244_524f_4450_5553;
/// Room for the header and the alignment the heads want, in one constant so
/// the writer and the reader cannot disagree about where the body starts.
const HEADER: usize = 64;
const HEAD: usize = 8;
/// Heads between two samples of the top level: a run of 512 bytes, eight
/// cache lines the prefetcher walks, so a seek's cold probes fall in one
/// run instead of across the file.
pub(crate) const TOP_STRIDE: usize = 64;
/// The heads one ask of the top level's late read takes (`read_top`): a
/// whole number of the level's strides, and the bytes one request of the
/// device carries on the hosts this runs on (`bytes::WILLNEED_PIECE`).
const TOP_RUN: usize = crate::bytes::WILLNEED_PIECE / HEAD;
/// Header word: one more than the keys' common length when every key has
/// one length and it is at most `pfx + HEAD`, so a head is a whole key and
/// a seek needs no record; 0 otherwise, and in every file from before the
/// word existed.
const UNIFORM_AT: usize = 32;
/// Header words: where the facts a segment's open takes from its index lie
/// and how long they are (`Composer::finish_with`), both 0 where the file
/// carries none, as in every file from before the words. A file that
/// carries them has its facts between its heads and its checksum, so a
/// reader from before them finds heads that do not fill the file and
/// refuses it, and a store's open rebuilds what it refuses
/// (`db::Seg::open_ord`): the facts moved no magic.
const FACTS_AT: usize = 40;
const FACTS_LEN_AT: usize = 48;
/// Header word, the header's last: what the index was derived from, `SOURCE_BOUND` with the
/// CRC-32C of its segment's key-section checksum row (`blob::ZSource`'s
/// `row_crc`) in the low half; 0 for an index bound to nothing, which only
/// a caller outside a store writes (`Builder::finish`). The index is a
/// function of the keys alone, and the row is a fingerprint of every byte
/// of the key section, so a whole index whose word matches its segment's
/// row is that segment's. Bound to the segment's content and not to its
/// name, since the engine hands segment ids out again after a crash: an
/// index a swept orphan left, under the name a later segment of the same
/// key count takes, matches the count and its own checksum and was taken
/// as the new segment's while the key count was the only check.
const SOURCE_AT: usize = 56;
/// The flag a bound index's source word carries above the row's CRC.
const SOURCE_BOUND: u64 = 1 << 32;

fn bad(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidData, format!("ordered index: {msg}"))
}

/// A key's head: the `HEAD` bytes past the prefix, big-endian, zeros
/// past the key's end. One load for any key of a head's width or more:
/// the head itself where the key has a whole head past the prefix, and
/// otherwise the key's last eight bytes shifted up past the prefix's --
/// the suite's sixteen digits over a prefix of twelve are that, a head of
/// four bytes and four zeros. The copy below, of a length known only at
/// run time, was a call into the C library's `memcpy` for every key the
/// finish's pass composed a head of.
#[inline]
fn head_of(key: &[u8], pfx: usize) -> u64 {
    let len = key.len();
    let tail = len - pfx.min(len);
    if tail >= HEAD {
        return u64::from_be_bytes(
            key[len - tail..len - tail + HEAD]
                .try_into()
                .expect("a head"),
        );
    }
    if tail == 0 {
        return 0;
    }
    if len >= HEAD {
        let last = u64::from_be_bytes(
            key[len - HEAD..]
                .try_into()
                .expect("a key's last eight bytes"),
        );
        return last << ((HEAD - tail) * 8);
    }
    let mut h = [0u8; HEAD];
    let from = pfx.min(key.len());
    let n = (key.len() - from).min(HEAD);
    h[..n].copy_from_slice(&key[from..from + n]);
    u64::from_be_bytes(h)
}

/// Collects a segment's keys as they are written and composes the file.
///
/// The writer already holds the keys sorted -- a seal sorts the memtable by
/// key before writing and a merge emits in key order -- so this costs the
/// copy and nothing else: 2.2ns a key measured, against the 20.2ns a
/// separate pass spends reading them back out of the finished segment.
pub struct Builder {
    /// The keys as they arrive, kept only until `finish` knows the common
    /// prefix. They are not written.
    starts: crate::db::blocks::BigVec<u32>,
    bytes: crate::db::blocks::BigVec<u8>,
    n: usize,
    /// Where the index is composed at the finish: as the copies are kept
    /// (`new_in`), or where `composed_in` says.
    composes: crate::db::blocks::PieceMaps,
}

impl Default for Builder {
    fn default() -> Builder {
        Builder::new()
    }
}

impl Builder {
    pub fn new() -> Builder {
        Builder::new_in(false)
    }

    /// `new`, its copies of the keys the engine's own mappings once they
    /// are large where `mapped`, as a store's jobs have them.
    pub(crate) fn new_in(mapped: impl Into<crate::db::blocks::Maps>) -> Builder {
        let mapped = mapped.into();
        Builder {
            starts: crate::db::blocks::BigVec::new(crate::db::blocks::Site::IndexStarts, mapped),
            bytes: crate::db::blocks::BigVec::new(crate::db::blocks::Site::IndexKeys, mapped),
            n: 0,
            composes: mapped.into(),
        }
    }

    /// This builder with its index composed where `maps` says, whatever
    /// its copies are kept in: a store's piece composes in a mapping of
    /// its own only where its room is in reach.
    pub(crate) fn composed_in(mut self, maps: crate::db::blocks::PieceMaps) -> Builder {
        self.composes = maps;
        self
    }

    /// Where this builder composes its index (`composed_in`).
    pub(crate) fn composes_in(&self) -> crate::db::blocks::PieceMaps {
        self.composes.clone()
    }

    /// Room for `n` keys of about `key_bytes` in all, so the buffers do
    /// not grow by doubling as the keys arrive.
    pub fn reserve(&mut self, n: usize, key_bytes: usize) {
        self.starts.reserve(n + 1);
        self.bytes.reserve(key_bytes);
    }

    /// Keys arrive in the order they are written, which is key order.
    pub fn push(&mut self, key: &[u8]) {
        self.starts.push(self.bytes.len() as u32);
        self.bytes.extend_from_slice(key);
        self.n += 1;
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// The file's bytes: a header, one head a key, a checksum. Bound to no
    /// segment: an index a store opens is bound (`finish_bound`).
    pub fn finish(self) -> Vec<u8> {
        self.finish_source(0).to_vec()
    }

    /// `finish`, the index bound to the segment whose key-section checksum
    /// row has the CRC-32C `row_crc` (`SOURCE_AT`).
    pub fn finish_bound(self, row_crc: u32) -> Vec<u8> {
        self.finish_bound_in(row_crc).to_vec()
    }

    /// `finish_bound` for the store's own jobs: the bytes in the buffer
    /// they were composed in, a mapping where the builder's arrays are.
    pub(crate) fn finish_bound_in(self, row_crc: u32) -> IndexBytes {
        self.finish_source(SOURCE_BOUND | u64::from(row_crc))
    }

    fn finish_source(mut self, source: u64) -> IndexBytes {
        self.starts.push(self.bytes.len() as u32);
        // Taken whole, so the builder is dropped as one thing: moved out
        // of beside the borrows below, it left a flag for the drop.
        let maps = std::mem::replace(&mut self.composes, crate::db::blocks::PieceMaps::Heap);
        let (starts, bytes) = (&self.starts, &self.bytes);
        Builder::finish_from_source(
            self.n,
            &|i| &bytes[starts[i] as usize..starts[i + 1] as usize],
            source,
            maps,
        )
    }

    /// `finish` for keys a caller holds elsewhere -- `n` of them, in key
    /// order, `key_at(i)` the i-th -- through the one `Composer` `finish`
    /// also runs its own copies through, so the two produce the same bytes.
    pub fn finish_from<'a>(n: usize, key_at: &dyn Fn(usize) -> &'a [u8]) -> Vec<u8> {
        Builder::finish_from_source(n, key_at, 0, crate::db::blocks::PieceMaps::Heap).to_vec()
    }

    fn finish_from_source<'a>(
        n: usize,
        key_at: &dyn Fn(usize) -> &'a [u8],
        source: u64,
        maps: crate::db::blocks::PieceMaps,
    ) -> IndexBytes {
        let mut c = if n == 0 {
            Composer::new_in(0, &[], &[], maps)
        } else {
            Composer::new_in(n, key_at(0), key_at(n - 1), maps)
        };
        c.fill(key_at);
        c.finish_source(source)
    }
}

/// What `with_facts` asks of a finished index's bytes, so one body serves
/// the store's buffer and a `Vec`.
pub(crate) trait FinishedBytes: std::ops::DerefMut<Target = [u8]> {
    fn truncate(&mut self, n: usize);
    fn extend_from_slice(&mut self, s: &[u8]);
}

impl FinishedBytes for Vec<u8> {
    fn truncate(&mut self, n: usize) {
        Vec::truncate(self, n)
    }
    fn extend_from_slice(&mut self, s: &[u8]) {
        Vec::extend_from_slice(self, s)
    }
}

impl FinishedBytes for IndexBytes {
    fn truncate(&mut self, n: usize) {
        crate::db::blocks::PieceBuf::truncate(self, n)
    }
    fn extend_from_slice(&mut self, s: &[u8]) {
        crate::db::blocks::PieceBuf::extend_from_slice(self, s)
    }
}

/// A composed index's bytes, in the buffer they were composed in
/// (`blocks::PieceBuf`): the allocator's, or a mapping of its own for a
/// store's job (`Composer::new_in`).
pub(crate) type IndexBytes = crate::db::blocks::PieceBuf;

/// The index composed a key at a time from keys someone else is walking:
/// told the count and the first and last key up front -- the common
/// prefix is theirs alone, the keys being sorted -- it writes each key's
/// head as the key is pushed and keeps no key. A direct run's close walks
/// its table's keys once for the segment's trailer and tells the composer
/// each, so the builder's copy of the keys
/// is never made.
pub struct Composer {
    out: IndexBytes,
    pfx: usize,
    len0: usize,
    uniform: bool,
    n: usize,
    pushed: usize,
}

impl Composer {
    /// For `n` keys, the first and the last of them.
    pub fn new(n: usize, first: &[u8], last: &[u8]) -> Composer {
        Composer::new_in(n, first, last, crate::db::blocks::Maps::Heap)
    }

    /// `new` for the store's own jobs: the index composed in a mapping of
    /// its own where `maps` says the job's arrays are and the index is
    /// large, eight bytes a key, which a seal's or a merge's thread
    /// otherwise takes from its arena and leaves there free and resident
    /// when the index is written -- sixteen megabytes of an arena's top at
    /// thirty million keys, which no trim returns.
    pub(crate) fn new_in(
        n: usize,
        first: &[u8],
        last: &[u8],
        maps: impl Into<crate::db::blocks::PieceMaps>,
    ) -> Composer {
        let pfx = if n == 0 {
            0
        } else {
            common_prefix(first, last)
        };
        let len0 = if n == 0 { 0 } else { first.len() };
        // Laid out whole: every head has its place from here, so a push
        // is one store of eight bytes where the extend it was, of a
        // length the compiler did not see, called `memcpy` for each key.
        let mut out = IndexBytes::with_capacity(
            HEADER + n * HEAD + 4,
            crate::db::blocks::Site::IndexHeads,
            maps,
        );
        out.resize_zeroed(HEADER + n * HEAD);
        Composer {
            out,
            pfx,
            len0,
            uniform: n > 0 && len0 <= pfx + HEAD,
            n,
            pushed: 0,
        }
    }

    /// The next key in key order.
    #[inline]
    pub fn push(&mut self, key: &[u8]) {
        assert!(
            self.pushed < self.n,
            "an ordered index of the keys it was told of"
        );
        self.uniform &= key.len() == self.len0;
        let at = HEADER + self.pushed * HEAD;
        self.out[at..at + HEAD].copy_from_slice(&head_of(key, self.pfx).to_be_bytes());
        self.pushed += 1;
    }

    /// Every key pushed, `key_at(i)` the i-th in key order, into a
    /// composer nothing has been pushed to: `push` for each, with what the
    /// loop reads held outside the composer -- the heads' bytes borrowed
    /// once, the prefix, the first key's length and `uniform` in scalars
    /// -- so the loop carries none of the buffer but where its heads are.
    #[inline]
    fn fill<'a>(&mut self, key_at: impl Fn(usize) -> &'a [u8]) {
        assert_eq!(self.pushed, 0, "a fill of a composer nothing was pushed to");
        let (n, pfx, len0) = (self.n, self.pfx, self.len0);
        let mut uniform = self.uniform;
        let heads = &mut self.out[HEADER..HEADER + n * HEAD];
        for (i, head) in heads.as_chunks_mut::<HEAD>().0.iter_mut().enumerate() {
            let key = key_at(i);
            uniform &= key.len() == len0;
            *head = head_of(key, pfx).to_be_bytes();
        }
        self.uniform = uniform;
        self.pushed = n;
    }

    /// The file's bytes: a header, one head a key, a checksum. Bound to no
    /// segment: an index a store opens is bound (`finish_bound`).
    pub fn finish(self) -> Vec<u8> {
        self.finish_source(0).to_vec()
    }

    /// `finish`, the index bound to the segment whose key-section checksum
    /// row has the CRC-32C `row_crc` (`SOURCE_AT`).
    pub fn finish_bound(self, row_crc: u32) -> Vec<u8> {
        self.finish_bound_in(row_crc).to_vec()
    }

    /// `finish_bound` for the store's own jobs: the bytes in the buffer
    /// they were composed in.
    pub(crate) fn finish_bound_in(self, row_crc: u32) -> IndexBytes {
        self.finish_source(SOURCE_BOUND | u64::from(row_crc))
    }

    fn finish_source(mut self, source: u64) -> IndexBytes {
        assert_eq!(
            self.pushed, self.n,
            "an ordered index of every key it was told of"
        );
        let w = |out: &mut IndexBytes, at: usize, v: u64| {
            out[at..at + 8].copy_from_slice(&v.to_le_bytes());
        };
        w(&mut self.out, 0, MAGIC);
        w(&mut self.out, 8, self.n as u64);
        w(&mut self.out, 16, self.pfx as u64);
        w(&mut self.out, 24, HEADER as u64);
        w(
            &mut self.out,
            UNIFORM_AT,
            if self.uniform {
                self.len0 as u64 + 1
            } else {
                0
            },
        );
        w(&mut self.out, SOURCE_AT, source);
        // The checksum goes last and covers everything before it, the spare
        // header words included. Covering only the body left those
        // unchecked and the damage test found it: a flip there opened clean,
        // which is the shape of the bug that made the key section's checksum
        // row name its own piece shift.
        let crc = crc32(&self.out);
        self.out.extend_from_slice(&crc.to_le_bytes());
        self.out
    }
}

/// An index's bytes as a `Builder` or a `Composer` finished them, with
/// `facts` laid between the heads and the checksum and named in the header
/// (`FACTS_AT`): what a segment's open takes from its index rather than
/// walking the segment for it (`db::Seg::open_full`, a level-0 piece's
/// Bloom and tombstone flags). The checksum is taken again over the whole,
/// the facts covered by it and by a checksum of their own. A step after the
/// finish and not in it, so that an index written without facts is
/// composed as it always was.
pub(crate) fn with_facts<B: FinishedBytes>(mut bytes: B, facts: &[u8]) -> B {
    debug_assert!(bytes.len() >= HEADER + 4, "a finished index");
    let body = bytes.len() - 4;
    bytes.truncate(body);
    let at = bytes.len() as u64;
    bytes.extend_from_slice(facts);
    bytes[FACTS_AT..FACTS_AT + 8].copy_from_slice(&at.to_le_bytes());
    bytes[FACTS_LEN_AT..FACTS_LEN_AT + 8].copy_from_slice(&(facts.len() as u64).to_le_bytes());
    let crc = crc32(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

/// Where a file's facts lie (`FACTS_AT`): none where both words are zero;
/// otherwise from the heads' end, `heads_at + want`, to the checksum at
/// `body`, or the file is refused as damaged.
fn facts_span(
    at: u64,
    len: u64,
    heads_at: u64,
    want: usize,
    body: usize,
) -> Result<Option<(usize, usize)>> {
    if at == 0 && len == 0 {
        return Ok(None);
    }
    let end = (heads_at as usize).checked_add(want);
    match (usize::try_from(at), usize::try_from(len)) {
        (Ok(a), Ok(l)) if Some(a) == end && a.checked_add(l) == Some(body) && l > 0 => {
            Ok(Some((a, l)))
        }
        _ => Err(bad("facts do not lie between the heads and the checksum")),
    }
}

/// That a file whose heads do not reach its checksum has facts filling
/// the rest (`facts_span`), and the heads at their place: an error where
/// it has not. Out of line of the open of a file that carries none.
#[cold]
#[inline(never)]
fn facts_fill(heads_at: usize, want: usize, body: usize, at: u64, len: u64) -> Result<()> {
    match facts_span(at, len, heads_at as u64, want, body)? {
        Some(_) if heads_at == HEADER => Ok(()),
        _ => Err(bad("heads do not fill the file")),
    }
}

/// The facts a level-0 piece's ordered index carries for its open
/// (`with_facts`), as they lie, and the key count its header names; none
/// for a file that carries none, or whose header does not read. Read
/// without the file's checksum: they hold to a checksum of their own,
/// which the caller takes (`db::Seg::open_first_read`).
pub(crate) fn read_facts(path: &Path) -> Option<(Vec<u8>, usize)> {
    let map = crate::db::vault::map(path).ok()?;
    let head = map.slice_at(0, HEADER)?;
    let rd = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("eight bytes"));
    if rd(0) != MAGIC {
        return None;
    }
    let n = usize::try_from(rd(8)).ok()?;
    let body = (map.len() as usize).checked_sub(4)?;
    let want = n.checked_mul(HEAD)?;
    let (at, len) =
        facts_span(rd(FACTS_AT), rd(FACTS_LEN_AT), HEADER as u64, want, body).ok()??;
    Some((map.slice_at(at as u64, len)?.to_vec(), n))
}

/// The bytes every key shares, from the first and the last: the keys are
/// sorted, so no key between them can differ earlier than those two do.
fn common_prefix(first: &[u8], last: &[u8]) -> usize {
    first
        .iter()
        .zip(last.iter())
        .take_while(|(a, b)| a == b)
        .count()
}

/// The stride of heads a seek will search, named ahead of the seek
/// (`OrdIndex::plan_seek`): ranks `lo..hi`, the answer among them or `hi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekPlan {
    lo: u32,
    hi: u32,
    /// The query's head, taken once.
    head: u64,
}

/// One segment's ordered index, mapped.
pub struct OrdIndex {
    map: MmapBytes,
    /// What was last asked of the kernel for this mapping, so a check can
    /// compare the record against the policy that should have set it. The
    /// mapping itself cannot be interrogated portably, and the failure worth
    /// catching is not the kernel ignoring `madvise` -- it is this call site
    /// going away again.
    advised: std::sync::atomic::AtomicBool,
    n: usize,
    pfx: usize,
    /// The keys' one length, when they have one and it is at most
    /// `pfx + HEAD`: a head is then a whole key.
    uniform_len: Option<usize>,
    /// The common prefix, learned from the segment's first key once at
    /// open, so the seek's prefix check reads no record. Absent until
    /// `learn_prefix`; the seek then reads the first key itself.
    prefix: Option<Vec<u8>>,
    /// Every `TOP_STRIDE`th head, built at open and held in memory: a
    /// sixty-fourth of the file, hot after a few seeks, so the search's
    /// probes into the mapping are confined to one run of heads. Without
    /// it a seek over a partition of seven hundred thousand keys was
    /// twenty probes, the lower ten of them cache misses into a 5 MB
    /// file, 0.4 us of a 2.6 us scan at thirty million keys. Built at
    /// open and not at the first seek: a segment is opened by the seal
    /// or the merge that made it, off every read's path, and the first
    /// seek is the first scan of a pass, which paid the build's walk over
    /// every eighth line of the file -- 60 us at three hundred thousand
    /// keys, a third of that scan.
    top_eager: Vec<u64>,
    /// The top level of a mapping that lends by the piece, read at the
    /// first seek (`top`): read through `top()` and never the field, which
    /// is empty for such a mapping.
    top_late: std::sync::OnceLock<Vec<u64>>,
    /// Where the heads are read: the mapping's, past its header, or a copy
    /// of them the segment holds in anonymous memory (`set_heads`). Under
    /// a memory bound the mapping's pages leave the page cache between two
    /// seeks of them, and a seek that finds one gone waits on the device;
    /// a copy in the process's own memory is not the cache's to take.
    heads: std::sync::atomic::AtomicPtr<u8>,
    /// The heads a read may take through `heads`: `n` for a mapped file,
    /// whose heads are in memory, and none for a mapping read by the
    /// piece, whose every head is asked for out of line (`head_absent`).
    /// It is the bound every head read tests anyway, so a mapped file's
    /// read asks nothing it did not ask before.
    lim: usize,
}

impl OrdIndex {
    /// Map and verify. `keys` is the segment's own key count: a companion
    /// describing a different segment -- an orphan a crashed merge left
    /// under an id handed out again later -- is refused here rather than
    /// believed. The tests' own: a store opens its indexes by `open_bound`.
    #[cfg(test)]
    pub(crate) fn open(path: &Path, keys: usize) -> crate::Result<OrdIndex> {
        Self::over(crate::db::vault::map(path)?, keys, None).map_err(crate::Error::from)
    }

    /// `open` for the index of the segment whose key-section checksum row
    /// has the CRC-32C `row_crc`: one bound to another segment, or to none,
    /// is refused (`SOURCE_AT`). What a store opens its indexes by, and the
    /// crate's alone: a file is mapped here on the store's word that nothing
    /// writes or cuts it while it is, which a caller's own path does not
    /// carry (`MmapBytes::open`).
    pub(crate) fn open_bound(path: &Path, keys: usize, row_crc: u32) -> crate::Result<OrdIndex> {
        Self::over(crate::db::vault::map(path)?, keys, Some(row_crc)).map_err(crate::Error::from)
    }

    /// `open` over a mapping already made: out of line, so that the counts
    /// name it whatever opens an index (`scripts/cost-hot.txt`).
    #[inline(never)]
    fn over(map: MmapBytes, keys: usize, row_crc: Option<u32>) -> Result<OrdIndex> {
        // A mapping that lends by the piece (`Bytes::piecewise`: a store
        // under a cipher's, whose bytes are decrypted as they are asked
        // for) is read by the piece: its header here, and its heads as a
        // seek reads them. Its checksum is not taken, since that would ask
        // for the file whole and what such a source lends has passed a
        // check of its own; and its top level, one head a stride and so a
        // read of every page of the file, is left to the first seek
        // (`top`).
        let paged = map.piecewise();
        let len = map.len() as usize;
        if len < HEADER + 4 {
            return Err(bad("shorter than its header"));
        }
        let body = len - 4;
        // The mapping as it lies: all of a mapped file, and nothing of a
        // paged one, of which none is read below.
        let whole = map.lend_whole_map(lend_seal::Token::new());
        let head = map
            .slice_at(0, HEADER)
            .ok_or_else(|| bad("its header does not read"))?;
        if !paged {
            let crc = u32::from_le_bytes(whole[body..].try_into().expect("four bytes"));
            if crc32(&whole[..body]) != crc {
                return Err(bad("checksum does not match"));
            }
        }
        let rd = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("eight bytes"));
        if rd(0) != MAGIC {
            return Err(bad("wrong magic"));
        }
        let n = rd(8) as usize;
        let (pfx, heads_at) = (rd(16) as usize, rd(24) as usize);
        if n != keys {
            return Err(bad("describes a different segment"));
        }
        if let Some(crc) = row_crc {
            if rd(SOURCE_AT) != SOURCE_BOUND | u64::from(crc) {
                return Err(bad("is bound to another segment's key section, or to none"));
            }
        }
        // The word is absent, or a length the prefix and the head bound.
        // Anything else is damage the checksum missed, not a length with
        // extra meaning.
        let uniform_len = match rd(UNIFORM_AT) {
            0 => None,
            w => {
                let l = (w - 1) as usize;
                if l < pfx || l > pfx + HEAD {
                    return Err(bad("uniform length is outside the prefix and the head"));
                }
                Some(l)
            }
        };
        // The heads have to fill the file exactly. A header saying otherwise
        // is damage, and indexing past it later would be a panic rather than
        // an error.
        let want = n
            .checked_mul(HEAD)
            .ok_or_else(|| bad("key count overflows"))?;
        // A file that carries facts has them between its heads and its
        // checksum, the heads filling what is before them (`facts_span`),
        // asked only of a file whose heads do not reach its checksum.
        if heads_at != HEADER || heads_at.checked_add(want) != Some(body) {
            facts_fill(heads_at, want, body, rd(FACTS_AT), rd(FACTS_LEN_AT))?;
        }
        let top = if paged {
            Vec::new()
        } else {
            (0..n)
                .step_by(TOP_STRIDE)
                .map(|i| {
                    let at = HEADER + i * HEAD;
                    u64::from_be_bytes(whole[at..at + HEAD].try_into().expect("eight bytes"))
                })
                .collect()
        };
        // A mapping read by the piece has no heads to point at: its heads
        // are asked for out of line (`head_absent`), and it is never given a
        // copy (`mapped_heads`).
        let heads = std::sync::atomic::AtomicPtr::new(if paged {
            std::ptr::null_mut()
        } else {
            whole[HEADER..].as_ptr() as *mut u8
        });
        Ok(OrdIndex {
            heads,
            lim: if paged { 0 } else { n },
            map,
            n,
            pfx,
            uniform_len,
            prefix: None,
            advised: std::sync::atomic::AtomicBool::new(false),
            top_eager: top,
            top_late: std::sync::OnceLock::new(),
        })
    }

    /// The top level: every `TOP_STRIDE`th head, in memory. Read at the
    /// open for a mapped file. For a mapping that lends by the piece it is
    /// read at the first seek and kept: `top` is empty until then, which
    /// for a mapped file means an index of no keys, so the test a mapped
    /// file pays is of a length it has loaded already.
    #[inline]
    fn top(&self) -> &[u64] {
        if !self.top_eager.is_empty() {
            return &self.top_eager;
        }
        self.top_late()
    }

    #[cold]
    #[inline(never)]
    fn top_late(&self) -> &[u64] {
        if self.n == 0 {
            return &self.top_eager;
        }
        self.top_late.get_or_init(|| self.read_top())
    }

    /// The top level read now where a first seek would read it
    /// (`top_late`): for whoever publishes a segment it has just written,
    /// whose index a store under a cipher still holds in its cache, so
    /// that the read is of memory and no reader's first seek waits for it.
    /// Nothing for a mapped file, whose level its open read.
    pub(crate) fn top_now(&self) {
        let _ = self.top();
    }

    /// Whether the top level is in memory: read at the open, or since.
    #[cfg(feature = "cipher")]
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn top_is_read(&self) -> bool {
        self.n == 0 || !self.top_eager.is_empty() || self.top_late.get().is_some()
    }

    /// The top level of a mapping that lends by the piece, read from its
    /// heads a run of them an ask (`TOP_RUN`). A sample lies in every
    /// piece of the heads, eight of them in four kilobytes, so the level
    /// is the heads read whole; asked for a head at a time each piece was
    /// made present by itself, and where the store's cache had given the
    /// heads back that was a wait for the device a piece: twenty-six
    /// milliseconds for an index of two hundred thousand keys, at the
    /// first seek of every partition, which was nine tenths of the suite's
    /// one-thread scan pass under a cipher at five million keys under 640
    /// MiB. A run asked for at once has its pieces' bytes asked of the
    /// device together (`db::pager`). A run that does not lend is read a
    /// head at a time, where a head that does not read answers zero and
    /// its source records what failed (`head_absent`).
    fn read_top(&self) -> Vec<u64> {
        let mut top = Vec::with_capacity(self.n.div_ceil(TOP_STRIDE));
        let mut i = 0;
        while i < self.n {
            let run = (self.n - i).min(TOP_RUN);
            match self.map.slice_at((HEADER + i * HEAD) as u64, run * HEAD) {
                Some(heads) => top.extend(
                    heads
                        .as_chunks::<HEAD>()
                        .0
                        .iter()
                        .step_by(TOP_STRIDE)
                        .map(|h| u64::from_be_bytes(*h)),
                ),
                None => top.extend((i..i + run).step_by(TOP_STRIDE).map(|j| self.head(j))),
            }
            i += run;
        }
        top
    }

    /// A head that did not read: past the heads of a mapped file, which is
    /// the index out of range it always was, or a piece its source could
    /// not lend, which the source records (`db::pager`) and the read
    /// answers for; the head is then zero and no rank is trusted by it.
    #[cold]
    #[inline(never)]
    fn head_absent(&self, i: usize) -> u64 {
        assert!(
            self.map.piecewise() && i < self.n,
            "head {i} of an ordered index of {}",
            self.n
        );
        let at = (HEADER + i * HEAD) as u64;
        match self.map.slice_at(at, HEAD) {
            Some(b) => u64::from_be_bytes(b.try_into().expect("eight bytes")),
            None => 0,
        }
    }

    /// Whether the heads are in the order every search takes them to be in:
    /// none below the one before it, and none its equal where each is a whole
    /// key. What the open of a store asks of an index it reads back, and no
    /// landing of one it has just written: a pass over every head, with no
    /// branch a head. Said of a mapping read by the piece without a look, whose
    /// source has checked what it lends. Out of line, so that an open's walk is
    /// counted by its own name.
    #[inline(never)]
    pub(crate) fn in_order(&self) -> bool {
        let (mut last, mut falls, mut ties) = (0, false, false);
        for (i, h) in self.heads_held().iter().enumerate() {
            let h = u64::from_be_bytes(*h);
            falls |= h < last;
            ties |= h == last && i > 0;
            last = h;
        }
        !falls && !(self.uniform() && ties)
    }

    /// Every key of one length no more than the prefix plus eight bytes,
    /// so a seek reads no record.
    pub fn uniform(&self) -> bool {
        self.uniform_len.is_some()
    }

    /// Learn the common prefix from the segment's first key, which every
    /// key starts with, so the seek's prefix check is a compare against
    /// these bytes and not a record read. A first key shorter than the
    /// prefix is damage; what is learned is what there is, and the seek's
    /// compare is bounded by it either way.
    pub fn learn_prefix(&mut self, first_key: &[u8]) {
        let m = self.pfx.min(first_key.len());
        self.prefix = Some(first_key[..m].to_vec());
    }

    /// The key of `rank` from the top level alone, read from no page:
    /// `Some` where the rank is one the top level holds, every
    /// `TOP_STRIDE`th, and the heads are whole keys (`whole_key_at`). A
    /// block's first rank is one: the block cache's boundaries are its keys
    /// (`Reader::cache_key_at`), each a record on a page of its own out of
    /// core where the top level has it in memory.
    pub fn top_key_at<'b>(&self, rank: usize, buf: &'b mut Vec<u8>) -> Option<&'b [u8]> {
        if !rank.is_multiple_of(TOP_STRIDE) {
            return None;
        }
        self.whole_key_at(rank, buf)
    }

    /// The key at `rank` from its head alone, written into `buf`: `Some`
    /// when every key is one length no longer than a head, so a head is a
    /// whole key, and the prefix is learned, which is what a segment's
    /// index has after `Seg::open`. `None` where the records would have
    /// to say, and the caller reads the record. A block boundary's key
    /// read this way touches no record: the boundary ranks are the top
    /// level's, in memory. A table's walk over a partition's boundaries
    /// read the record instead, a cold line per block for each source it
    /// mapped: 640 us for one piece and 290 for the snapshot in a handle's
    /// first scan at three hundred thousand keys, an eighth of the
    /// suite's threaded scan pass, and the writer paid the same at its
    /// first scan over every state a seal or a merge published.
    ///
    /// The one bound is `lim`'s: a mapped file's is `n`, so a rank under
    /// it reads its head in memory, and a mapping read by the piece has
    /// none, so every rank of it goes to `whole_key_at_by_piece`, which
    /// answers as this half does with the heads asked for. That half is a
    /// tail call, so this half keeps no register across a call for it.
    /// Out of line, as it was before it had halves: inlined into a
    /// caller's walk, its instructions are counted as the caller's.
    #[inline(never)]
    pub fn whole_key_at<'b>(&self, rank: usize, buf: &'b mut Vec<u8>) -> Option<&'b [u8]> {
        let len = self.uniform_len?;
        let prefix = self.prefix.as_deref()?;
        if rank >= self.lim || prefix.len() != self.pfx {
            return self.whole_key_at_by_piece(rank, buf);
        }
        let h = if rank.is_multiple_of(TOP_STRIDE) {
            self.top_eager[rank / TOP_STRIDE]
        } else {
            // SAFETY: `rank` is under `lim`, which a mapped file's heads in
            // memory number (`head`'s own bound).
            unsafe { self.head_in_memory(rank) }
        };
        Some(Self::key_from_head(prefix, h, len - self.pfx, buf))
    }

    /// `whole_key_at` past `lim`: a rank past the index, a prefix learned
    /// short, or a mapping read by the piece, whose top level is read at
    /// the first seek (`top`) and whose heads are asked for
    /// (`head_absent`).
    #[cold]
    #[inline(never)]
    fn whole_key_at_by_piece<'b>(&self, rank: usize, buf: &'b mut Vec<u8>) -> Option<&'b [u8]> {
        let len = self.uniform_len?;
        let prefix = self.prefix.as_deref()?;
        if rank >= self.n || prefix.len() != self.pfx {
            return None;
        }
        let h = if rank.is_multiple_of(TOP_STRIDE) {
            self.top()[rank / TOP_STRIDE]
        } else {
            self.head(rank)
        };
        Some(Self::key_from_head(prefix, h, len - self.pfx, buf))
    }

    /// The key a head is the whole of: the prefix and the head's first
    /// `kept` bytes, written into `buf`.
    #[inline(always)]
    fn key_from_head<'b>(prefix: &[u8], h: u64, kept: usize, buf: &'b mut Vec<u8>) -> &'b [u8] {
        buf.clear();
        buf.extend_from_slice(prefix);
        buf.extend_from_slice(&h.to_be_bytes()[..kept]);
        &buf[..]
    }

    /// What the head of the key at `rank` says of the key where it is not
    /// the whole of it (`whole_key_at`): `lo`, a byte string the key starts
    /// with, so no key below `lo` is the key or above it, and `hi`, the
    /// least byte string above every key with that head, so no key at or
    /// above `hi` is the key or below it. Read from no page, and so only
    /// for a rank the top level holds; false for any other, where the
    /// prefix is not learned, or where the head is all ones and has no
    /// such `hi`.
    ///
    /// A head is the key's bytes after the common prefix, eight of them,
    /// zero-filled where the key ends first. So the key is the prefix, the
    /// head's bytes up to some length at or past its last non-zero byte,
    /// and, where that length is the whole eight, whatever follows: the
    /// prefix with the head less its trailing zeros is a prefix of every
    /// such key, and the prefix with the head plus one is above every one
    /// -- a key the head covers whole differs from it first inside the
    /// head, and a shorter one ends where the two still agree.
    ///
    /// A walk of a sorted source against a partition's block boundaries
    /// needs each boundary's key only to place the source's keys on either
    /// side of it (`block_bounds_of`), and a source with no key between
    /// `lo` and `hi` is placed by the two alone: the record, a page of its
    /// own out of core, is read only where a key of the source falls
    /// inside (`Options::bounds_by_heads`).
    pub fn head_bracket(&self, rank: usize, lo: &mut Vec<u8>, hi: &mut Vec<u8>) -> bool {
        let Some(prefix) = self.prefix.as_deref() else {
            return false;
        };
        if rank >= self.n || !rank.is_multiple_of(TOP_STRIDE) || prefix.len() != self.pfx {
            return false;
        }
        let h = self.top()[rank / TOP_STRIDE];
        let Some(above) = h.checked_add(1) else {
            return false;
        };
        let kept = HEAD - (h.trailing_zeros() / 8) as usize;
        lo.clear();
        lo.extend_from_slice(prefix);
        lo.extend_from_slice(&h.to_be_bytes()[..kept]);
        hi.clear();
        hi.extend_from_slice(prefix);
        hi.extend_from_slice(&above.to_be_bytes());
        true
    }

    /// The first rank at or past `from` whose key is not below `key`, or
    /// `n`: `rank_below` run along the heads, with the prefix's verdict
    /// and the query's head taken once. A table walks every key of a
    /// piece against a partition's block boundaries when it is made, a
    /// few keys per boundary; per key this is one sequential word.
    pub fn advance_below<'a>(
        &self,
        from: usize,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> usize {
        self.advance_below_to(from, self.n, key, key_at)
    }

    /// `advance_below` stopped at `end`, or at `n` where that is less: the
    /// answer is that rank where every key before it is below `key`.
    #[inline]
    pub(crate) fn advance_below_to<'a>(
        &self,
        from: usize,
        end: usize,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> usize {
        let end = end.min(self.n);
        let Some(prefix) = self.prefix.as_deref() else {
            let mut r = from;
            while r < end && key_at(r).is_some_and(|k| k < key) {
                r += 1;
            }
            return r;
        };
        if self.pfx > 0 {
            let m = self.pfx.min(key.len()).min(prefix.len());
            match cmp_short(&key[..m], &prefix[..m]) {
                std::cmp::Ordering::Less => return from,
                std::cmp::Ordering::Greater => return end,
                std::cmp::Ordering::Equal if m < self.pfx => return from,
                std::cmp::Ordering::Equal => {}
            }
        }
        let hk = head_of(key, self.pfx);
        let mut r = from;
        while r < end {
            let h = self.head(r);
            if h > hk {
                break;
            }
            if h == hk {
                let below = match self.uniform_len {
                    Some(len) => key.len() > len,
                    None => key_at(r).is_some_and(|k| k < key),
                };
                if !below {
                    break;
                }
            }
            r += 1;
        }
        r
    }

    /// This index again over the mapping it has, reading its heads where it
    /// reads them now: for a second segment over the same file, whose index
    /// is then neither mapped nor checked a second time. A copy of the
    /// heads (`set_heads`) is held by whoever holds both. `None` for a
    /// mapping read by the piece.
    pub(crate) fn again(&self) -> Option<OrdIndex> {
        // Taken apart by name, so that a field added is said to be carried
        // or made again here.
        let OrdIndex {
            map,
            advised,
            n,
            pfx,
            uniform_len,
            prefix,
            top_eager,
            // A mapped file's top level is `top_eager`.
            top_late: _,
            heads,
            lim,
        } = self;
        let load = std::sync::atomic::Ordering::Acquire;
        Some(OrdIndex {
            map: map.plain()?,
            advised: std::sync::atomic::AtomicBool::new(advised.load(load)),
            n: *n,
            pfx: *pfx,
            uniform_len: *uniform_len,
            prefix: prefix.clone(),
            top_eager: top_eager.clone(),
            top_late: std::sync::OnceLock::new(),
            heads: std::sync::atomic::AtomicPtr::new(heads.load(load)),
            lim: *lim,
        })
    }

    /// `MADV_RANDOM` for the heads.
    ///
    /// Every access to them is `seek`'s binary search, so this mapping is
    /// random in BOTH of the store's phases -- unlike the segment, whose
    /// advice follows the workload and which `Db::advise` flips. It was
    /// advised by nothing at all until a measurement went looking for a
    /// scan that collapsed once the store outgrew memory: under the
    /// kernel's default readahead a probe fetched a window to consume its
    /// eight bytes, and out of core that cost 12% of scan throughput.
    pub fn advise_random(&self) {
        self.map.advise_random();
        self.advised
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The mapping's pages unmapped from the process
    /// (`Bytes::advise_dontneed`).
    pub fn advise_dontneed(&self) {
        self.map.advise_dontneed();
    }

    /// The file's bytes, mapped.
    pub fn file_bytes(&self) -> u64 {
        self.map.len()
    }

    /// The share of the file a read would find in memory now, asked of its
    /// mapping (`Bytes::resident_share`): zero where the source cannot say.
    pub fn resident_share(&self) -> f64 {
        self.map
            .resident_share(0, self.map.len() as usize)
            .unwrap_or(0.0)
    }

    /// The file mapped into this process's page tables, asked of its
    /// mapping (`Bytes::populate_read`): true where the kernel took the
    /// advice. No byte of it is read here.
    pub fn populate_read(&self) -> bool {
        self.map.populate_read(0, self.map.len() as usize)
    }

    /// The share of the file a read reaches with no fault of the page
    /// tables' now, asked of its mapping (`Bytes::mapped_share`); `None`
    /// where the source will not say.
    pub fn mapped_share(&self) -> Option<f64> {
        self.map.mapped_share(0, self.map.len() as usize)
    }

    /// Whether `advise_random` was called on this mapping.
    pub fn advised(&self) -> bool {
        self.advised.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    #[inline]
    fn head(&self, i: usize) -> u64 {
        if i >= self.lim {
            return self.head_absent(i);
        }
        // SAFETY: `i` is under `lim`, tested above.
        unsafe { self.head_in_memory(i) }
    }

    /// Head `i` read from memory, for a caller that has held `i` under
    /// `lim` itself.
    ///
    /// # Safety
    /// `i < self.lim`.
    #[inline(always)]
    unsafe fn head_in_memory(&self, i: usize) -> u64 {
        debug_assert!(i < self.lim, "head {i} of {} in memory", self.lim);
        let p = self.heads.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: the pointer names `n` heads -- the mapping's, which `open`
        // held to that many, or a copy of exactly those (`set_heads`) --
        // and `i` is one of them, being under `lim`, which is `n` where it
        // is not zero.
        u64::from_be(unsafe { p.add(i * HEAD).cast::<u64>().read_unaligned() })
    }

    /// The heads in memory, `lim` of them, for a search that reads several
    /// under one pin: the pointer loaded once, where `head` loads it a
    /// head. Empty for a mapping read by the piece.
    #[inline]
    fn heads_held(&self) -> &[[u8; HEAD]] {
        if self.lim == 0 {
            return &[];
        }
        let p = self.heads.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: as `head`'s: the pointer names `n` heads (`lim` of them,
        // where `lim` is not zero) for as long as the caller's pin stands,
        // and a head is eight bytes with no alignment of its own.
        unsafe { std::slice::from_raw_parts(p as *const [u8; HEAD], self.lim) }
    }

    /// The address of head `lo`, or one past the last; `None` for a mapping
    /// read by the piece, whose heads are not in memory to point at.
    #[inline]
    fn heads_at(&self, lo: usize) -> Option<*const u8> {
        debug_assert!(lo <= self.n);
        let p = self.heads.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: inside the heads or one past them.
        (!p.is_null()).then(|| unsafe { p.add(lo * HEAD) as *const u8 })
    }

    /// The mapping's heads: what a copy of them is made from. `None` for a
    /// mapping read by the piece, which lends nothing whole and is never
    /// given a copy.
    pub(crate) fn mapped_heads(&self) -> Option<&[u8]> {
        self.map
            .lend_whole_map(lend_seal::Token::new())
            .get(HEADER..HEADER + self.n * HEAD)
            .filter(|_| !self.map.piecewise())
    }

    /// Whether the heads are read from a copy and not from the mapping.
    pub fn heads_owned(&self) -> bool {
        let p = self.heads.load(std::sync::atomic::Ordering::Acquire);
        match self.mapped_heads() {
            Some(m) => !p.is_null() && !std::ptr::eq(p, m.as_ptr()),
            None => false,
        }
    }

    /// The heads read from `p` from here on.
    ///
    /// # Safety
    /// `p` holds a copy of `mapped_heads`, whole before this call, that
    /// stays as it is and allocated until `reset_heads` and past every
    /// reader that may have loaded the pointer before it; the mapping is
    /// one `mapped_heads` answers for.
    pub(crate) unsafe fn set_heads(&self, p: *const u8) {
        debug_assert!(
            self.mapped_heads().is_some(),
            "heads copied for a paged mapping"
        );
        self.heads
            .store(p as *mut u8, std::sync::atomic::Ordering::Release);
    }

    /// The heads read from the mapping again.
    pub(crate) fn reset_heads(&self) {
        if let Some(m) = self.mapped_heads() {
            self.heads
                .store(m.as_ptr() as *mut u8, std::sync::atomic::Ordering::Release);
        }
    }

    /// `seek` within ranks `lo..hi`: the first rank there whose key is
    /// not below `key`, or `hi` when none is. The search runs over the
    /// range's heads alone -- a block's sixty-four are eight lines, hot
    /// after the block's first build -- and reads a key only to break a
    /// tie, as `seek` does. A block's build asked this of the records
    /// before, a gallop and a binary search of parsed keys for each of
    /// the block's overlay keys.
    pub fn seek_in<'a>(
        &self,
        lo: usize,
        hi: usize,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> usize {
        self.seek_in_exact(lo, hi, key, key_at).0
    }

    /// The stride of heads a seek for `key` will search, from the top
    /// level alone (`seek_exact_hint`'s window): `None` where the key does
    /// not carry the common prefix, or the prefix is not learned, since the
    /// seek then reads no head for it. For a reader asking for the stride's
    /// page ahead of the seek (`willneed_heads`).
    /// The stride of the top level whose ranks hold `key`'s floor -- the
    /// last rank whose key is at or below it, or rank 0 below the first --
    /// read off the samples alone, where the key's head lies strictly
    /// between two of them, below the first or above the last: a head
    /// strictly below or above a sample's is a key strictly below or above
    /// that rank's, so the floor is past one sample and before the next.
    /// `None` where the head ties a sample, which only the stride's heads
    /// (and past them the records) can settle, and where the key is not
    /// under the index's prefix.
    pub fn floor_stride(&self, key: &[u8]) -> Option<usize> {
        if self.n == 0 {
            return None;
        }
        if self.pfx > 0 {
            let prefix = self.prefix.as_deref()?;
            if key.len() < self.pfx || key[..self.pfx] != prefix[..self.pfx.min(prefix.len())] {
                return None;
            }
        }
        let h = head_of(key, self.pfx);
        let top = self.top();
        let t = lower_bound(top, h);
        if top.get(t) == Some(&h) {
            return None;
        }
        Some(t.saturating_sub(1))
    }

    pub fn stride_window(&self, key: &[u8]) -> Option<(usize, usize)> {
        if self.n == 0 {
            return None;
        }
        if self.pfx > 0 {
            let prefix = self.prefix.as_deref()?;
            if key.len() < self.pfx || key[..self.pfx] != prefix[..self.pfx.min(prefix.len())] {
                return None;
            }
        }
        let h = head_of(key, self.pfx);
        let t = lower_bound(self.top(), h);
        Some(if t == 0 {
            (0, TOP_STRIDE.min(self.n))
        } else {
            ((t - 1) * TOP_STRIDE + 1, (t * TOP_STRIDE).min(self.n))
        })
    }

    /// The heads of ranks `lo..hi` asked of the kernel ahead of a seek over
    /// them (`Bytes::advise_willneed`), nothing where their first page is
    /// resident already (`Bytes::resident_at`): the bytes submitted. A
    /// settle resolving a burst's keys out of core faulted a page of heads
    /// a key, ten to fourteen thousand in a row on one thread.
    pub fn willneed_heads(&self, lo: usize, hi: usize) -> usize {
        let hi = hi.min(self.n);
        if lo >= hi || self.heads_owned() {
            return 0;
        }
        let off = (HEADER + lo * HEAD) as u64;
        if self.map.resident_at(off) == Some(true) {
            return 0;
        }
        self.map.advise_willneed(off, (hi - lo) * HEAD)
    }

    /// Whether every page of the heads is in memory now, by one question
    /// of the mapping (`Bytes::resident_share`, one `mincore` for a mapped
    /// file): what a reader about to ask for the heads a run or a stride at
    /// a time looks at first, since each of those asks reads its own
    /// page's residency with a call of its own (`willneed_heads`), and over
    /// an index that is resident whole they are calls and nothing else.
    /// False where the source will not say.
    pub fn heads_all_resident(&self) -> bool {
        if self.n == 0 || self.heads_owned() {
            return true;
        }
        self.map.resident_share(HEADER as u64, self.n * HEAD) == Some(1.0)
    }

    /// Every head asked of the kernel, resident or not: for a release under
    /// the hot-raw policy, which brings the index back whole. The bytes
    /// submitted.
    pub fn willneed_heads_all(&self) -> usize {
        if self.n == 0 || self.heads_owned() {
            return 0;
        }
        self.map.advise_willneed(HEADER as u64, self.n * HEAD)
    }

    /// The page of `page` bytes holding the head of `rank`, and the first
    /// rank whose head is on the page after it: a settle's asks for the
    /// heads coalesce by page (`willneed_heads`).
    pub fn head_page(&self, rank: usize, page: usize) -> usize {
        (HEADER + rank * HEAD) / page
    }

    pub fn page_end(&self, rank: usize, page: usize) -> usize {
        ((self.head_page(rank, page) + 1) * page)
            .saturating_sub(HEADER)
            .div_ceil(HEAD)
    }

    /// `seek_in`, and whether the key at the rank it answers is `key`
    /// where the heads can say: `Some(true)` for the key itself;
    /// `Some(false)` for a rank whose head differs from the query's, for
    /// one that ties it where a head is a whole key and the query is not
    /// that key, and for `hi`; `None` where only the record could say,
    /// which the caller then reads. A block's build asks this for each
    /// overlay key's cut and read the record at the cut for the compare
    /// the emit needs, a page a sparse build touches for nothing else:
    /// under a bound a major fault per overlay key, a quarter more faults
    /// over the ten-percent lag pass at ten million keys, for an answer
    /// the heads had.
    pub fn seek_in_exact<'a>(
        &self,
        lo: usize,
        hi: usize,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> (usize, Option<bool>) {
        let hi = hi.min(self.n);
        if lo >= hi {
            return (hi, Some(false));
        }
        // A query without the common prefix is below or above every key,
        // as `seek` decides it; below is `lo` here, above is `hi`, and
        // neither rank's key is the query.
        if self.pfx > 0 {
            let m = self.pfx.min(key.len());
            let learned = self.prefix.as_deref();
            let first = match learned {
                Some(p) => p,
                None => match key_at(0) {
                    Some(k) => k,
                    None => return (lo, Some(false)),
                },
            };
            let m = m.min(first.len());
            match cmp_short(&key[..m], &first[..m]) {
                std::cmp::Ordering::Less => return (lo, Some(false)),
                std::cmp::Ordering::Greater => return (hi, Some(false)),
                std::cmp::Ordering::Equal if m < self.pfx => return (lo, Some(false)),
                std::cmp::Ordering::Equal => {}
            }
        }
        let h = head_of(key, self.pfx);
        // Heads in memory are searched as the slice they are, the pointer
        // loaded once and the window bounded once (`heads_held`): through
        // `head` the search paid a test of the bound a probe and a call
        // that returns behind it. A mapping read by the piece holds none,
        // and is searched a head at a time.
        let held = self.heads_held();
        let a = if hi <= held.len() {
            let (mut a, mut b) = (lo, hi);
            while a < b {
                let m = (a + b) / 2;
                // SAFETY: `lo <= a <= m < b <= hi <= held.len()`.
                if u64::from_be_bytes(*unsafe { held.get_unchecked(m) }) < h {
                    a = m + 1;
                } else {
                    b = m;
                }
            }
            a
        } else {
            let (mut a, mut b) = (lo, hi);
            while a < b {
                let m = (a + b) / 2;
                if self.head(m) < h {
                    a = m + 1;
                } else {
                    b = m;
                }
            }
            a
        };
        if a >= hi || self.head(a) != h {
            // No head in the window ties the query: a head is a function
            // of its key's bytes, so the key at `a`, if the window has
            // one, is not the query.
            return (a, Some(false));
        }
        if let Some(len) = self.uniform_len {
            // A head is a whole key: a query of the keys' length that ties
            // one is that key, a shorter one a proper prefix of it, and a
            // longer one is above every key with this head.
            return if key.len() <= len {
                (a, Some(key.len() == len))
            } else {
                (self.run_end(h, a).min(hi), Some(false))
            };
        }
        let (mut a, mut b) = (a, self.run_end(h, a).min(hi));
        while a < b {
            let m = (a + b) / 2;
            match key_at(m) {
                Some(k) if k < key => a = m + 1,
                _ => b = m,
            }
        }
        (a, if a >= hi { Some(false) } else { None })
    }

    /// The end of the run of heads equal to `h` that starts at `from`.
    ///
    /// Galloping, not a binary search over the whole array. A run is one
    /// entry long whenever the head separates the keys, which is the usual
    /// case and is every case in the suite -- and a seek for a key that is
    /// PRESENT always reaches here, because its head necessarily matches.
    /// Searching the whole array for the end of a run of one made every such
    /// seek pay the binary search twice: measured, a seek that should cost
    /// one search over the heads plus one key comparison was costing about
    /// three times that.
    #[inline]
    fn run_end(&self, h: u64, from: usize) -> usize {
        let mut lo = from;
        let mut step = 1usize;
        loop {
            let p = from.saturating_add(step);
            if p >= self.n || self.head(p) != h {
                break;
            }
            lo = p;
            step *= 2;
        }
        let mut hi = from.saturating_add(step).min(self.n);
        let mut a = lo + 1;
        while a < hi {
            let m = (a + hi) / 2;
            if self.head(m) == h {
                a = m + 1;
            } else {
                hi = m;
            }
        }
        a
    }

    /// The first rank whose key is not less than `key` -- what `Blob::seek`
    /// answers.
    ///
    /// `key_at` reads the segment's own key at a rank, and is asked only
    /// where heads tie. Eight bytes past the common prefix separate every
    /// key in any distribution that is not adversarial, so the usual seek is
    /// the head search alone; where they do not separate, a second binary
    /// search over the run of equal heads resolves it and the answer is
    /// exact either way.
    pub fn seek<'a>(&self, key: &[u8], key_at: impl Fn(usize) -> Option<&'a [u8]>) -> usize {
        self.seek_exact(key, key_at).0
    }

    /// `seek`, and whether the key at the rank is `key` itself when the
    /// heads alone can say: `Some` when every key is one length no longer
    /// than a head, where a head that ties the query is the query, and
    /// `None` where the segment's records would have to be read to tell.
    /// A scan's start asked the segment for the key at the rank to learn
    /// which block owns it, a record read on a cold line every scan.
    pub fn seek_exact<'a>(
        &self,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> (usize, Option<bool>) {
        self.seek_exact_hint(key, key_at, |_, _| {})
    }

    /// `seek_exact`, telling `on_window` the stride window `(lo, hi)` the
    /// answer lies in -- `lo..=hi`, one stride at most, `(0, 0)` for a
    /// query below every sample -- at the moment the window's heads are
    /// asked for and before any is read, so a caller can ask for what it
    /// will read next by the window alone: the partition's directory
    /// words for those ranks, a fill that otherwise waits behind the
    /// heads' (the engine's scan seek). A query outside the common
    /// prefix is answered from the prefix with no window and no call;
    /// so is an empty index.
    pub fn seek_exact_hint<'a>(
        &self,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
        on_window: impl FnOnce(usize, usize),
    ) -> (usize, Option<bool>) {
        if self.n == 0 {
            return (0, Some(false));
        }
        if let Some(end) = self.outside_prefix(key, &key_at) {
            return end;
        }
        let h = head_of(key, self.pfx);
        // The samples below the query: the answer lies past the last of
        // them and no further than the next, so the search over the heads
        // runs within one stride.
        // A binary search whose step is a select and not a branch: the
        // branch form mispredicted about half its eleven steps over the
        // 2,300 samples of a partition at 300k keys, and each miss cost
        // what a step costs three times over.
        let t = lower_bound(self.top(), h);
        // No sample below the query is the first head at or above it. Past
        // the last sample below it, the search runs to the next sample and
        // lands on it when every head between is below.
        let (mut lo, hi) = if t == 0 {
            (0, 0)
        } else {
            ((t - 1) * TOP_STRIDE + 1, (t * TOP_STRIDE).min(self.n))
        };
        // The stride's eight lines together: the search below probes
        // three of them one after another, each a miss on a cold
        // partition, and issued at once they cost one.
        if lo < hi {
            if let Some(heads) = self.heads_at(lo) {
                crate::db::prefetch_lines(heads, (hi - lo) * HEAD);
            }
        }
        on_window(lo, hi);
        // The stride's heads searched with a mask a step, as the top
        // level is: the branch form mispredicted about half its steps.
        let base = lo;
        lo = base + crate::db::select_lower_bound(hi - lo, |i| self.head(base + i) < h);
        self.exact_at(lo, h, key, key_at)
    }

    /// `seek_exact` for a query expected at or past rank `from`, the
    /// answer to the query before it in key order: the heads are galloped
    /// from there -- probes one, two, four past it, each twice as far,
    /// until one is not below the query -- and searched inside that span,
    /// so each of a run of queries in key order costs about two log of its
    /// distance from the last in probes, over heads the last search left
    /// warm, where a seek from the top reads a stride's eight lines cold.
    /// The settle resolved each of a batch's keys to its block with a seek
    /// from the top, in arrival order, a cold stride a key: a quarter of
    /// the upkeep thread's time over a dense burst. A query below `from`,
    /// or one whose head ties the head before `from`, takes the full
    /// seek, so the answer is `seek_exact`'s from any rank.
    pub fn seek_exact_from<'a>(
        &self,
        from: usize,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> (usize, Option<bool>) {
        if from == 0 || from >= self.n {
            return self.seek_exact(key, key_at);
        }
        if let Some(end) = self.outside_prefix(key, &key_at) {
            return end;
        }
        let h = head_of(key, self.pfx);
        // The answer is at or past `from` only where the head before it
        // is below the query; a head there that ties or exceeds it puts
        // the answer at or before `from`, which the full seek finds.
        if self.head(from - 1) >= h {
            return self.seek_exact(key, key_at);
        }
        let lo = if self.head(from) >= h {
            from
        } else {
            let mut lo = from;
            let mut step = 1usize;
            let hi = loop {
                let p = lo + step;
                if p >= self.n {
                    break self.n;
                }
                if self.head(p) < h {
                    lo = p;
                    step *= 2;
                } else {
                    break p;
                }
            };
            // `head(lo) < h`, and `head(hi)` is not, or `hi` is the end:
            // the answer is in `lo + 1..=hi`.
            let base = lo + 1;
            base + crate::db::select_lower_bound(hi - base, |i| self.head(base + i) < h)
        };
        self.exact_at(lo, h, key, key_at)
    }

    /// The stride a seek for `key` will search, found from the top level
    /// in memory and its lines asked of the core, for a caller that
    /// resolves a batch of keys in key order and can name each key's
    /// stride a few keys before it seeks it: the lines then arrive while
    /// the keys before are resolved, and `seek_exact_planned` searches
    /// them with nothing to wait for. The gallop from the last answer
    /// (`seek_exact_from`) reads a line a probe once the keys stand more
    /// than a stride apart, a dozen probes one after another for keys a
    /// few thousand ranks apart, each waiting on the one before.
    ///
    /// `t` is the caller's, the top-level position the key before it in
    /// key order planned at (anything past the top level for none): a key
    /// in the same stride plans with two compares and asks for nothing,
    /// its lines asked for already. `None` where the seek answers without
    /// the heads or cannot be planned from memory -- an empty index, a
    /// query outside the common prefix, a prefix not learned -- and the
    /// caller seeks as it did.
    #[inline]
    pub fn plan_seek(&self, key: &[u8], t: &mut usize) -> Option<SeekPlan> {
        // An empty top level is an index of no keys for a mapped file, the
        // test this made of `n` before a mapping read by the piece left it
        // empty until its first seek (`top`): one test for both, and the
        // second kind planned out of line (`plan_seek_late`), so that a
        // caller this is inlined into keeps no call that returns.
        if self.top_eager.is_empty() {
            return self.plan_seek_late(key, t);
        }
        self.plan_over(&self.top_eager, key, t)
    }

    /// `plan_seek` for an index with no top level read at its open: none
    /// for an index of no keys, and the level read at the first seek for
    /// a mapping read by the piece (`top_late`).
    #[cold]
    #[inline(never)]
    fn plan_seek_late(&self, key: &[u8], t: &mut usize) -> Option<SeekPlan> {
        if self.n == 0 {
            return None;
        }
        self.plan_over(self.top_late(), key, t)
    }

    /// `plan_seek` over the top level `top`.
    #[inline(always)]
    fn plan_over(&self, top: &[u64], key: &[u8], t: &mut usize) -> Option<SeekPlan> {
        if self.pfx > 0 {
            let prefix = self.prefix.as_deref()?;
            if key.len() < self.pfx
                || prefix.len() < self.pfx
                || cmp_short(&key[..self.pfx], &prefix[..self.pfx]) != std::cmp::Ordering::Equal
            {
                return None;
            }
        }
        let h = head_of(key, self.pfx);
        let was = *t;
        let same = was < top.len() && top[was] >= h && (was == 0 || top[was - 1] < h);
        let at = if same { was } else { lower_bound(top, h) };
        *t = at;
        // `seek_exact_hint`'s window: nothing to search below the first
        // sample, and otherwise the heads past the last sample below the
        // query up to the next sample or the end.
        let (lo, hi) = if at == 0 {
            (0, 0)
        } else {
            ((at - 1) * TOP_STRIDE + 1, (at * TOP_STRIDE).min(self.n))
        };
        if !same && lo < hi {
            if let Some(heads) = self.heads_at(lo) {
                crate::db::prefetch_lines(heads, (hi - lo) * HEAD);
            }
        }
        Some(SeekPlan {
            lo: lo as u32,
            hi: hi as u32,
            head: h,
        })
    }

    /// `seek_exact` for a key whose stride `plan_seek` named on this
    /// index: the stride's heads searched, and the answer from there as
    /// every seek gives it.
    pub fn seek_exact_planned<'a>(
        &self,
        plan: SeekPlan,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> (usize, Option<bool>) {
        let h = plan.head;
        debug_assert_eq!(h, head_of(key, self.pfx), "a plan is its own key's");
        // The heads of a mapped file are in memory, every one of them
        // (`lim` is `n`), and are read here with a bound that cannot fail
        // and panics if it does; a mapping read by the piece, whose heads
        // are asked for by a call that returns (`head_absent`), is sought
        // out of line (`seek_planned_by_piece`). Kept in the function a
        // settle inlines this into, the call that returns cost the settle
        // instructions a key in values it kept across the call.
        if self.lim == 0 {
            return self.seek_planned_by_piece(plan, key, key_at);
        }
        let heads = self.heads_held();
        debug_assert!(
            plan.lo <= plan.hi && plan.hi as usize <= heads.len(),
            "a plan's stride ends before it begins or past the heads"
        );
        let (base, hi) = (plan.lo as usize, (plan.hi as usize).min(heads.len()));
        let stride = &heads[base.min(hi)..hi];
        let lo = base
            + crate::db::select_lower_bound(stride.len(), |i| {
                debug_assert!(i < stride.len(), "a probe past the stride");
                // SAFETY: `select_lower_bound` probes below its `n`, the
                // stride's length, and nowhere else.
                u64::from_be_bytes(*unsafe { stride.get_unchecked(i) }) < h
            });
        // `exact_at`'s test of the head at `lo`, over the heads in hand:
        // `lim` is `n`, so the one bound is both of its tests.
        match heads.get(lo) {
            Some(x) if u64::from_be_bytes(*x) == h => self.exact_tied(lo, h, key, key_at),
            _ => (lo, Some(false)),
        }
    }

    /// `seek_exact_planned` for a mapping read by the piece.
    #[cold]
    #[inline(never)]
    fn seek_planned_by_piece<'a>(
        &self,
        plan: SeekPlan,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> (usize, Option<bool>) {
        let h = plan.head;
        let (base, hi) = (plan.lo as usize, (plan.hi as usize).min(self.n));
        let lo = base + crate::db::select_lower_bound(hi - base, |i| self.head(base + i) < h);
        self.exact_at(lo, h, key, key_at)
    }

    /// The heads order only keys that carry the common prefix. A query
    /// that does not is above or below every key, and its own first
    /// bytes against the prefix say which; its bytes after the prefix,
    /// which the heads are, say nothing. The prefix is read off the first
    /// key, which every key starts with. A first key the segment will not
    /// resolve sorts the query below everything, widening the answer the
    /// way the record search does with damage. `None` for a query that
    /// carries the prefix, which the heads then order.
    fn outside_prefix<'a>(
        &self,
        key: &[u8],
        key_at: &impl Fn(usize) -> Option<&'a [u8]>,
    ) -> Option<(usize, Option<bool>)> {
        if self.pfx == 0 {
            return None;
        }
        let m = self.pfx.min(key.len());
        let learned = self.prefix.as_deref();
        let first = match learned {
            Some(p) => p,
            None => match key_at(0) {
                Some(k) => k,
                None => return Some((0, Some(false))),
            },
        };
        let m = m.min(first.len());
        match cmp_short(&key[..m], &first[..m]) {
            std::cmp::Ordering::Less => Some((0, Some(false))),
            std::cmp::Ordering::Greater => Some((self.n, Some(false))),
            std::cmp::Ordering::Equal if m < self.pfx => Some((0, Some(false))),
            std::cmp::Ordering::Equal => None,
        }
    }

    /// The seek's answer from `lo`, the first rank whose head is not below
    /// the query's `h`: the rank, and whether the key there is the query,
    /// from the heads where they can say and the records where they must.
    fn exact_at<'a>(
        &self,
        lo: usize,
        h: u64,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> (usize, Option<bool>) {
        if lo >= self.n || self.head(lo) != h {
            // No head ties the query, and equal keys have equal heads: the
            // key at the rank is not the query.
            return (lo, Some(false));
        }
        self.exact_tied(lo, h, key, key_at)
    }

    /// `exact_at` where the head at `lo` ties the query's.
    #[inline(always)]
    fn exact_tied<'a>(
        &self,
        lo: usize,
        h: u64,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> (usize, Option<bool>) {
        if let Some(len) = self.uniform_len {
            // A head is a whole key. A query no longer than the keys that
            // ties one is that key or a proper prefix of it, so not below
            // it; a longer query has the key with this head as a proper
            // prefix, so is above it.
            return if key.len() <= len {
                (lo, Some(key.len() == len))
            } else {
                (self.run_end(h, lo), Some(false))
            };
        }
        let (mut a, mut b) = (lo, self.run_end(h, lo));
        while a < b {
            let m = (a + b) / 2;
            // A rank the segment will not resolve sorts as "not less", the
            // same rule the record search uses, so damage widens the answer
            // rather than moving it.
            match key_at(m) {
                Some(k) if k < key => a = m + 1,
                _ => b = m,
            }
        }
        (a, None)
    }

    /// Where `key` stands by its head and by the records that read, for a
    /// seek that stopped at one that does not: a search that asks the next
    /// record that reads in a lost one's place.
    #[cold]
    #[inline(never)]
    pub(crate) fn place_past_lost<'a>(
        &self,
        key: &[u8],
        key_at: impl Fn(usize) -> Option<&'a [u8]>,
    ) -> Stands {
        if let Some((rank, _)) = self.outside_prefix(key, &key_at) {
            return Stands::At(rank, false);
        }
        let h = head_of(key, self.pfx);
        let lo = crate::db::select_lower_bound(self.n, |i| self.head(i) < h);
        if lo >= self.n || self.head(lo) != h {
            return Stands::At(lo, false);
        }
        let end = self.run_end(h, lo);
        let reads = |from: usize, to: usize| (from..to).find_map(|r| key_at(r).map(|k| (r, k)));
        // `a` is past every record that reads and is below the key.
        let (mut a, mut b) = (lo, end);
        while a < b {
            let m = a + (b - a) / 2;
            match reads(m, b) {
                Some((r, k)) if k < key => a = r + 1,
                _ => b = m,
            }
        }
        match reads(a, end) {
            _ if a == end => Stands::At(a, false),
            Some((r, k)) if k == key => Stands::At(r, true),
            Some((r, _)) if r == a => Stands::At(a, false),
            Some((r, _)) => Stands::Among(a..r),
            None => Stands::Among(a..end),
        }
    }
}

/// Where a key stands in a segment some of whose records do not read
/// (`OrdIndex::place_past_lost`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stands {
    /// At this rank, the first not below it, and whether the key there is it.
    At(usize, bool),
    /// At one of these ranks, none of whose records reads, or just past them.
    Among(std::ops::Range<usize>),
}

/// Two slices of one short length compared in place, a word at a time
/// and then a byte: the prefix compare at every seek is of a dozen bytes,
/// and `<[u8]>::cmp` answered it through `memcmp`, a hundred instructions
/// of call and dispatch for one word compare.
fn cmp_short(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    debug_assert_eq!(a.len(), b.len());
    let n = a.len().min(b.len());
    let word =
        |s: &[u8], i: usize| u64::from_be_bytes(s[i..i + 8].try_into().expect("eight bytes"));
    let mut i = 0usize;
    while i + 8 <= n {
        let (x, y) = (word(a, i), word(b, i));
        if x != y {
            return x.cmp(&y);
        }
        i += 8;
    }
    if i < n {
        if n >= 8 {
            // The tail as the last word, overlapping bytes already equal:
            // the first byte that differs is past them, so the word's
            // order is the tail's.
            let (x, y) = (word(a, n - 8), word(b, n - 8));
            if x != y {
                return x.cmp(&y);
            }
        } else {
            while i < n {
                if a[i] != b[i] {
                    return a[i].cmp(&b[i]);
                }
                i += 1;
            }
        }
    }
    a.len().cmp(&b.len())
}

/// The first index in `a`, sorted, whose value is not below `h`, or
/// `a.len()`: `partition_point(|&s| s < h)`, with the step a select.
fn lower_bound(a: &[u64], h: u64) -> usize {
    crate::db::select_lower_bound(a.len(), |i| a[i] < h)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The head read as one word where the key has a whole head past the
    /// prefix is the head the byte copy makes, at every key length around
    /// the head's width and every prefix up to past the key's end.
    #[test]
    fn a_heads_word_read_is_its_byte_copy() {
        let copied = |key: &[u8], pfx: usize| -> u64 {
            let mut h = [0u8; HEAD];
            let from = pfx.min(key.len());
            let n = (key.len() - from).min(HEAD);
            h[..n].copy_from_slice(&key[from..from + n]);
            u64::from_be_bytes(h)
        };
        let key: Vec<u8> = (0..40u8).map(|b| b.wrapping_mul(37) ^ 0xA5).collect();
        for len in 0..key.len() {
            for pfx in 0..len + 3 {
                assert_eq!(
                    head_of(&key[..len], pfx),
                    copied(&key[..len], pfx),
                    "a key of {len} bytes past a prefix of {pfx}"
                );
            }
        }
    }

    #[test]
    fn the_short_compare_answers_as_the_slice_compare_does() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for n in [0usize, 1, 3, 7, 8, 9, 12, 15, 16, 17, 24, 31] {
            for _ in 0..300 {
                let a: Vec<u8> = (0..n).map(|_| (next() % 3) as u8).collect();
                let mut b = a.clone();
                if n > 0 && next() % 2 == 0 {
                    let i = (next() as usize) % n;
                    b[i] = (next() % 3) as u8;
                }
                assert_eq!(
                    cmp_short(&a, &b),
                    a.as_slice().cmp(b.as_slice()),
                    "{a:?} {b:?}"
                );
            }
        }
    }

    #[test]
    fn the_select_search_answers_as_partition_point_does() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for n in [0usize, 1, 2, 3, 7, 64, 65, 1000, 2301] {
            let mut a: Vec<u64> = (0..n).map(|_| next() % 5000).collect();
            a.sort_unstable();
            for _ in 0..200 {
                let h = next() % 5200;
                assert_eq!(
                    super::lower_bound(&a, h),
                    a.partition_point(|&s| s < h),
                    "n {n} h {h}"
                );
            }
            for &h in a.iter().take(50) {
                assert_eq!(super::lower_bound(&a, h), a.partition_point(|&s| s < h));
                assert_eq!(
                    super::lower_bound(&a, h + 1),
                    a.partition_point(|&s| s < h + 1)
                );
            }
        }
    }

    fn build(keys: &[&[u8]]) -> Vec<u8> {
        let mut b = Builder::new();
        for k in keys {
            b.push(k);
        }
        b.finish()
    }

    fn lower_bound(keys: &[&[u8]], key: &[u8]) -> usize {
        keys.partition_point(|k| *k < key)
    }

    /// The segment's role in a seek: the key at a rank.
    fn resolver<'a>(keys: &'a [&'a [u8]]) -> impl Fn(usize) -> Option<&'a [u8]> + 'a {
        move |i: usize| keys.get(i).copied()
    }

    fn write(bytes: &[u8], name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("ordidx-{name}-{}", std::process::id()));
        std::fs::write(&p, bytes).expect("write");
        p
    }

    /// An index whose checksum holds over facts that do not lie where the
    /// header says they must -- straight after heads that start straight
    /// after the header, and up to the checksum -- is refused: a check
    /// behind the checksum, held to firing by forging the checksum over
    /// each misplacement (`facts_fill`, `facts_span`). The index as written
    /// opens, and its facts read back (`read_facts`).
    #[test]
    fn a_forged_index_whose_facts_do_not_lie_after_its_heads_is_refused() {
        let owned: Vec<Vec<u8>> = (0u32..100)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let whole = with_facts(build(&keys), b"the facts of a piece");
        let p = write(&whole, "facts-whole");
        assert!(
            OrdIndex::open(&p, keys.len()).is_ok(),
            "as written it opens"
        );
        assert_eq!(
            read_facts(&p),
            Some((b"the facts of a piece".to_vec(), keys.len())),
            "its facts read back"
        );
        let _ = std::fs::remove_file(&p);
        let word = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let forge = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = whole.clone();
            f(&mut b);
            let body = b.len() - 4;
            let c = crc32(&b[..body]);
            b[body..].copy_from_slice(&c.to_le_bytes());
            b
        };
        let set =
            |b: &mut Vec<u8>, at: usize, v: u64| b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        let forged: [(&str, Vec<u8>); 5] = [
            (
                "heads past the header",
                forge(&|b| set(b, 24, HEADER as u64 + 8)),
            ),
            (
                "heads and facts past the header",
                forge(&|b| {
                    set(b, 24, HEADER as u64 + 8);
                    let at = word(b, FACTS_AT);
                    set(b, FACTS_AT, at + 8);
                    let len = word(b, FACTS_LEN_AT);
                    set(b, FACTS_LEN_AT, len - 8);
                }),
            ),
            (
                "facts past the heads",
                forge(&|b| {
                    let at = word(b, FACTS_AT);
                    set(b, FACTS_AT, at + 8);
                    let len = word(b, FACTS_LEN_AT);
                    set(b, FACTS_LEN_AT, len - 8);
                }),
            ),
            (
                "facts short of the checksum",
                forge(&|b| {
                    let len = word(b, FACTS_LEN_AT);
                    set(b, FACTS_LEN_AT, len - 1);
                }),
            ),
            ("facts of no length", forge(&|b| set(b, FACTS_LEN_AT, 0))),
        ];
        for (what, bytes) in forged {
            let p = write(&bytes, "facts-forged");
            assert!(OrdIndex::open(&p, keys.len()).is_err(), "{what} opened");
            let _ = std::fs::remove_file(&p);
        }
    }

    fn check_all(keys: &[&[u8]], name: &str) {
        let p = write(&build(keys), name);
        let idx = OrdIndex::open(&p, keys.len()).expect("opens");
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(
                idx.seek(k, resolver(keys)),
                lower_bound(keys, k),
                "present {i}"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// `seek_in_exact` answers `seek_in`'s rank, which is the window's
    /// lower bound, and says whether the key at it is the query wherever
    /// the heads can: always over keys of one length, and never wrongly
    /// over keys of two lengths whose heads tie, where it leaves the
    /// records to say.
    #[test]
    fn the_top_level_answers_a_strides_first_key_as_the_records_do() {
        let uniform: Vec<Vec<u8>> = (0..3000u32)
            .map(|i| format!("k{:08}", i * 3).into_bytes())
            .collect();
        let mut mixed = uniform.clone();
        mixed.push(b"k00000001extra".to_vec());
        for (name, mut keys) in [("uniform", uniform), ("mixed", mixed)] {
            keys.sort();
            let refs: Vec<&[u8]> = keys.iter().map(|k| k.as_slice()).collect();
            let p = write(&build(&refs), &format!("top-keys-{name}"));
            let mut idx = OrdIndex::open(&p, refs.len()).expect("opens");
            let mut buf = Vec::new();
            // The prefix unlearned: nothing is answered.
            assert!(idx.top_key_at(0, &mut buf).is_none(), "{name}");
            idx.learn_prefix(refs[0]);
            for (r, want) in refs.iter().enumerate() {
                let got = idx.top_key_at(r, &mut buf).map(<[u8]>::to_vec);
                match got {
                    Some(k) => {
                        assert_eq!(name, "uniform", "a mixed index answers nothing");
                        assert_eq!(r % TOP_STRIDE, 0, "only a stride's first rank: {r}");
                        assert_eq!(k.as_slice(), *want, "rank {r}");
                    }
                    None => assert!(name == "mixed" || r % TOP_STRIDE != 0, "{name} rank {r}"),
                }
            }
            assert!(
                idx.top_key_at(refs.len(), &mut buf).is_none(),
                "past the end"
            );
            std::fs::remove_file(&p).ok();
        }
    }

    #[test]
    fn a_heads_page_ends_where_the_next_begins() {
        let keys: Vec<Vec<u8>> = (0..3000u32)
            .map(|i| format!("k{i:08}").into_bytes())
            .collect();
        let refs: Vec<&[u8]> = keys.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&refs), "head-pages");
        let idx = OrdIndex::open(&p, refs.len()).expect("opens");
        for page in [4096usize, 16384] {
            for rank in (0..refs.len()).step_by(7).chain([0, 1, refs.len() - 1]) {
                let end = idx.page_end(rank, page);
                assert!(
                    end > rank,
                    "the end is past the rank: {rank} {end} at {page}"
                );
                assert_eq!(
                    idx.head_page(end - 1, page),
                    idx.head_page(rank, page),
                    "{rank} {page}"
                );
                assert_eq!(
                    idx.head_page(end, page),
                    idx.head_page(rank, page) + 1,
                    "{rank} {page}"
                );
            }
        }
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn the_windowed_seek_says_whether_its_rank_is_the_key() {
        let uniform: Vec<Vec<u8>> = (0..300u32)
            .map(|i| format!("k{:08}", i * 7).into_bytes())
            .collect();
        let mut mixed = uniform.clone();
        for i in (0..300u32).step_by(5) {
            for j in 1..=3u32 {
                mixed.push(format!("k{:08}{:08}", i * 7, j).into_bytes());
            }
        }
        for (name, mut keys) in [("uniform", uniform), ("mixed", mixed)] {
            keys.sort();
            keys.dedup();
            let refs: Vec<&[u8]> = keys.iter().map(|k| k.as_slice()).collect();
            let p = write(&build(&refs), &format!("seek-in-exact-{name}"));
            let idx = OrdIndex::open(&p, refs.len()).expect("opens");
            assert_eq!(idx.uniform_len.is_some(), name == "uniform", "{name}");
            let n = refs.len();
            let mut probes: Vec<Vec<u8>> = keys.clone();
            probes.extend(keys.iter().map(|k| [k.as_slice(), b"+"].concat()));
            probes.extend(keys.iter().map(|k| k[..k.len() - 1].to_vec()));
            probes.extend([b"a".to_vec(), b"zzz".to_vec(), b"k0".to_vec(), Vec::new()]);
            let mut said = 0usize;
            let mut left = 0usize;
            for lo in (0..=n).step_by(23) {
                for hi in (lo..=n).step_by(41).chain([n, lo]) {
                    for q in &probes {
                        let (r, exact) = idx.seek_in_exact(lo, hi, q, resolver(&refs));
                        let want = lo + refs[lo..hi].partition_point(|k| *k < q.as_slice());
                        let q = String::from_utf8_lossy(q);
                        assert_eq!(r, want, "{name}: [{lo}, {hi}) {q}");
                        assert_eq!(
                            r,
                            idx.seek_in(lo, hi, q.as_bytes(), resolver(&refs)),
                            "{name}: [{lo}, {hi}) {q}: the two seeks agree"
                        );
                        let is = r < hi && refs[r] == q.as_bytes();
                        match exact {
                            Some(e) => {
                                said += 1;
                                assert_eq!(e, is, "{name}: [{lo}, {hi}) {q}");
                            }
                            None => {
                                left += 1;
                                assert_eq!(name, "mixed", "[{lo}, {hi}) {q}: whole heads say");
                            }
                        }
                    }
                }
            }
            assert!(said > 0, "{name}: the heads said something");
            assert_eq!(
                left > 0,
                name == "mixed",
                "{name}: ties left to the records"
            );
            let _ = std::fs::remove_file(&p);
        }
    }

    /// `seek_exact_from` answers as `seek_exact` does from every rank,
    /// those past the answer included: the settle's resolve in key order
    /// relies on the ranks before the answer, and a tie among the sixteen
    /// bytes it sorts by on the full seek the others fall back to.
    fn check_from(keys: &[&[u8]], probes: &[&[u8]], name: &str) {
        let p = write(&build(keys), name);
        let idx = OrdIndex::open(&p, keys.len()).expect("opens");
        let n = keys.len();
        let froms: Vec<usize> = (0..=n)
            .step_by(37)
            .chain([1, n.saturating_sub(1), n])
            .collect();
        for k in keys.iter().chain(probes) {
            let want = idx.seek_exact(k, resolver(keys));
            for &from in &froms {
                assert_eq!(
                    idx.seek_exact_from(from, k, resolver(keys)),
                    want,
                    "{name}: from {from}, key {:?}",
                    String::from_utf8_lossy(k)
                );
            }
        }
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_seek_from_a_rank_answers_as_the_seek_does() {
        let digits: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{:016}", i * 3).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = digits.iter().map(|k| k.as_slice()).collect();
        let between: Vec<Vec<u8>> = (0u32..700)
            .map(|i| format!("{:016}", i * 9 + 1).into_bytes())
            .collect();
        let probes: Vec<&[u8]> = between.iter().map(|k| k.as_slice()).collect();
        check_from(&keys, &probes, "from-digits");
        let tied: Vec<Vec<u8>> = (0u32..300)
            .map(|i| {
                let mut k = vec![b'x'; 40];
                k.extend_from_slice(format!("{i:06}").as_bytes());
                k
            })
            .collect();
        let keys: Vec<&[u8]> = tied.iter().map(|k| k.as_slice()).collect();
        let longer: Vec<u8> = {
            let mut k = vec![b'x'; 40];
            k.extend_from_slice(b"000150a");
            k
        };
        check_from(&keys, &[b"x", longer.as_slice(), b"zz"], "from-headtie");
    }

    /// A plan's stride begins at or before it ends and within the heads:
    /// `plan_seek` makes no other, and the planned seek holds it to that in
    /// a checked build, where its slice of the heads would otherwise read a
    /// disordered plan as an empty stride, or one past the heads as a stride
    /// cut to them, and answer as if the plan were another.
    #[test]
    #[cfg(debug_assertions)]
    fn a_plan_out_of_order_or_past_the_heads_is_refused_in_a_checked_build() {
        let owned: Vec<Vec<u8>> = (0u32..1_000)
            .map(|i| format!("{:016}", i * 3).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "planned-disordered");
        let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
        idx.learn_prefix(keys[0]);
        let key = keys[500];
        let mut t = usize::MAX;
        let good = idx.plan_seek(key, &mut t).expect("a mapped index plans");
        assert!(good.lo <= good.hi, "plan_seek's own plan is in order");
        let bad = SeekPlan {
            lo: good.hi + 5,
            hi: good.hi,
            head: good.head,
        };
        let past = SeekPlan {
            lo: good.lo,
            hi: keys.len() as u32 + 10,
            head: good.head,
        };
        for (plan, what) in [
            (bad, "ends before it begins"),
            (past, "ends past the heads"),
        ] {
            let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                idx.seek_exact_planned(plan, key, |_| None)
            }));
            assert!(
                refused.is_err(),
                "a plan whose stride {what} was searched as a stride cut to the heads"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// A mapped index of no keys plans no seek (`plan_seek`'s `None`), and
    /// its seek answers rank zero.
    #[test]
    fn an_index_of_no_keys_plans_nothing() {
        let p = write(&build(&[]), "planned-empty");
        let idx = OrdIndex::open(&p, 0).expect("opens");
        let mut t = usize::MAX;
        for k in [&b""[..], b"k", b"0000000000000000"] {
            assert!(
                idx.plan_seek(k, &mut t).is_none(),
                "an empty index plans {k:?}"
            );
            assert_eq!(idx.seek_exact(k, |_| None).0, 0);
        }
        let _ = std::fs::remove_file(&p);
    }

    /// A mapped file's planned seeks read the top level its open read,
    /// and never the one a mapping read by the piece makes at its first
    /// seek (`top_late`).
    #[test]
    fn a_mapped_index_plans_from_the_top_level_read_at_its_open() {
        let owned: Vec<Vec<u8>> = (0u32..3_000)
            .map(|i| format!("{:016}", i * 3).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "planned-eager-top");
        let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
        idx.learn_prefix(keys[0]);
        let mut t = usize::MAX;
        for k in &keys {
            assert!(
                idx.plan_seek(k, &mut t).is_some(),
                "a key of the index plans"
            );
        }
        assert!(
            idx.top_late.get().is_none(),
            "a mapped file's plans read its top level again, which its open read already"
        );
    }

    /// A planned seek answers as `seek_exact` does, for keys and for
    /// probes between them, with the top-level position carried from one
    /// query to the next in key order, carried from a query anywhere
    /// else, and not carried at all; and nothing is planned where the
    /// seek reads no head: a prefix not learned, a query outside it.
    #[test]
    fn a_planned_seek_answers_as_the_seek_does() {
        let digits: Vec<Vec<u8>> = (0u32..5_000)
            .map(|i| format!("{:016}", i * 3).into_bytes())
            .collect();
        let spread: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{:08}", i * 50_000).into_bytes())
            .collect();
        let tied: Vec<Vec<u8>> = (0u32..300)
            .map(|i| {
                let mut k = vec![b'x'; 40];
                k.extend_from_slice(format!("{i:06}").as_bytes());
                k
            })
            .collect();
        let mut mixed = digits.clone();
        for i in (0u32..5_000).step_by(7) {
            mixed.push(format!("{:016}tail{}", i * 3, i % 3).into_bytes());
        }
        mixed.sort();
        for (name, owned) in [
            ("digits", digits),
            ("spread", spread),
            ("tied", tied),
            ("mixed", mixed),
        ] {
            let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
            let p = write(&build(&keys), &format!("planned-{name}"));
            let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
            if idx.pfx > 0 {
                let mut t = usize::MAX;
                assert!(
                    idx.plan_seek(keys[keys.len() / 2], &mut t).is_none(),
                    "{name}: no plan before the prefix is learned"
                );
            }
            idx.learn_prefix(keys[0]);
            let mut probes: Vec<Vec<u8>> = owned.clone();
            probes.extend(owned.iter().map(|k| [k.as_slice(), b"+"].concat()));
            probes.extend(owned.iter().map(|k| k[..k.len() - 1].to_vec()));
            probes.extend([Vec::new(), b"zzzzzzzzzzzzzzzzzzzz".to_vec()]);
            probes.sort();
            probes.dedup();
            // In key order, the position carried; then each probe from the
            // position a probe far from it left; then from none.
            let far: Vec<&Vec<u8>> = (0..probes.len())
                .map(|i| &probes[(i * 7919) % probes.len()])
                .collect();
            let mut planned = 0usize;
            for (mode, order) in [
                ("carried", probes.iter().collect::<Vec<_>>()),
                ("stale", far),
                ("fresh", probes.iter().collect::<Vec<_>>()),
            ] {
                let mut t = usize::MAX;
                for q in order {
                    if mode == "fresh" {
                        t = usize::MAX;
                    }
                    let want = idx.seek_exact(q, resolver(&keys));
                    match idx.plan_seek(q, &mut t) {
                        Some(plan) => {
                            planned += 1;
                            assert_eq!(
                                idx.seek_exact_planned(plan, q, resolver(&keys)),
                                want,
                                "{name} {mode}: {:?}",
                                String::from_utf8_lossy(q)
                            );
                        }
                        None => assert!(
                            idx.pfx > 0
                                && (q.len() < idx.pfx || q[..idx.pfx] != keys[0][..idx.pfx]),
                            "{name} {mode}: {:?} carries the prefix and has no plan",
                            String::from_utf8_lossy(q)
                        ),
                    }
                }
            }
            assert!(
                planned >= 3 * owned.len(),
                "{name}: every key was planned in every order, {planned}"
            );
            let _ = std::fs::remove_file(&p);
        }
    }

    /// The heads read from a copy answer every seek as the mapping's do,
    /// and again once the reads go back to the mapping: the seek from the
    /// top, the seek from a rank, the planned seek and the windowed one.
    #[test]
    fn an_index_read_through_a_copy_of_its_heads_answers_the_same() {
        let digits: Vec<Vec<u8>> = (0u32..3_000)
            .map(|i| format!("{:016}", i * 3).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = digits.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "owned-heads");
        let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
        idx.learn_prefix(keys[0]);
        let mut probes: Vec<Vec<u8>> = digits.clone();
        probes.extend(digits.iter().map(|k| [k.as_slice(), b"+"].concat()));
        probes.extend([Vec::new(), b"zzz".to_vec()]);
        probes.sort();
        let answers = |idx: &OrdIndex| -> Vec<(usize, Option<bool>)> {
            let mut out = Vec::new();
            let mut t = usize::MAX;
            let mut from = 0usize;
            for q in &probes {
                let a = idx.seek_exact(q, resolver(&keys));
                assert_eq!(idx.seek_exact_from(from, q, resolver(&keys)), a);
                if let Some(plan) = idx.plan_seek(q, &mut t) {
                    assert_eq!(idx.seek_exact_planned(plan, q, resolver(&keys)), a);
                }
                assert_eq!(idx.seek_in(0, keys.len(), q, resolver(&keys)), a.0);
                from = a.0;
                out.push(a);
            }
            out
        };
        let mapped = answers(&idx);
        assert!(!idx.heads_owned());
        let copy: Vec<u8> = idx.mapped_heads().expect("a mapped file").to_vec();
        // SAFETY: a whole copy of the heads, alive until the reset below.
        unsafe { idx.set_heads(copy.as_ptr()) };
        assert!(idx.heads_owned());
        assert!(idx.heads_all_resident(), "a copy is resident");
        assert_eq!(idx.willneed_heads(0, keys.len()), 0, "and asks nothing");
        assert_eq!(answers(&idx), mapped, "through the copy");
        idx.reset_heads();
        assert!(!idx.heads_owned());
        assert_eq!(answers(&idx), mapped, "through the mapping again");
        drop(copy);
        let _ = std::fs::remove_file(&p);
    }

    /// The window the hinted seek names holds its answer and spans one
    /// stride at most, for every key, between keys and at both ends;
    /// `(0, 0)` for a query below every sample of the top level; and the
    /// answer is `seek_exact`'s. The first and the last key share no
    /// prefix, so no query is outside it and every seek reaches the
    /// window, the ends included.
    #[test]
    fn the_hinted_seek_names_a_window_of_one_stride_that_holds_its_answer() {
        let digits: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{:08}", i * 50_000).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = digits.iter().map(|k| k.as_slice()).collect();
        let between: Vec<Vec<u8>> = (0u32..700)
            .map(|i| format!("{:08}", i * 50_000 + 1).into_bytes())
            .collect();
        let mut probes: Vec<&[u8]> = between.iter().map(|k| k.as_slice()).collect();
        // The ends: below every key, and above every key.
        probes.push(b"");
        probes.push(b"99999999");
        let p = write(&build(&keys), "hint-window");
        let idx = OrdIndex::open(&p, keys.len()).expect("opens");
        for k in keys.iter().chain(probes.iter()) {
            let want = idx.seek_exact(k, resolver(&keys));
            let mut window = None;
            let got = idx.seek_exact_hint(k, resolver(&keys), |lo, hi| window = Some((lo, hi)));
            assert_eq!(got, want, "key {:?}", String::from_utf8_lossy(k));
            let (lo, hi) = window.expect("every seek here reaches its window");
            assert!(lo <= hi && hi - lo <= TOP_STRIDE, "one stride: {lo}..{hi}");
            assert!(
                lo <= want.0 && want.0 <= hi,
                "the window {lo}..={hi} holds the rank {} for {:?}",
                want.0,
                String::from_utf8_lossy(k)
            );
            let h = head_of(k, idx.pfx);
            if super::lower_bound(idx.top(), h) == 0 {
                assert_eq!((lo, hi), (0, 0), "below every sample");
            }
        }
        let _ = std::fs::remove_file(&p);
    }

    /// A paged mapping over bytes held in memory, which says the share it
    /// is given of any range that meets its cold range is resident and all
    /// of any other: what a mapping read by the piece is to an index. It
    /// counts what it is asked to make present, and refuses any range
    /// that meets its last field's.
    struct InMemory(
        Vec<u8>,
        f64,
        std::ops::Range<u64>,
        std::sync::atomic::AtomicUsize,
        std::ops::Range<u64>,
    );
    impl crate::bytes::Paging for InMemory {
        fn base_address(&self, _: crate::bytes::BaseAddressToken) -> *const u8 {
            self.0.as_ptr()
        }
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        fn ensure(&self, off: u64, len: usize) -> bool {
            self.3.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            off.checked_add(len as u64)
                .is_some_and(|e| e <= self.size() && !(off < self.4.end && self.4.start < e))
        }
        fn place(&self, off: u64, len: usize) -> Option<*const u8> {
            self.ensure(off, len)
                .then(|| self.0.as_ptr().wrapping_add(off as usize))
        }
        fn place_piece(&self, off: u64) -> Option<(*const u8, usize)> {
            match self.piece_from(off) {
                0 => None,
                n => Some((self.0.as_ptr().wrapping_add(off as usize), n)),
            }
        }
        fn piece_end(&self, _: u64) -> u64 {
            self.size()
        }
        fn piece_from(&self, off: u64) -> usize {
            self.size().saturating_sub(off) as usize
        }
        fn advise(&self, _: bool) {}
        fn resident(&self, off: u64, len: usize) -> f64 {
            let end = off.saturating_add(len as u64);
            if off < self.2.end && self.2.start < end {
                self.1
            } else {
                1.0
            }
        }
        fn forget(&self, _: u64, _: usize) {}
        fn willneed(&self, _: u64, _: usize) -> usize {
            0
        }
        fn populate(&self, _: u64, _: usize) -> bool {
            false
        }
        fn mapped(&self, _: u64, _: usize) -> Option<f64> {
            None
        }
    }

    /// `bytes` as an index's mapping read by the piece, `share` of any
    /// range of it that meets `cold` said to be resident.
    fn in_memory(bytes: Vec<u8>, share: f64, cold: std::ops::Range<u64>) -> MmapBytes {
        MmapBytes::paged(std::sync::Arc::new(InMemory(
            bytes,
            share,
            cold,
            std::sync::atomic::AtomicUsize::new(0),
            0..0,
        )))
    }

    /// Whether every head is in memory is asked of the source, for either
    /// kind of mapping: an index read by the piece over a source that holds
    /// all of it answers yes, as a mapped index just written does, and one
    /// over a source that holds part of it no. Asked of a mapping's lent
    /// slice, it answered no for ever.
    #[test]
    fn the_heads_resident_are_asked_of_the_source_for_either_kind() {
        let owned: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{:016}", i * 3).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "heads-resident");
        let mapped = OrdIndex::open(&p, keys.len()).expect("opens");
        let over = |share: f64| {
            OrdIndex::over(
                in_memory(std::fs::read(&p).unwrap(), share, 0..u64::MAX),
                keys.len(),
                None,
            )
            .expect("opens by the piece")
        };
        assert!(mapped.heads_all_resident(), "a file just written");
        assert!(
            over(1.0).heads_all_resident(),
            "a source that holds all of it"
        );
        assert!(
            !over(0.99).heads_all_resident(),
            "one that holds most of it"
        );
        assert!(!over(0.0).heads_all_resident(), "one that holds none of it");
        // The question is of the heads' own bytes, by their place in the
        // file: the header's being out says nothing of them, and the last
        // head's being out is an answer of no.
        let cold = |range: std::ops::Range<u64>| {
            OrdIndex::over(
                in_memory(std::fs::read(&p).unwrap(), 0.0, range),
                keys.len(),
                None,
            )
            .expect("opens by the piece")
        };
        let heads_end = (HEADER + keys.len() * HEAD) as u64;
        assert!(
            cold(0..HEADER as u64).heads_all_resident(),
            "a source whose header alone is out"
        );
        assert!(
            !cold(heads_end - 1..heads_end).heads_all_resident(),
            "a source whose last head is out"
        );
        let _ = std::fs::remove_file(&p);
    }

    /// An index read by the piece answers every seek as the mapped one
    /// does: its top level is read at the first seek, so a path that reads
    /// the level's field and not `top()` sees an index of no samples --
    /// `plan_seek` planned every key into the window below the first
    /// sample and the settle filed it at rank zero, under a cipher.
    #[test]
    fn an_index_read_by_the_piece_seeks_as_the_mapped_one() {
        let owned: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{:016}", i * 3).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let probes: Vec<Vec<u8>> = (0u32..6_100)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let p = write(&build(&keys), "by-the-piece");
        let mapped = OrdIndex::open(&p, keys.len()).expect("opens");
        let bytes = std::fs::read(&p).expect("reads");
        let paged = in_memory(bytes, 1.0, 0..u64::MAX);
        assert!(paged.piecewise());
        let mut by_piece = OrdIndex::over(paged, keys.len(), None).expect("opens by the piece");
        let mut mapped = mapped;
        mapped.learn_prefix(keys[0]);
        by_piece.learn_prefix(keys[0]);
        let (mut tm, mut tp) = (usize::MAX, usize::MAX);
        for k in probes.iter().map(|k| k.as_slice()) {
            let want = mapped.seek_exact(k, resolver(&keys));
            assert_eq!(by_piece.seek_exact(k, resolver(&keys)), want);
            assert_eq!(by_piece.floor_stride(k), mapped.floor_stride(k));
            let (pm, pp) = (mapped.plan_seek(k, &mut tm), by_piece.plan_seek(k, &mut tp));
            assert_eq!(pm.is_some(), pp.is_some());
            if let (Some(pm), Some(pp)) = (pm, pp) {
                assert_eq!(mapped.seek_exact_planned(pm, k, resolver(&keys)), want);
                assert_eq!(by_piece.seek_exact_planned(pp, k, resolver(&keys)), want);
            }
        }
        let _ = std::fs::remove_file(&p);
    }

    /// The top level an index read by the piece reads late is the mapped
    /// one's, sample for sample, and is asked of its source a run of heads
    /// at a time (`TOP_RUN`): three asks for an index of two runs and a
    /// part of one, where a head an ask was six hundred and more, each a
    /// piece of the heads made present by itself. `top_now` is that read,
    /// made once, and a seek after it asks for its stride alone. A run the
    /// source cannot lend is read a head at a time, where a head that
    /// does not read answers zero and every other sample is right.
    #[test]
    fn a_top_level_read_late_is_asked_for_a_run_at_a_time() {
        let n = 2 * TOP_RUN + 6_037;
        let owned: Vec<Vec<u8>> = (0..n as u64)
            .map(|i| format!("{:016}", i * 3 + 1).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "top-by-runs");
        let mut mapped = OrdIndex::open(&p, n).expect("opens");
        mapped.learn_prefix(keys[0]);
        let want = mapped.top().to_vec();
        assert_eq!(want.len(), n.div_ceil(TOP_STRIDE));
        let over = |no: std::ops::Range<u64>| {
            let src = std::sync::Arc::new(InMemory(
                std::fs::read(&p).expect("reads"),
                1.0,
                0..0,
                std::sync::atomic::AtomicUsize::new(0),
                no,
            ));
            let mut idx =
                OrdIndex::over(MmapBytes::paged(src.clone()), n, None).expect("opens by the piece");
            idx.learn_prefix(keys[0]);
            (idx, src)
        };
        let asked = |src: &InMemory| src.3.load(std::sync::atomic::Ordering::Relaxed);

        let (idx, src) = over(0..0);
        let at_open = asked(&src);
        idx.top_now();
        assert_eq!(asked(&src) - at_open, 3, "an ask a run of heads");
        assert_eq!(idx.top(), &want[..], "the mapped index's samples");
        idx.top_now();
        assert_eq!(asked(&src) - at_open, 3, "read once");
        let read = asked(&src);
        let mut t = usize::MAX;
        let plan = idx
            .plan_seek(keys[n / 2], &mut t)
            .expect("a key of the index plans");
        let got = idx.seek_exact_planned(plan, keys[n / 2], resolver(&keys));
        assert_eq!(got, mapped.seek_exact(keys[n / 2], resolver(&keys)));
        assert!(
            asked(&src) - read <= TOP_STRIDE + 2,
            "a seek after the level is read asks for its stride: {}",
            asked(&src) - read
        );

        // A byte of the second run that does not read: the run is refused
        // whole and asked for again a head at a time, where the one head
        // over that byte answers zero and every other sample is the
        // mapped index's.
        let second = (HEADER + TOP_RUN * HEAD) as u64;
        let (idx, src) = over(second..second + 1);
        let at_open = asked(&src);
        let top = idx.top().to_vec();
        let per_run = TOP_RUN / TOP_STRIDE;
        assert_eq!(top.len(), want.len());
        assert_eq!(top[per_run], 0, "the head that did not read");
        assert_ne!(want[per_run], 0);
        assert_eq!(&top[..per_run], &want[..per_run], "the run before it");
        assert_eq!(
            &top[per_run + 1..],
            &want[per_run + 1..],
            "every sample after it"
        );
        assert_eq!(
            asked(&src) - at_open,
            3 + per_run,
            "the run refused is asked for again a head at a time"
        );
        let _ = std::fs::remove_file(&p);
    }

    /// A head's bracket from an index read by the piece is the mapped
    /// one's, at every rank: the top level it reads is the one read at the
    /// first seek (`top()`), so a bracket that read the level's field saw
    /// an index of no samples under a cipher.
    #[test]
    fn a_heads_bracket_by_the_piece_is_the_mapped_ones() {
        let owned: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{:08}-{:05}", i / 7, i % 7).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "bracket-by-the-piece");
        let mut mapped = OrdIndex::open(&p, keys.len()).expect("opens");
        let paged = in_memory(std::fs::read(&p).expect("reads"), 1.0, 0..u64::MAX);
        let mut by_piece = OrdIndex::over(paged, keys.len(), None).expect("opens by the piece");
        mapped.learn_prefix(keys[0]);
        by_piece.learn_prefix(keys[0]);
        assert!(!mapped.uniform(), "the heads are not whole keys");
        let (mut lo, mut hi, mut plo, mut phi) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut bracketed = 0usize;
        for r in 0..=keys.len() {
            let want = mapped.head_bracket(r, &mut lo, &mut hi);
            let got = by_piece.head_bracket(r, &mut plo, &mut phi);
            assert_eq!(got, want, "a bracket at rank {r}");
            if want {
                bracketed += 1;
                assert_eq!((&plo, &phi), (&lo, &hi), "the bracket at rank {r}");
            }
        }
        assert!(bracketed > 1, "brackets taken: {bracketed}");
        let _ = std::fs::remove_file(&p);
    }

    /// A key from the heads of an index read by the piece is the mapped
    /// one's, at every rank and one past the last, a top level's rank and
    /// a head's alike: the mapped index reads its heads in memory under
    /// one bound (`lim`), and the one read by the piece, whose bound is
    /// zero, answers through `whole_key_at_by_piece` -- a half that read
    /// the mapped one's top level or heads saw none under a cipher. A
    /// prefix learned short sends a mapped index there too, and answers
    /// nothing.
    #[test]
    fn a_whole_key_by_the_piece_is_the_mapped_ones() {
        let owned: Vec<Vec<u8>> = (0u32..1_000)
            .map(|i| format!("{:016}", i * 7).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "whole-by-the-piece");
        let mut mapped = OrdIndex::open(&p, keys.len()).expect("opens");
        let paged = in_memory(std::fs::read(&p).expect("reads"), 1.0, 0..u64::MAX);
        let mut by_piece = OrdIndex::over(paged, keys.len(), None).expect("opens by the piece");
        mapped.learn_prefix(keys[0]);
        by_piece.learn_prefix(keys[0]);
        assert!(
            mapped.uniform() && by_piece.uniform(),
            "heads are whole keys"
        );
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for r in 0..keys.len() + 2 {
            let want = keys.get(r).copied();
            assert_eq!(mapped.whole_key_at(r, &mut a), want, "mapped, rank {r}");
            assert_eq!(
                by_piece.whole_key_at(r, &mut b),
                want,
                "by the piece, rank {r}"
            );
        }
        mapped.learn_prefix(&keys[0][..2]);
        for r in [0, 1, TOP_STRIDE, keys.len() - 1] {
            assert_eq!(
                mapped.whole_key_at(r, &mut a),
                None,
                "prefix short, rank {r}"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// A prefix learned short of the index's common prefix -- from a key
    /// shorter than it, which `learn_prefix` takes -- brackets nothing: a
    /// head is the key's bytes after `pfx` of them, and a bracket built from
    /// fewer would place a key by bytes that are not its head's.
    #[test]
    fn a_heads_bracket_is_refused_under_a_prefix_learned_short() {
        let owned: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{:08}-{:05}", i / 7, i % 7).into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "bracket-short-prefix");
        let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
        assert!(
            idx.pfx > 2,
            "the keys share a prefix longer than the one learned"
        );
        let (mut lo, mut hi) = (Vec::new(), Vec::new());
        idx.learn_prefix(keys[0]);
        assert!(
            idx.head_bracket(0, &mut lo, &mut hi),
            "learned whole, rank 0 brackets"
        );
        idx.learn_prefix(&keys[0][..2]);
        for r in 0..=keys.len() {
            assert!(
                !idx.head_bracket(r, &mut lo, &mut hi),
                "a bracket at rank {r}"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// Sixteen zero-padded digits: the shape whose first ten bytes are
    /// identical, which is why the head is taken after the prefix.
    #[test]
    fn a_seek_answers_what_a_lower_bound_answers() {
        let owned: Vec<Vec<u8>> = (0u32..2_000)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        check_all(&keys, "lower");
        let p = write(&build(&keys), "probes");
        let idx = OrdIndex::open(&p, keys.len()).expect("opens");
        for probe in [
            "",
            "0",
            "00000000000000000",
            "9999999999999999",
            "00000000000001005",
        ] {
            let b = probe.as_bytes();
            assert_eq!(
                idx.seek(b, resolver(&keys)),
                lower_bound(&keys, b),
                "probe {probe:?}"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// A shared prefix longer than the head: stripping it is what keeps the
    /// heads distinct.
    #[test]
    fn keys_behind_a_long_shared_prefix_still_seek_exactly() {
        let owned: Vec<Vec<u8>> = (0u32..500)
            .map(|i| format!("a-very-long-shared-prefix-indeed-{i:06}").into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        check_all(&keys, "prefix");
    }

    /// Keys that tie on their head whatever the prefix strips: the second
    /// search has to carry the whole answer.
    #[test]
    fn keys_indistinguishable_by_head_still_seek_exactly() {
        let owned: Vec<Vec<u8>> = (0u32..300)
            .map(|i| {
                let mut k = vec![b'x'; 40];
                k.extend_from_slice(format!("{i:06}").as_bytes());
                k
            })
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        check_all(&keys, "headtie");
    }

    /// A query that does not carry the segment's common prefix: above every
    /// key or below every key by its first bytes, and its bytes after the
    /// prefix, which the heads are, say nothing about which. The seek once
    /// took them anyway, and a scan from past the last key of a partition
    /// whose keys share a prefix walked that partition from its first key.
    #[test]
    fn a_query_outside_the_common_prefix_seeks_to_an_end() {
        let owned: Vec<Vec<u8>> = (552u32..600)
            .step_by(3)
            .map(|i| format!("key-{i:05}").into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "offprefix");
        let idx = OrdIndex::open(&p, keys.len()).expect("opens");
        for probe in [
            "zzz",       // above, shorter than the prefix
            "kez",       // above, differs inside the prefix
            "key-006",   // above, differs at the prefix's last byte
            "a",         // below, shorter than the prefix
            "abc-99zzz", // below, with bytes after the prefix that read high
            "key-00",    // below: a proper prefix of the common prefix
            "key-005",   // the prefix itself: below the first key
            "key-00552", // the first key
            "key-00598", // above the last key, carrying the prefix
        ] {
            let b = probe.as_bytes();
            assert_eq!(
                idx.seek(b, resolver(&keys)),
                lower_bound(&keys, b),
                "probe {probe:?}"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// Sixteen-digit keys behind a twelve-byte prefix have one length,
    /// four short of the prefix plus eight, so the index records it and a
    /// seek reads no record: the resolver here panics if asked. Present
    /// keys, keys between, shorter and longer queries, and queries outside
    /// the prefix, against the lower bound over the keys.
    #[test]
    fn a_uniform_index_seeks_without_reading_a_record() {
        let owned: Vec<Vec<u8>> = (0u32..3_000)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "uniform");
        let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
        assert!(idx.uniform(), "every key has one length within prefix + 8");
        idx.learn_prefix(keys[0]);
        let never = |r: usize| -> Option<&'static [u8]> { panic!("read record {r}") };
        let mut probes: Vec<Vec<u8>> = owned.clone();
        for i in [0u32, 1, 7, 1_005, 2_999] {
            let k = format!("{i:016}");
            probes.push(format!("{k}x").into_bytes()); // longer: above the key
            probes.push(format!("{k}\0").into_bytes()); // longer by a zero: still above
            probes.push(k.as_bytes()[..15].to_vec()); // shorter: a prefix, so not above
            probes.push(k.as_bytes()[..12].to_vec());
        }
        probes.push(b"0000000000005000".to_vec()); // between, past the end
        probes.push(b"".to_vec());
        probes.push(b"9".to_vec());
        probes.push(b"00000000000".to_vec()); // a proper prefix of the prefix
        for q in &probes {
            assert_eq!(
                idx.seek(q, never),
                lower_bound(&keys, q),
                "probe {:?}",
                String::from_utf8_lossy(q)
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// Keys shorter than the prefix plus eight pad their heads with zeros,
    /// so `k-1`, `k-1\0` and `k-1\0\0` share one head while being three
    /// keys in order. The flag must stay off for such a file and the tie
    /// search must still answer exactly, resolver and all.
    #[test]
    fn mixed_lengths_keep_the_tie_search() {
        let mut owned: Vec<Vec<u8>> = Vec::new();
        for i in 0u32..50 {
            let base = format!("k-{i:02}").into_bytes();
            owned.push(base.clone());
            let mut z1 = base.clone();
            z1.push(0);
            owned.push(z1);
            let mut z2 = base.clone();
            z2.extend_from_slice(&[0, 0]);
            owned.push(z2);
            let mut full = base.clone();
            full.extend_from_slice(b"000000"); // exactly prefix + 8
            owned.push(full);
        }
        owned.sort();
        owned.dedup();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "mixed");
        let idx = OrdIndex::open(&p, keys.len()).expect("opens");
        assert!(!idx.uniform(), "lengths differ, so a head is not a key");
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(
                idx.seek(k, resolver(&keys)),
                lower_bound(&keys, k),
                "present {i}"
            );
        }
        for q in [
            &b"k-07\0"[..],
            b"k-07\0\0\0",
            b"k-07x",
            b"k-0",
            b"k-99",
            b"k-070000000",
        ] {
            assert_eq!(
                idx.seek(q, resolver(&keys)),
                lower_bound(&keys, q),
                "probe {:?}",
                String::from_utf8_lossy(q)
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// One length, but longer than the prefix plus eight: keys can tie on
    /// their first eight suffix bytes and differ after, so the index must
    /// not claim a head is a key.
    #[test]
    fn equal_lengths_past_the_head_keep_the_tie_search() {
        let owned: Vec<Vec<u8>> = (0u32..40)
            .flat_map(|i| (0u32..5).map(move |j| format!("pre{i:02}000000{j:02}").into_bytes()))
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "toolong");
        let idx = OrdIndex::open(&p, keys.len()).expect("opens");
        assert!(
            !idx.uniform(),
            "fifteen-byte keys behind a three-byte prefix tie on their heads"
        );
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(
                idx.seek(k, resolver(&keys)),
                lower_bound(&keys, k),
                "present {i}"
            );
        }
        for q in [
            &b"pre0700000003"[..],
            b"pre07000000",
            b"pre0700000004x",
            b"pre99",
        ] {
            assert_eq!(
                idx.seek(q, resolver(&keys)),
                lower_bound(&keys, q),
                "probe {:?}",
                String::from_utf8_lossy(q)
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// Over records of which any may be lost, a key is placed at its own rank
    /// wherever that is said, and is among the ranks said where it is not: the
    /// lost ones alone, no fewer than hold it, and none where a record that
    /// reads tells.
    #[test]
    fn a_key_is_placed_by_the_records_that_read() {
        let owned: Vec<Vec<u8>> = (0u32..4)
            .flat_map(|i| {
                let n = [1u32, 6, 2, 3][i as usize];
                (0..n).map(move |j| format!("pre{i:02}000000{j:02}").into_bytes())
            })
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "placed");
        let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
        idx.learn_prefix(keys[0]);
        let mut probes: Vec<Vec<u8>> = vec![b"".to_vec(), b"pre".to_vec(), b"z".to_vec()];
        for k in &owned {
            let mut over = k.clone();
            over.push(0);
            probes.extend([k.clone(), over, k[..11].to_vec()]);
        }
        let (mut placed, mut among) = (0, 0);
        for lost in 0u32..1 << keys.len() {
            let reads = |r: usize| lost >> r & 1 == 0;
            let key_at = |r: usize| keys.get(r).filter(|_| reads(r)).copied();
            for q in &probes {
                let (rank, what) = (lower_bound(&keys, q), format!("{q:02x?} lost {lost:b}"));
                match idx.place_past_lost(q, key_at) {
                    Stands::At(at, same) => {
                        assert_eq!(at, rank, "{what}");
                        assert_eq!(same, keys.get(at) == Some(&q.as_slice()), "{what}");
                        placed += 1;
                    }
                    Stands::Among(r) => {
                        assert!((r.start..=r.end).contains(&rank), "{what}: {r:?}");
                        assert!(!r.is_empty() && !r.clone().any(reads), "{what}: {r:?}");
                        among += 1;
                    }
                }
            }
        }
        assert!(
            placed > 1000 && among > 1000,
            "{placed} placed, {among} not"
        );
        let _ = std::fs::remove_file(&p);
    }

    /// The flag `seek_exact` returns is believed: a point read
    /// (`Options::point_via_ord`) answers a key absent from `Some(false)`
    /// with no record read. So it is held to the keys and not only to the
    /// rank: `Some(f)` says whether the key at the rank is the query, for
    /// every query, over keys that end in zero and 0xff bytes. A head pads
    /// with zeros, so a query a byte shorter than a key whose last byte is
    /// zero ties its head, and so does a query a byte longer than a key,
    /// and neither is the key. A uniform index always says, with no record
    /// to ask; any other says only for a query outside the prefix, and
    /// never says yes.
    #[test]
    fn the_flag_of_an_exact_seek_says_whether_the_key_is_there() {
        // Uniform: three bytes of prefix, then six of four values.
        let uniform: Vec<Vec<u8>> = (0u32..4096)
            .map(|n| {
                let mut k = vec![b'p', 0x00, 0xff];
                for i in (0..6).rev() {
                    k.push([0x00, 0x01, 0xfe, 0xff][((n >> (2 * i)) & 3) as usize]);
                }
                k
            })
            .collect();
        // Not uniform: every string of up to six bytes of three values
        // behind one byte, so that the lengths differ and heads tie.
        let mut mixed: Vec<Vec<u8>> = vec![b"k".to_vec()];
        let mut level = mixed.clone();
        for _ in 0..6 {
            level = level
                .iter()
                .flat_map(|k| {
                    [0x00u8, 0x01, 0xff].map(|b| {
                        let mut longer = k.clone();
                        longer.push(b);
                        longer
                    })
                })
                .collect();
            mixed.extend(level.iter().cloned());
        }
        mixed.sort();
        mixed.dedup();
        let never = |r: usize| -> Option<&'static [u8]> { panic!("read record {r}") };
        for (name, owned) in [("uniform", &uniform), ("mixed", &mixed)] {
            let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
            let p = write(&build(&keys), &format!("flag-{name}"));
            let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
            idx.learn_prefix(keys[0]);
            assert_eq!(idx.uniform(), name == "uniform", "{name}");
            let mut probes: Vec<Vec<u8>> = vec![
                vec![],
                b"p".to_vec(),
                b"k".to_vec(),
                vec![0x00; 16],
                vec![0xff; 16],
            ];
            for k in &keys {
                probes.push(k.to_vec());
                probes.push(k[..k.len() - 1].to_vec());
                for tail in [0x00u8, 0xff] {
                    let mut longer = k.to_vec();
                    longer.push(tail);
                    probes.push(longer);
                }
                let last = k[k.len() - 1];
                for near_last in [last.wrapping_sub(1), last.wrapping_add(1)] {
                    let mut near = k.to_vec();
                    *near.last_mut().unwrap() = near_last;
                    probes.push(near);
                }
            }
            let (mut present, mut shorter_tie) = (0usize, 0usize);
            for q in &probes {
                let rank = lower_bound(&keys, q);
                let is_key = keys.get(rank) == Some(&q.as_slice());
                let (got, flag) = if idx.uniform() {
                    idx.seek_exact(q, never)
                } else {
                    idx.seek_exact(q, resolver(&keys))
                };
                let what = format!("{name}: query {q:02x?}");
                assert_eq!(got, rank, "{what}: the rank");
                match flag {
                    Some(f) => assert_eq!(f, is_key, "{what}: the flag against the key at {rank}"),
                    None => {
                        assert!(!idx.uniform(), "{what}: a uniform index always says");
                        let h = head_of(q, idx.pfx);
                        assert!(
                            (0..keys.len()).any(|r| idx.head(r) == h),
                            "{what}: no head ties"
                        );
                    }
                }
                if !idx.uniform() {
                    assert_ne!(flag, Some(true), "{what}: only a uniform index says yes");
                }
                present += usize::from(is_key);
                let mut padded = q.clone();
                padded.push(0x00);
                shorter_tie += usize::from(keys.binary_search(&padded.as_slice()).is_ok());
            }
            // The cases are in the probes: every key is asked for (a probe
            // a byte off a key can be another key, so at least that many
            // are present), and the keys that end in a zero byte are each
            // asked for a byte short.
            assert!(present >= keys.len(), "{name}: {present} keys asked");
            assert!(shorter_tie > keys.len() / 4, "{name}: {shorter_tie} ties");
            let _ = std::fs::remove_file(&p);
        }
    }

    #[test]
    fn an_empty_segment_builds_and_seeks() {
        let p = write(&build(&[]), "empty");
        let idx = OrdIndex::open(&p, 0).expect("opens");
        assert!(idx.is_empty());
        let none: Vec<&[u8]> = Vec::new();
        assert_eq!(idx.seek(b"anything", resolver(&none)), 0);
        let _ = std::fs::remove_file(&p);
    }

    /// There is no fallback, so damage has to be refused rather than read
    /// around. Every seventh byte, the way `tests/segwriter.rs` does it.
    #[test]
    fn a_flipped_byte_anywhere_fails_the_open() {
        let owned: Vec<Vec<u8>> = (0u32..300)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let good = build(&keys);
        for at in (0..good.len()).step_by(7) {
            let mut damaged = good.clone();
            damaged[at] ^= 0x40;
            let p = write(&damaged, &format!("flip{at}"));
            assert!(
                OrdIndex::open(&p, keys.len()).is_err(),
                "a flip at {at} opened clean"
            );
            let _ = std::fs::remove_file(&p);
        }
    }

    /// A companion left by a crashed merge, under an id handed out again
    /// later, must not be adopted by the segment that now holds it.
    #[test]
    fn a_companion_for_another_segment_is_refused() {
        let owned: Vec<Vec<u8>> = (0u32..64)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
        let p = write(&build(&keys), "wrongseg");
        assert!(OrdIndex::open(&p, keys.len() + 1).is_err());
        let _ = std::fs::remove_file(&p);
    }

    /// `whole_key_at` is the key from the heads where a head is a whole
    /// key and nothing where it is not, and `advance_below` from any rank
    /// against any query, stopped at any rank or not, is what walking the
    /// records would answer: over
    /// keys of one length, over keys of one length that tie on the head,
    /// over keys of many lengths that tie on the head, and with no prefix
    /// learned, where only the records can say.
    #[test]
    fn a_walk_along_the_heads_answers_as_the_records_do() {
        let uniform: Vec<Vec<u8>> = (0u32..700)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let tied: Vec<Vec<u8>> = (0u32..300)
            .map(|i| {
                let mut k = vec![b'x'; 40];
                k.extend_from_slice(format!("{i:06}").as_bytes());
                k
            })
            .collect();
        let ragged: Vec<Vec<u8>> = (0u32..600)
            .map(|i| {
                let mut k = format!("pp{:08}", i / 3).into_bytes();
                k.extend(std::iter::repeat_n(b'a', (i % 3) as usize));
                k
            })
            .collect();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for (name, owned, learn) in [
            ("uniform", &uniform, true),
            ("tied", &tied, true),
            ("ragged", &ragged, true),
            ("unlearned", &ragged, false),
        ] {
            let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
            let p = write(&build(&keys), &format!("walk-{name}"));
            let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
            if learn {
                idx.learn_prefix(keys[0]);
            }
            let mut buf = Vec::new();
            for (r, k) in keys.iter().enumerate() {
                let got = idx.whole_key_at(r, &mut buf);
                if learn && idx.uniform() {
                    assert_eq!(got, Some(*k), "{name}: whole key at {r}");
                } else {
                    assert_eq!(got, None, "{name}: no whole key at {r}");
                }
            }
            // Probes: every key, each key with a byte more and one less,
            // and queries off the prefix on either side.
            let mut probes: Vec<Vec<u8>> = Vec::new();
            for k in &keys {
                probes.push(k.to_vec());
                let mut longer = k.to_vec();
                longer.push(b'0');
                probes.push(longer);
                probes.push(k[..k.len() - 1].to_vec());
            }
            for p in [
                "",
                "a",
                "zzz",
                "pp",
                "p",
                "q",
                "xxxx",
                "00000000000",
                "0000000000999999",
            ] {
                probes.push(p.as_bytes().to_vec());
            }
            let naive = |from: usize, q: &[u8]| {
                (from..keys.len())
                    .find(|&i| keys[i] >= q)
                    .unwrap_or(keys.len())
            };
            for q in &probes {
                for _ in 0..4 {
                    let from = (next() % (keys.len() as u64 + 1)) as usize;
                    assert_eq!(
                        idx.advance_below(from, q, resolver(&keys)),
                        naive(from, q),
                        "{name}: from {from} query {:?}",
                        String::from_utf8_lossy(q)
                    );
                    // To one past the last rank, which is the last.
                    let to = from + (next() % (keys.len() - from + 2) as u64) as usize;
                    assert_eq!(
                        idx.advance_below_to(from, to, q, resolver(&keys)),
                        naive(from, q).min(to),
                        "{name}: from {from} to {to} query {:?}",
                        String::from_utf8_lossy(q)
                    );
                }
            }
            let _ = std::fs::remove_file(&p);
        }
    }

    /// `head_bracket` over keys whose heads are not whole keys: at every
    /// rank the top level holds, `lo` is a prefix of the key and `hi` is
    /// above it, and every key of the set at or above `hi` is above the
    /// key while every key below `lo` is below it, which is all a walk
    /// places a source by. The sets hold what a head hides: keys that run
    /// on past the head, keys that end inside it, zero bytes at a key's
    /// end and inside it, and a head of all ones, which has no `hi`.
    #[test]
    fn a_heads_bracket_holds_the_key_and_nothing_it_does_not_say() {
        let long: Vec<Vec<u8>> = (0u32..900)
            .map(|i| format!("{:08}-{:05}", i / 7, i % 7).into_bytes())
            .collect();
        let mut ragged: Vec<Vec<u8>> = (0u32..800)
            .map(|i| {
                let mut k = format!("pp{:04}", i / 5).into_bytes();
                k.extend(std::iter::repeat_n(0u8, (i % 5) as usize));
                k
            })
            .collect();
        ragged.sort();
        ragged.dedup();
        let mut zeros: Vec<Vec<u8>> = (0u32..700)
            .map(|i| {
                let mut k = vec![b'z'];
                k.extend_from_slice(&(u64::from(i / 3) << 16).to_be_bytes());
                k.extend(std::iter::repeat_n(b'q', (i % 3) as usize * 5));
                k
            })
            .collect();
        zeros.sort();
        zeros.dedup();
        let mut ones: Vec<Vec<u8>> = (0u32..200)
            .map(|i| {
                let mut k = vec![b'm'];
                k.extend_from_slice(&if i < 64 {
                    [0xFFu8; 8]
                } else {
                    (u64::from(i) << 40).to_be_bytes()
                });
                k.extend_from_slice(format!("{i:04}").as_bytes());
                k
            })
            .collect();
        ones.sort();
        for (name, owned) in [
            ("long", &long),
            ("ragged", &ragged),
            ("zeros", &zeros),
            ("ones", &ones),
        ] {
            let keys: Vec<&[u8]> = owned.iter().map(|k| k.as_slice()).collect();
            let p = write(&build(&keys), &format!("bracket-{name}"));
            let mut idx = OrdIndex::open(&p, keys.len()).expect("opens");
            let (mut lo, mut hi) = (Vec::new(), Vec::new());
            assert!(
                !idx.head_bracket(0, &mut lo, &mut hi),
                "{name}: no bracket before the prefix is learned"
            );
            idx.learn_prefix(keys[0]);
            assert!(!idx.uniform(), "{name}: the heads are not whole keys");
            let (mut bracketed, mut refused) = (0usize, 0usize);
            for (r, k) in keys.iter().enumerate() {
                let got = idx.head_bracket(r, &mut lo, &mut hi);
                if !r.is_multiple_of(TOP_STRIDE) {
                    assert!(!got, "{name}: rank {r} is not the top level's");
                    continue;
                }
                let all_ones = head_of(k, idx.pfx) == u64::MAX;
                assert_eq!(got, !all_ones, "{name}: a bracket at rank {r}");
                if !got {
                    refused += 1;
                    continue;
                }
                bracketed += 1;
                assert!(k.starts_with(&lo), "{name}: lo is a prefix at {r}");
                assert!(*k < hi.as_slice(), "{name}: hi is above at {r}");
                // The bracket is the head's and no wider: the least and the
                // greatest keys of the set with this rank's head stand at
                // its two ends.
                let same: Vec<&&[u8]> = keys
                    .iter()
                    .filter(|q| head_of(q, idx.pfx) == head_of(k, idx.pfx))
                    .collect();
                for q in &keys {
                    let inside = lo.as_slice() <= *q && *q < hi.as_slice();
                    assert_eq!(
                        inside,
                        same.iter().any(|s| **s == *q),
                        "{name}: {:?} against the bracket at {r}",
                        String::from_utf8_lossy(q)
                    );
                }
            }
            assert!(bracketed > 0, "{name}: brackets taken");
            assert_eq!(
                refused > 0,
                name == "ones",
                "{name}: a head of all ones, and no other, has no bracket"
            );
            assert!(
                !idx.head_bracket(keys.len(), &mut lo, &mut hi),
                "{name}: no bracket past the index"
            );
            let _ = std::fs::remove_file(&p);
        }
    }
}
