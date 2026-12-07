//! Where the forms' buffers live (`FormVec`): the store's own mapped
//! memory, carved into slots of a few sizes, and given back to the system
//! by the store itself.
//!
//! From the global allocator a freed form went back to the arena its
//! thread took it from. An arena gives memory to the system from its top
//! alone, so the forms a burst's patches built on the upkeep thread and
//! the scans after it shed stayed as small free chunks in an arena nothing
//! allocated from any more, resident beside a cache that had shrunk; the
//! store trimmed the host's heap (`malloc_trim`) to get them back, every
//! arena's pages under that arena's lock.
//!
//! Here a form's buffer is a slot of a size class, carved from a chunk of
//! `CHUNK` bytes the class maps for itself (`blocks::map_aligned`), so a
//! chunk holds one size and a freed slot is the next slot of that size.
//! Which slots are live, and how many live slots overlap each page, is
//! kept beside the chunk and never in it, so a page whose slots are all
//! free holds nothing anybody reads, and can be given back at any time:
//! the page-granular return the trim gave, with no lock but the class's.
//!
//! How free memory goes back:
//! - a slot freed makes the pages no other live slot overlaps free and
//!   dirty: still resident, kept for the next slot of the class, which
//!   takes the lowest free slot of the lowest chunk with one, so live
//!   slots pack low and dirty pages are taken again before clean ones;
//! - `purge` gives every dirty page back (`MADV_DONTNEED`, in runs of
//!   adjacent pages), each class's under that class's lock; the store
//!   asks it when its forms have freed a stride and the dirty pages are a
//!   stride (`Options::forms_trim_bytes`), on the trim thread;
//! - a chunk whose every slot is free is unmapped, unless it is its
//!   class's last.
//!
//! What stays resident beyond the bytes in use is then the dirty pages,
//! under a stride between purges, and the free slots on pages a live slot
//! still overlaps (`Census::slack`): both counted. A buffer of more than
//! `MAX_CLASS` bytes is a mapping of its own (`blocks::alloc`), unmapped
//! at its free.

use super::blocks;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// A chunk's bytes, and its alignment: a slot finds its chunk's header by
/// its address.
const CHUNK: usize = 1 << 20;

/// The largest slot; a buffer above it is a mapping of its own.
pub(crate) const MAX_CLASS: usize = 128 << 10;

/// The classes: 16 to 64 bytes by 16, then four to each doubling up to
/// `MAX_CLASS`, so a slot is at most a quarter larger than its buffer.
const CLASSES: usize = 4 + 4 * 11;

/// The class of a buffer of `n` bytes, `0 < n <= MAX_CLASS`.
#[inline]
fn class_of(n: usize) -> usize {
    debug_assert!(n > 0 && n <= MAX_CLASS);
    if n <= 64 {
        return n.div_ceil(16) - 1;
    }
    let lg = (usize::BITS - 1 - (n - 1).leading_zeros()) as usize;
    let base = 1usize << lg;
    let k = (n - 1 - base) / (base / 4);
    4 + (lg - 6) * 4 + k
}

/// The bytes of class `c`'s slots.
#[inline]
const fn class_size(c: usize) -> usize {
    if c < 4 {
        return (c + 1) * 16;
    }
    let lg = (c - 4) / 4 + 6;
    let base = 1usize << lg;
    base + ((c - 4) % 4 + 1) * (base / 4)
}

/// What a chunk's header slot holds: its class, read by a free without
/// the class's lock, since it is written before the chunk's first slot is
/// handed out and never again while the chunk is mapped.
#[repr(C)]
struct Header {
    class: u32,
}

/// One chunk's bookkeeping, kept beside it.
struct Chunk {
    base: usize,
    /// Live slots, a bit each; slot 0 is the header's and live for good.
    live: Vec<u64>,
    slots: usize,
    used: usize,
    /// No free slot below this one.
    hint: usize,
    /// The live slots that overlap each page.
    pages: Vec<u16>,
    /// The pages free and possibly resident, a bit each.
    dirty: Vec<u64>,
    dirty_pages: usize,
}

