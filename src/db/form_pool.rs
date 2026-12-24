//! The buffers of the forms a scan reads, and the store's pool of them.
//!
//! A store makes and frees buffers of a few pages from several threads: the
//! writer and its upkeep build forms, the handles copy them, and whichever
//! thread sweeps frees what was replaced. From the C library's allocator
//! such a buffer goes back to the arena of the thread that made it, which
//! keeps its pages for that thread's next, and they are given back only by
//! a walk of every arena under its lock (`heap::trim`). The pool's blocks
//! are the store's, whichever thread took them: what one frees the next to
//! ask is given, and what nobody asks for goes back to the kernel a range
//! at a time, with no lock held.
//!
//! A block is of one of `SIZES`, cut from mappings of `CHUNK` bytes
//! (`blocks::alloc`) that stand until the pool drops, which every buffer
//! out of it holds off. A class has the blocks nobody has in two stacks:
//! `warm`, whose pages are resident, the last given back taken first, and
//! `cold`, whose pages the kernel has. What lay at the bottom of `warm`
//! untouched since the last two looks is what `look` gives back, a share at
//! a time, and `release` gives back all of it.
//!
//! One short lock a class: under it a stack is pushed, popped or cut, and
//! nothing is mapped, advised or allocated.

use super::*;
use crate::sync::Mutex;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::Arc;

/// The blocks' lengths: four a doubling where that is whole pages. The
/// greatest holds a copy of a block of records with values of four
/// kilobytes.
const SIZES: [usize; 19] = {
    let kib = [
        8, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256,
    ];
    let mut out = [0; 19];
    let mut i = 0;
    while i < 19 {
        out[i] = kib[i] << 10;
        i += 1;
    }
    out
};

/// A buffer of at least this many bytes is a block: under it more than a
/// quarter of the smallest would be left over, and the allocator's own
/// small chunks serve it.
const FROM: usize = 6 << 10;

/// A mapping's bytes.
const CHUNK: usize = 1 << 20;

/// The least of a class's idle bytes one look gives back, where as many lie
/// idle; and the part of them it gives back where that is more.
const LOOK_LEAST: usize = 4 << 20;
const LOOK_PART: usize = 8;

/// The class of a buffer of `bytes`, none where it is no block.
#[inline]
fn class_of(bytes: usize) -> Option<usize> {
    if bytes < FROM || bytes > SIZES[SIZES.len() - 1] {
        return None;
    }
    Some(SIZES.partition_point(|&s| s < bytes))
}

/// A class's blocks that nobody has, by address.
#[derive(Default)]
struct Free {
    warm: VecDeque<usize>,
    cold: Vec<usize>,
    /// The least `warm` has come to since the last look, and between the
    /// two before it: so many at its bottom nobody has asked for.
    low: usize,
    was: usize,
}

/// `Free` under its lock, and how many are warm, for the counts that read
/// every class. On lines of its own: threads that make forms of two lengths
/// share nothing.
#[repr(align(128))]
pub(super) struct Class {
    free: Mutex<Free>,
    warm: AtomicUsize,
}

impl Class {
    pub(super) fn new() -> Class {
        Class {
            free: Mutex::new(Free::default()),
            warm: AtomicUsize::new(0),
        }
    }

