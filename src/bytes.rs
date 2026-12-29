//! Where a reader's bytes come from.
//!
//! Over a mapping the read path hands back `&[Ext]` borrowed straight out of
//! the file. That borrow is the entire point of `flatindex` -- an index that
//! is *addressed* where it lies rather than decoded -- and it is the thing a
//! byte-source abstraction is most likely to destroy, because the obvious
//! trait ("give me these bytes in this buffer") forces a copy on every path
//! including the one that had none.
//!
//! So the trait has two halves. `read_at` is the one every source can answer
//! and is what a browser has: a synchronous positional read into a caller's
//! buffer. `slice_at` is the one a source backed by memory can answer, and it
//! lends the bytes instead of copying them. A reader over a mapping takes the
//! second path for every access and copies nothing; a reader over an OPFS
//! file handle takes the first, and pays a copy per section rather than per
//! lookup, because it reads whole sections once at open.
//!
//! ## Why this is synchronous
//!
//! `flatindex::lookup` returns a borrow into the index section. A borrow
//! cannot survive an `await`, and an async trait method would infect every
//! caller up to the top. The browser side resolves this outside Rust: JS
//! downloads the object into the Origin Private File System once,
//! asynchronously, and thereafter `FileSystemSyncAccessHandle.read(buf, {at})`
//! is a synchronous random read. That costs one full download per index,
//! which was measured and accepted, and requires the reader to run
//! in a Web Worker, since sync access handles are not available on the main
//! thread. Both were acceptable, so the API needed no shape change.
//!
//! ## Endianness
//!
//! Every scalar in the file is written little-endian, but the zero-copy read
//! path reinterprets an extent array as `&[Ext]`, which is native-endian. The
//! two agree only on a little-endian machine, so `Blob::open` refuses a
//! big-endian target explicitly rather than misreading a file there. Every
//! browser is little-endian and so is every machine the suite has run on, so
//! this costs nothing and is checked rather than assumed.

// The door (scripts/door/clippy.toml, tests/data/door.txt): the mapped byte source and its advice.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::io::{Error, ErrorKind, Result};

/// The read path's token, which `Bytes::lend_at` takes and only `blob` makes.
use crate::blob::lend_seal::Token as LendToken;
/// The stride form's token, which `MmapBytes::lend_whole_map` takes and
/// only `db::zfile` makes.
#[cfg(not(target_family = "wasm"))]
use crate::db::StrideLendToken;
/// The ordered index's token, which `MmapBytes::lend_whole_map` takes and
/// only `ordindex` makes.
#[cfg(not(target_family = "wasm"))]
use crate::ordindex::OrdLendToken;

/// The readers of a mapping as it lies, one token each; a trait in a
/// private module, so no module but this one can give it to a type, and
/// `MmapBytes::lend_whole_map` takes a token of these readers and of
/// nobody else.
#[cfg(not(target_family = "wasm"))]
mod whole_map_readers {
    pub trait Reader {}
}
#[cfg(not(target_family = "wasm"))]
impl whole_map_readers::Reader for OrdLendToken {}
#[cfg(not(target_family = "wasm"))]
impl whole_map_readers::Reader for StrideLendToken {}

/// A range of address space lent by its address and length
/// (`MmapBytes::lend_asked_map`), whose bytes are read a span at a time,
/// each span inside the pages its reader asked for: no reference is made
/// over the rest, which other threads fill and give back. Also a plain
/// slice's bytes, for the readers that check a file in memory.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy)]
pub(crate) struct AskedRange<'a> {
    ptr: *const u8,
    len: usize,
    _lent: std::marker::PhantomData<&'a [u8]>,
}

#[cfg(not(target_family = "wasm"))]
impl<'a> AskedRange<'a> {
    /// A slice's bytes as a range, every span of which may be read.
    pub(crate) fn of(bytes: &'a [u8]) -> AskedRange<'a> {
        AskedRange {
            ptr: bytes.as_ptr(),
            len: bytes.len(),
            _lent: std::marker::PhantomData,
        }
    }

    /// The range's length.
    #[inline(always)]
    pub(crate) fn len(self) -> usize {
        self.len
    }

    /// The bytes of `r`, inside the range or a panic, as a slice's index
    /// checks it.
    ///
    /// # Safety
    /// Every byte of `r` is one no thread writes while the slice stands: a
    /// slice's (`AskedRange::of`), a mapped file's, a paged mapping's
    /// inside a page the caller asked for under a pin or hold that stands
    /// as long as the slice does, or a paged mapping's inside a page asked
    /// for once that nothing gives back while the slice stands: a build's
    /// own output, which the store's cache holds whole until it has an
    /// envelope, so a rest of the build's hold gives none of it back
    /// (`check_stride`).
    #[inline(always)]
    pub(crate) unsafe fn span(self, r: std::ops::Range<usize>) -> &'a [u8] {
        assert!(
            r.start <= r.end && r.end <= self.len,
            "a span past the range"
        );
        // SAFETY: inside the range, which `'a` keeps mapped; the bytes are
        // the caller's to vouch for.
        unsafe { std::slice::from_raw_parts(self.ptr.add(r.start), r.end - r.start) }
    }
}

/// A synchronous, random-access source of bytes.
///
/// Implementors must be consistent for the life of the reader: supdb's file
/// format is written once and sealed, and a reader that saw the header change
/// underneath it would be reading two different files.
pub trait Bytes {
    /// Total length of the object.
    fn len(&self) -> u64;

    /// Whether the object holds no byte.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fill `dst` from `off`. Short reads are an error, not a partial fill:
    /// every caller here has already decided how many bytes it needs from a
    /// length in the file, so a short read means the file is not what it says.
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()>;

    /// Borrow `off..off+len` if these bytes are contiguous in memory.
    ///
    /// `None` is always a correct answer and means "copy it with `read_at`".
    /// A source that can answer this makes the whole read path zero-copy, and
    /// that is not an optimisation detail -- `flatindex` exists to win on
    /// exactly this axis, and a trait that forced a copy on the native path
    /// would be a regression rather than a refactor.
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        let _ = (off, len);
        None
    }

    /// A section lent whole, for a reader that borrows it once and
    /// addresses into it: `slice_at` for a source that lends whole, and
    /// nothing for one that lends by the piece, where the borrow would be
    /// the section made present whole. A reader asks this of its key
    /// section at every lookup and goes by the piece where it is refused
    /// (`flatindex::Pieces`), so for a mapped file it is a range check and
    /// nothing else.
    ///
    /// Sealed: the token is the read path's (`LendToken`,
    /// `blob::lend_seal`), whose module alone makes one, so the read path's
    /// dispatch is the one caller of this, by the compiler, and no source
    /// outside the crate can write the method to override it -- a reader
    /// written elsewhere asks with `slice_at`, which every kind of source
    /// answers. The token is a
    /// zero-sized value and costs the call nothing.
    #[inline]
    fn lend_at(&self, off: u64, len: usize, _: LendToken) -> Option<&[u8]> {
        if self.piecewise() {
            return None;
        }
        self.slice_at(off, len)
    }

    /// Whether this source lends by the piece: `slice_at` answers, and what
    /// it lends is made present by the asking, so a reader asks for the
    /// bytes it is about to read and for no more. A reader over a source
    /// that lends whole borrows a section once and addresses into it; over
    /// one that lends by the piece that borrow would ask for the section
    /// whole at every lookup, which for a source that decrypts what it is
    /// asked for is the section decrypted. `Blob` holds such a source's
    /// sections by offset and reads them through `flatindex::Pieces`.
    ///
    /// Each range is lent where its address and its offset agree modulo
    /// eight, as they do in a mapping: a record's extents are read where
    /// they lie, and a record lent anywhere else does not read. A source
    /// that lends whole is held to that by the open, which copies a section
    /// lent otherwise.
    ///
    /// A range of the key section such a source declines is read as damage:
    /// nothing copies it by `read_at` in its place.
    fn piecewise(&self) -> bool {
        false
    }

    /// Whether every byte this source lends has passed a check of the
    /// source's own -- an authenticating cipher's tag over the chunk it
    /// lies in -- before it is lent. `Blob::open` reads this: over a source
    /// that lends by the piece it skips the key section's checksum row
    /// where the answer is yes, and verifies the row a piece at a time
    /// where it is no. The ordered index (`OrdIndex::over`) skips its
    /// checksum over any source that lends by the piece without asking
    /// this, since its one such source is a paged mapping (`vault::map`),
    /// which answers yes. `false` is always a correct answer.
    fn authenticated(&self) -> bool {
        false
    }

    /// Whether a reader that has not been told has to ask `piecewise` of a
    /// source of this type. Every type says yes but the mapped file, whose
    /// kind that lends by the piece is made by the engine alone
    /// (`MmapBytes::paged`) and read by it through the entry that finds
    /// the kind out for nothing (`Blob::scan_either`): asked at
    /// `Blob::scan_at`, the question was three instructions a scan of a
    /// mapped file that no caller's mapped file can answer yes to.
    const ASK_PIECES: bool = true;

    /// Where the piece holding `off` ends, for a source that lends by the
    /// piece: a reader that does not know how long the thing at `off` is
    /// asks to here first, and for more only when that fell short. The
    /// default is a page's worth.
    fn piece_end(&self, off: u64) -> u64 {
        off.saturating_add(4096).min(self.len())
    }

    /// The bytes from `off` to the end of the piece holding it, lent: what
    /// `slice_at(off, piece_end(off) - off)` lends, in one ask of a source
    /// for which the two are one look at one piece.
    fn piece_at(&self, off: u64) -> Option<&[u8]> {
        let end = self.piece_end(off);
        self.slice_at(off, usize::try_from(end.checked_sub(off)?).ok()?)
    }

    /// Hint that access will be random.
    ///
    /// A no-op where the target has no mapping to advise, which is every
    /// non-native source -- not an error. There is nothing to tell an OPFS
    /// file handle about page-fault patterns.
    fn advise_random(&self) {}

    /// This source's pages unmapped from the process (`MADV_DONTNEED`), so
    /// that a drop of the file's page cache after it can take them: a cache
    /// drop skips a page a mapping holds. The bytes do not change; a later
    /// touch faults the page back from the cache or the file. A no-op where
    /// there is no mapping, or no file behind it.
    fn advise_dontneed(&self) {}

    /// Fetch `len` bytes at `off` in the background, now.
    ///
    /// `MADV_WILLNEED` on a mapped file: not a hint about a pattern but an
    /// explicit asynchronous read of exactly those bytes, which is the one
    /// thing a reader can tell the kernel that the kernel cannot work out --
    /// where the span it is about to walk ends.
    ///
    /// Returns the span actually submitted rather than nothing, because an
    /// implementation may clamp: a caller counting what it *asked* for would
    /// report bytes that were never submitted, and this reader's whole
    /// argument is that its numbers say what happened. Zero on any source
    /// with no mapping behind it.
    fn advise_willneed(&self, _off: u64, _len: usize) -> usize {
        0
    }

    /// Undo `advise_random`: back to the kernel's default readahead.
    ///
    /// The pair exists so a reader can follow its workload rather than pick a
    /// side once; whether that is worth doing is a measurement, not a given. A
    /// no-op wherever `advise_random` is one.
    fn advise_normal(&self) {}

    /// The kernel's default advice for a source just opened, where the
    /// source's own default is another: nothing for a mapped file, whose
    /// mapping has the default already, and `advise_normal` for a paged
    /// mapping, whose envelope opens advised for reads far apart. What a
    /// reader that advises random only in a phase of point reads gives a
    /// source it opens in any other phase.
    fn advise_default(&self) {}

    /// Whether the page holding `off` is in the page cache now (`mincore`),
    /// `None` where the source cannot say: a mapping with no page cache
    /// behind it, no mapping at all, or a file whose pages the kernel tells
    /// only its owner and its writers of (`MmapBytes::open`). The one
    /// question a reader asks before `advise_willneed`: an ask over pages
    /// already resident walks
    /// them in the kernel for nothing, ten to twenty microseconds a scan
    /// whose pages a settle had just pulled in, where a scan that hits is
    /// five.
    fn resident_at(&self, _off: u64) -> Option<bool> {
        None
    }

    /// The share of `len` bytes at `off` a read would find in memory now,
    /// from 0 to 1, `None` where the source cannot say: a mapping with no
    /// page cache behind it, no mapping at all, or, for a mapped file, a
    /// kernel that will not answer; a paged mapping always answers. A
    /// mapped file answers by `mincore` over the pages the range
    /// lies in, clamped to the file, each page a byte of it lies in
    /// counting, the first from its start; a paged mapping by what its
    /// pager holds present or the kernel holds of the file behind it
    /// (`Paging::resident`). Zero for a range that is empty or past the
    /// end. The question a whole range asks, where `resident_at` asks it
    /// of a page: whether a warm of a file can skip a span, or a partition
    /// is read from memory or the device.
    fn resident_share(&self, _off: u64, _len: usize) -> Option<f64> {
        None
    }

    /// The pages holding `len` bytes at `off` unmapped from the process
    /// (`MADV_DONTNEED` over the whole pages inside the range), so that a
    /// drop of the file's page cache behind them can take them: a merge
    /// streams its inputs once and never again, and the pages it has read
    /// would otherwise stand in the cache as the newest, pushing out what
    /// the readers beside it are using. The bytes do not change; a later
    /// touch faults the page back. A no-op where there is no mapping, or no
    /// file behind it.
    fn advise_dontneed_range(&self, _off: u64, _len: usize) {}

    /// The whole pages inside `len` bytes at `off` mapped into this
    /// process's page tables now (`MADV_POPULATE_READ` on a mapped file),
    /// whichever of them the page cache does not hold read in first: true
    /// where the kernel took the advice. A page resident and unmapped
    /// costs its first reader a fault, and under a bound that fault is not
    /// the cheap one. A paged mapping forwards it to what stands behind
    /// the bytes it does not hold present (`Paging::populate`), which is
    /// where a read of them faults. False where there is no mapping, or no
    /// whole page inside the range.
    fn populate_read(&self, _off: u64, _len: usize) -> bool {
        false
    }

    /// The share of `len` bytes at `off` a read reaches with no fault of
    /// the page tables' now, from 0 to 1: for a mapped file the pages the
    /// range lies in that this process's page tables map, by the present
    /// bit of `/proc/self/pagemap`; for a paged mapping what its pager
    /// holds present or has mapped of what stands behind the rest
    /// (`Paging::mapped`). `None` for an empty range, a source with no
    /// mapping, or where the kernel will not say. What `populate_read`
    /// changes and `resident_share` cannot see, since a page may be
    /// resident and unmapped.
    fn mapped_share(&self, _off: u64, _len: usize) -> Option<f64> {
        None
    }
}