struct Class {
    chunks: std::collections::BTreeMap<usize, Chunk>,
    /// The chunks with a free slot.
    open: std::collections::BTreeSet<usize>,
}

static CLASS: [Mutex<Class>; CLASSES] = [const {
    Mutex::new(Class {
        chunks: std::collections::BTreeMap::new(),
        open: std::collections::BTreeSet::new(),
    })
}; CLASSES];

fn class(c: usize) -> std::sync::MutexGuard<'static, Class> {
    CLASS[c].lock().unwrap_or_else(|e| e.into_inner())
}

/// Process-wide counts, in bytes but for the counts of events.
static CHUNK_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static DIRTY_BYTES: AtomicUsize = AtomicUsize::new(0);
static LARGE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PURGES: AtomicU64 = AtomicU64::new(0);
static PURGED_BYTES: AtomicU64 = AtomicU64::new(0);
static CHUNKS_MAPPED: AtomicU64 = AtomicU64::new(0);
static CHUNKS_UNMAPPED: AtomicU64 = AtomicU64::new(0);

impl Chunk {
    fn new(c: usize, size: usize) -> Chunk {
        let base = blocks::map_aligned(CHUNK, CHUNK);
        CHUNK_BYTES.fetch_add(CHUNK, Ordering::Relaxed);
        CHUNKS_MAPPED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the chunk's first bytes, its own, nobody's yet.
        unsafe { (base as *mut Header).write(Header { class: c as u32 }) };
        let page = blocks::page_size();
        let npages = CHUNK / page;
        let slots = CHUNK / size;
        let mut ch = Chunk {
            base: base as usize,
            live: vec![0; slots.div_ceil(64)],
            slots,
            used: 0,
            hint: 0,
            pages: vec![0; npages],
            dirty: vec![0; npages.div_ceil(64)],
            dirty_pages: 0,
        };
        let header = ch.take(size);
        debug_assert_eq!(header, 0);
        ch
    }

    /// The pages slot `i` overlaps, first and last.
    #[inline]
    fn pages_of(i: usize, size: usize) -> (usize, usize) {
        let page = blocks::page_size();
        (i * size / page, ((i + 1) * size - 1) / page)
    }

    /// The lowest free slot taken; the chunk has one.
    fn take(&mut self, size: usize) -> usize {
        let mut w = self.hint / 64;
        while self.live[w] == u64::MAX {
            w += 1;
        }
        let i = w * 64 + (!self.live[w]).trailing_zeros() as usize;
        debug_assert!(i < self.slots);
        self.live[w] |= 1 << (i % 64);
        self.used += 1;
        self.hint = i + 1;
        let page = blocks::page_size();
        let (lo, hi) = Self::pages_of(i, size);
        for k in lo..=hi {
            if self.pages[k] == 0 && self.dirty[k / 64] & (1 << (k % 64)) != 0 {
                self.dirty[k / 64] &= !(1 << (k % 64));
                self.dirty_pages -= 1;
                DIRTY_BYTES.fetch_sub(page, Ordering::Relaxed);
            }
            self.pages[k] += 1;
        }
        i
    }

    /// Slot `i` freed: the pages it alone held made dirty.
    fn give(&mut self, i: usize, size: usize) {
        debug_assert!(i > 0 && i < self.slots);
        debug_assert!(
            self.live[i / 64] & (1 << (i % 64)) != 0,
            "a slot freed twice"
        );
        self.live[i / 64] &= !(1 << (i % 64));
        self.used -= 1;
        self.hint = self.hint.min(i);
        let page = blocks::page_size();
        let (lo, hi) = Self::pages_of(i, size);
        for k in lo..=hi {
            self.pages[k] -= 1;
            if self.pages[k] == 0 {
                self.dirty[k / 64] |= 1 << (k % 64);
                self.dirty_pages += 1;
                DIRTY_BYTES.fetch_add(page, Ordering::Relaxed);
            }
        }
    }