    /// `f` of the stacks under the lock.
    fn with<R>(&self, f: impl FnOnce(&mut Free) -> R) -> R {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut free);
        self.warm.store(free.warm.len(), AtomicOrdering::Relaxed);
        r
    }

    /// A block nobody has, one with its pages where there is one.
    pub(super) fn take(&self) -> Option<usize> {
        self.with(|f| {
            let p = f.warm.pop_back();
            f.low = f.low.min(f.warm.len());
            p.or_else(|| f.cold.pop())
        })
    }

    /// A block its buffer has done with. There is room for it: `grow` made
    /// some for every block there is.
    pub(super) fn put(&self, p: usize) {
        self.with(|f| {
            debug_assert!(f.warm.len() < f.warm.capacity(), "a block never grown for");
            f.warm.push_back(p);
        });
    }

    /// `new`, blocks whose pages are the kernel's, added to a class that has
    /// `total` with them. The room for all of them is made before the lock.
    pub(super) fn grow(&self, new: impl DoubleEndedIterator<Item = usize>, total: usize) {
        let mut warm = VecDeque::with_capacity(total);
        let mut cold = Vec::with_capacity(total);
        self.with(|f| {
            if f.warm.capacity() < total {
                warm.extend(f.warm.drain(..));
                std::mem::swap(&mut f.warm, &mut warm);
            }
            if f.cold.capacity() < total {
                cold.append(&mut f.cold);
                std::mem::swap(&mut f.cold, &mut cold);
            }
            f.cold.extend(new.rev());
        });
    }

    /// Of what nobody has asked for since the look before the last, as many
    /// as `most` says of so many, the longest idle first. They are the
    /// caller's, to `give`.
    pub(super) fn idle(&self, most: impl FnOnce(usize) -> usize) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.warm.load(AtomicOrdering::Relaxed));
        self.with(|f| {
            let due = f.low.min(f.was);
            let n = due.min(most(due)).min(out.capacity());
            out.extend(f.warm.drain(..n));
            f.was = f.low - n;
            f.low = f.warm.len();
        });
        out
    }

    /// Every warm block, as `idle` answers some.
    pub(super) fn all(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.warm.load(AtomicOrdering::Relaxed));
        self.with(|f| {
            let n = f.warm.len().min(out.capacity());
            out.extend(f.warm.drain(..n));
            f.low = f.warm.len();
            f.was = 0;
        });
        out
    }

    /// The pages of `idle`, blocks of `size` bytes `idle` or `all` took off
    /// the stacks, given back by `pages`, neighbours in one call of it, and
    /// the blocks free again after. Answers their bytes.
    pub(super) fn give(
        &self,
        size: usize,
        mut idle: Vec<usize>,
        mut pages: impl FnMut(usize, usize),
    ) -> usize {
        if idle.is_empty() {
            return 0;
        }
        idle.sort_unstable();
        for run in idle.chunk_by(|a, b| a + size == *b) {
            pages(run[0], run.len() * size);
        }
        // The highest first, so that the lowest is the next taken.
        idle.reverse();
        self.with(|f| f.cold.extend_from_slice(&idle));
        idle.len() * size
    }
}

/// What a pool holds, in bytes: its mappings, and the idle blocks' whose
/// pages are resident.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PoolBytes {
    pub(super) mapped: usize,
    pub(super) idle: usize,
}

/// A store's pool of blocks for `FormBuf`.
pub(super) struct FormPool {
    classes: [Class; SIZES.len()],
    /// Every mapping, and how many of them each class was cut from.
    chunks: std::sync::Mutex<Vec<usize>>,
    /// The blocks each class was cut into.
    cut: [AtomicUsize; SIZES.len()],
    page: usize,
    /// `forked::forks_now` where the pool was made: in a child forked since,
    /// any lock may be one its holder is not there to give up.
    forks: u64,
    /// The bytes given back over the pool's life.
    given: AtomicU64,
    heap: Heap,
}

/// The bytes the allocator holds of the buffers too small for a block, on a
/// line of its own: every thread that makes a form writes it.
#[repr(align(128))]
struct Heap(AtomicUsize);

impl FormPool {
    pub(super) fn new() -> Arc<FormPool> {
        Arc::new(FormPool {
            classes: std::array::from_fn(|_| Class::new()),
            chunks: std::sync::Mutex::new(Vec::new()),
            cut: std::array::from_fn(|_| AtomicUsize::new(0)),
            page: blocks::page_size(),
            forks: forked::forks_now(),
            given: AtomicU64::new(0),
            heap: Heap(AtomicUsize::new(0)),
        })
    }

    fn left_to_parent(&self) -> bool {
        self.forks != forked::forks_now()
    }

    /// The class of a buffer of `bytes` here: none where a block of it is
    /// not whole pages of this machine's.
    #[inline]
    fn class(&self, bytes: usize) -> Option<usize> {
        class_of(bytes).filter(|&c| SIZES[c].is_multiple_of(self.page))
    }