/// Read `len` bytes at `off`, borrowing when the source allows it.
///
/// The one helper every caller wants: it takes the zero-copy path when there
/// is one and falls back to filling `scratch` when there is not, without the
/// caller branching on which.
///
/// A range past the source's end is the caller's mistake
/// (`crate::ErrorKind::Refused`), and no word on the source's bytes.
pub fn take<'a, B: Bytes + ?Sized>(
    src: &'a B,
    off: u64,
    len: usize,
    scratch: &'a mut Vec<u8>,
) -> crate::Result<&'a [u8]> {
    if src.slice_at(off, len).is_some() {
        // Re-borrowed rather than returned from the `if`, because the borrow
        // checker cannot see that the `Some` arm does not also need `scratch`.
        return Ok(src.slice_at(off, len).unwrap());
    }
    if past(src, off, len) {
        let e = short(off, len, src.len());
        return Err(Error::new(ErrorKind::InvalidInput, e).into());
    }
    copy_out(src, off, len, scratch)?;
    Ok(&scratch[..])
}

/// Whether `len` bytes at `off` run past the end of `src`.
fn past<B: Bytes + ?Sized>(src: &B, off: u64, len: usize) -> bool {
    off.checked_add(len as u64)
        .is_none_or(|end| end > src.len())
}

/// Read `len` bytes at `off` into `scratch`, which holds them and nothing
/// else after.
pub(crate) fn copy_out<B: Bytes + ?Sized>(
    src: &B,
    off: u64,
    len: usize,
    scratch: &mut Vec<u8>,
) -> Result<()> {
    // Checked before the scratch is sized: `len` is a length out of the
    // file, and a source that would refuse the read must not be asked to
    // back it first. Off the borrowing path, which `slice_at` has checked.
    if past(src, off, len) {
        return Err(short(off, len, src.len()));
    }
    scratch.clear();
    fill(scratch, len)?;
    src.read_at(off, scratch)
}

/// `v` grown to `n` of its elements, zeroed, or an error that names the
/// length where the process has no room for them: a length out of a file
/// may be more than an address space holds, as in a browser's module.
pub(crate) fn fill<T: Default + Clone>(v: &mut Vec<T>, n: usize) -> Result<()> {
    if v.try_reserve(n.saturating_sub(v.len())).is_err() {
        return Err(no_room(n.saturating_mul(std::mem::size_of::<T>())));
    }
    v.resize(n, T::default());
    Ok(())
}

/// `n` zeroes, by `fill` in a browser's module, whose memory ends at 4 GiB
/// and which ends itself where it cannot grow. A process's own allocator
/// has the pages zeroed already.
#[inline]
pub(crate) fn zeroes<T: Default + Clone>(n: usize) -> Result<Vec<T>> {
    if cfg!(target_family = "wasm") {
        let mut v = Vec::new();
        fill(&mut v, n)?;
        return Ok(v);
    }
    Ok(vec![T::default(); n])
}

/// The error of a length there is no memory for.
#[cold]
#[inline(never)]
pub(crate) fn no_room(bytes: usize) -> Error {
    Error::new(
        ErrorKind::OutOfMemory,
        format!("no memory for {bytes} bytes at once"),
    )
}

pub(crate) fn short(off: u64, want: usize, have: u64) -> Error {
    Error::new(
        ErrorKind::UnexpectedEof,
        format!("wanted {want} bytes at {off} of a {have}-byte object"),
    )
}

// ------------------------------------------------------------------ memory --

/// Bytes already in memory: a downloaded object, a test fixture, a `Vec` the
/// host handed over. Zero-copy, because there is nothing to copy from.
pub struct SliceBytes<'a>(pub &'a [u8]);

impl Bytes for SliceBytes<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
        let end = off
            .checked_add(dst.len() as u64)
            .ok_or_else(|| short(off, dst.len(), self.len()))?;
        if end > self.len() {
            return Err(short(off, dst.len(), self.len()));
        }
        dst.copy_from_slice(&self.0[off as usize..end as usize]);
        Ok(())
    }
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        let end = off.checked_add(len as u64)?;
        if end > self.len() {
            return None;
        }
        self.0.get(off as usize..end as usize)
    }
}

/// The same, owning its bytes.
pub struct VecBytes(pub Vec<u8>);

impl Bytes for VecBytes {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
        SliceBytes(&self.0).read_at(off, dst)
    }
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        let end = off.checked_add(len as u64)?;
        if end > self.len() {
            return None;
        }
        self.0.get(off as usize..end as usize)
    }
}

// ------------------------------------------------------------------ mapping --

/// A memory mapping. The native source, and the only one that is zero-copy
/// without first being read into memory.
///
/// Two kinds, behind one type so that a reader over either is one reader.
/// A mapped file lends any range of itself with a bounds check and nothing
/// else. A paged mapping (`Paging`) is address space the length of a file
/// whose bytes are made present by the asking: it lends nothing unasked --
/// its lendable length is zero, so every `slice_at` fails the bounds check
/// a mapped file's passes and goes round by `slice_slow`, which asks the
/// pager for the range and then lends it. The check a mapped file pays is
/// the one it paid when this type was a mapped file and nothing else.
#[cfg(not(target_family = "wasm"))]
pub struct MmapBytes {
    ptr: *const u8,
    /// The bytes lent on the bounds check alone: all of a mapped file's,
    /// none of a paged mapping's.
    lend: u64,
    len: u64,
    own: Own,
    /// Whether every byte lent has passed a check of every byte: a mapped
    /// file checks nothing; a paged mapping's pager -- the cipher's --
    /// checks each chunk's tag; and a mapped file lent through checks of
    /// one section (`checked`) is paged and checks that section alone.
    /// Whether it lends by the piece is `Bytes::piecewise`, another
    /// question.
    authenticated: bool,
    /// Whether the kernel's word on the file's resident pages is one
    /// (`residency_told`).
    told: bool,
    /// Whether the mapping is memory with no file behind it
    /// (`from_memory`): what an advice to drop its pages would leave of it
    /// is zeroes.
    fileless: bool,
    /// The file's own mapping, where what is lent is a copy of its bytes in
    /// memory for as long as its sync is owed (`open_store_copied`).
    #[cfg(target_os = "linux")]
    copy: Option<Box<Copied>>,
}

/// What a mapping lent out of a copy in memory waits for: the file's own
/// mapping, which takes the copy's place in the address space once the
/// file's sync has answered `Ok` (`MmapBytes::file_back`). Of the mapping it
/// belongs to and of nothing else, so a mapping dropped before that drops
/// both, and nothing is mapped over an address another has been given.
#[cfg(target_os = "linux")]
struct Copied {
    /// The file mapped, and what the copy is charged by, until the file
    /// takes the copy's place.
    file: std::sync::Mutex<Option<Behind>>,
}

/// The size of a huge page, and what the kernel lays a mapping of a file of
/// as much or more on.
#[cfg(target_os = "linux")]
const HUGE: usize = 2 << 20;

#[cfg(not(target_family = "wasm"))]
thread_local! {
    /// Whether a read of a store's file was refused on this thread, ever.
    pub(crate) static MISREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a read of a store's file was refused on this thread: what it took
/// for the bytes since may be none of the file's. Every operation of the store
/// ends in the refusal, so nothing worked out from them is anyone's answer,
/// and an assertion that holds two such reads to one another has no premise.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn misread() -> bool {
    MISREAD.get()
}

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    /// The next move of `MmapBytes::file_back` on this thread refused, with
    /// the range taken down first where `true`.
    pub(crate) static MOVE_REFUSED: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// `Copied`'s file and charge.
#[cfg(target_os = "linux")]
struct Behind {
    file: std::fs::File,
    map: memmap2::Mmap,
    charge: Option<std::sync::Arc<dyn MapHeld>>,
}

#[cfg(target_os = "linux")]
impl Copied {
    fn file(&self) -> std::sync::MutexGuard<'_, Option<Behind>> {
        self.file.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Whether the kernel tells this process which pages of the file at `path`
/// are in memory. Linux tells the file's owner and whoever may write it, and
/// answers anyone else that every page is, which `mincore` hands on as if it
/// were so.
#[cfg(target_os = "linux")]
fn residency_told(file: &std::fs::File, path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    // SAFETY: a query with no side effect.
    let me = unsafe { libc::geteuid() };
    if file.metadata().is_ok_and(|m| m.uid() == me) {
        return true;
    }
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a query of a path that is a string for the call, by the ids
    // the process acts under, as the kernel's own is.
    unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
}

// Whether what a mapping lends has passed a check is not read off its kind:
// `MmapBytes::authenticated` is a field each constructor sets, true in
// `paged` for a pager that checks every chunk, and false in `checked` for a
// mapping lent through one section's checks, which is `Paged` too.
//
// The tag is a word of its own. Folded into the values an `Arc` never has,
// it leaves the source no more spare values than a segment's other fields
// have, the compiler lays the segment's reader out behind them
// (`Seg::blob`), and every read adds the reader's place to the segment's
// address before it calls it.
#[cfg(not(target_family = "wasm"))]
#[repr(u64)]
enum Own {
    Map(std::sync::Arc<Mapped>),
    Paged(std::sync::Arc<dyn Paging>),
}

/// A mapped file, counted: a source lent through checks and the plain one
/// that follows it (`MmapBytes::plain`) are over one mapping, which goes
/// with the last of them.
#[cfg(not(target_family = "wasm"))]
struct Mapped {
    map: memmap2::Mmap,
    /// Memory whose file has since been put in its place (`file_over`).
    filed: std::sync::atomic::AtomicBool,
    /// What a mapping of part of a file holds on for as long as it stands
    /// (`MmapBytes::from_map_held`), behind `map` and so dropped once the
    /// mapping has gone. Beside the kind and no kind of its own: a mapped
    /// part of a file is a mapped file in every answer, and a third kind
    /// was a third arm in every match a reader of a mapped file makes.
    _hold: Option<Box<dyn MapHeld>>,
}

/// The process's thread starts asked for whose threads have not begun.
static STARTING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One start of `STARTING`, dropped by its thread as it begins, when what its
/// start maps is mapped, or with the closure of a start the system refused.
pub(crate) struct ThreadRoom(());

impl ThreadRoom {
    /// One more, and how many that makes. Counted before anything is asked
    /// for: of two that ask at once, one at least asks for both.
    fn counted() -> (ThreadRoom, usize) {
        let before = STARTING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (ThreadRoom(()), before + 1)
    }