    /// Every dirty page given back, in runs of adjacent pages; the bytes.
    fn purge(&mut self) -> usize {
        if self.dirty_pages == 0 {
            return 0;
        }
        let page = blocks::page_size();
        let n = self.pages.len();
        let mut k = 0;
        let mut bytes = 0;
        while k < n {
            if self.dirty[k / 64] & (1 << (k % 64)) == 0 {
                k += 1;
                continue;
            }
            let start = k;
            while k < n && self.dirty[k / 64] & (1 << (k % 64)) != 0 {
                self.dirty[k / 64] &= !(1 << (k % 64));
                k += 1;
            }
            let len = (k - start) * page;
            // SAFETY: whole pages of this chunk that no live slot
            // overlaps, under the class's lock, so none is handed out
            // meanwhile; the bookkeeping is not in them.
            unsafe { blocks::drop_pages((self.base + start * page) as *mut u8, len) };
            bytes += len;
        }
        DIRTY_BYTES.fetch_sub(bytes, Ordering::Relaxed);
        self.dirty_pages = 0;
        bytes
    }

    fn unmap(self) {
        DIRTY_BYTES.fetch_sub(self.dirty_pages * blocks::page_size(), Ordering::Relaxed);
        CHUNK_BYTES.fetch_sub(CHUNK, Ordering::Relaxed);
        CHUNKS_UNMAPPED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: mapped by `map_aligned` with these, and no slot of it is
        // live but the header, which nothing reads once its class's lock
        // has dropped the chunk.
        unsafe { blocks::unmap_aligned(self.base as *mut u8, CHUNK, CHUNK) };
    }
}

/// A slot for `n` bytes, `0 < n`, and its bytes: from a class where it
/// fits one, a mapping of its own of whole pages otherwise.
pub(crate) fn alloc(n: usize) -> (*mut u8, usize) {
    debug_assert!(n > 0);
    if n > MAX_CLASS {
        let len = n.next_multiple_of(blocks::page_size());
        LARGE_BYTES.fetch_add(len, Ordering::Relaxed);
        return (blocks::alloc(len, false, true), len);
    }
    let c = class_of(n);
    let mut cl = class(c);
    let size = class_size(c);
    let base = match cl.open.first() {
        Some(&b) => b,
        None => {
            let ch = Chunk::new(c, size);
            let b = ch.base;
            cl.chunks.insert(b, ch);
            cl.open.insert(b);
            b
        }
    };
    let ch = cl.chunks.get_mut(&base).expect("an open chunk is kept");
    let i = ch.take(size);
    let full = ch.used == ch.slots;
    if full {
        cl.open.remove(&base);
    }
    drop(cl);
    LIVE_BYTES.fetch_add(size, Ordering::Relaxed);
    ((base + i * size) as *mut u8, size)
}

/// The class a slot at `p` of `bytes` came from: the header's, for a slot
/// of a chunk.
///
/// # Safety
/// `p` came from `alloc` and its slot is live.
unsafe fn class_at(p: *mut u8) -> usize {
    let base = p as usize & !(CHUNK - 1);
    // SAFETY: the caller's slot is live, so its chunk is mapped, and the
    // header is written once before any slot of it is handed out.
    unsafe { (*(base as *const Header)).class as usize }
}