    /// A block of class `c`, or none where the kernel gives no mapping.
    fn take(&self, c: usize) -> Option<NonNull<u8>> {
        if self.left_to_parent() {
            return None;
        }
        let p = match self.classes[c].take() {
            Some(p) => p,
            None => self.cut(c)?,
        };
        NonNull::new(p as *mut u8)
    }

    /// A mapping cut into class `c`'s blocks, the first of them the caller's.
    #[cold]
    #[inline(never)]
    fn cut(&self, c: usize) -> Option<usize> {
        let at = blocks::alloc(CHUNK, false, true).ok()? as usize;
        self.chunks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(at);
        let (size, n) = (SIZES[c], CHUNK / SIZES[c]);
        let total = self.cut[c].fetch_add(n, AtomicOrdering::Relaxed) + n;
        // Room past what there is, so that a class that grows a mapping at a
        // time moves its stacks once a doubling.
        self.classes[c].grow(
            (1..n).map(|i| at + i * size),
            total.next_power_of_two().max(64),
        );
        Some(at)
    }

    /// A block of class `c` back from its buffer.
    fn put(&self, c: usize, p: NonNull<u8>) {
        if self.left_to_parent() {
            return;
        }
        // A reader still in the form the buffer was of reads this.
        // SAFETY: a whole block, whose buffer has done with it.
        #[cfg(debug_assertions)]
        unsafe {
            p.write_bytes(0xDD, SIZES[c])
        };
        self.classes[c].put(p.as_ptr() as usize);
    }

    /// The idle blocks' pages given back, those nobody has asked for since
    /// the look before the last, a part of them at one look. Answers the
    /// bytes given.
    pub(super) fn look(&self) -> usize {
        self.give(|k, size| k.idle(|due| (due / LOOK_PART).max(LOOK_LEAST / size)))
    }

    /// Every idle block's pages given back.
    pub(super) fn release(&self) -> usize {
        self.give(|k, _| k.all())
    }

    fn give(&self, of: impl Fn(&Class, usize) -> Vec<usize>) -> usize {
        if self.left_to_parent() {
            return 0;
        }
        let mut bytes = 0;
        for (k, &size) in self.classes.iter().zip(&SIZES) {
            // SAFETY: whole blocks of a mapping of this pool's, which `of`
            // took off the stacks: nobody has them.
            let pages = |p, len| unsafe { blocks::give_pages(p as *mut u8, len) };
            bytes += k.give(size, of(k, size), pages);
        }
        self.given.fetch_add(bytes as u64, AtomicOrdering::Relaxed);
        bytes
    }

    /// The idle blocks' bytes whose pages are resident.
    pub(super) fn idle_bytes(&self) -> usize {
        let of = |(k, size): (&Class, &usize)| k.warm.load(AtomicOrdering::Relaxed) * size;
        self.classes.iter().zip(&SIZES).map(of).sum()
    }

    /// The bytes of the pool the kernel has resident, asked of it for each
    /// run of mappings that lie together. A block's length does not say it:
    /// a buffer need not fill its block.
    #[cfg(target_os = "linux")]
    pub(super) fn resident_bytes(&self) -> usize {
        let mut at = {
            let chunks = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
            chunks.clone()
        };
        at.sort_unstable();
        at.chunk_by(|a, b| a + CHUNK == *b)
            .map(|run| blocks::resident_of(run[0] as *mut u8, run.len() * CHUNK))
            .sum()
    }

    /// Where the kernel cannot be asked, every mapped byte, as
    /// `blocks::mapped_resident_bytes` answers.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn resident_bytes(&self) -> usize {
        self.bytes().mapped
    }

    pub(super) fn bytes(&self) -> PoolBytes {
        let chunks = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
        PoolBytes {
            mapped: chunks.len() * CHUNK,
            idle: self.idle_bytes(),
        }
    }

    /// The allocator's bytes of this pool's buffers.
    pub(super) fn heap_bytes(&self) -> usize {
        self.heap.0.load(AtomicOrdering::Relaxed)
    }

    /// The bytes given back over the pool's life.
    pub(super) fn given(&self) -> u64 {
        self.given.load(AtomicOrdering::Relaxed)
    }
}