    /// What the thread runs: `body`, the start no longer in flight.
    pub(crate) fn then<R>(self, body: impl FnOnce() -> R) -> impl FnOnce() -> R {
        move || {
            drop(self);
            body()
        }
    }
}

impl Drop for ThreadRoom {
    fn drop(&mut self) {
        STARTING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A mapping the kernel counts as `2 * pairs + 1`, each a page nothing
/// touches: pages that may be read between pages of no access.
#[cfg(target_os = "linux")]
struct Split {
    at: usize,
    len: usize,
}

#[cfg(target_os = "linux")]
impl Split {
    /// The kernel's refusal where it has not as many left for the process
    /// (`vm.max_map_count`).
    fn of(pairs: usize) -> std::io::Result<Split> {
        // Pages the kernel keeps in sections of 64 KiB at the most.
        const PAGE: usize = 64 << 10;
        let len = (2 * pairs + 1) * PAGE;
        // SAFETY: a new mapping of pages nothing touches.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let split = Split {
            at: p as usize,
            len,
        };
        for i in 0..pairs {
            // SAFETY: a page of the mapping above. Between two it splits it.
            let rc = unsafe { libc::mprotect(p.byte_add((2 * i + 1) * PAGE), PAGE, 0) };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(split)
    }
}

#[cfg(target_os = "linux")]
impl Drop for Split {
    fn drop(&mut self) {
        // SAFETY: the mapping `of` made, whole, which nothing else holds.
        unsafe { libc::munmap(self.at as *mut libc::c_void, self.len) };
    }
}

/// The mappings the start of a thread of the standard library's takes, made
/// and given back: a stack, a heap and a signal stack, each beside pages of no
/// access. As many again for each start in flight, which may have mapped none
/// of its own yet. The standard library ends the process where the kernel
/// refuses the last two. A thread that is no start may take them in the few
/// calls between.
#[cold]
#[inline(never)]
pub(crate) fn room_for_a_thread() -> std::io::Result<ThreadRoom> {
    let (room, starts) = ThreadRoom::counted();
    #[cfg(target_os = "linux")]
    drop(Split::of(3 * starts)?);
    #[cfg(not(target_os = "linux"))]
    let _ = starts;
    Ok(room)
}

/// The mappings a start by the system's call takes: a stack and a heap, each
/// beside pages of no access.
#[cfg(target_os = "linux")]
const STARTED: usize = 2;

/// The starts at once that `SPARE` has mappings for, as many as a store makes.
#[cfg(target_os = "linux")]
const SPARED: usize = 4;

/// Mappings the process keeps from its first start on, for a thread that
/// begins where the kernel has none left (`first_memory`).
#[cfg(target_os = "linux")]
static SPARE: std::sync::Mutex<Option<Split>> = std::sync::Mutex::new(None);

/// The room of a start by the system's call: `SPARE`, made where it is not
/// held, and refused where the kernel has not the mappings. Past the starts it
/// serves each asks for its own, as `room_for_a_thread` does.
#[cfg(not(target_family = "wasm"))]
fn spare_for_a_thread() -> std::io::Result<ThreadRoom> {
    let (room, starts) = ThreadRoom::counted();
    #[cfg(target_os = "linux")]
    if starts > SPARED {
        drop(Split::of(STARTED * starts)?);
    } else {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        if spare.is_none() {
            *spare = Some(Split::of(STARTED * SPARED)?);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = starts;
    Ok(room)
}

/// The first memory this thread asks for, which maps it a heap: where the
/// kernel has no mapping left for one, `SPARE` is given back for it. Asked for
/// here, where a refusal can be answered: everywhere else it ends the process.
#[cfg(not(target_family = "wasm"))]
fn first_memory() {
    let some = std::alloc::Layout::new::<[u64; 8]>();
    // SAFETY: a layout of some bytes, given back below as it was asked for.
    // Seen by the compiler as used, which else asks for none.
    let two = [(); 2].map(|()| std::hint::black_box(unsafe { std::alloc::alloc(some) }));
    // glibc answers a thread it can map no heap for with a mapping apiece,
    // whose bytes begin sixteen past a page's. Two of a heap never both do.
    let none = two.map(|p| p.is_null() || (cfg!(target_env = "gnu") && p as usize % 4096 == 16));
    for p in two.into_iter().filter(|p| !p.is_null()) {
        // SAFETY: as asked for above.
        unsafe { std::alloc::dealloc(p, some) };
    }
    #[cfg(target_os = "linux")]
    if none == [true; 2] {
        // Unmapped under the lock: a second thread that finds it gone finds
        // its mappings free.
        drop(SPARE.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = none;
}

#[cfg(not(target_family = "wasm"))]
/// The stack of a thread `start_thread` makes: the standard library's own.
#[cfg(not(target_family = "wasm"))]
pub(crate) const THREAD_STACK: usize = 2 << 20;

#[cfg(all(any(test, debug_assertions), not(target_family = "wasm")))]
thread_local! {
    /// The name `start_thread` gave the thread that asks.
    static NAMED: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// The name of the thread that asks, where `start_thread` made it. The
/// standard library knows such a thread by no name.
#[cfg(all(any(test, debug_assertions), not(target_family = "wasm")))]
pub(crate) fn thread_name() -> Option<&'static str> {
    NAMED.try_with(|n| n.get()).ok().flatten()
}

/// What wakes a thread `start_thread` made, whether it stands yet or not: a
/// wake that comes before it does is its first sleep's.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Default)]
pub(crate) struct ThreadWaker(std::sync::Arc<Stands>);

#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
struct Stands {
    thread: std::sync::OnceLock<std::thread::Thread>,
    /// Woken before `thread` was set, which is set under this lock.
    owed: std::sync::Mutex<bool>,
}

#[cfg(not(target_family = "wasm"))]
impl ThreadWaker {
    pub(crate) fn unpark(&self) {
        match self.0.thread.get() {
            Some(t) => t.unpark(),
            None => self.owe(),
        }
    }

    #[cold]
    fn owe(&self) {
        let mut owed = self.0.owed.lock().unwrap_or_else(|e| e.into_inner());
        match self.0.thread.get() {
            Some(t) => t.unpark(),
            None => *owed = true,
        }
    }

    /// This thread is the one to wake.
    fn stands(&self) {
        let me = std::thread::current();
        let owed = self.0.owed.lock().unwrap_or_else(|e| e.into_inner());
        if *owed {
            me.unpark();
        }
        let _ = self.0.thread.set(me);
    }
}

/// What a thread's body answered, or its panic.
#[cfg(not(target_family = "wasm"))]
type Ran<T> = std::sync::Mutex<Option<std::thread::Result<T>>>;

/// The system's name for a thread, a pointer in some of its libraries.
#[cfg(not(target_family = "wasm"))]
struct ThreadId(libc::pthread_t);

// SAFETY: a name nothing here looks behind, which the calls that take it take
// on any thread.
#[cfg(not(target_family = "wasm"))]
unsafe impl Send for ThreadId {}
// SAFETY: as `Send`: read alone where it is shared.
#[cfg(not(target_family = "wasm"))]
unsafe impl Sync for ThreadId {}

/// A thread `start_thread` made, as `std::thread::JoinHandle` is one of the
/// standard library's: dropped, the thread goes on and nobody joins it.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct ThreadHandle<T> {
    /// Taken by the join, past which the id is another thread's to have.
    id: Option<ThreadId>,
    waker: ThreadWaker,
    ran: std::sync::Arc<Ran<T>>,
}

#[cfg(not(target_family = "wasm"))]
impl<T> ThreadHandle<T> {
    pub(crate) fn thread(&self) -> &ThreadWaker {
        &self.waker
    }

    /// Whether the body has answered: the thread lets go of `ran` after.
    pub(crate) fn is_finished(&self) -> bool {
        std::sync::Arc::strong_count(&self.ran) == 1
    }

    pub(crate) fn join(mut self) -> std::thread::Result<T> {
        if let Some(ThreadId(id)) = self.id.take() {
            // SAFETY: a thread neither joined nor detached, by its one handle.
            let rc = unsafe { libc::pthread_join(id, std::ptr::null_mut()) };
            assert_eq!(rc, 0, "a store's thread is joined");
        }
        let answer = self.ran.lock().unwrap_or_else(|e| e.into_inner()).take();
        answer.expect("a thread that ended has answered")
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T> Drop for ThreadHandle<T> {
    fn drop(&mut self) {
        if let Some(ThreadId(id)) = self.id {
            // SAFETY: a thread not joined, by its one handle.
            unsafe { libc::pthread_detach(id) };
        }
    }
}

/// `body` on a thread of its own, named `name`, by the system's call. One the
/// standard library starts maps a signal stack once it has begun, and ends
/// the process where the kernel refuses it (`vm.max_map_count`).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn start_thread<T: Send + 'static>(
    name: &'static str,
    stack: usize,
    body: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<ThreadHandle<T>> {
    let room = spare_for_a_thread()?;
    let waker = ThreadWaker::default();
    let ran: std::sync::Arc<Ran<T>> = Default::default();
    let (stands, answer) = (waker.clone(), ran.clone());
    let id = start_boxed(
        name,
        stack,
        Box::new(move || {
            stands.stands();
            drop(room);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
            *answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        }),
    )?;
    let id = Some(ThreadId(id));
    Ok(ThreadHandle { id, waker, ran })
}

/// A thread's name and what it runs, which raises no panic, until it runs it.
#[cfg(not(target_family = "wasm"))]
type Started = (&'static str, Option<Box<dyn FnOnce() + Send>>);

/// `start_thread`'s call, once for every type of body.
#[cfg(not(target_family = "wasm"))]
#[cold]
#[inline(never)]
fn start_boxed(
    name: &'static str,
    stack: usize,
    body: Box<dyn FnOnce() + Send>,
) -> std::io::Result<libc::pthread_t> {
    extern "C" fn run(started: *mut libc::c_void) -> *mut libc::c_void {
        first_memory();
        // Given back once the body has run. It is of the starter's heap: given
        // back sooner, the body's first request of its size has it, and grows
        // it under that heap's lock, which the starter waits for.
        // SAFETY: the box below, given up to this thread alone.
        let mut started = unsafe { Box::from_raw(started.cast::<Started>()) };
        let (name, body) = (started.0, started.1.take());
        #[cfg(any(test, debug_assertions))]
        NAMED.set(Some(name));
        // The system's name for the thread: fifteen bytes and a zero.
        let mut said = [0u8; 16];
        for (to, from) in said[..15].iter_mut().zip(name.bytes()) {
            *to = from;
        }
        // SAFETY: a C string, and this thread.
        unsafe {
            #[cfg(target_os = "macos")]
            libc::pthread_setname_np(said.as_ptr().cast());
            #[cfg(not(target_os = "macos"))]
            libc::pthread_setname_np(libc::pthread_self(), said.as_ptr().cast());
        }
        if let Some(body) = body {
            body();
        }
        drop(started);
        std::ptr::null_mut()
    }
    let started: *mut Started = Box::into_raw(Box::new((name, Some(body))));
    let mut id = std::mem::MaybeUninit::<libc::pthread_t>::uninit();
    let mut attr = std::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
    // SAFETY: attributes made, used and given back here.
    let rc = unsafe {
        match libc::pthread_attr_init(attr.as_mut_ptr()) {
            0 => {
                let rc = match libc::pthread_attr_setstacksize(attr.as_mut_ptr(), stack) {
                    0 => libc::pthread_create(id.as_mut_ptr(), attr.as_ptr(), run, started.cast()),
                    rc => rc,
                };
                libc::pthread_attr_destroy(attr.as_mut_ptr());
                rc
            }
            rc => rc,
        }
    };
    if rc != 0 {
        // SAFETY: no thread was made, and the box is this call's still.
        drop(unsafe { Box::from_raw(started) });
        return Err(std::io::Error::from_raw_os_error(rc));
    }
    // SAFETY: a call that answered zero has written the id.
    Ok(unsafe { id.assume_init() })
}

/// A file of the process's memory, gone with its last handle and its last
/// mapping.
#[cfg(target_os = "linux")]
pub(crate) fn memory_file() -> std::io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    // SAFETY: a NUL-terminated name and a flag; the descriptor returned is
    // owned by nothing else.
    let fd = unsafe { libc::memfd_create(c"supdb".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a descriptor just made and owned here.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}
/// Asked for by nothing: no index is kept in memory for its file to come
/// (`Options::ords_behind`).
#[cfg(not(any(target_os = "linux", target_family = "wasm")))]
pub(crate) fn memory_file() -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// What a mapping of part of a file holds on for as long as it stands
/// (`MmapBytes::from_map_held`): dropped once the mapping is unmapped. A
/// store kept in one file holds a file's room by it, so the room is not
/// given to another file under a reader (`db::onefile`).
#[cfg(not(target_family = "wasm"))]
pub(crate) trait MapHeld: Send + Sync {
    /// The memory mapped is a file's pages from here (`MmapBytes::file_over`),
    /// asked once, while its readers stand.
    fn filed(&self) {}
}

// SAFETY: the pointer is into a mapping `own` keeps for the value's life,
// read-only through this type; a mapped file is `Send + Sync` and so is a
// pager.
#[cfg(not(target_family = "wasm"))]
unsafe impl Send for MmapBytes {}
// SAFETY: as `Send`'s.
#[cfg(not(target_family = "wasm"))]
unsafe impl Sync for MmapBytes {}

/// What stands behind a paged mapping: address space `len` bytes long at
/// `base`, of which a range is readable once `ensure` has answered for it
/// and for as long as the caller's protection holds (`db::pager`).
///
/// The engine's: crate-private, and its address asked for only with a token
/// this module alone makes (`BaseAddressToken`), so the one reader of it is
/// `MmapBytes::paged`, which lends nothing of it unasked.
///
/// A paged mapping answers `Bytes::authenticated` with yes, but for one
/// lent through a section's checks (`MmapBytes::checked`), and the readers
/// over it skip the checks of their own that would ask for a section whole
/// (the key section's checksum row, the ordered index's checksum). So an
/// implementor answers `ensure` and `piece_from` only for bytes it has
/// checked: the pager does, by each chunk's tag. A stand-in that checks
/// nothing, as a test's does, leaves those bytes checked by nobody.
#[cfg(not(target_family = "wasm"))]
pub(crate) trait Paging: Send + Sync {
    /// The mapping's first byte; it does not move.
    fn base_address(&self, _: BaseAddressToken) -> *const u8;
    /// The file's length in bytes.
    fn size(&self) -> u64;
    /// `len` bytes at `off` made present; false where they cannot be (a
    /// range past the end, bytes that fail their check, a read that
    /// failed), in which case nothing of the range may be read.
    #[cfg(any(feature = "cipher", test))]
    fn ensure(&self, off: u64, len: usize) -> bool;
    /// `len` bytes at `off` made present, and where they lie: in the
    /// mapping at its base and `off` for the pager's cache, which a range
    /// asked for again finds in the same place, or wherever a view read
    /// in order keeps them (`pager::Stream`), which recycles its buffer
    /// at its holder's rests and so lends a range until then and no
    /// longer. `None` where `ensure` would answer false.
    fn place(&self, off: u64, len: usize) -> Option<*const u8>;
    /// `piece_from`, and where the piece's bytes from `off` lie, as
    /// `place` says.
    fn place_piece(&self, off: u64) -> Option<(*const u8, usize)>;
    /// Where the piece holding `off` ends.
    fn piece_end(&self, off: u64) -> u64;
    /// The piece holding `off` made present from `off` to its end, and how
    /// many bytes that is; zero where it cannot be, or `off` is past the
    /// end.
    fn piece_from(&self, off: u64) -> usize;
    /// How what stands behind the mapping is about to be read: far apart
    /// (`random`), or in order.
    fn advise(&self, random: bool);
    /// The share of `len` bytes at `off` that a read would find in memory:
    /// present in the mapping, or in the kernel's cache of what stands
    /// behind it.
    fn resident(&self, off: u64, len: usize) -> f64;
    /// The kernel's cache of what stands behind `len` bytes at `off` given
    /// up, for bytes nothing is expected to read again soon; what the
    /// mapping holds present is its owner's to give back.
    fn forget(&self, off: u64, len: usize);
    /// What stands behind `len` bytes at `off` asked of the kernel now, in
    /// the background, and the bytes asked for: nothing for bytes the
    /// mapping holds present.
    fn willneed(&self, off: u64, len: usize) -> usize;
    /// What stands behind the bytes of `len` at `off` that the mapping
    /// does not hold present, mapped into this process's page tables
    /// (`Bytes::populate_read`): true where the kernel took the advice for
    /// any of it. Nothing for bytes the mapping holds present.
    fn populate(&self, off: u64, len: usize) -> bool;
    /// The share of `len` bytes at `off` a read reaches with no fault of
    /// the page tables': present in the mapping, or what stands behind
    /// them mapped (`Bytes::mapped_share`). `None` for an empty range or
    /// where the kernel will not say.
    fn mapped(&self, off: u64, len: usize) -> Option<f64>;
    /// The mapped file this lends through checks of its own
    /// (`MmapBytes::checked`), for `MmapBytes::plain`; a pager has none.
    fn checks_mapped(&self) -> Option<&MmapBytes> {
        None
    }
    /// Whether what holds the byte at `off` has been given back whole, so
    /// that the next read of it makes it present from the file again, for a
    /// test that damages the file. `mapped` answers less: it stops counting
    /// a chunk once it is marked to go, and a read may take it back from
    /// the mark as it was.
    #[cfg(all(test, target_os = "linux", feature = "cipher"))]
    fn given_back(&self, _off: u64) -> bool {
        false
    }
}

/// What a mapped file read as a paged one is held to before it lends a
/// range (`MmapBytes::checked`): given the bytes of the whole file and the
/// range asked for, the bytes the range is lent from -- the file's own
/// where the range holds, another copy of the file's bytes where the check
/// made one, at the same offsets -- and none where it may not be lent.
#[cfg(not(target_family = "wasm"))]
pub(crate) trait LendCheck: Send + Sync {
    /// `ask` is told the file's bytes a check is about to read in order,
    /// and answers whether it asked the kernel for them (`CheckedMap::ask`).
    fn source<'a>(
        &'a self,
        whole: &'a [u8],
        off: u64,
        len: usize,
        ask: &dyn Fn(u64, usize) -> bool,
    ) -> Option<&'a [u8]>;
}

/// A mapped file lent as a paged mapping lends, a range at a time and each
/// range held to `check` first (`MmapBytes::checked`): for a segment whose
/// key section is verified a piece at the first read that touches it
/// (`blob::Blob::open_checked_as_read`), which a reader then reads by the
/// piece, out of line of every reader of a mapped file.
#[cfg(not(target_family = "wasm"))]
struct CheckedMap {
    map: MmapBytes,
    check: std::sync::Arc<dyn LendCheck>,
}

#[cfg(not(target_family = "wasm"))]
impl CheckedMap {
    fn whole(&self) -> &[u8] {
        // SAFETY: the whole of a mapped file, which `map` keeps.
        unsafe { std::slice::from_raw_parts(self.map.ptr, self.map.lend as usize) }
    }

    /// The `len` bytes at `off` that a check is about to read in order,
    /// asked of the kernel where they are not resident, and whether they
    /// were: the mapping is advised for reads far apart in a phase of point
    /// reads, under which a piece's four pages came in four faults one
    /// after another, 7.9 a cold first read of a store of a million keys.
    #[cold]
    #[inline(never)]
    fn ask(&self, off: u64, len: usize) -> bool {
        if self.map.resident_share(off, len).unwrap_or(0.0) >= 1.0 {
            return false;
        }
        self.map.advise_willneed(off, len) > 0
    }
}

#[cfg(not(target_family = "wasm"))]
impl Paging for CheckedMap {
    fn base_address(&self, _: BaseAddressToken) -> *const u8 {
        self.map.ptr
    }
    fn size(&self) -> u64 {
        self.map.len
    }
    #[cfg(any(feature = "cipher", test))]
    fn ensure(&self, off: u64, len: usize) -> bool {
        self.place(off, len).is_some()
    }
    fn place(&self, off: u64, len: usize) -> Option<*const u8> {
        let end = off.checked_add(len as u64)?;
        let from = self
            .check
            .source(self.whole(), off, len, &|at, n| self.ask(at, n))?;
        from.get(off as usize..end as usize).map(<[u8]>::as_ptr)
    }
    fn place_piece(&self, off: u64) -> Option<(*const u8, usize)> {
        let n = self.piece_from(off);
        (n > 0)
            .then(|| self.place(off, n).map(|p| (p, n)))
            .flatten()
    }
    fn piece_end(&self, off: u64) -> u64 {
        self.map.piece_end(off)
    }
    fn piece_from(&self, off: u64) -> usize {
        let end = self.piece_end(off);
        let n = end.saturating_sub(off) as usize;
        if n == 0 || self.place(off, n).is_none() {
            return 0;
        }
        n
    }
    fn advise(&self, random: bool) {
        if random {
            self.map.advise_random();
        } else {
            self.map.advise_normal();
        }
    }
    fn resident(&self, off: u64, len: usize) -> f64 {
        self.map.resident_share(off, len).unwrap_or(0.0)
    }
    fn forget(&self, off: u64, len: usize) {
        self.map.advise_dontneed_range(off, len);
    }
    fn willneed(&self, off: u64, len: usize) -> usize {
        self.map.advise_willneed(off, len)
    }
    fn populate(&self, off: u64, len: usize) -> bool {
        self.map.populate_read(off, len)
    }
    fn mapped(&self, off: u64, len: usize) -> Option<f64> {
        self.map.mapped_share(off, len)
    }
    fn checks_mapped(&self) -> Option<&MmapBytes> {
        Some(&self.map)
    }
}

/// The token `Paging::base_address` takes: made in this module alone (its
/// field is private), so the address behind a paged mapping is asked for by
/// `MmapBytes::paged` and by nobody else.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct BaseAddressToken(());

/// The most of a mapping one `MADV_WILLNEED` asks for. Linux reads a
/// will-need range ahead only up to the larger of the device's largest
/// request and the file's readahead window, and drops the rest of the
/// range without a word (`force_page_cache_ra`): one ask over 104 evicted
/// pages brought in all of them where the device takes 4 MiB a request and
/// 64 where it takes 256 KiB, the ARM runner's. The window is 128 KiB unless
/// it was lowered, so an ask cut into pieces of that is read whole.
#[cfg(not(target_family = "wasm"))]
pub const WILLNEED_PIECE: usize = 128 << 10;

/// The refusal of what stands at `path`, a name of a store's: damage, as a
/// file's bytes can be.
#[cold]
#[cfg(not(target_family = "wasm"))]
pub(crate) fn not_of_a_store(path: &std::path::Path, what: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("{} is {what}, not a file of a store", path.display()),
    )
}

/// The flag under which an open waits for nobody (`store_open`). Miri knows
/// no such flag and refuses the open: it runs the reads of a segment, which
/// a test writes to a file of its own first.
#[cfg(all(unix, not(miri)))]
const UNWAITED: libc::c_int = libc::O_NONBLOCK;
#[cfg(all(unix, miri))]
const UNWAITED: libc::c_int = 0;

/// A file of a store opened by `how`: what every open of one by its name
/// goes through, a creation's included.
///
/// A final symlink is not followed: a store makes none, so a name of its
/// own that is one was put there by someone who can write the directory, to
/// point a read or a write of the store's at a file outside it. The names
/// the store joins are each a plain file of the directory
/// (`db::vault::plain_name`), so an open cannot leave it by a name; this is
/// the other way out. And nothing opened waits: an open
/// of a pipe waits for its other end, for good where none comes, so it is
/// opened without waiting and refused by what it is.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn store_open(
    how: &mut std::fs::OpenOptions,
    path: &std::path::Path,
) -> Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = match how.custom_flags(libc::O_NOFOLLOW | UNWAITED).open(path) {
            Ok(f) => f,
            Err(e) => {
                return Err(match e.raw_os_error() {
                    Some(libc::ELOOP) => not_of_a_store(path, "a symbolic link"),
                    // A pipe with no reader, or a socket.
                    Some(libc::ENXIO) => not_of_a_store(path, "a pipe or a socket"),
                    _ => e,
                });
            }
        };
        // A directory opens and answers every read with the system's own
        // refusal, so it is left to that.
        let kind = file.metadata()?.file_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(not_of_a_store(path, "a pipe or a device"));
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    how.open(path)
}

#[cfg(not(target_family = "wasm"))]
impl MmapBytes {
    /// The file at `path`, mapped for reading.
    ///
    /// # Safety
    ///
    /// The file must not be cut short, and its mapped bytes must not be
    /// written, by this process or any other, for as long as the mapping
    /// or any slice lent from it lives. A read of a page a file no longer
    /// holds ends the process with `SIGBUS`, and bytes changed under a
    /// lent slice break what Rust's references promise. A store's own
    /// files keep this contract while the store is open (`docs/rust.md`).
    pub unsafe fn open(path: impl AsRef<std::path::Path>) -> crate::Result<MmapBytes> {
        let path = path.as_ref();
        let said = |e| crate::error::said_at(e, "mapping", path);
        let file = std::fs::File::open(path).map_err(said)?;
        // SAFETY: the caller's contract, above.
        let map = MmapBytes::from_map(unsafe { memmap2::Mmap::map(&file).map_err(said)? });
        #[cfg(target_os = "linux")]
        let map = MmapBytes {
            told: residency_told(&file, path),
            ..map
        };
        Ok(map)
    }

    /// `open` for a file of a store, which the store's contract keeps
    /// whole and unchanged while it is open: it writes a file it has
    /// named never again, and another process's change is the host's to
    /// keep from it (`docs/rust.md`).
    ///
    /// Opened as every file of a store is (`store_open`).
    pub(crate) fn open_store(path: &std::path::Path) -> Result<MmapBytes> {
        Ok(MmapBytes::from_map(MmapBytes::store_map(path)?.1))
    }

    /// A store's file opened and mapped whole.
    fn store_map(path: &std::path::Path) -> Result<(std::fs::File, memmap2::Mmap)> {
        let file = store_open(std::fs::OpenOptions::new().read(true), path)?;
        // SAFETY: the store's contract, as `open_store` has it.
        match unsafe { memmap2::Mmap::map(&file) } {
            Ok(map) => Ok((file, map)),
            Err(e) => Err(crate::db::vault::unmapped(&file, e)),
        }
    }

    /// `open_store`, its bytes lent from a copy of them in memory until the
    /// file is said to be synced (`file_back`): for a file this process has
    /// written and not synced, whose pages the kernel may drop unwritten
    /// where the device refuses them. The copy is read back from the file,
    /// so whoever asks for one holds it to the file's checksums before a
    /// byte of it is handed on. The plain mapping where the memory or the
    /// read is refused, and off Linux, which has no call that puts one
    /// mapping in another's place.
    #[cfg(target_os = "linux")]
    pub(crate) fn open_store_copied(path: &std::path::Path) -> Result<MmapBytes> {
        use std::os::unix::fs::FileExt;
        let (file, map) = MmapBytes::store_map(path)?;
        let len = map.len();
        // As far past a boundary of a huge page as the file's own mapping,
        // which the kernel lays as the file's large pages lie: the file is
        // moved here, and read here for the store's life. A processor that
        // takes neighbouring pages in one entry of its TLB does so only where
        // address and frame agree in their low bits.
        let spare = if len < HUGE { 0 } else { HUGE };
        let copied = || {
            let mut to = memmap2::MmapOptions::new().len(len + spare).map_anon()?;
            let at = match spare {
                0 => 0,
                _ => (map.as_ptr() as usize).wrapping_sub(to.as_ptr() as usize) % HUGE,
            };
            let _ = to.advise_range(memmap2::Advice::HugePage, at, len);
            file.read_exact_at(&mut to[at..at + len], 0)?;
            Ok::<_, std::io::Error>((to.make_read_only()?, at))
        };
        Ok(match copied() {
            Ok((copy, at)) => MmapBytes {
                ptr: copy[at..].as_ptr(),
                lend: len as u64,
                len: len as u64,
                copy: Some(Box::new(Copied {
                    file: std::sync::Mutex::new(Some(Behind {
                        file,
                        map,
                        charge: None,
                    })),
                })),
                ..MmapBytes::from_map(copy)
            },
            Err(_) => MmapBytes::from_map(map),
        })
    }
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn open_store_copied(path: &std::path::Path) -> Result<MmapBytes> {
        MmapBytes::open_store(path)
    }

    /// Whether what is lent is a copy in memory still (`open_store_copied`).
    pub(crate) fn copied(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.copy.as_ref().is_some_and(|c| c.file().is_some());
        #[cfg(not(target_os = "linux"))]
        false
    }

    /// Whether what is lent is memory with no file behind it (`from_memory`).
    pub(crate) fn no_file(&self) -> bool {
        let filed = |m: &Mapped| m.filed.load(std::sync::atomic::Ordering::Acquire);
        self.fileless && !matches!(&self.own, Own::Map(m) if filed(m))
    }

    /// A mapping's bytes whole, of memory with no file behind it.
    pub(crate) fn whole(&self) -> &[u8] {
        debug_assert!(self.fileless, "memory of the store's own");
        // SAFETY: `ptr` and `lend` are the mapping `own` keeps, which nothing
        // writes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.lend as usize) }
    }

    pub(crate) fn len_whole(&self) -> usize {
        self.lend as usize
    }

    /// `charge` kept for as long as the copy stands, where one does.
    pub(crate) fn charge_copy(&self, charge: &std::sync::Arc<dyn MapHeld>) {
        #[cfg(target_os = "linux")]
        if let Some(c) = &self.copy {
            if let Some(b) = c.file().as_mut() {
                b.charge = Some(charge.clone());
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = charge;
    }

    /// The file's own mapping put in the copy's place, under every borrow
    /// into it: the caller says the file's sync has answered `Ok`, so the
    /// two hold the same bytes and keep them. A mapping with no copy is left
    /// as it is.
    ///
    /// Moved and not mapped again: the move asks nothing of the file system,
    /// and carries the advice the file's mapping was given meanwhile. A
    /// reader that touches the range while the kernel moves it waits in its
    /// fault for the address space's lock and finds the file there.
    ///
    /// The kernel refuses a move at one of two points. Before it takes the
    /// range down, where the process has its most mappings, the copy stands
    /// and is kept, the same bytes. Past that, where it has no memory for
    /// the move, the range is a hole, which any thread's next mapping may be
    /// given: the file is mapped there at once, and where that is refused
    /// too the process ends, since a read would go on over a hole or over
    /// another's bytes. Told apart by whether the range is mapped whole, so
    /// another thread's mapping given all of a hole in the moment between is
    /// not told from the copy.
    pub(crate) fn file_back(&self) {
        #[cfg(target_os = "linux")]
        if let Some(c) = &self.copy {
            let mut file = c.file();
            let Some(b) = file.take() else {
                return;
            };
            *file = MmapBytes::move_over(self.ptr, b);
        }
    }

    /// The file at `path`, which holds what this memory does and is synced,
    /// put in the memory's place under every borrow into it and every
    /// mapping that shares it, as `file_back` puts a copy's, and advised for
    /// reads far apart where `random`: the memory stands where the file does
    /// not open or the kernel refuses. Opened by its name, the handle it was
    /// written through being no reader's: the name is one this store alone
    /// gave, once, and no file a store names changes.
    #[cfg(target_os = "linux")]
    pub(crate) fn file_over(&self, path: &std::path::Path, random: bool) -> Result<()> {
        let Own::Map(own) = &self.own else {
            return Ok(());
        };
        let (file, map) = MmapBytes::store_map(path)?;
        if !self.no_file() || map.len() != own.map.len() {
            return Err(std::io::Error::other("no memory of the file's length"));
        }
        if random {
            let _ = map.advise(memmap2::Advice::Random);
        }
        let b = Behind {
            file,
            map,
            charge: None,
        };
        if MmapBytes::move_over(self.ptr, b).is_none() {
            own.filed.store(true, std::sync::atomic::Ordering::Release);
            if let Some(held) = &own._hold {
                held.filed();
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn file_over(&self, _: &std::path::Path, _: bool) -> Result<()> {
        Ok(())
    }

    /// `b`'s mapping moved to `ptr`, over as many bytes of memory that hold
    /// what it does (`file_back`); handed back where the memory stands.
    #[cfg(target_os = "linux")]
    fn move_over(ptr: *const u8, b: Behind) -> Option<Behind> {
        {
            let (from, len) = (b.map.as_ptr() as *mut libc::c_void, b.map.len());
            let to = ptr as *mut libc::c_void;
            #[cfg(test)]
            let refused = MOVE_REFUSED.take();
            #[cfg(not(test))]
            let refused = None;
            let at = match refused {
                // SAFETY: both ranges are whole pages of mappings this value
                // owns, the file's and the copy's, `len` bytes of each; the
                // copy's is replaced under one hold of the address space's
                // lock by the same bytes, read-only as it was, so every
                // borrow into it reads on; and the file's is owned from here
                // by `own`, whose range is the copy's.
                None => unsafe {
                    libc::mremap(
                        from,
                        len,
                        len,
                        libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED,
                        to,
                    )
                },
                Some(hole) => {
                    if hole {
                        // SAFETY: as the refused move leaves it, for a test
                        // whose readers hold no borrow meanwhile.
                        unsafe { libc::munmap(to, len) };
                    }
                    libc::MAP_FAILED
                }
            };
            if at != libc::MAP_FAILED {
                std::mem::forget(b.map);
                return None;
            }
            // SAFETY: a question of the range, which writes nothing: `ENOMEM`
            // where part of it is mapped by nothing.
            if unsafe { libc::msync(to, len, libc::MS_ASYNC) } == 0 {
                return Some(b);
            }
            use std::os::fd::AsRawFd;
            // SAFETY: never over a mapping that stands there: the range is
            // the reservation's own, and the bytes the copy's.
            let at = unsafe {
                libc::mmap(
                    to,
                    len,
                    libc::PROT_READ,
                    libc::MAP_SHARED | libc::MAP_FIXED_NOREPLACE,
                    b.file.as_raw_fd(),
                    0,
                )
            };
            if at != to {
                eprintln!(
                    "supdb: a segment's mapping was lost to a move the kernel refused: {}",
                    std::io::Error::last_os_error()
                );
                std::process::abort();
            }
            None
        }
    }

    /// A mapping already made, under the contract `open` takes, and of a
    /// file this process owns or may write: of any other, Linux says that
    /// every page is in memory, and the asks a reader makes ahead of its
    /// reads are not made. `open` tells the two apart.
    pub fn from_map(map: memmap2::Mmap) -> MmapBytes {
        MmapBytes::over(std::sync::Arc::new(Mapped {
            map,
            filed: Default::default(),
            _hold: None,
        }))
    }

    /// All of a mapped file, lent on the bounds check alone.
    fn over(mapped: std::sync::Arc<Mapped>) -> MmapBytes {
        MmapBytes {
            ptr: mapped.map.as_ptr(),
            lend: mapped.map.len() as u64,
            len: mapped.map.len() as u64,
            own: Own::Map(mapped),
            authenticated: false,
            told: true,
            fileless: false,
            #[cfg(target_os = "linux")]
            copy: None,
        }
    }

    /// Memory no file is behind, read as a mapped file is, and never told
    /// to drop its pages: they are the only copy there is. With `held`, where
    /// it is given, kept until the mapping has gone.
    pub(crate) fn from_memory(map: memmap2::Mmap, held: Option<Box<dyn MapHeld>>) -> MmapBytes {
        MmapBytes {
            fileless: true,
            ..MmapBytes::over(std::sync::Arc::new(Mapped {
                map,
                filed: Default::default(),
                _hold: held,
            }))
        }
    }

    /// The mapped file under this source, lent on the bounds check alone
    /// over the same mapping: a mapped file's own, and the one a source
    /// lent through checks (`checked`) checks. `None` for a pager's, which
    /// has none. No page is mapped again and no address moves, so what was
    /// taken of the one stands for the other. `None` too for a mapping lent
    /// from a copy, or once lent so (`open_store_copied`), which begins
    /// inside its reservation and is the one that puts its file back.
    pub(crate) fn plain(&self) -> Option<MmapBytes> {
        #[cfg(target_os = "linux")]
        if self.copy.is_some() {
            return None;
        }
        match &self.own {
            Own::Map(m) => Some(MmapBytes {
                told: self.told,
                fileless: self.fileless,
                ..MmapBytes::over(m.clone())
            }),
            _ => self.behind()?.checks_mapped()?.plain(),
        }
    }

    /// What makes this mapping's bytes present, where they are lent by the
    /// range; `None` for a mapped file.
    fn behind(&self) -> Option<&dyn Paging> {
        match &self.own {
            Own::Map(_) => None,
            Own::Paged(p) => Some(&**p),
        }
    }

    /// A mapping of part of a file, under the contract `open` takes, and
    /// `held` kept until the mapping has gone.
    pub(crate) fn from_map_held(map: memmap2::Mmap, held: Box<dyn MapHeld>) -> MmapBytes {
        MmapBytes::over(std::sync::Arc::new(Mapped {
            map,
            filed: Default::default(),
            _hold: Some(held),
        }))
    }

    /// A mapped file lent as a paged mapping is, a range at a time, each
    /// range held to `check` before it is lent (`LendCheck`): what a reader
    /// that verifies a section as its reads touch it reads through. A
    /// mapping already paged, or not a mapped file, is handed back as it
    /// came (`Err`), its own lending checked as it is.
    pub(crate) fn checked(
        map: MmapBytes,
        check: std::sync::Arc<dyn LendCheck>,
    ) -> std::result::Result<MmapBytes, MmapBytes> {
        if map.map().is_none() || map.lend != map.len {
            return Err(map);
        }
        let mut checked = MmapBytes::paged(std::sync::Arc::new(CheckedMap { map, check }));
        checked.authenticated = false;
        Ok(checked)
    }

    /// `checked` in place: this mapping made the checked one where it can
    /// be, and left as it is where it cannot (`checked`'s `Err`); whether
    /// it was made so.
    pub(crate) fn check_in_place(&mut self, check: std::sync::Arc<dyn LendCheck>) -> bool {
        /// Ends the process if dropped: an unwind between the read out of
        /// `self` and the write back would drop the mapping twice.
        struct Abort;
        impl Drop for Abort {
            fn drop(&mut self) {
                std::process::abort();
            }
        }
        let armed = Abort;
        // SAFETY: the value read out of `self` is written back before
        // `self` is touched again; nothing between unwinds (`checked` tests
        // the mapping and makes an `Arc`, whose failure to allocate aborts),
        // and were it to, `armed` ends the process before `self` is dropped.
        let map = unsafe { std::ptr::read(self) };
        let (map, made) = match MmapBytes::checked(map, check) {
            Ok(m) => (m, true),
            Err(m) => (m, false),
        };
        // SAFETY: `self` holds the value read above, moved out; this puts
        // one back without dropping it.
        unsafe { std::ptr::write(self, map) };
        std::mem::forget(armed);
        made
    }

    /// Whether the chunk that holds the byte at `off` of a paged mapping has
    /// been given back (`Paging::given_back`).
    #[cfg(all(test, target_os = "linux", feature = "cipher"))]
    pub(crate) fn given_back(&self, off: u64) -> bool {
        self.behind().is_some_and(|p| p.given_back(off))
    }

    /// A paged mapping: nothing of it is lent but through `pager`.
    pub(crate) fn paged(pager: std::sync::Arc<dyn Paging>) -> MmapBytes {
        MmapBytes {
            ptr: pager.base_address(BaseAddressToken(())),
            lend: 0,
            len: pager.size(),
            own: Own::Paged(pager),
            authenticated: true,
            told: true,
            fileless: false,
            #[cfg(target_os = "linux")]
            copy: None,
        }
    }

    /// The mapping as it lies: all of a mapped file, and nothing of a
    /// paged mapping, whose bytes are asked for through `slice_at`. Sealed:
    /// the token is a reader's that may read a mapping so
    /// (`whole_map_readers::Reader`, implemented here alone): the ordered
    /// index, which checks its checksum over its heads and reads them where
    /// they lie (`ordindex::lend_seal`), and the stride form, which holds a
    /// mapped file's page to its check over it (`db::zfile::lend_seal`),
    /// each token made in its own module alone, so the compiler refuses
    /// this call in any other. Any other reader asks with `slice_at`. The
    /// token is a zero-sized value and costs the call nothing.
    #[inline]
    pub(crate) fn lend_whole_map<T: whole_map_readers::Reader>(&self, _: T) -> &[u8] {
        // SAFETY: `lend` bytes at `ptr` are a mapped file's, kept by `own`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.lend as usize) }
    }

    /// The mapping's whole range, for a reader that asks for every page of
    /// it before it reads the page. All of a mapped file, as
    /// `lend_whole_map` lends it, the asking nothing. Of a paged mapping it
    /// is address space and not yet bytes: a range of it holds the file's
    /// bytes once it has been asked for (`slice_at`), for as long as the
    /// pin or the hold it was asked under stands, and what was never asked
    /// for, or was asked for under a pin that has ended, reads as anything
    /// at all. So the borrow says where a page is and never that it may be
    /// read, which is the ask's to say.
    ///
    /// Sealed to the stride form's token alone (`db::zfile::lend_seal`):
    /// its readers hold every page a value or a number lies in to the
    /// page's check before the bytes are read (`StrideBody`'s `good`), and
    /// for a file that lends nothing whole that check is where the page is
    /// asked for (`ZFile::stride_page_check`), so a value read through this
    /// borrow is read out of a page asked for under the read's own pin. A
    /// reader with no such check a page asks with `slice_at` and reads what
    /// it is handed.
    ///
    /// Lent as an `AskedRange`, an address and a length that make no
    /// reference: a paged mapping's pages are filled by the thread that
    /// first asks for one and given back once no pinned reader could hold
    /// it, so a slice over the whole range would be a shared borrow of
    /// bytes other threads write. A reader takes a slice of the bytes it
    /// reads, each inside a page it asked for (`AskedRange::span`).
    #[inline]
    pub(crate) fn lend_asked_map(&self, _: StrideLendToken) -> AskedRange<'_> {
        AskedRange {
            ptr: self.ptr,
            len: self.len as usize,
            _lent: std::marker::PhantomData,
        }
    }

    /// The first byte of each system page of `len` bytes at `off` read,
    /// and their wrapping sum, for a warm that makes the pages present
    /// before the reads that want them: a mapped file's pages, clamped to
    /// it; nothing of a paged mapping, whose pages are made present only by
    /// asking for them, so a touch here is none (its lendable length is
    /// zero).
    pub(crate) fn touch(&self, off: u64, len: usize) -> u64 {
        let page = os_page_size() as u64;
        let end = off.saturating_add(len as u64).min(self.lend);
        let mut sum = 0u64;
        let mut at = off;
        while at < end {
            // SAFETY: `at` is inside the `lend` bytes of a mapped file,
            // which `own` keeps for this value's life.
            sum = sum.wrapping_add(u64::from(unsafe { *self.ptr.add(at as usize) }));
            at += page;
        }
        sum
    }

    /// How many bytes from the start the mapping lends whole: a test's
    /// look, which holds a paged mapping to none whatever its bytes are.
    #[cfg(feature = "cipher")]
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn lends(&self) -> u64 {
        self.lend
    }

    /// Where the mapping lies in the process, for a test that reads the
    /// kernel's page table over it.
    #[cfg(all(test, target_os = "linux", not(supdb_emulated)))]
    pub(crate) fn addr(&self) -> usize {
        self.ptr as usize
    }

    /// `how` said of the mapped file `m`, or of the file whose copy it is:
    /// the file's mapping carries it to where the copy lies (`file_back`),
    /// and memory has no use for it.
    fn advise_file(&self, m: &memmap2::Mmap, how: memmap2::Advice) {
        #[cfg(target_os = "linux")]
        if let Some(c) = &self.copy {
            let file = c.file();
            let on = file.as_ref().map_or(m, |b| &b.map);
            debug_assert!(
                file.is_none() || on.len() as u64 == self.len,
                "the file whole"
            );
            let _ = on.advise(how);
            return;
        }
        let _ = m.advise(how);
    }

    /// The mapped file, where this is one. `None` for every other kind,
    /// which says nothing of what it checks (`authenticated`).
    fn map(&self) -> Option<&memmap2::Mmap> {
        match &self.own {
            Own::Map(m) => Some(&m.map),
            Own::Paged(_) => None,
        }
    }

    /// `slice_at` for a range the bounds check did not pass: past the end
    /// of a mapped file, or any range of a paged mapping, which is asked
    /// of its pager here. Out of line and cold, so a mapped file's
    /// `slice_at` is its compare and its slice.
    #[cold]
    #[inline(never)]
    fn slice_slow(&self, off: u64, len: usize) -> Option<&[u8]> {
        let Own::Paged(p) = &self.own else {
            return None;
        };
        if off.checked_add(len as u64)? > self.len {
            return None;
        }
        let at = p.place(off, len)?;
        // SAFETY: `len` bytes made present by `place` where it says they
        // lie, for as long as the pin or the hold they were asked under.
        Some(unsafe { std::slice::from_raw_parts(at, len) })
    }

    /// How many of the system pages that `len` bytes at `off` of a mapped
    /// file lie in the kernel holds in memory now, by `mincore`, and how
    /// many pages that is: the range clamped to the mapping, every page a
    /// byte of it lies in counting, the first from its start; `(0, 0)` for
    /// a range that is empty or past the mapping, and `None` where the
    /// kernel will not say. `Bytes::resident_share` for a mapped file.
    fn mapped_resident(&self, off: usize, len: usize) -> Option<(usize, usize)> {
        if !self.told {
            return None;
        }
        let page = os_page_size();
        let end = off.saturating_add(len).min(self.lend as usize);
        if end <= off {
            return Some((0, 0));
        }
        let base = self.ptr as usize;
        let at = pages_of(base + off..base + end);
        let mut vec = vec![0u8; at.len() / page];
        // SAFETY: the pages are this mapping's, which lives for the call,
        // and `vec` has a byte for every one of them.
        let rc = unsafe {
            libc::mincore(
                at.start as *mut libc::c_void,
                at.len(),
                vec.as_mut_ptr().cast(),
            )
        };
        if rc != 0 {
            return None;
        }
        Some((vec.iter().filter(|&&b| b & 1 != 0).count(), vec.len()))
    }
}

/// What the kernel's count (`mincore`) may say of the `len` mapped bytes at
/// `p` once the bytes of `touched`, offsets in them, have been written and no
/// others: no fewer than the pages touched, and no more than the kernel may
/// have mapped with them. A kernel that hands out larger pages unasked maps a
/// whole one, at a multiple of its size, at the touch of a byte in it: around
/// the bytes touched here, and over an end of the block that lies inside one,
/// which a touch of the mapping beside it brings. Where the kernel is not
/// asked every byte is taken as there.
#[cfg(test)]
pub(crate) fn may_be_resident(
    p: *const u8,
    len: usize,
    touched: std::ops::Range<usize>,
) -> std::ops::RangeInclusive<usize> {
    if !cfg!(target_os = "linux") {
        return len..=len;
    }
    let page = os_page_size();
    may_come(p as usize, len, touched, page, large_page(page))
}

/// `may_be_resident` of pages of `page` bytes under a kernel whose largest
/// page unasked is `large`.
#[cfg(test)]
fn may_come(
    p: usize,
    len: usize,
    touched: std::ops::Range<usize>,
    page: usize,
    large: usize,
) -> std::ops::RangeInclusive<usize> {
    let (from, to) = (p + touched.start, p + touched.end);
    let (mut least, mut most) = (0, 0);
    for at in (p..p + len).step_by(page) {
        let there = |a: usize, n: usize| from < to && a < to && from < a + n;
        let whole = at / large * large;
        least += usize::from(there(at, page));
        most += usize::from(there(whole, large) || whole < p || whole + large > p + len);
    }
    least * page..=most * page
}

/// The largest page this kernel may map at a touch of memory nobody advised:
/// of the sizes it lists, the largest that is `always`, or that is `inherit`
/// where the setting for all is; and `page` where none is.
#[cfg(test)]
fn large_page(page: usize) -> usize {
    let at = std::path::Path::new("/sys/kernel/mm/transparent_hugepage");
    let is = |f: std::path::PathBuf, what: &str| {
        std::fs::read_to_string(f).is_ok_and(|s| s.contains(&format!("[{what}]")))
    };
    let all = is(at.join("enabled"), "always");
    let mut sizes: Vec<usize> = Vec::new();
    let mut listed = false;
    for e in std::fs::read_dir(at).into_iter().flatten().flatten() {
        let name = e.file_name();
        let kb = name.to_str().and_then(|n| {
            let kb = n.strip_prefix("hugepages-")?.strip_suffix("kB")?;
            kb.parse::<usize>().ok()
        });
        let Some(kb) = kb else { continue };
        listed = true;
        let enabled = || e.path().join("enabled");
        if is(enabled(), "always") || all && is(enabled(), "inherit") {
            sizes.push(kb << 10);
        }
    }
    // A kernel from before the list has the one size, and the one setting.
    if !listed && all {
        sizes.push(2 << 20);
    }
    sizes.into_iter().max().unwrap_or(page).max(page)
}

/// The system's page size.
#[cfg(not(target_family = "wasm"))]
pub fn os_page_size() -> usize {
    // SAFETY: a query with no side effect.
    let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(n).unwrap_or(4096).max(1)
}

/// The processors the calling thread may run on: one system call, asked where
/// work is handed to a thread that is to run beside its giver.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn processors() -> usize {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: a set of processors is plain bits, for which zeroes are the
        // empty set, and the call writes no more than the size it is told.
        let n = unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            match libc::sched_getaffinity(0, std::mem::size_of_val(&set), &mut set) {
                0 => libc::CPU_COUNT(&set),
                _ => 0,
            }
        };
        if let Ok(n @ 1..) = usize::try_from(n) {
            return n;
        }
    }
    // Refused, for more processors than the set has room for, or on another
    // system: those that are on.
    // SAFETY: a query with no side effect.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    usize::try_from(n).unwrap_or(1).max(1)
}

/// The pages of `page` bytes that hold a byte of the addresses `at`, whole.
/// Taken of the addresses and not of offsets in a mapping, whose first byte
/// lies inside a page where what it maps does: a file inside another's
/// (`onefile`) may lie at any four kilobytes, and a page may be larger.
#[cfg(not(target_family = "wasm"))]
fn pages_over(at: std::ops::Range<usize>, page: usize) -> std::ops::Range<usize> {
    at.start / page * page..at.end.next_multiple_of(page)
}

/// The pages of `page` bytes wholly inside the addresses `at`, empty where
/// none is (`pages_over`): the kernel refuses an advice that starts anywhere
/// but at one.
#[cfg(any(
    target_os = "linux",
    all(feature = "cipher", not(target_family = "wasm"))
))]
fn pages_within(at: std::ops::Range<usize>, page: usize) -> std::ops::Range<usize> {
    let Some(from) = at.start.checked_next_multiple_of(page) else {
        return at.end..at.end;
    };
    from..(at.end / page * page).max(from)
}

/// `pages_over` of the system's pages.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn pages_of(at: std::ops::Range<usize>) -> std::ops::Range<usize> {
    pages_over(at, os_page_size())
}

/// `pages_within` of the system's pages.
#[cfg(any(
    target_os = "linux",
    all(feature = "cipher", not(target_family = "wasm"))
))]
pub(crate) fn pages_inside(at: std::ops::Range<usize>) -> std::ops::Range<usize> {
    pages_within(at, os_page_size())
}