/// A slot from `alloc` given back: `bytes` is any count whose slot
/// (`slot_bytes`) is the one `alloc` answered.
///
/// # Safety
/// `p` came from `alloc`, nothing reads it after, and it is freed once.
pub(crate) unsafe fn free(p: *mut u8, bytes: usize) {
    if bytes > MAX_CLASS {
        let len = bytes.next_multiple_of(blocks::page_size());
        LARGE_BYTES.fetch_sub(len, Ordering::Relaxed);
        // SAFETY: the caller's; mapped by `blocks::alloc` with this length.
        unsafe { blocks::free(p, len, true) };
        return;
    }
    // SAFETY: the caller's.
    let c = unsafe { class_at(p) };
    let base = p as usize & !(CHUNK - 1);
    let mut cl = class(c);
    let size = class_size(c);
    let ch = cl
        .chunks
        .get_mut(&base)
        .expect("a live slot's chunk is kept");
    ch.give((p as usize - base) / size, size);
    let empty = ch.used == 1;
    cl.open.insert(base);
    if empty && (cl.chunks.len() > 1 || TENANTS.load(Ordering::Acquire) == 0) {
        cl.open.remove(&base);
        let ch = cl.chunks.remove(&base).expect("the chunk just freed into");
        ch.unmap();
    }
    drop(cl);
    LIVE_BYTES.fetch_sub(size, Ordering::Relaxed);
}

/// The stores open, the heap's tenants (`Tenant`).
static TENANTS: AtomicUsize = AtomicUsize::new(0);

/// A store counted as the heap's tenant from its making to its drop.
/// While any is, a class keeps its last chunk when its slots have all
/// gone, so a store whose forms of one size come and go one at a time
/// maps and unmaps nothing for them; once none is, every empty chunk is
/// unmapped, at the last tenant's drop and at any free after it, so a
/// process whose stores have all closed holds nothing of the heap.
pub(crate) struct Tenant(());

impl Tenant {
    pub(crate) fn new() -> Tenant {
        TENANTS.fetch_add(1, Ordering::AcqRel);
        Tenant(())
    }
}

impl Drop for Tenant {
    fn drop(&mut self) {
        if TENANTS.fetch_sub(1, Ordering::AcqRel) == 1 {
            release_empty();
        }
    }
}

/// Every chunk with no live slot unmapped.
fn release_empty() {
    for c in 0..CLASSES {
        let mut cl = class(c);
        let empty: Vec<usize> = cl
            .chunks
            .iter()
            .filter(|(_, ch)| ch.used == 1)
            .map(|(&b, _)| b)
            .collect();
        for b in empty {
            cl.open.remove(&b);
            if let Some(ch) = cl.chunks.remove(&b) {
                ch.unmap();
            }
        }
    }
}

/// The bytes a slot of `n` bytes would have: what a buffer asked for `n`
/// gets.
pub(crate) fn slot_bytes(n: usize) -> usize {
    if n == 0 {
        0
    } else if n > MAX_CLASS {
        n.next_multiple_of(blocks::page_size())
    } else {
        class_size(class_of(n))
    }
}

/// The dirty pages' bytes: free, resident or possibly so, kept for the
/// next slots.
pub(crate) fn dirty_bytes() -> usize {
    DIRTY_BYTES.load(Ordering::Relaxed)
}

/// Every dirty page given back to the system (`MADV_DONTNEED`), class by
/// class under each class's lock; the bytes given.
pub(crate) fn purge() -> usize {
    let mut bytes = 0;
    for c in 0..CLASSES {
        let mut cl = class(c);
        for ch in cl.chunks.values_mut() {
            bytes += ch.purge();
        }
    }
    PURGES.fetch_add(1, Ordering::Relaxed);
    PURGED_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    bytes
}

/// The heap counted, process-wide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Census {
    /// Chunks' bytes mapped, and of them the bytes the kernel has resident.
    pub(crate) mapped: usize,
    pub(crate) resident: usize,
    /// Live slots' bytes, headers apart.
    pub(crate) live: usize,
    /// Dirty pages' bytes.
    pub(crate) dirty: usize,
    /// Free bytes on pages a live slot overlaps: resident, and taken back
    /// only by a slot of the class.
    pub(crate) slack: usize,
    /// The bytes of the pages a live slot, a header's included, overlaps:
    /// all the kernel holds of the chunks once they are purged.
    pub(crate) held: usize,
    /// Buffers above `MAX_CLASS`, mapped each on its own.
    pub(crate) large: usize,
    pub(crate) purges: u64,
    pub(crate) purged: u64,
    pub(crate) chunks_mapped: u64,
    pub(crate) chunks_unmapped: u64,
}