impl Drop for FormPool {
    fn drop(&mut self) {
        // The child's copy goes with the child: the list of blocks alive is
        // under a lock too.
        if self.left_to_parent() {
            return;
        }
        let chunks = self.chunks.get_mut().unwrap_or_else(|e| e.into_inner());
        for at in chunks.drain(..) {
            // SAFETY: mapped by `cut` with this length; a buffer out of it
            // would hold the pool.
            unsafe { blocks::free(at as *mut u8, CHUNK, true) };
        }
    }
}

/// The pool a buffer takes its blocks from: none leaves it the allocator's.
pub(super) type Pool = Option<Arc<FormPool>>;

/// A form's buffer: a `Vec` of plain elements whose block is the store's
/// pool's where it is of a length the pool cuts, a mapping of its own past
/// that, and the allocator's under it or where the buffer has no pool.
pub(super) struct FormBuf<T: Copy> {
    ptr: NonNull<T>,
    len: u32,
    /// The block's bytes, which with the pool says whose it is; none for a
    /// buffer that has no block.
    bytes: u32,
    pool: Pool,
    of: PhantomData<T>,
}

// SAFETY: the buffer owns its block, and `T` is plain data.
unsafe impl<T: Copy + Send> Send for FormBuf<T> {}
// SAFETY: a shared buffer is read alone.
unsafe impl<T: Copy + Sync> Sync for FormBuf<T> {}

/// Where a buffer's block came from.
enum Whose {
    Heap,
    Pool(usize),
    Map,
}

impl<T: Copy> FormBuf<T> {
    const SIZE: usize = {
        let size = std::mem::size_of::<T>();
        assert!(size > 0 && std::mem::align_of::<T>() <= blocks::ALIGN);
        size
    };

    pub(super) const fn new(pool: Pool) -> FormBuf<T> {
        FormBuf {
            ptr: NonNull::dangling(),
            len: 0,
            bytes: 0,
            pool,
            of: PhantomData,
        }
    }

    pub(super) fn with_capacity(n: usize, pool: &Pool) -> FormBuf<T> {
        let mut b = FormBuf::new(pool.clone());
        if n > 0 {
            b.regrow(n);
        }
        b
    }

    /// An empty buffer with room for `n`, of the pool this one is of.
    pub(super) fn beside<U: Copy>(&self, n: usize) -> FormBuf<U> {
        FormBuf::with_capacity(n, &self.pool)
    }

    /// The buffer, and an empty one of its pool left in its place.
    pub(super) fn take(&mut self) -> FormBuf<T> {
        let empty = FormBuf::new(self.pool.clone());
        std::mem::replace(self, empty)
    }

    #[inline]
    pub(super) fn capacity(&self) -> usize {
        self.bytes as usize / Self::SIZE
    }

    fn whose(pool: &Pool, bytes: usize) -> Whose {
        let Some(pool) = pool else {
            return Whose::Heap;
        };
        match pool.class(bytes) {
            Some(c) => Whose::Pool(c),
            None if bytes > SIZES[SIZES.len() - 1] => Whose::Map,
            None => Whose::Heap,
        }
    }