/// Whether this process's page tables map each page from the one holding
/// address `start` to the one holding `end - 1`, by the present bit of
/// `/proc/self/pagemap`: a flag a page, in order. `None` for an empty
/// range or where the file cannot be read. What `mincore` cannot say,
/// since a page may be resident and unmapped.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn pagemap_present(start: usize, end: usize) -> Option<Vec<bool>> {
    use std::io::{Read, Seek, SeekFrom};
    if end <= start {
        return None;
    }
    let page = os_page_size();
    let (a, b) = (start / page, end.div_ceil(page));
    let mut f = std::fs::File::open("/proc/self/pagemap").ok()?;
    f.seek(SeekFrom::Start((a * 8) as u64)).ok()?;
    let mut buf = vec![0u8; (b - a) * 8];
    f.read_exact(&mut buf).ok()?;
    let (words, _) = buf.as_chunks::<8>();
    Some(words.iter().map(|w| w[7] & 0x80 != 0).collect())
}

#[cfg(not(target_family = "wasm"))]
impl Bytes for MmapBytes {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
        let got = self
            .slice_at(off, dst.len())
            .ok_or_else(|| short(off, dst.len(), self.len))?;
        dst.copy_from_slice(got);
        Ok(())
    }
    #[inline]
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        let end = off.checked_add(len as u64)?;
        if end > self.lend {
            return self.slice_slow(off, len);
        }
        // SAFETY: `off..end` is inside the `lend` bytes of a mapped file,
        // which `own` keeps for this value's life.
        Some(unsafe { std::slice::from_raw_parts(self.ptr.add(off as usize), len) })
    }
    /// A paged mapping lends no byte without being asked for it, and its
    /// lendable length is zero: the range check a mapped file passes is
    /// the refusal, with no test of which kind this is.
    #[inline]
    fn lend_at(&self, off: u64, len: usize, _: LendToken) -> Option<&[u8]> {
        let end = off.checked_add(len as u64)?;
        if end > self.lend {
            return None;
        }
        // SAFETY: as `slice_at`.
        Some(unsafe { std::slice::from_raw_parts(self.ptr.add(off as usize), len) })
    }
    fn piecewise(&self) -> bool {
        matches!(self.own, Own::Paged(_))
    }
    /// A paged mapping lends what its pager has checked, which for the
    /// pager of a store under a cipher is every byte, by its chunk's tag,
    /// and for a mapping lent through a section's checks is that section's
    /// alone (`MmapBytes::checked`); a mapped file checks nothing.
    fn authenticated(&self) -> bool {
        self.authenticated
    }
    const ASK_PIECES: bool = false;
    fn piece_end(&self, off: u64) -> u64 {
        match &self.own {
            Own::Map(_) => off.saturating_add(4096).min(self.len),
            Own::Paged(p) => p.piece_end(off).min(self.len),
        }
    }
    fn piece_at(&self, off: u64) -> Option<&[u8]> {
        match &self.own {
            Own::Map(_) => {
                let end = off.saturating_add(4096).min(self.len);
                self.slice_at(off, usize::try_from(end.checked_sub(off)?).ok()?)
            }
            Own::Paged(p) => {
                let (at, n) = p.place_piece(off)?;
                // SAFETY: `n` bytes made present by `place_piece` where it
                // says they lie.
                Some(unsafe { std::slice::from_raw_parts(at, n) })
            }
        }
    }
    fn advise_random(&self) {
        match &self.own {
            Own::Map(m) => self.advise_file(&m.map, memmap2::Advice::Random),
            Own::Paged(p) => p.advise(true),
        }
    }
    fn advise_normal(&self) {
        match &self.own {
            Own::Map(m) => self.advise_file(&m.map, memmap2::Advice::Normal),
            Own::Paged(p) => p.advise(false),
        }
    }
    fn advise_default(&self) {
        if let Some(p) = self.behind() {
            p.advise(false);
        }
    }
    #[cfg(target_os = "linux")]
    fn advise_dontneed_range(&self, off: u64, len: usize) {
        // A paged mapping's pages are its pager's to give back, never an
        // advice's: its lendable length is zero, so the range below is
        // empty, and what a drop reaches is the kernel's cache of the file
        // behind it.
        if let Some(p) = self.behind() {
            p.forget(off, len);
            return;
        }
        if self.no_file() {
            return;
        }
        // A copy's pages are the only ones there are until the file is in
        // its place, which waits for this look to end.
        let copy = self.copy.as_ref().map(|c| c.file());
        if copy.as_ref().is_some_and(|f| f.is_some()) {
            return;
        }
        let Ok(off) = usize::try_from(off) else {
            return;
        };
        let end = off.saturating_add(len).min(self.lend as usize);
        let base = self.ptr as usize;
        let at = pages_inside(base + off.min(end)..base + end);
        if at.is_empty() {
            return;
        }
        // SAFETY: whole pages inside this read-only shared mapping of a
        // file, and the advice drops the page-table entries for them and
        // nothing else.
        unsafe {
            libc::madvise(at.start as *mut libc::c_void, at.len(), libc::MADV_DONTNEED);
        }
    }
    #[cfg(target_os = "linux")]
    fn resident_at(&self, off: u64) -> Option<bool> {
        if let Some(p) = self.behind() {
            return (off < self.len).then(|| p.resident(off, 1) > 0.0);
        }
        let off = usize::try_from(off).ok()?;
        if off >= self.lend as usize || !self.told {
            return None;
        }
        // SAFETY: the page size is a constant of the process, and the
        // address handed to `mincore` is one page of this mapping, aligned
        // down to the page and within it.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = usize::try_from(page).ok().filter(|p| p.is_power_of_two())?;
        let base = self.ptr as usize;
        let at = (base + off) & !(page - 1);
        let mut vec = [0u8; 1];
        // SAFETY: `mincore` reads no memory and writes one byte a page asked
        // of, into `vec`'s one; the address is the page's `at` is in, inside
        // the mapping.
        let rc = unsafe { libc::mincore(at as *mut libc::c_void, page, vec.as_mut_ptr()) };
        (rc == 0).then_some(vec[0] & 1 == 1)
    }
    fn resident_share(&self, off: u64, len: usize) -> Option<f64> {
        let Own::Paged(p) = &self.own else {
            let (have, pages) = self.mapped_resident(usize::try_from(off).ok()?, len)?;
            return Some(if pages == 0 {
                0.0
            } else {
                have as f64 / pages as f64
            });
        };
        Some(p.resident(off, len))
    }
    fn populate_read(&self, off: u64, len: usize) -> bool {
        if let Own::Paged(p) = &self.own {
            return p.populate(off, len);
        }
        #[cfg(target_os = "linux")]
        {
            let Ok(off) = usize::try_from(off) else {
                return false;
            };
            let end = off.saturating_add(len).min(self.lend as usize);
            if end <= off {
                return false;
            }
            let base = self.ptr as usize;
            let at = pages_inside(base + off..base + end);
            if at.is_empty() {
                return false;
            }
            // SAFETY: whole pages inside this read-only shared file
            // mapping, which lives for the call; the advice maps them and
            // changes no byte.
            let rc = unsafe {
                libc::madvise(
                    at.start as *mut libc::c_void,
                    at.len(),
                    libc::MADV_POPULATE_READ,
                )
            };
            rc == 0
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (off, len);
            false
        }
    }
    fn mapped_share(&self, off: u64, len: usize) -> Option<f64> {
        if let Own::Paged(p) = &self.own {
            return p.mapped(off, len);
        }
        let off = usize::try_from(off).ok()?;
        let end = off.saturating_add(len).min(self.lend as usize);
        let base = self.ptr as usize;
        let pages = pagemap_present(base + off.min(end), base + end)?;
        Some(pages.iter().filter(|&&p| p).count() as f64 / pages.len() as f64)
    }
    fn advise_dontneed(&self) {
        if self.no_file() {
            return;
        }
        // As `advise_dontneed_range`.
        #[cfg(target_os = "linux")]
        let copy = self.copy.as_ref().map(|c| c.file());
        #[cfg(target_os = "linux")]
        if copy.as_ref().is_some_and(|f| f.is_some()) {
            return;
        }
        #[cfg(target_os = "linux")]
        if self.lend > 0 {
            let base = self.ptr as usize;
            let at = pages_of(base..base + self.lend as usize);
            // SAFETY: an advice over the whole of a read-only shared file
            // mapping this value owns: it drops this process's page-table
            // entries for the range and changes no byte, and a later touch
            // faults the page back from the file, so a borrow into the
            // mapping reads the same bytes after it as before. From the
            // start of the page the bytes begin in, which the mapping holds
            // (`pages_inside`). A paged mapping lends nothing here and is
            // not advised, and neither is memory with no file.
            unsafe {
                libc::madvise(at.start as *mut libc::c_void, at.len(), libc::MADV_DONTNEED);
            }
        }
        // A paged mapping's own pages are its pager's to give back; what
        // the kernel caches of the file behind it is what a drop can
        // reach.
        if let Own::Paged(p) = &self.own {
            p.forget(0, self.len as usize);
        }
    }
    fn advise_willneed(&self, off: u64, len: usize) -> usize {
        let Some(map) = self.map() else {
            // A paged mapping: the file behind it asked for, where the
            // bytes are not present already.
            return match &self.own {
                Own::Paged(p) => p.willneed(off, len),
                Own::Map(_) => 0,
            };
        };
        // Clamped rather than trusted: the offsets come from a plan built out
        // of a file's own block table, and a damaged one must not hand the
        // kernel a range past the end of the mapping. `try_from` rather than
        // `as` on the offset because a wrapped one would name a valid page
        // that is the wrong page, which clamping cannot catch -- a length
        // only ever comes out short, an offset comes out wrong.
        let Ok(start) = usize::try_from(off) else {
            return 0;
        };
        let start = start.min(self.len as usize);
        let span = len.min(self.len as usize - start);
        // A copy's place begins inside its reservation (`open_store_copied`).
        let start = start + (self.ptr as usize - map.as_ptr() as usize);
        // In pieces, each read whole (`WILLNEED_PIECE`); what is reported
        // is what was submitted, up to the first piece the kernel refused.
        let mut done = 0;
        while done < span {
            let n = WILLNEED_PIECE.min(span - done);
            if map
                .advise_range(memmap2::Advice::WillNeed, start + done, n)
                .is_err()
            {
                break;
            }
            done += n;
        }
        done
    }
}