/// The heap counted: every class walked under its lock, and the chunks'
/// residency read from the kernel (`blocks::resident_of`).
pub(crate) fn census() -> Census {
    let page = blocks::page_size();
    let mut out = Census::default();
    for c in 0..CLASSES {
        let cl = class(c);
        for ch in cl.chunks.values() {
            out.mapped += CHUNK;
            #[cfg(target_os = "linux")]
            {
                out.resident += blocks::resident_of(ch.base as *mut u8, CHUNK);
            }
            out.live += (ch.used - 1) * class_size(c);
            let used_pages = ch.pages.iter().filter(|&&n| n > 0).count();
            out.slack += (used_pages * page).saturating_sub(ch.used * class_size(c));
            out.held += used_pages * page;
            out.dirty += ch.dirty_pages * page;
        }
    }
    out.large = LARGE_BYTES.load(Ordering::Relaxed);
    out.purges = PURGES.load(Ordering::Relaxed);
    out.purged = PURGED_BYTES.load(Ordering::Relaxed);
    out.chunks_mapped = CHUNKS_MAPPED.load(Ordering::Relaxed);
    out.chunks_unmapped = CHUNKS_UNMAPPED.load(Ordering::Relaxed);
    out
}

/// The chunks' resident bytes no live slot holds: the dirty pages the
/// kernel still has, and the free bytes on pages a live slot overlaps:
/// what the resident count beyond the allocator's use adds back, which
/// is glibc's alone (`heap::resident_beyond_use`).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn resident_free() -> usize {
    let c = census();
    c.resident.saturating_sub(c.live)
}

/// A vector of plain values whose buffer is a slot of the form heap: the
/// calls of `Vec` the forms make, and its growth and capacity exactly as a
/// `Vec` has them, so a form is counted as it was; a capacity within the
/// slot it holds moves no byte.
pub(crate) struct FormVec<T: Copy> {
    ptr: std::ptr::NonNull<T>,
    len: usize,
    cap: usize,
}

// SAFETY: a `FormVec` owns its buffer of plain values, as a `Vec` does.
unsafe impl<T: Copy + Send> Send for FormVec<T> {}
// SAFETY: as above; a shared borrow reads only.
unsafe impl<T: Copy + Sync> Sync for FormVec<T> {}

impl<T: Copy> Default for FormVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> FormVec<T> {
    /// A value with a size, aligned within a slot's alignment.
    const FITS: () = assert!(std::mem::size_of::<T>() > 0 && std::mem::align_of::<T>() <= 16);

    pub(crate) const fn new() -> FormVec<T> {
        let () = Self::FITS;
        FormVec {
            ptr: std::ptr::NonNull::dangling(),
            len: 0,
            cap: 0,
        }
    }

    pub(crate) fn with_capacity(n: usize) -> FormVec<T> {
        let mut v = Self::new();
        if n > 0 {
            v.grow_to(n);
        }
        v
    }

    pub(crate) fn from_slice(s: &[T]) -> FormVec<T> {
        let mut v = Self::with_capacity(s.len());
        v.extend_from_slice(s);
        v
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.cap
    }