    /// The buffer moved to a block with room for `n` elements, no fewer
    /// than it holds.
    #[cold]
    #[inline(never)]
    fn regrow(&mut self, n: usize) {
        debug_assert!(n >= self.len as usize && n > 0);
        let want = n.checked_mul(Self::SIZE).expect("a form's buffer's bytes");
        assert!(want <= u32::MAX as usize, "a form's buffer past 4 GiB");
        let mut to = FormBuf::<T>::new(self.pool.clone());
        let got = match Self::whose(&to.pool, want) {
            Whose::Heap => None,
            Whose::Pool(c) => {
                let pool = to.pool.as_ref().expect("a class is a pool's");
                pool.take(c).map(|p| (p, SIZES[c]))
            }
            Whose::Map => blocks::alloc(want, false, true)
                .ok()
                .and_then(NonNull::new)
                .map(|p| (p, want)),
        };
        let (p, bytes) = got.unwrap_or_else(|| {
            // Too small for a block, or the kernel gave none: the
            // allocator's, as every block of this buffer is from here on
            // where the length says a block.
            if !matches!(Self::whose(&to.pool, want), Whose::Heap) {
                to.pool = None;
            }
            if let Some(pool) = &to.pool {
                pool.heap.0.fetch_add(want, AtomicOrdering::Relaxed);
            }
            let layout = Self::layout(want);
            // SAFETY: a layout of `want` bytes, which are some.
            let p = unsafe { std::alloc::alloc(layout) };
            let p = NonNull::new(p).unwrap_or_else(|| std::alloc::handle_alloc_error(layout));
            (p, want)
        });
        to.ptr = p.cast();
        to.bytes = bytes as u32;
        // SAFETY: this buffer's first `len` elements are written, the other
        // block has room for them, and the two are two blocks.
        unsafe { to.ptr.copy_from_nonoverlapping(self.ptr, self.len as usize) };
        to.len = self.len;
        *self = to;
    }

    fn layout(bytes: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(bytes, std::mem::align_of::<T>())
            .expect("a form's buffer's layout")
    }

    /// Room for `more` elements past what is held, at least twice what there
    /// was where there was too little.
    #[inline]
    pub(super) fn reserve(&mut self, more: usize) {
        if self.capacity() - self.len as usize >= more {
            return;
        }
        let n = self.len as usize + more;
        let twice = (2 * self.capacity()).min(u32::MAX as usize / Self::SIZE);
        self.regrow(n.max(twice).max(8));
    }

    /// Room for `more` elements past what is held and for no more than its
    /// block has besides.
    #[inline]
    pub(super) fn reserve_exact(&mut self, more: usize) {
        if self.capacity() - (self.len as usize) < more {
            self.regrow(self.len as usize + more);
        }
    }

    /// The buffer in the smallest block that holds it.
    pub(super) fn shrink_to_fit(&mut self) {
        let want = self.len as usize * Self::SIZE;
        if want == 0 {
            drop(self.take());
            return;
        }
        let least = match Self::whose(&self.pool, want) {
            Whose::Pool(c) => SIZES[c],
            Whose::Heap | Whose::Map => want,
        };
        if least < self.bytes as usize {
            self.regrow(self.len as usize);
        }
    }

    #[inline]
    pub(super) fn push(&mut self, v: T) {
        self.reserve(1);
        // SAFETY: there is room for one more.
        unsafe { self.ptr.add(self.len as usize).write(v) };
        self.len += 1;
    }

    #[inline]
    pub(super) fn extend_from_slice(&mut self, s: &[T]) {
        self.reserve(s.len());
        // SAFETY: there is room for `s`, which borrows nothing of a buffer
        // held by `&mut`.
        unsafe {
            self.ptr
                .add(self.len as usize)
                .as_ptr()
                .copy_from_nonoverlapping(s.as_ptr(), s.len())
        };
        // No more than `bytes`, which is a `u32`.
        self.len += s.len() as u32;
    }

    /// `v` put before element `i`, those from it on moved up by one.
    pub(super) fn insert(&mut self, i: usize, v: T) {
        let n = self.len as usize;
        assert!(i <= n, "an element past the end");
        self.reserve(1);
        // SAFETY: there is room for one more, and `i` is no further than the
        // end of what is written.
        unsafe {
            let at = self.ptr.add(i);
            std::ptr::copy(at.as_ptr(), at.as_ptr().add(1), n - i);
            at.write(v);
        }
        self.len += 1;
    }
}