/// Waits until `done` holds, and fails the test with what `what` says if it
/// does not within a minute: the unit tests' wait for the count an event
/// leaves, as `tests/common`'s `wait_for` is the integration tests'; in
/// the seam, so both sides of the wall name it. Its
/// baseline is read by the caller before the event is caused.
#[cfg(test)]
pub(crate) fn wait_for_with(mut done: impl FnMut() -> bool, what: impl FnOnce() -> String) {
    let t = std::time::Instant::now();
    while !done() {
        if t.elapsed() > std::time::Duration::from_secs(60) {
            panic!("waited a minute for: {}", what());
        }
        // The one sleep of a wait (tests/data/sleeps.txt): it paces the
        // reads of the count, and decides nothing.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Waits until `count` stands past `base`, the count read before the event
/// was caused, and returns the count it read: `tests/common`'s
/// `wait_past`. The baseline is passed so the wait is for the event's own
/// mark; one read after the event never moves.
#[cfg(test)]
pub(crate) fn wait_past(what: &str, base: u64, mut count: impl FnMut() -> u64) -> u64 {
    let seen = std::cell::Cell::new(base);
    wait_for_with(
        || {
            seen.set(count());
            seen.get() > base
        },
        || {
            format!(
                "{what}: the count stands at {}, not past {base}",
                seen.get()
            )
        },
    );
    seen.get()
}

/// `wait_for_with`, its failure's words fixed: for a state a seam holds,
/// or a count reaching a mark fixed before the event; an event's count
/// that moves from wherever it stood is waited for by `wait_past`.
#[cfg(test)]
pub(crate) fn wait_for(what: &str, done: impl FnMut() -> bool) {
    wait_for_with(done, || what.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Within a minute, on whatever thread it is asked.
    #[cfg(not(target_family = "wasm"))]
    const SOON: std::time::Duration = std::time::Duration::from_secs(60);

    /// A wake before a thread stands is its first sleep's, as one after is.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_wake_before_a_thread_stands_is_its_first_sleeps() {
        for (before, after) in [(true, false), (false, true), (true, true)] {
            let (woken, slept) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                let w = ThreadWaker::default();
                if before {
                    w.clone().unpark();
                }
                w.stands();
                if after {
                    w.clone().unpark();
                }
                std::thread::park();
                woken.send(()).unwrap();
            });
            let r = slept.recv_timeout(SOON);
            assert!(r.is_ok(), "woken before {before}, after {after}");
        }
    }

    /// A wake beside the thread's first steps is never lost, on whichever
    /// side of them it falls.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_wake_beside_a_threads_first_steps_is_not_lost() {
        for i in 0..2000u32 {
            let (woken, slept) = std::sync::mpsc::channel::<()>();
            let t = start_thread("supdb-woken", THREAD_STACK, move || {
                std::thread::park();
                woken.send(()).unwrap();
            })
            .unwrap();
            for _ in 0..(i % 64) * 16 {
                std::hint::spin_loop();
            }
            t.thread().unpark();
            let r = slept.recv_timeout(SOON);
            assert!(r.is_ok(), "the wake of round {i}");
            t.join().unwrap();
        }
    }

    /// A thread's body answers its join, by a value or by its panic, and says
    /// it has finished once it has answered; its name is the system's and the
    /// store's; its start is in flight no longer than it.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_started_thread_answers_its_join_by_its_value_or_its_panic() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let t = start_thread("supdb-of-a-long-name", THREAD_STACK, move || {
            wait.recv().unwrap();
            let mut said = [1u8; 16];
            // SAFETY: this thread, and room for the longest name and its zero.
            let rc = unsafe {
                libc::pthread_getname_np(libc::pthread_self(), said.as_mut_ptr().cast(), said.len())
            };
            assert_eq!(rc, 0);
            assert_eq!(thread_name(), Some("supdb-of-a-long-name"));
            said
        })
        .unwrap();
        assert!(!t.is_finished(), "its body waits");
        go.send(()).unwrap();
        let t0 = std::time::Instant::now();
        while !t.is_finished() {
            assert!(t0.elapsed() < SOON, "the thread's end is said");
            std::thread::yield_now();
        }
        assert_eq!(&t.join().unwrap(), b"supdb-of-a-long\0");
        assert_eq!(thread_name(), None, "this thread is no store's");

        let t = start_thread("supdb-panics", THREAD_STACK, || -> u32 {
            std::panic::panic_any("a test's panic of a started thread")
        })
        .unwrap();
        let p = t.join().unwrap_err();
        let said = p.downcast_ref::<&str>();
        assert_eq!(said, Some(&"a test's panic of a started thread"));
    }

    /// The mappings `all_but` has left to make once `most_mappings` is held.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    const FEW: usize = 1 << 12;

    /// All but the last thousands of the mappings the kernel lets the process
    /// have, by its own limit: a machine's may be sixteen times another's.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    fn most_mappings() -> Split {
        let limit = std::fs::read_to_string("/proc/sys/vm/max_map_count").unwrap();
        let limit: usize = limit.trim().parse().unwrap();
        let some = FEW..=1 << 22;
        assert!(some.contains(&limit), "premise: {limit} can be used up");
        Split::of((limit - FEW / 2) / 2).unwrap()
    }

    /// Every mapping but `left` of the most the kernel lets the process have,
    /// for as long as the answer is held: pages of nothing, one mapping each,
    /// beside what `most_mappings` made.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    fn all_but(left: usize) -> Vec<Split> {
        let page = |i: usize| {
            let prot = [libc::PROT_NONE, libc::PROT_READ][i % 2];
            let how = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            // SAFETY: a page of nothing, anywhere.
            let p = unsafe { libc::mmap(std::ptr::null_mut(), 4096, prot, how, -1, 0) };
            let at = p as usize;
            (p != libc::MAP_FAILED).then_some(Split { at, len: 4096 })
        };
        let mut pages = Vec::with_capacity(FEW);
        pages.extend((0..FEW).map_while(page));
        assert!(pages.len() < FEW, "premise: the kernel's limit is met");
        pages.truncate(pages.len() - left);
        pages
    }

    /// Whether this is the process of the test `name` alone; where it is not,
    /// the test is run in one and passes there.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    fn alone(name: &str) -> bool {
        const ALONE: &str = "SUPDB_TEST_BYTES_ALONE";
        if std::env::var_os(ALONE).is_some() {
            return true;
        }
        let name = format!("bytes::tests::{name}");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1", "--nocapture"])
            .env(ALONE, "")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && text.contains("1 passed"),
            "in a process of its own: {:?} {text}",
            out.status
        );
        false
    }

    /// A started thread's body is given no block of its starter's heap: glibc
    /// grows a block under the lock of the heap it is of, which the starter
    /// then waits for. In a process of its own, whose few threads have a heap
    /// each.
    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        target_pointer_width = "64",
        not(supdb_emulated)
    ))]
    #[test]
    fn a_started_threads_body_is_given_none_of_its_starters_heap() {
        if !alone("a_started_threads_body_is_given_none_of_its_starters_heap") {
            return;
        }
        // A thread's heap is aligned to the most it may be, 64 MiB.
        fn heap_of(block: *const u8) -> usize {
            block as usize >> 26
        }
        let starter = std::thread::spawn(|| {
            let own = heap_of(Vec::with_capacity(32).as_ptr());
            let body = || {
                let some = (1..=128)
                    .map(|n| Vec::<u8>::with_capacity(8 * n))
                    .collect::<Vec<_>>();
                some.iter().map(|b| heap_of(b.as_ptr())).collect::<Vec<_>>()
            };
            let t = start_thread("supdb-heap", THREAD_STACK, body).unwrap();
            (own, t.join().unwrap())
        });
        let (own, of) = starter.join().unwrap();
        assert!(of.iter().any(|h| *h != own), "premise: a heap of its own");
        let theirs: Vec<_> = (1..=128).filter(|n| of[n - 1] == own).collect();
        assert!(
            theirs.is_empty(),
            "blocks of the starter's, in words: {theirs:?}"
        );
    }

    /// Where the kernel has no mapping left, a start is refused, or its
    /// thread has its first memory by the spare; the spare is made again
    /// before another start, or that one is refused; and more starts at once
    /// than it serves ask for their own. In a process of its own, whose
    /// mappings it uses up.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn a_thread_that_finds_no_mapping_left_begins_by_the_spare() {
        if !alone("a_thread_that_finds_no_mapping_left_begins_by_the_spare") {
            return;
        }
        let held = || SPARE.lock().unwrap().is_some();
        // Each stands to the end, so that the next has a stack and a heap of
        // its own to map.
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = std::sync::Arc::new(std::sync::Mutex::new(wait));
        let mut made = Vec::with_capacity(16);
        let mut start = || {
            let (stood, stands) = std::sync::mpsc::channel::<usize>();
            let wait = wait.clone();
            let t = start_thread("supdb-late", THREAD_STACK, move || {
                let some: Vec<_> = (0..100u64).map(Box::new).collect();
                // Sixteen past a page's first byte: one mapped apiece, or one
                // of a heap's in a page of them.
                let at = some.iter().map(|b| &raw const **b as usize % 4096);
                stood.send(at.filter(|at| *at == 16).count()).unwrap();
                let _ = wait.lock().unwrap().recv();
            })?;
            let apart = stands.recv_timeout(SOON).expect("the thread begins");
            assert!(apart <= 1, "{apart} of 100 mapped apiece: no heap");
            made.push(t);
            std::io::Result::Ok(())
        };
        start().unwrap();
        assert!(held(), "from the first start on");
        let _most = most_mappings();
        {
            let _full = all_but(0);
            let rooms: Vec<_> = (0..SPARED).map(|_| spare_for_a_thread()).collect();
            assert!(rooms.iter().all(|r| r.is_ok()), "the spare is theirs");
            let e = spare_for_a_thread().err().expect("one more asks");
            assert_eq!(e.raw_os_error(), Some(libc::ENOMEM));
        }
        let (mut refused, mut spared) = (0, 0);
        for left in 0..8 {
            let full = all_but(left);
            let r = start();
            let mut used = false;
            if r.is_ok() && !held() {
                used = true;
                // Whatever the thread left of the spare's.
                let _rest = all_but(0);
                let e = start().expect_err("no spare to be had");
                assert_eq!(e.raw_os_error(), Some(libc::ENOMEM));
            }
            drop(full);
            refused += u32::from(r.is_err());
            spared += u32::from(used);
            start().unwrap();
            assert!(held(), "made again");
        }
        assert!(
            refused > 0 && spared > 0,
            "refused {refused}, spared {spared}"
        );
        drop(go);
        for t in made {
            t.join().unwrap();
        }
    }

    /// A handle dropped leaves its thread to run, and a start the system
    /// refuses is an error that drops the body unrun.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_dropped_handles_thread_goes_on_and_a_refused_start_drops_its_body() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (done, ended) = std::sync::mpsc::channel::<()>();
        drop(start_thread("supdb-alone", THREAD_STACK, move || {
            wait.recv().unwrap();
            done.send(()).unwrap();
        }));
        go.send(()).unwrap();
        ended.recv_timeout(SOON).expect("the thread ran on");

        let held = std::sync::Arc::new(());
        let taken = held.clone();
        let e = start_thread("supdb-refused", usize::MAX / 4, move || drop(taken))
            .err()
            .expect("no address space holds the stack");
        assert!(e.raw_os_error().is_some(), "the system's own: {e}");
        assert_eq!(
            std::sync::Arc::strong_count(&held),
            1,
            "the body is dropped"
        );
    }

    /// What may be resident is the run touched, out to the ends of the large
    /// pages it lies in, and the large pages over the block's own ends, never
    /// past the block; with no large page, the pages touched.
    #[test]
    fn what_may_be_resident_is_the_large_pages_that_meet_a_touch_or_an_end() {
        const P: usize = 4096;
        let at = |first: usize, pages: usize, touched: std::ops::Range<usize>, large: usize| {
            let may = may_come(
                (64 + first) * P,
                pages * P,
                touched.start * P..touched.end * P,
                P,
                large * P,
            );
            (may.start() / P, may.end() / P)
        };
        assert_eq!(at(0, 45, 0..3, 1), (3, 3), "small pages alone");
        assert_eq!(at(1, 45, 0..0, 1), (0, 0));
        assert_eq!(at(0, 48, 0..0, 4), (0, 0), "no end inside one");
        assert_eq!(at(0, 48, 0..3, 4), (3, 4), "out to its end");
        assert_eq!(at(0, 48, 5..6, 4), (1, 4));
        assert_eq!(at(0, 48, 3..5, 4), (2, 8), "a run over two");
        assert_eq!(at(1, 47, 0..0, 4), (0, 3), "the first end");
        assert_eq!(at(0, 45, 0..0, 4), (0, 1), "and the last");
        assert_eq!(at(2, 45, 0..3, 4), (3, 9), "a touch and both ends");
        assert_eq!(at(0, 48, 0..1, 512), (1, 48), "never past the block");
        assert_eq!(at(0, 48, 0..48, 4), (48, 48));
    }

    /// The pages an advice covers begin and end at pages of the address
    /// space, whatever the mapping's bytes begin at: with pages of 64 KiB,
    /// a part of a file that begins 4096 bytes into one.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_pages_an_advice_covers_are_the_addresses_own() {
        const P: usize = 64 << 10;
        let base = 0x7f00_0000_0000 + 4096;
        for (off, len, want) in [
            (0, 3 * P, Some((1, 3))),
            (P - 4096, P, Some((1, 2))),
            (P - 4095, P, None),
            (0, P, None),
            (P, 0, None),
        ] {
            let want = want.map(|(a, b)| base - 4096 + a * P..base - 4096 + b * P);
            let got = pages_within(base + off..base + off + len, P);
            let got = (!got.is_empty()).then_some(got);
            assert_eq!(got, want, "{len} bytes at {off}");
        }
        assert!(pages_within(usize::MAX - 5..usize::MAX, P).is_empty());
    }

    /// The pages a range lies on begin where the address's page does,
    /// wherever in a page the mapping's bytes begin: `mincore` refuses an
    /// address inside one.
    #[cfg(unix)]
    #[test]
    fn the_pages_a_range_lies_on_begin_at_a_pages_address() {
        const P: usize = 16 << 10;
        let at = 7 * P;
        for (start, end, want) in [
            (at, at + 1, (at, 1)),
            (at + 4096, at + P, (at, 1)),
            (at + 4096, at + P + 1, (at, 2)),
            (at + P - 1, at + 3 * P, (at, 3)),
            (at + P, at + 3 * P, (at + P, 2)),
        ] {
            let want = want.0..want.0 + want.1 * P;
            assert_eq!(pages_over(start..end, P), want, "{start}..{end}");
        }
    }

    /// Every page a byte of the range lies in counts, from the first one's
    /// start, and nothing past the mapping does: a file of three pages and a
    /// hundred bytes, all of it just written and so in the page cache. The
    /// share is of those pages, and none for a range with none.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn residency_counts_every_page_a_range_touches_and_none_past_the_end() {
        let page = os_page_size();
        let len = 3 * page + 100;
        let path = crate::scratch::path("resident-pages");
        std::fs::write(&path, vec![7u8; len]).unwrap();
        let m = MmapBytes::open_store(&path).unwrap();
        let sum: u64 = (0..len)
            .step_by(page)
            .map(|o| u64::from(m.slice_at(o as u64, 1).unwrap()[0]))
            .sum();
        assert_eq!(sum, 4 * 7, "every page touched");
        let pages = |off: usize, n: usize| m.mapped_resident(off, n).unwrap();
        assert_eq!(pages(0, len), (4, 4));
        assert_eq!(
            pages(page - 1, 2),
            (2, 2),
            "two bytes across a page boundary"
        );
        assert_eq!(pages(page, page), (1, 1), "one page exactly");
        assert_eq!(pages(len - 1, 100), (1, 1), "clamped to the last page");
        assert_eq!(pages(len, 5), (0, 0), "past the mapping");
        assert_eq!(pages(len + page, 5), (0, 0), "well past the mapping");
        assert_eq!(pages(5, 0), (0, 0), "an empty range");
        assert_eq!(m.resident_share(0, len), Some(1.0));
        assert_eq!(m.resident_share(page as u64 - 1, 2), Some(1.0));
        assert_eq!(
            m.resident_share(len as u64, 5),
            Some(0.0),
            "past the mapping"
        );
        assert_eq!(m.resident_share(5, 0), Some(0.0), "an empty range");
        drop(m);
        let _ = std::fs::remove_file(&path);
    }

    /// A page resident and unmapped is not one a read reaches for free: a
    /// file in the page cache and out of this process's page tables reads
    /// as resident and as not mapped (`mincore` answers the first and
    /// `/proc/self/pagemap` the second); a populate maps every whole page
    /// inside its range, and nothing far from it -- a fault maps the pages
    /// around it, sixteen by default, so "far" is past that; and a range
    /// with no whole page inside it, an empty one or one past the mapping
    /// maps nothing. Written a page a write, since the cache holds a file
    /// in folios the size of the writes that made it and a fault maps a
    /// folio's pages together. Not under qemu-user (`supdb_emulated`),
    /// which answers an advice with success and passes nothing to the
    /// kernel.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn a_populate_maps_the_whole_pages_inside_its_range_and_nothing_far_from_it() {
        use std::io::Write;
        let page = os_page_size();
        let pages = 512;
        let len = pages * page + 100;
        let path = crate::scratch::path("populate-pages");
        let mut f = std::fs::File::create(&path).unwrap();
        for _ in 0..pages {
            f.write_all(&vec![9u8; page]).unwrap();
        }
        f.write_all(&[9u8; 100]).unwrap();
        drop(f);
        let m = MmapBytes::open_store(&path).unwrap();
        assert_eq!(m.resident_share(0, len), Some(1.0), "in the page cache");
        assert_eq!(
            m.mapped_share(0, len),
            Some(0.0),
            "and no page of it mapped"
        );
        assert_eq!(m.mapped_share(len as u64, 5), None, "past the mapping");
        assert_eq!(m.mapped_share(5, 0), None, "an empty range");
        // From the middle of one page to the middle of another: the whole
        // pages between them, 201 to 263.
        let (a, b) = (200 * page + page / 2, 264 * page + page / 2);
        assert!(m.populate_read(a as u64, b - a), "the kernel took it");
        assert_eq!(
            m.mapped_share((201 * page) as u64, 63 * page),
            Some(1.0),
            "every whole page inside"
        );
        assert_eq!(m.mapped_share(0, 150 * page), Some(0.0), "well below");
        assert_eq!(
            m.mapped_share((320 * page) as u64, len - 320 * page),
            Some(0.0),
            "well above"
        );
        assert!(!m.populate_read(10, page - 20), "no whole page inside");
        assert!(!m.populate_read(len as u64, 5), "past the mapping");
        assert!(!m.populate_read(5, 0), "an empty range");
        assert_eq!(
            m.mapped_share(0, 150 * page),
            Some(0.0),
            "and nothing mapped"
        );
        drop(m);
        let _ = std::fs::remove_file(&path);
    }

    /// A mapping that begins inside a system page, as one of a segment in a
    /// store's data file does where a page is larger than what the file lays
    /// a segment on, answers and takes every ask by the pages it lies in:
    /// the kernel refuses one that begins anywhere else.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn a_mapping_that_begins_inside_a_page_is_asked_about_by_its_pages() {
        struct Nothing;
        impl MapHeld for Nothing {}
        let page = os_page_size();
        let path = crate::scratch::path("inside-a-page");
        std::fs::write(&path, vec![7u8; 4 * page + 100]).unwrap();
        let f = std::fs::File::open(&path).unwrap();
        // SAFETY: the test's own file, written once above.
        let map = unsafe { memmap2::MmapOptions::new().offset(512).map(&f) }.unwrap();
        assert_eq!(map.as_ptr() as usize % page, 512, "the premise");
        let m = MmapBytes::from_map_held(map, Box::new(Nothing));
        let len = 4 * page + 100 - 512;
        assert_eq!(m.len(), len as u64);
        assert_eq!(m.resident_share(0, len), Some(1.0));
        let pages = |off: usize, n: usize| m.mapped_resident(off, n).unwrap();
        assert_eq!(pages(0, len), (5, 5));
        assert_eq!(pages(page - 513, 2), (2, 2), "across the first boundary");
        assert_eq!(pages(page - 512, page), (1, 1), "one page exactly");
        let mapped = |i: usize| m.mapped_share((i * page - 512) as u64, 1) == Some(1.0);
        let touch = || {
            for i in 0..5 {
                let at = (i * page).saturating_sub(512);
                assert_eq!(m.slice_at(at as u64, 1).unwrap()[0], 7);
            }
            assert!(mapped(4), "the premise");
        };
        // The whole pages inside a range, two of them, and no other.
        touch();
        let from = 2 * page - 512 - 10;
        m.advise_dontneed_range(from as u64, 2 * page + 20);
        assert_eq!([1, 2, 3, 4].map(mapped), [true, false, false, true]);
        assert!(m.populate_read(from as u64, 2 * page + 20));
        assert!(mapped(2) && mapped(3));
        // The whole of it, the page it begins inside with the rest.
        touch();
        m.advise_dontneed();
        assert_eq!(m.mapped_share(0, len), Some(0.0));
        drop(m);
        let _ = std::fs::remove_file(&path);
    }

    /// A touch reads the first byte of every page of the range from the
    /// range's start, the last page of the file too where it is short, and
    /// nothing past the mapping: a file of five pages and a hundred bytes
    /// whose pages begin with 1, 2, 3, 4, 5 and 7 and hold zeroes after.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_touch_reads_each_page_of_its_range_once_and_nothing_past_the_file() {
        let page = os_page_size();
        let len = 5 * page + 100;
        let mut body = vec![0u8; len];
        for (i, first) in [1u8, 2, 3, 4, 5, 7].into_iter().enumerate() {
            body[i * page] = first;
        }
        // Bytes inside every whole page that a touch reads none of: a
        // stride shorter than a page, or one that starts past a page's
        // first byte, reads one of them.
        for i in 0..5 {
            for at in [1, page / 4, page / 2, page - 1] {
                body[i * page + at] = 100;
            }
        }
        let path = crate::scratch::path("touch");
        std::fs::write(&path, &body).unwrap();
        let m = MmapBytes::open_store(&path).unwrap();
        assert_eq!(m.touch(0, len), 22, "every page, the short last one too");
        assert_eq!(m.touch(0, len + 3 * page), 22, "clamped to the file");
        assert_eq!(m.touch(0, 1), 1, "the range's first page");
        assert_eq!(m.touch(page as u64, 2 * page), 2 + 3, "two pages exactly");
        assert_eq!(m.touch(5 * page as u64, 1), 7, "the last page alone");
        assert_eq!(m.touch(len as u64, page), 0, "past the file");
        assert_eq!(m.touch(3, 0), 0, "an empty range");
        drop(m);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn slice_source_lends_and_refuses_past_the_end() {
        let data: Vec<u8> = (0..64u8).collect();
        let s = SliceBytes(&data);
        assert_eq!(s.len(), 64);
        assert_eq!(s.slice_at(8, 4), Some(&data[8..12]));
        assert_eq!(s.slice_at(60, 8), None);
        assert_eq!(s.slice_at(u64::MAX, 8), None);
        let mut buf = [0u8; 4];
        s.read_at(8, &mut buf).unwrap();
        assert_eq!(buf, [8, 9, 10, 11]);
        assert!(s.read_at(62, &mut buf).is_err());
    }

    /// A source with no memory behind it: the shape an OPFS handle has.
    struct Copying(Vec<u8>);
    impl Bytes for Copying {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
            SliceBytes(&self.0).read_at(off, dst)
        }
    }

    #[test]
    fn take_borrows_from_memory_and_copies_otherwise() {
        let data: Vec<u8> = (0..64u8).collect();
        let mut scratch = Vec::new();
        let src = SliceBytes(&data);
        let got = take(&src, 8, 4, &mut scratch).unwrap();
        assert_eq!(got, &[8, 9, 10, 11]);
        // Nothing was copied: the borrow came out of the source.
        assert!(scratch.is_empty());

        let c = Copying(data.clone());
        let mut scratch = Vec::new();
        let got = take(&c, 8, 4, &mut scratch).unwrap();
        assert_eq!(got, &[8, 9, 10, 11]);
    }

    #[test]
    fn a_copying_source_still_refuses_a_short_read() {
        let c = Copying(vec![0u8; 16]);
        let mut scratch = Vec::new();
        let e = take(&c, 12, 8, &mut scratch).unwrap_err();
        assert_eq!(e.kind(), crate::ErrorKind::Refused, "{e}");
        assert!(e.to_string().contains("wanted 8 bytes at 12"), "{e}");
        // The library's own reads, by a length out of the file.
        let e = crate::Error::from(copy_out(&c, 12, 8, &mut scratch).unwrap_err());
        assert_eq!(e.kind(), crate::ErrorKind::Damaged, "{e}");
    }

    /// The kernel answers a process that neither owns a file nor may write
    /// it that every page of it is resident, so such a mapping does not say.
    /// Run as root, the three files are asked about under another user's ids
    /// too: a run that is not root holds the owner's case and the stranger's.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn residency_is_not_told_of_anothers_file() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: a query with no side effect.
        let root = unsafe { libc::geteuid() } == 0;
        // The files are opened by path under another user's ids, so where a
        // run's temporary directory is its own alone they are made beside it.
        let mut base = std::env::temp_dir();
        let searched = |d: &std::path::Path| {
            let mode = |d: &std::path::Path| std::fs::metadata(d).unwrap().permissions().mode();
            d.ancestors().all(|d| mode(d) & 0o001 != 0)
        };
        if root && !searched(&base.canonicalize().unwrap()) {
            base = "/tmp".into();
            assert!(searched(&base), "premise: a directory any user searches");
        }
        let at = base.join(format!("supdb-told-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
        let make = |name: &str, mode: u32| {
            let p = at.join(name);
            std::fs::write(&p, [7u8; 10_000]).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        let (open, shut) = (make("open", 0o666), make("shut", 0o444));
        let of = |p: &std::path::Path| {
            // SAFETY: nothing writes or cuts these files.
            let m = unsafe { MmapBytes::open(p) }.unwrap();
            assert!(m.read_at(0, &mut [0; 1]).is_ok());
            (m.resident_at(0), m.resident_share(0, 1).map(|s| s > 0.0))
        };
        let own = make("own", 0o444);
        if root {
            std::os::unix::fs::chown(&own, Some(65534), Some(65534)).unwrap();
        }
        // The owner's, though it may not write the second.
        assert_eq!(of(&open), (Some(true), Some(true)));
        assert_eq!(of(&shut), (Some(true), Some(true)));
        std::thread::scope(|s| {
            s.spawn(|| {
                if root {
                    // The ids of this thread alone, which the system call
                    // changes and the C library's wrapper would of all.
                    // SAFETY: a system call that touches no memory.
                    let r = unsafe { libc::syscall(libc::SYS_setresuid, 65534, 65534, 65534) };
                    assert_eq!(r, 0);
                    assert_eq!(of(&open), (Some(true), Some(true)), "a writer's");
                    assert_eq!(of(&shut), (None, None), "neither's");
                    assert_eq!(of(&own), (Some(true), Some(true)), "its own");
                }
                assert_eq!(of("/etc/passwd".as_ref()), (None, None));
            });
        });
        std::fs::remove_dir_all(&at).unwrap();
    }
}