    #[inline]
    pub(crate) fn as_ptr(&self) -> *const T {
        self.ptr.as_ptr()
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        // SAFETY: `len` values written from `ptr`, or none at a dangling
        // pointer.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: as above, and the borrow is exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// The buffer moved to a slot for `cap` values, `cap >= len`, or freed
    /// where `cap` is zero.
    fn grow_to(&mut self, cap: usize) {
        debug_assert!(cap >= self.len);
        let sz = std::mem::size_of::<T>();
        if cap == 0 {
            self.release();
            return;
        }
        let want = cap.checked_mul(sz).expect("form: capacity overflow");
        // A capacity the slot in hand already has room for is taken
        // there, as a `Vec` would report it, so the store counts a form as
        // it did and the slot's rounding is the heap's alone.
        if self.cap > 0 && slot_bytes(want) == slot_bytes(self.cap * sz) {
            self.cap = cap;
            return;
        }
        let (p, _) = alloc(want);
        if self.len > 0 {
            // SAFETY: `len` values of the old buffer, into a new slot of
            // at least as many, apart from it.
            unsafe {
                std::ptr::copy_nonoverlapping(self.ptr.as_ptr(), p as *mut T, self.len);
            }
        }
        let len = self.len;
        self.release();
        self.ptr = std::ptr::NonNull::new(p as *mut T).expect("form: a slot is not null");
        self.cap = cap;
        self.len = len;
    }

    /// The buffer given back, the vector left empty with none.
    fn release(&mut self) {
        if self.cap > 0 {
            // SAFETY: the slot `alloc` answered, its bytes no fewer than
            // `cap` whole values' and no more than the slot's.
            unsafe {
                free(
                    self.ptr.as_ptr() as *mut u8,
                    self.cap * std::mem::size_of::<T>(),
                )
            };
        }
        self.ptr = std::ptr::NonNull::dangling();
        self.cap = 0;
        self.len = 0;
    }

    /// Room for `n` more, by doubling as a `Vec` grows.
    pub(crate) fn reserve(&mut self, n: usize) {
        if self.cap - self.len >= n {
            return;
        }
        let need = self.len.checked_add(n).expect("form: capacity overflow");
        let min = if std::mem::size_of::<T>() == 1 {
            8
        } else if std::mem::size_of::<T>() <= 1024 {
            4
        } else {
            1
        };
        self.grow_to(need.max(2 * self.cap).max(min));
    }

    /// Room for `n` more and no more than a slot rounds it to.
    pub(crate) fn reserve_exact(&mut self, n: usize) {
        if self.cap - self.len >= n {
            return;
        }
        let need = self.len.checked_add(n).expect("form: capacity overflow");
        self.grow_to(need);
    }

    /// The buffer moved to the smallest slot that holds what it holds.
    pub(crate) fn shrink_to_fit(&mut self) {
        if self.len == 0 {
            self.release();
            return;
        }
        if self.len < self.cap {
            self.grow_to(self.len);
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, v: T) {
        if self.len == self.cap {
            self.reserve(1);
        }
        // SAFETY: `len < cap`, inside the slot.
        unsafe { self.ptr.as_ptr().add(self.len).write(v) };
        self.len += 1;
    }

    pub(crate) fn extend_from_slice(&mut self, s: &[T]) {
        if s.is_empty() {
            return;
        }
        self.reserve(s.len());
        // SAFETY: room for `s.len()` more past `len`, and `s` is not the
        // slot's, which only this vector reaches mutably.
        unsafe {
            std::ptr::copy_nonoverlapping(s.as_ptr(), self.ptr.as_ptr().add(self.len), s.len());
        }
        self.len += s.len();
    }

    pub(crate) fn insert(&mut self, i: usize, v: T) {
        assert!(i <= self.len, "form: insert past the end");
        if self.len == self.cap {
            self.reserve(1);
        }
        // SAFETY: room for one more; the tail moved up by one inside it.
        unsafe {
            let p = self.ptr.as_ptr().add(i);
            std::ptr::copy(p, p.add(1), self.len - i);
            p.write(v);
        }
        self.len += 1;
    }
}

impl<T: Copy> Drop for FormVec<T> {
    fn drop(&mut self) {
        self.release();
    }
}

impl<T: Copy> Clone for FormVec<T> {
    fn clone(&self) -> Self {
        Self::from_slice(self.as_slice())
    }
}

impl<T: Copy> std::ops::Deref for FormVec<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T: Copy> std::ops::DerefMut for FormVec<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T: Copy> Extend<T> for FormVec<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let it = iter.into_iter();
        self.reserve(it.size_hint().0);
        for v in it {
            self.push(v);
        }
    }
}