impl<T: Copy> Drop for FormBuf<T> {
    fn drop(&mut self) {
        if self.bytes == 0 {
            return;
        }
        let (p, bytes) = (self.ptr.cast::<u8>(), self.bytes as usize);
        match (Self::whose(&self.pool, bytes), &self.pool) {
            (Whose::Pool(c), Some(pool)) => pool.put(c, p),
            // SAFETY: mapped by `regrow` with this length.
            (Whose::Map, _) => unsafe { blocks::free(p.as_ptr(), bytes, true) },
            (_, pool) => {
                // SAFETY: the allocator's, by `regrow` with this layout.
                unsafe { std::alloc::dealloc(p.as_ptr(), Self::layout(bytes)) };
                if let Some(pool) = pool {
                    pool.heap.0.fetch_sub(bytes, AtomicOrdering::Relaxed);
                }
            }
        }
    }
}

impl<T: Copy> std::ops::Deref for FormBuf<T> {
    type Target = [T];
    #[inline(always)]
    fn deref(&self) -> &[T] {
        // SAFETY: the first `len` elements are written, and a buffer of none
        // has a dangling pointer aligned for them.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl<T: Copy> std::ops::DerefMut for FormBuf<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as `deref`, by the one borrow of the buffer.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl<T: Copy> Default for FormBuf<T> {
    fn default() -> FormBuf<T> {
        FormBuf::new(None)
    }
}

impl<T: Copy> Clone for FormBuf<T> {
    fn clone(&self) -> FormBuf<T> {
        let mut b = FormBuf::with_capacity(self.len(), &self.pool);
        b.extend_from_slice(self);
        b
    }
}

impl<T: Copy + std::fmt::Debug> std::fmt::Debug for FormBuf<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: Copy + PartialEq> PartialEq for FormBuf<T> {
    fn eq(&self, other: &FormBuf<T>) -> bool {
        **self == **other
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn next(seed: &mut u64) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 11) as usize
    }

    /// Every operation against a `Vec`'s, over buffers alive together, of
    /// the pool and of none, through every class and past the last: each
    /// holds what its `Vec` does, so no two have a byte in common.
    #[test]
    fn a_buffer_holds_what_a_vec_does() {
        let pool: Pool = Some(FormPool::new());
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let made = |i| (FormBuf::new(pool.clone().filter(|_| i % 6 > 0)), Vec::new());
        let mut all: Vec<_> = (0..24).map(made).collect();
        for round in 0..6000u32 {
            let i = next(&mut seed) % all.len();
            let n = next(&mut seed);
            let j = next(&mut seed) % all.len();
            let (b, v) = &mut all[i];
            let e = [round, i as u32, n as u32];
            match n % 10 {
                0 => {
                    b.push(e);
                    v.push(e);
                }
                1..=4 => {
                    let s: Vec<_> = (0..(n >> 8) % (4 << (n % 9)))
                        .map(|k| [round, i as u32, k as u32])
                        .collect();
                    b.extend_from_slice(&s);
                    v.extend_from_slice(&s);
                }
                5 => {
                    let at = (n >> 8) % (v.len() + 1);
                    b.insert(at, e);
                    v.insert(at, e);
                }
                6 => {
                    b.shrink_to_fit();
                    assert!(b.len() <= b.capacity());
                }
                7 => {
                    b.reserve_exact((n >> 8) % 3000);
                    assert!(b.capacity() - b.len() >= (n >> 8) % 3000);
                }
                8 => {
                    let c = b.clone();
                    let had = b.take();
                    assert_eq!((&*had, b.len(), b.capacity()), (&v[..], 0, 0));
                    *b = c;
                }
                _ => {
                    let (b, v) = (b.clone(), v.clone());
                    all[j] = (b, v);
                }
            }
            let (b, v) = &all[i];
            assert_eq!(**b, **v, "round {round}");
            if v.len() > 60_000 {
                let pool = b.pool.clone();
                all[i] = (FormBuf::new(pool), Vec::new());
            }
        }
        for (b, v) in &all {
            assert_eq!(**b, **v);
        }
        let pool = pool.expect("made above");
        let used = pool
            .cut
            .iter()
            .filter(|n| n.load(AtomicOrdering::Relaxed) > 0)
            .count();
        assert!(used > SIZES.len() / 2, "premise: {used} classes");
        drop(all);
        let held = pool.bytes();
        assert!(held.idle > 0);
        assert_eq!(Arc::strong_count(&pool), 1, "every buffer let the pool go");
    }