impl<'a, T: Copy> IntoIterator for &'a FormVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<T: Copy + PartialEq> PartialEq for FormVec<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Copy + std::fmt::Debug> std::fmt::Debug for FormVec<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every buffer's class is the smallest whose slot holds it: a slot's
    /// own size is its class, a byte more the next, and the last class is
    /// `MAX_CLASS`; no slot is more than a quarter larger than the least
    /// buffer it takes.
    #[test]
    fn a_buffer_takes_the_smallest_slot_that_holds_it() {
        assert_eq!(class_size(CLASSES - 1), MAX_CLASS);
        for c in 0..CLASSES {
            assert_eq!(class_of(class_size(c)), c, "class {c}");
            if c > 0 {
                assert_eq!(class_of(class_size(c - 1) + 1), c, "class {c}");
                let least = class_size(c - 1) + 1;
                assert!(
                    least < 64 || class_size(c) * 4 <= least * 5 + 4,
                    "class {c}: {} for {least}",
                    class_size(c)
                );
            }
            assert_eq!(class_size(c) % 16, 0, "class {c} keeps the alignment");
        }
        for n in 1..=MAX_CLASS {
            let c = class_of(n);
            assert!(
                class_size(c) >= n && (c == 0 || class_size(c - 1) < n),
                "{n}"
            );
        }
    }

    /// A chunk's pages: a slot freed makes dirty the pages no other live
    /// slot overlaps, and only those; a slot taken again takes its pages
    /// out of the dirty count; a purge gives every dirty page back, held
    /// to the kernel's count (`mincore`) of the very pages, and leaves the
    /// pages live slots overlap resident and their bytes as they were.
    #[test]
    fn a_purge_gives_back_the_pages_no_live_slot_holds_and_no_other() {
        let page = blocks::page_size();
        // A class whose slots straddle pages, and one of slots within one.
        for size in [class_size(class_of(5000)), class_size(class_of(96))] {
            let c = class_of(size);
            let mut ch = Chunk::new(c, size);
            let mut slots = Vec::new();
            // Enough slots for several pages, each written whole.
            let want = (8 * page).div_ceil(size) + 2;
            for _ in 0..want {
                let i = ch.take(size);
                // SAFETY: a slot this test holds.
                unsafe { std::ptr::write_bytes((ch.base + i * size) as *mut u8, 0xa5, size) };
                slots.push(i);
            }
            assert_eq!(ch.dirty_pages, 0);
            // Every other slot freed, then a run of them at the middle.
            let freed: Vec<usize> = slots
                .iter()
                .copied()
                .filter(|&i| i % 2 == 0 || (i > want / 3 && i < 2 * want / 3))
                .collect();
            for &i in &freed {
                ch.give(i, size);
            }
            let live: Vec<usize> = slots
                .iter()
                .copied()
                .filter(|i| !freed.contains(i))
                .collect();
            // The dirty pages are exactly those no live slot, the header's
            // included, overlaps.
            let held = |k: usize| {
                std::iter::once(0).chain(live.iter().copied()).any(|i| {
                    let (lo, hi) = Chunk::pages_of(i, size);
                    (lo..=hi).contains(&k)
                })
            };
            let touched = Chunk::pages_of(*slots.last().unwrap(), size).1 + 1;
            let expect: Vec<usize> = (0..touched).filter(|&k| !held(k)).collect();
            let dirty: Vec<usize> = (0..ch.pages.len())
                .filter(|&k| ch.dirty[k / 64] & (1 << (k % 64)) != 0)
                .collect();
            assert_eq!(dirty, expect, "size {size}: the dirty pages");
            assert!(
                !expect.is_empty(),
                "size {size}: the test frees whole pages"
            );
            assert_eq!(ch.dirty_pages, expect.len());
            #[cfg(target_os = "linux")]
            for &k in &expect {
                assert_eq!(
                    blocks::resident_of((ch.base + k * page) as *mut u8, page),
                    page,
                    "size {size}: dirty page {k} is resident before the purge"
                );
            }
            // A slot taken again takes its pages out of the dirty count.
            let again = ch.take(size);
            let (lo, hi) = Chunk::pages_of(again, size);
            for k in lo..=hi {
                assert_eq!(
                    ch.dirty[k / 64] & (1 << (k % 64)),
                    0,
                    "page {k} taken again"
                );
            }
            ch.give(again, size);
            let gave = ch.purge();
            assert_eq!(gave, expect.len() * page, "size {size}: the bytes given");
            assert_eq!(ch.dirty_pages, 0);
            #[cfg(target_os = "linux")]
            {
                for &k in &expect {
                    assert_eq!(
                        blocks::resident_of((ch.base + k * page) as *mut u8, page),
                        0,
                        "size {size}: page {k} given back"
                    );
                }
                for k in (0..touched).filter(|&k| held(k)) {
                    assert_eq!(
                        blocks::resident_of((ch.base + k * page) as *mut u8, page),
                        page,
                        "size {size}: page {k} a live slot holds stays"
                    );
                }
            }
            for &i in &live {
                // SAFETY: a slot this test holds.
                let b =
                    unsafe { std::slice::from_raw_parts((ch.base + i * size) as *const u8, size) };
                assert!(
                    b.iter().all(|&x| x == 0xa5),
                    "size {size}: live slot {i} kept"
                );
            }
            for &i in &live {
                ch.give(i, size);
            }
            assert_eq!(ch.used, 1);
            ch.unmap();
        }
    }

    /// A small deterministic generator for the model test.
    fn next(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    /// A `FormVec` holds what a `Vec` given the same calls holds, at the
    /// capacity the `Vec` reports,
    /// through growth by doubling and by exact reserves, inserts, shrinks
    /// and clones, over elements of one byte, of sixteen and of an odd
    /// size; every slot is given back at its drop.
    #[test]
    fn a_form_vector_holds_what_a_vec_holds() {
        fn run<T: Copy + PartialEq + std::fmt::Debug>(seed: u64, make: impl Fn(u64) -> T) {
            let mut s = seed;
            let mut v: FormVec<T> = FormVec::new();
            let mut m: Vec<T> = Vec::new();
            for _ in 0..4000 {
                match next(&mut s) % 8 {
                    0 | 1 => {
                        let x = make(next(&mut s));
                        v.push(x);
                        m.push(x);
                    }
                    2 => {
                        let n = (next(&mut s) % 300) as usize;
                        let add: Vec<T> = (0..n).map(|_| make(next(&mut s))).collect();
                        v.extend_from_slice(&add);
                        m.extend_from_slice(&add);
                    }
                    3 => {
                        let n = (next(&mut s) % 5000) as usize;
                        v.reserve_exact(n);
                        m.reserve_exact(n);
                    }
                    4 => {
                        let i = (next(&mut s) as usize) % (m.len() + 1);
                        let x = make(next(&mut s));
                        v.insert(i, x);
                        m.insert(i, x);
                    }
                    5 => {
                        v.shrink_to_fit();
                        m.shrink_to_fit();
                    }
                    6 => {
                        let c = v.clone();
                        assert_eq!(c.as_slice(), m.as_slice());
                        v = c;
                        m = m.clone();
                    }
                    _ => {
                        if m.len() > 20_000 {
                            v = FormVec::new();
                            m = Vec::new();
                        }
                    }
                }
                assert_eq!(v.as_slice(), m.as_slice());
                assert_eq!(v.capacity(), m.capacity(), "a Vec's capacity");
            }
        }
        run(1, |x| x as u8);
        run(2, |x| [x as u32, (x >> 32) as u32, 7, x as u32 ^ 1]);
        run(3, |x| (x as u32, (x >> 8) as u16, x as u8));
    }
}