    fn blocks(pool: &Pool, n: usize, size: usize) -> Vec<FormBuf<u8>> {
        let mut out: Vec<_> = (0..n).map(|_| FormBuf::with_capacity(size, pool)).collect();
        for b in &mut out {
            let zeros = vec![1; size];
            b.extend_from_slice(&zeros);
        }
        out
    }

    #[cfg(target_os = "linux")]
    fn resident(pool: &FormPool) -> usize {
        let chunks = pool.chunks.lock().unwrap();
        chunks
            .iter()
            .map(|&p| super::blocks::resident_of(p as *mut u8, CHUNK))
            .sum()
    }

    /// What nobody asks for goes back a part a look, from the third look on,
    /// the blocks in use and those asked for between the looks left alone;
    /// and the kernel has the pages.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn idle_blocks_go_back_and_used_ones_stay() {
        let pool = Some(FormPool::new());
        let p = pool.as_deref().unwrap();
        if !SIZES[0].is_multiple_of(p.page) {
            return;
        }
        const SIZE: usize = 32 << 10;
        // Whole mappings with the ten kept: a first touch may bring in pages
        // past its block, which a block never taken would show.
        let n = 3 * LOOK_LEAST / SIZE - 10;
        let kept = blocks(&pool, 10, SIZE);
        drop(blocks(&pool, n, SIZE));
        assert_eq!(p.idle_bytes(), n * SIZE);
        // In use at every moment of these and none held: ten blocks.
        let busy = || drop(blocks(&pool, 10, SIZE));
        for _ in 0..2 {
            busy();
            assert_eq!(p.look(), 0, "asked for since the look before the last");
        }
        let mut given = 0;
        for _ in 0..3 {
            busy();
            let g = p.look();
            assert!(g <= LOOK_LEAST, "{g} at one look");
            given += g;
        }
        busy();
        p.look();
        assert_eq!(given, (n - 10) * SIZE, "all but what is used");
        assert_eq!(p.idle_bytes(), 10 * SIZE);
        assert_eq!(resident(p), 20 * SIZE);
        assert_eq!(p.release(), 10 * SIZE);
        assert_eq!((p.idle_bytes(), resident(p)), (0, 10 * SIZE));
        assert_eq!(p.given(), (n * SIZE) as u64);
        assert!(kept.iter().all(|b| b.iter().all(|&x| x == 1)));
        // They are blocks again, and no mapping is made for as many.
        let mapped = p.bytes().mapped;
        drop(blocks(&pool, n, SIZE));
        assert_eq!(p.bytes().mapped, mapped);
        // The allocator's part, while it stands.
        let mut small = FormBuf::<u32>::with_capacity(8, &pool);
        assert_eq!(p.heap_bytes(), 32);
        small.reserve_exact(100);
        assert_eq!(p.heap_bytes(), 400);
        small.reserve_exact(4 << 10);
        assert_eq!(p.heap_bytes(), 0, "grown to a block");
    }

    /// A child forked with the pool takes nothing of it and gives nothing
    /// back, whoever holds its locks.
    #[test]
    fn a_child_touches_no_lock_of_the_pools() {
        let mut p = FormPool::new();
        Arc::get_mut(&mut p).unwrap().forks = forked::forks_now().wrapping_add(1);
        let holds: Vec<_> = p.classes.iter().map(|k| k.free.lock().unwrap()).collect();
        let pool = Some(p.clone());
        let mut b = FormBuf::<u8>::with_capacity(SIZES[3], &pool);
        assert!(b.pool.is_none(), "the allocator's");
        b.extend_from_slice(&[7; 1 << 20]);
        assert!(b.iter().all(|&x| x == 7));
        assert_eq!((p.look(), p.release()), (0, 0));
        // One the parent's had: left as it is.
        let c = p.class(SIZES[0]).unwrap_or(0);
        let block = Box::leak(Box::new([0u8; 64]));
        p.put(c, NonNull::from(block).cast());
        drop(holds);
        assert_eq!(p.idle_bytes(), 0);
    }
}
