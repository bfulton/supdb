//! The buffers of the forms a scan reads, and the store's pool of them.
//!
//! A store makes and frees buffers of a few pages from several threads: the
//! writer and its upkeep build forms, the handles copy them, and whichever
//! thread sweeps frees what was replaced. From the C library's allocator
//! such a buffer goes back to the arena of the thread that made it, which
//! keeps its pages for that thread's next, and they are given back only by
//! a walk of every arena under its lock (`heap::trim`). The pool's blocks
//! are the store's, whichever thread took them: what one frees the next to
//! ask is given, and what nobody asks for goes back to the kernel many
//! ranges at a call (`blocks::give_runs`), with no lock held.
//!
//! A block is of one of `SIZES`, cut from mappings of `CHUNK` bytes
//! (`blocks::alloc_lent`) that stand until the pool drops, which every buffer
//! out of it holds off. A class has the blocks nobody has in two stacks:
//! `warm`, whose pages are resident, the last given back taken first, and
//! `cold`, whose pages the kernel has. What lay at the bottom of `warm`
//! untouched since the last two looks is what `look` gives back, a share at
//! a time; `release` gives back all that is idle, and `release_most` as much
//! as a store is over by, the longest idle first.
//!
//! A buffer too small for a block has a part of one: a slab is a block of
//! one of `SLABS` cut into parts of one of `PARTS`, and a block nobody has
//! again once the last part of it comes back.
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

/// The parts' lengths, four a doubling as the blocks' from 64 bytes, for a
/// buffer too small for a block: a sparse form of a delta or two is of three
/// buffers of tens of bytes.
const PARTS: [usize; 30] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024,
    1280, 1536, 1792, 2048, 2560, 3072, 3584, 4096, 5120, 6144,
];

/// The classes of the blocks parts are cut from, each of a length that is a
/// power of two, which such a block starts at a multiple of; and the
/// greatest's length.
const SLABS: [usize; 3] = [0, 2, 6];
pub(super) const SLAB_BYTES: usize = SIZES[SLABS[2]];

/// The class of the blocks parts of `size` bytes are cut from on a machine
/// of `page` bytes a page: the shortest that parts fill but for a sixteenth.
/// What a form's parts leave when it goes is a slab's as long as another
/// form has one part of it, and the fewer parts it has the sooner none does.
fn slab_of(size: usize, page: usize) -> usize {
    let fills = |c: usize| (SIZES[c] - PARTS_AT) / size * size >= SIZES[c] / 16 * 15;
    let whole = |c: &usize| SIZES[*c].is_multiple_of(page);
    let mut of = SLABS.into_iter().filter(whole);
    of.find(|&c| fills(c)).unwrap_or(SLABS[2])
}

/// Where a slab's first part starts: past its `Head`, on a line of its own.
const PARTS_AT: usize = 64;

/// A mapping's bytes.
const CHUNK: usize = 1 << 20;

/// The least of a class's idle bytes one look gives back, where as many lie
/// idle; and the part of them it gives back where that is more.
const LOOK_LEAST: usize = 4 << 20;
const LOOK_PART: usize = 2;

/// The most of a class's idle bytes that are off its stack at once to be
/// given back: until the kernel has their pages the blocks are nobody's to
/// take, and who asks for one takes a page that was free.
const GIVE_MOST: usize = 4 << 20;

/// The least who takes a page in a store that is short gives back of the
/// idle blocks (`FormPool::make_room`), where there is as much: what is over
/// what was taken is the next taker's.
const SWAP_LEAST: usize = 256 << 10;

/// The class of a buffer of `bytes`, none where it is no block.
#[inline]
fn class_of(bytes: usize) -> Option<usize> {
    if bytes <= PARTS[PARTS.len() - 1] || bytes > SIZES[SIZES.len() - 1] {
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

/// The looks a class's blocks have been left alone over.
#[derive(Clone, Copy)]
pub(super) enum Looks {
    Two,
    One,
    None,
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

    /// A block nobody has, one with its pages where there is one, and
    /// whether it has them.
    pub(super) fn take(&self) -> Option<(usize, bool)> {
        self.with(|f| {
            let p = f.warm.pop_back();
            f.low = f.low.min(f.warm.len());
            p.map(|p| (p, true))
                .or_else(|| f.cold.pop().map(|p| (p, false)))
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

    /// The warm blocks longest idle, `most` of them, as `idle` answers some: of
    /// those nobody has asked for since the look before the last (`Two`) or
    /// since the last (`One`), or of all.
    pub(super) fn oldest(&self, unasked: Looks, most: usize) -> Vec<usize> {
        let mut out = Vec::with_capacity(most);
        self.with(|f| {
            let due = match unasked {
                Looks::Two => f.low.min(f.was),
                Looks::One => f.low,
                Looks::None => f.warm.len(),
            };
            let n = due.min(most);
            out.extend(f.warm.drain(..n));
            // They were the bottom of what either mark is of.
            f.low = f.low.saturating_sub(n);
            f.was = f.was.saturating_sub(n);
        });
        out
    }

    /// The pages of `idle`, blocks of `size` bytes `idle` or `oldest` took off
    /// the stacks, given back by `pages`, which has them as ranges, neighbours
    /// in one, and answers the places of those the kernel left; and the blocks
    /// free again after: with their pages, the first to be given at a later
    /// look, where it left them. Answers the bytes it took.
    pub(super) fn give(
        &self,
        size: usize,
        mut idle: Vec<usize>,
        pages: impl FnOnce(&[(usize, usize)]) -> Vec<usize>,
    ) -> usize {
        if idle.is_empty() {
            return 0;
        }
        idle.sort_unstable();
        let near = |a: &usize, b: &usize| a + size == *b;
        let of = |run: &[usize]| (run[0], run.len() * size);
        let runs: Vec<_> = idle.chunk_by(near).map(of).collect();
        // In the runs' order.
        let mut stay = pages(&runs).into_iter().peekable();
        let (mut gone, mut left) = (Vec::with_capacity(idle.len()), Vec::new());
        for (i, run) in idle.chunk_by(near).enumerate() {
            let to = match stay.next_if_eq(&i) {
                None => &mut gone,
                Some(_) => &mut left,
            };
            to.extend_from_slice(run);
        }
        // The highest first, so that the lowest is the next taken.
        gone.reverse();
        self.with(|f| {
            f.cold.extend_from_slice(&gone);
            left.iter().for_each(|&p| f.warm.push_front(p));
        });
        gone.len() * size
    }
}

/// What a slab says of itself, at its start: a block cut into parts of
/// one length. Its class's lock covers it.
struct Head {
    /// The slabs with a part to give, a list both ways; null at its ends.
    next: *mut Head,
    prev: *mut Head,
    /// The offsets of the last part given back, whose first bytes are the
    /// offset of the one before it, and of the parts never given out.
    free: u32,
    fresh: u32,
    used: u32,
}

/// The slabs of one length of part that have one to give.
#[repr(align(128))]
pub(super) struct Parts {
    open: Mutex<Open>,
    /// A slab's length.
    slab: usize,
    /// The bytes of the slabs, and of the parts of them that are out.
    slabs: AtomicUsize,
    out: AtomicUsize,
}

struct Open(*mut Head);

// SAFETY: the slabs a list names are the pool's, reached under its lock.
unsafe impl Send for Open {}

impl Open {
    /// # Safety
    /// `h` is a slab's on no list.
    unsafe fn link(&mut self, h: *mut Head) {
        // SAFETY: the caller's word, and every slab listed stands.
        unsafe {
            (*h).next = self.0;
            (*h).prev = std::ptr::null_mut();
            if let Some(n) = self.0.as_mut() {
                n.prev = h;
            }
        }
        self.0 = h;
    }

    /// # Safety
    /// `h` is on this list.
    unsafe fn unlink(&mut self, h: *mut Head) {
        // SAFETY: the caller's word, and every slab listed stands.
        unsafe {
            let (next, prev) = ((*h).next, (*h).prev);
            match prev.as_mut() {
                Some(p) => p.next = next,
                None => self.0 = next,
            }
            if let Some(n) = next.as_mut() {
                n.prev = prev;
            }
        }
    }

    /// A part of `size` bytes of `h`, a slab of `slab` bytes, which has one
    /// and is on this list unless it was its last.
    ///
    /// # Safety
    /// `h` is on this list, of parts of `size` bytes.
    unsafe fn part(&mut self, h: *mut Head, size: usize, slab: usize) -> *mut u8 {
        // SAFETY: a slab on the list has a part free, given back or never
        // given out, and nobody else has it.
        unsafe {
            let at = if (*h).free != 0 {
                let at = (*h).free;
                (*h).free = h.byte_add(at as usize).cast::<u32>().read();
                at
            } else {
                let at = (*h).fresh;
                (*h).fresh += size as u32;
                at
            };
            (*h).used += 1;
            if (*h).free == 0 && (*h).fresh as usize + size > slab {
                self.unlink(h);
            }
            h.byte_add(at as usize).cast()
        }
    }
}

impl Parts {
    pub(super) fn new(slab: usize) -> Parts {
        Parts {
            slab,
            open: Mutex::new(Open(std::ptr::null_mut())),
            slabs: AtomicUsize::new(0),
            out: AtomicUsize::new(0),
        }
    }

    fn lock(&self) -> impl std::ops::DerefMut<Target = Open> + '_ {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A part of `size` bytes of a slab that has one.
    pub(super) fn take(&self, size: usize) -> Option<*mut u8> {
        let mut open = self.lock();
        let h = open.0;
        // SAFETY: the first of the list, by its lock.
        let p = (!h.is_null()).then(|| unsafe { open.part(h, size, self.slab) })?;
        self.out.fetch_add(size, AtomicOrdering::Relaxed);
        Some(p)
    }

    /// `slab`, a block nobody else has, made one of this length's, and its
    /// first part.
    pub(super) fn take_of(&self, slab: NonNull<u8>, size: usize) -> *mut u8 {
        let h = slab.cast::<Head>().as_ptr();
        self.slabs.fetch_add(self.slab, AtomicOrdering::Relaxed);
        self.out.fetch_add(size, AtomicOrdering::Relaxed);
        // SAFETY: a whole block, the caller's alone until it is listed.
        unsafe {
            h.write(Head {
                next: std::ptr::null_mut(),
                prev: std::ptr::null_mut(),
                free: 0,
                fresh: PARTS_AT as u32,
                used: 0,
            });
            let mut open = self.lock();
            open.link(h);
            open.part(h, size, self.slab)
        }
    }

    /// Part `p` back from its buffer; its slab where that was the last of it
    /// out, which is a block nobody has.
    ///
    /// # Safety
    /// `p` is a part of `size` bytes of this length's that nobody has.
    pub(super) unsafe fn put(&self, p: *mut u8, size: usize) -> Option<NonNull<u8>> {
        let at = p as usize % self.slab;
        let mut open = self.lock();
        self.out.fetch_sub(size, AtomicOrdering::Relaxed);
        // SAFETY: a slab starts at a multiple of its length, with its head,
        // which the lock covers; the part is the caller's to give.
        unsafe {
            let h = p.byte_sub(at).cast::<Head>();
            let full = (*h).free == 0 && (*h).fresh as usize + size > self.slab;
            p.cast::<u32>().write((*h).free);
            (*h).free = at as u32;
            (*h).used -= 1;
            if (*h).used > 0 {
                if full {
                    open.link(h);
                }
                return None;
            }
            if !full {
                open.unlink(h);
            }
            self.slabs.fetch_sub(self.slab, AtomicOrdering::Relaxed);
            Some(NonNull::new_unchecked(h.cast()))
        }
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
    parts: [Parts; PARTS.len()],
    /// The class of each length's slabs (`slab_of`).
    slabs: [usize; PARTS.len()],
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
    /// The bytes that may have pages: those of the blocks out or `warm`, and
    /// of the buffers that are mappings of their own (`map`).
    paged: Line,
    /// The latter's alone.
    long: AtomicUsize,
    /// The bytes the allocator holds of the buffers no part or block here is
    /// of the length of.
    heap: Line,
    /// Whether the last reading of the memory left the store short for the
    /// idle blocks (`Shared::idle_for_room`): who takes a page of the
    /// kernel's then gives as much of them back itself (`make_room`).
    short: std::sync::atomic::AtomicBool,
    /// The bytes given back so that nobody has taken for yet.
    ahead: AtomicUsize,
}

/// A count several threads write, on a line of its own.
#[repr(align(128))]
struct Line(AtomicUsize);

impl FormPool {
    pub(super) fn new() -> Arc<FormPool> {
        let page = blocks::page_size();
        let slabs = PARTS.map(|size| slab_of(size, page));
        Arc::new(FormPool {
            classes: std::array::from_fn(|_| Class::new()),
            parts: slabs.map(|c| Parts::new(SIZES[c])),
            slabs,
            chunks: std::sync::Mutex::new(Vec::new()),
            cut: std::array::from_fn(|_| AtomicUsize::new(0)),
            page,
            forks: forked::forks_now(),
            given: AtomicU64::new(0),
            paged: Line(AtomicUsize::new(0)),
            long: AtomicUsize::new(0),
            heap: Line(AtomicUsize::new(0)),
            short: std::sync::atomic::AtomicBool::new(false),
            ahead: AtomicUsize::new(0),
        })
    }

    fn left_to_parent(&self) -> bool {
        self.forks != forked::forks_now()
    }

    /// `bytes` about to have pages, before anybody writes one.
    fn pages_come(&self, bytes: usize) {
        self.paged.0.fetch_add(bytes, AtomicOrdering::Relaxed);
        blocks::forms_paged(bytes as isize);
    }

    /// `bytes` whose pages the kernel has taken.
    fn pages_went(&self, bytes: usize) {
        self.paged.0.fetch_sub(bytes, AtomicOrdering::Relaxed);
        blocks::forms_paged(-(bytes as isize));
    }

    /// The class of a buffer of `bytes` here: none where a block of it is
    /// not whole pages of this machine's.
    #[inline]
    fn class(&self, bytes: usize) -> Option<usize> {
        class_of(bytes).filter(|&c| SIZES[c].is_multiple_of(self.page))
    }

    /// The length of part a buffer of `bytes` is of here: none where a slab
    /// is not whole pages of this machine's.
    #[inline]
    fn part(&self, bytes: usize) -> Option<usize> {
        let small = bytes <= PARTS[PARTS.len() - 1] && !self.leaves_some();
        small.then(|| PARTS.partition_point(|&s| s < bytes))
    }

    fn take_part(&self, k: usize) -> Option<NonNull<u8>> {
        if self.left_to_parent() {
            return None;
        }
        let p = match self.parts[k].take(PARTS[k]) {
            Some(p) => p,
            None => self.parts[k].take_of(self.take(self.slabs[k])?, PARTS[k]),
        };
        NonNull::new(p)
    }

    /// A part of length `k` back from its buffer.
    fn put_part(&self, k: usize, p: NonNull<u8>) {
        if self.left_to_parent() {
            return;
        }
        // As `put` does.
        // SAFETY: a whole part, whose buffer has done with it.
        #[cfg(debug_assertions)]
        unsafe {
            p.write_bytes(0xDD, PARTS[k])
        };
        // SAFETY: a part of this length's by its buffer's bytes.
        if let Some(slab) = unsafe { self.parts[k].put(p.as_ptr(), PARTS[k]) } {
            self.put(self.slabs[k], slab);
        }
    }

    /// A block of class `c`, or none where the kernel gives no mapping.
    fn take(&self, c: usize) -> Option<NonNull<u8>> {
        if self.left_to_parent() {
            return None;
        }
        let (p, paged) = match self.classes[c].take() {
            Some(p) => p,
            None => (self.cut(c)?, false),
        };
        if !paged {
            self.make_room(SIZES[c]);
            self.pages_come(SIZES[c]);
        }
        NonNull::new(p as *mut u8)
    }

    /// A mapping cut into class `c`'s blocks, the first of them the caller's.
    #[cold]
    #[inline(never)]
    fn cut(&self, c: usize) -> Option<usize> {
        let at = blocks::alloc_lent(CHUNK, false).ok()? as usize;
        self.chunks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(at);
        let size = SIZES[c];
        let chunk = at;
        // A slab is found from its parts by where it starts.
        let at = if SLABS.contains(&c) {
            at.next_multiple_of(size)
        } else {
            at
        };
        let n = (chunk + CHUNK - at) / size;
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

    /// A mapping of its own for a buffer longer than a block, or none where
    /// the kernel gives none. It is no block of the pool's, but the list it
    /// stands in while it is out is under a lock as they are, so a child
    /// forked since takes and gives none.
    fn map(&self, bytes: usize) -> Option<NonNull<u8>> {
        if self.left_to_parent() {
            return None;
        }
        let p = NonNull::new(blocks::alloc_lent(bytes, true).ok()?);
        self.make_room(bytes);
        self.long.fetch_add(bytes, AtomicOrdering::Relaxed);
        self.pages_come(bytes);
        p
    }

    /// A mapping of `map`'s back from its buffer.
    fn unmap(&self, p: NonNull<u8>, bytes: usize) {
        if self.left_to_parent() {
            return;
        }
        // SAFETY: mapped by `map` with this length, and its buffer has done
        // with it.
        unsafe { blocks::free_lent(p.as_ptr(), bytes) };
        self.long.fetch_sub(bytes, AtomicOrdering::Relaxed);
        self.pages_went(bytes);
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn long_bytes(&self) -> usize {
        self.long.load(AtomicOrdering::Relaxed)
    }

    /// The idle blocks' pages given back, those nobody has asked for since
    /// the look before the last, a part of them at one look. Answers the
    /// bytes given.
    pub(super) fn look(&self) -> usize {
        if self.left_to_parent() {
            return 0;
        }
        let of = |(k, &size): (&Class, &usize)| {
            let idle = k.idle(|due| (due / LOOK_PART).max(LOOK_LEAST / size));
            self.give(k, size, idle)
        };
        self.classes.iter().zip(&SIZES).map(of).sum()
    }

    /// Every idle block's pages given back.
    pub(super) fn release(&self) -> usize {
        self.release_most(self.idle_bytes(), || ())
    }

    /// The pages of `most` bytes of the idle blocks given back, and of no
    /// more than the last of them is over: the blocks longest idle first by
    /// the looks, and of one age the longest blocks, which are the fewest
    /// ranges. They go `GIVE_MOST` at a time, with `beside` called after
    /// each: a store's idle blocks take the kernel a tenth of a second and
    /// more, and the thread that gives them has other work that waits.
    pub(super) fn release_most(&self, most: usize, mut beside: impl FnMut()) -> usize {
        if self.left_to_parent() {
            return 0;
        }
        // What the kernel leaves is counted off as what it takes is, or the
        // blocks it leaves would be asked of it without an end.
        let (mut left, mut bytes) = (most, 0);
        for unasked in [Looks::Two, Looks::One, Looks::None] {
            for (k, &size) in self.classes.iter().zip(&SIZES).rev() {
                while left > 0 {
                    let n = left.div_ceil(size).min(GIVE_MOST / size);
                    let idle = k.oldest(unasked, n);
                    if idle.is_empty() {
                        break;
                    }
                    left = left.saturating_sub(idle.len() * size);
                    bytes += self.give(k, size, idle);
                    beside();
                }
            }
        }
        bytes
    }

    /// Whether the store is short for its idle blocks, by a reading.
    pub(super) fn set_short(&self, short: bool) {
        if self.short.load(AtomicOrdering::Relaxed) != short {
            self.short.store(short, AtomicOrdering::Relaxed);
        }
    }

    /// `bytes` about to be taken of the kernel by a store that is short: as
    /// many of the idle blocks' given back first, by who takes them, so that
    /// what the pool has does not grow with how late the trim thread comes.
    fn make_room(&self, bytes: usize) {
        if self.short.load(AtomicOrdering::Relaxed) {
            self.swap_room(bytes);
        }
    }

    #[cold]
    #[inline(never)]
    fn swap_room(&self, bytes: usize) {
        let taken = |a: usize| Some(a.saturating_sub(bytes));
        let relaxed = AtomicOrdering::Relaxed;
        let ahead = self.ahead.try_update(relaxed, relaxed, taken);
        let want = bytes.saturating_sub(ahead.unwrap_or(0));
        if want == 0 {
            return;
        }
        let (most, mut gave) = (want.max(SWAP_LEAST), 0);
        // The longest first: the fewest calls.
        for (k, &size) in self.classes.iter().zip(&SIZES).rev() {
            let n = (most - gave)
                .div_ceil(size)
                .min(k.warm.load(AtomicOrdering::Relaxed));
            if n > 0 {
                gave += self.give(k, size, k.oldest(Looks::None, n));
            }
            if gave >= most {
                break;
            }
        }
        self.ahead.fetch_add(gave.saturating_sub(want), relaxed);
    }

    /// The pages of `idle`, blocks of class `k` that `k` took off its stack,
    /// given back.
    fn give(&self, k: &Class, size: usize, idle: Vec<usize>) -> usize {
        // SAFETY: whole blocks of a mapping of this pool's, off the stacks:
        // nobody has them.
        let pages = |runs: &[(usize, usize)]| unsafe { blocks::give_runs(runs) };
        let bytes = k.give(size, idle, pages);
        self.pages_went(bytes);
        self.given.fetch_add(bytes as u64, AtomicOrdering::Relaxed);
        bytes
    }

    /// The idle blocks' bytes whose pages are resident.
    pub(super) fn idle_bytes(&self) -> usize {
        let of = |(k, size): (&Class, &usize)| k.warm.load(AtomicOrdering::Relaxed) * size;
        self.classes.iter().zip(&SIZES).map(of).sum()
    }

    /// The bytes of the slabs that no part out of them holds.
    pub(super) fn slack_bytes(&self) -> usize {
        let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
        let of = |k: &Parts| ld(&k.slabs).saturating_sub(ld(&k.out));
        self.parts.iter().map(of).sum()
    }

    /// The bytes of the pool's buffers and blocks that may be resident: a
    /// count, and no walk of them. A page nobody has written of a block out
    /// is in it, and pages about to go or to come are, so it is over what the
    /// kernel has and never under it.
    pub(super) fn paged_bytes(&self) -> usize {
        self.paged.0.load(AtomicOrdering::Relaxed)
    }

    /// Those of its blocks that the kernel says are.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn resident_bytes(&self) -> usize {
        let chunks = self.chunks.lock().unwrap();
        let of = |&p: &usize| blocks::resident_of(p as *mut u8, CHUNK);
        chunks.iter().map(of).sum()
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

    /// Whether some of the buffers are the allocator's for their length: on a
    /// machine whose page a slab is no multiple of.
    pub(super) fn leaves_some(&self) -> bool {
        !SLAB_BYTES.is_multiple_of(self.page)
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
            unsafe { blocks::free_lent(at as *mut u8, CHUNK) };
        }
        blocks::forms_paged(-(self.paged_bytes() as isize));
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
    Part(usize),
    Pool(usize),
    Map,
}

impl<T: Copy> FormBuf<T> {
    const SIZE: usize = {
        let size = std::mem::size_of::<T>();
        // A part of `PARTS`' second starts at a multiple of sixteen.
        assert!(size > 0 && std::mem::align_of::<T>() <= 16);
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
            None => pool.part(bytes).map_or(Whose::Heap, Whose::Part),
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
            Whose::Part(k) => {
                let pool = to.pool.as_ref().expect("a part is a pool's");
                pool.take_part(k).map(|p| (p, PARTS[k]))
            }
            Whose::Pool(c) => {
                let pool = to.pool.as_ref().expect("a class is a pool's");
                pool.take(c).map(|p| (p, SIZES[c]))
            }
            Whose::Map => {
                let pool = to.pool.as_ref().expect("a mapping is a pool's");
                pool.map(want).map(|p| (p, want))
            }
        };
        let (p, bytes) = got.unwrap_or_else(|| {
            // No part or block here is of its length, or the kernel gave none: the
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
            Whose::Part(k) => PARTS[k],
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
            (Whose::Part(k), Some(pool)) => pool.put_part(k, p),
            (Whose::Pool(c), Some(pool)) => pool.put(c, p),
            (Whose::Map, Some(pool)) => pool.unmap(p, bytes),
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
        let of = FormPool::new();
        let pool: Pool = Some(of.clone());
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
        drop(pool);
        let pool = of;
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

    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    fn blocks(pool: &Pool, n: usize, size: usize) -> Vec<FormBuf<u8>> {
        let mut out: Vec<_> = (0..n).map(|_| FormBuf::with_capacity(size, pool)).collect();
        for b in &mut out {
            let zeros = vec![1; size];
            b.extend_from_slice(&zeros);
        }
        out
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
        // All but what is used, a half and then the least a look gives.
        let least = LOOK_LEAST / SIZE;
        let mut due = n - 10;
        assert!(due / LOOK_PART > least && due - due / LOOK_PART > least);
        for _ in 0..3 {
            busy();
            let gives = (due / LOOK_PART).max(least).min(due);
            assert_eq!(p.look(), gives * SIZE, "of {due}");
            due -= gives;
        }
        assert_eq!(due, 0);
        busy();
        assert_eq!(p.look(), 0);
        assert_eq!(p.idle_bytes(), 10 * SIZE);
        assert_eq!(
            (p.resident_bytes(), p.paged_bytes()),
            (20 * SIZE, 20 * SIZE)
        );
        assert_eq!(p.release(), 10 * SIZE);
        assert_eq!((p.idle_bytes(), p.resident_bytes()), (0, 10 * SIZE));
        assert_eq!(p.paged_bytes(), 10 * SIZE);
        assert_eq!(p.given(), (n * SIZE) as u64);
        assert!(kept.iter().all(|b| b.iter().all(|&x| x == 1)));
        // They are blocks again, and no mapping is made for as many.
        let mapped = p.bytes().mapped;
        drop(blocks(&pool, n, SIZE));
        assert_eq!(p.bytes().mapped, mapped);
        // The allocator's part, while it stands.
        let mut small = FormBuf::<u32>::with_capacity(8, &pool);
        assert_eq!(p.heap_bytes(), 0, "a part");
        small.reserve_exact(4 << 10);
        assert_eq!((p.heap_bytes(), p.slack_bytes()), (0, 0));
    }

    /// What the pool counts as having pages is never under what the kernel
    /// has of it, through buffers of every length made, written or not, and
    /// dropped in any order, with looks among them; and it is what lies idle
    /// once they are gone, and nothing once that is given back.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn the_count_of_what_has_pages_is_never_under_the_kernels() {
        let pool = Some(FormPool::new());
        let p = pool.as_deref().unwrap();
        if !SIZES[0].is_multiple_of(p.page) {
            return;
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let mut all: Vec<FormBuf<u8>> = Vec::new();
        let (mut gave, mut long) = (0, 0);
        for i in 0..3000 {
            let n = next(&mut seed);
            let size = match n % 8 {
                0 => (257 << 10) + n / 8 % (512 << 10),
                1..=3 => 1 + n / 8 % (6 << 10),
                _ => (6 << 10) + n / 8 % (250 << 10),
            };
            let mut b = FormBuf::with_capacity(size, &pool);
            if !(n / 64).is_multiple_of(4) {
                b.extend_from_slice(&vec![1; size]);
            }
            all.push(b);
            while all.len() > 200 + 150 * (i / 500 % 2) {
                all.swap_remove(next(&mut seed) % all.len());
            }
            match i % 100 {
                20 | 50 => gave += p.look(),
                80 => gave += p.release(),
                99 => {
                    let own = |b: &&FormBuf<u8>| b.capacity() > SIZES[SIZES.len() - 1];
                    let of =
                        |b: &FormBuf<u8>| blocks::resident_of(b.as_ptr() as *mut u8, b.capacity());
                    let has: usize = all.iter().filter(own).map(of).sum();
                    long += has;
                    let has = has + p.resident_bytes();
                    assert!(p.paged_bytes() >= has, "{} of {has}", p.paged_bytes());
                }
                _ => {}
            }
        }
        assert!(
            gave > 0 && long > 0,
            "premise: {gave} given, {long} by themselves"
        );
        drop(all);
        assert_eq!(p.paged_bytes(), p.idle_bytes());
        p.release();
        assert_eq!((p.paged_bytes(), p.resident_bytes()), (0, 0));
    }

    /// A release of so many bytes takes the blocks longest idle, by the looks,
    /// and of one age the longest blocks; those it leaves keep the age they
    /// have, so that the look after takes them as if there had been none.
    #[test]
    fn a_release_of_some_takes_the_longest_idle_first() {
        let pool = Some(FormPool::new());
        let p = pool.as_deref().unwrap();
        const KB: usize = 1 << 10;
        let (old, mid, new) = (16 * KB, 32 * KB, 64 * KB);
        if !old.is_multiple_of(p.page) {
            return;
        }
        let idle = |size| {
            p.classes[class_of(size).unwrap()]
                .warm
                .load(AtomicOrdering::Relaxed)
        };
        let has = || [idle(old), idle(mid), idle(new), idle(2 * new)];
        // Four blocks of each, left alone over two looks, one and none.
        let (a, b, c, d) = (
            blocks(&pool, 4, old),
            blocks(&pool, 4, mid),
            blocks(&pool, 4, new),
            blocks(&pool, 4, 2 * new),
        );
        drop(a);
        assert_eq!(p.look(), 0);
        drop(b);
        assert_eq!(p.look(), 0);
        drop((c, d));
        assert_eq!(has(), [4; 4], "premise");
        let mut beside = 0;
        assert_eq!(p.release_most(0, || beside += 1), 0);
        assert_eq!(p.release_most(2 * old, || beside += 1), 2 * old);
        assert_eq!((has(), beside), ([2, 4, 4, 4], 1), "the oldest");
        // A byte past a block is the next one's whole.
        assert_eq!(p.release_most(2 * old + 1, || ()), 2 * old + mid);
        assert_eq!(has(), [0, 3, 4, 4], "then those of one look");
        assert_eq!(p.release_most(3 * mid + 2 * new, || ()), 3 * mid + 2 * new);
        assert_eq!(has(), [0, 0, 4, 3], "the longest of an age first");
        assert_eq!((p.look(), p.release_most(new, || ())), (0, 2 * new));
        assert_eq!(p.look(), 0, "one look old");
        assert_eq!(p.look(), 4 * new + 2 * 2 * new, "their age is their own");
        assert_eq!(has(), [0; 4]);
    }

    /// Idle blocks with others in use between them go back in one call, each a
    /// range of it, and none by a call of its own.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn a_release_names_every_idle_block_in_one_call() {
        let pool = Some(FormPool::new());
        let p = pool.as_deref().unwrap();
        if !SIZES[0].is_multiple_of(p.page) || !blocks::many_go_at_once() {
            return;
        }
        const SIZE: usize = 64 << 10;
        let mut all = blocks(&pool, CHUNK / SIZE, SIZE);
        all.sort_by_key(|b| b.as_ptr() as usize);
        let mut i = 0;
        all.retain(|_| {
            i += 1;
            i % 2 == 0
        });
        let before = blocks::GIVEN_ALONE.get();
        assert_eq!(p.release(), CHUNK / 2, "premise: every other block");
        assert_eq!(blocks::GIVEN_ALONE.get(), before, "a call a block");
        assert_eq!(p.resident_bytes(), CHUNK / 2);
    }

    /// Pages the kernel will not take back stay the block's, counted and idle,
    /// until a look at which it does.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn blocks_whose_pages_the_kernel_leaves_are_idle_with_them() {
        let pool = Some(FormPool::new());
        let p = pool.as_deref().unwrap();
        if !SIZES[0].is_multiple_of(p.page) {
            return;
        }
        const SIZE: usize = 64 << 10;
        drop(blocks(&pool, CHUNK / SIZE, SIZE));
        let locked = p.chunks.lock().unwrap()[0] as *const libc::c_void;
        // SAFETY: a mapping of the pool's, all of it written.
        if unsafe { libc::mlock(locked, CHUNK) } != 0 {
            eprintln!("skipped: no leave to lock a mapping");
            return;
        }
        for _ in 0..2 {
            p.release();
            assert_eq!((p.given(), p.idle_bytes()), (0, CHUNK));
            assert_eq!((p.paged_bytes(), p.resident_bytes()), (CHUNK, CHUNK));
        }
        let again = blocks(&pool, CHUNK / SIZE, SIZE);
        assert_eq!(p.paged_bytes(), CHUNK, "the ones with pages first");
        drop(again);
        // SAFETY: as above.
        assert_eq!(unsafe { libc::munlock(locked, CHUNK) }, 0);
        assert_eq!(p.release(), CHUNK);
        assert_eq!((p.paged_bytes(), p.resident_bytes()), (0, 0));
    }

    /// Where a slab would be less than a page a small buffer is the
    /// allocator's, and counted.
    #[test]
    fn a_page_past_a_slab_leaves_small_buffers_the_allocators() {
        let mut p = FormPool::new();
        Arc::get_mut(&mut p).unwrap().page = 64 << 10;
        let pool = Some(p.clone());
        let mut small = FormBuf::<u32>::with_capacity(8, &pool);
        assert_eq!(p.heap_bytes(), 32);
        small.reserve_exact(100);
        assert_eq!(p.heap_bytes(), 400);
        small.reserve_exact(16 << 10);
        assert_eq!(p.heap_bytes(), 0, "grown to a block");
    }

    /// Parts of every length given out in turns with others and back in any
    /// order lie apart and inside their slabs, a slab half given back is the
    /// next to give, and one all of whose parts are back is a block again,
    /// with nothing of it kept.
    #[test]
    fn a_slab_whose_parts_are_back_is_a_block_again() {
        let pool = Some(FormPool::new());
        let p = pool.as_deref().unwrap();
        if !SLAB_BYTES.is_multiple_of(p.page) {
            return;
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let slabs = || {
            p.parts
                .iter()
                .map(|k| k.slabs.load(AtomicOrdering::Relaxed))
        };
        let mut most = 0;
        for _ in 0..3 {
            let mut all = Vec::new();
            for i in 0..6000 {
                let size = PARTS[next(&mut seed) % PARTS.len()];
                let mut b = FormBuf::<u8>::with_capacity(size - next(&mut seed) % 16, &pool);
                assert_eq!(b.capacity(), size);
                b.extend_from_slice(&vec![i as u8; size]);
                all.push((b, i as u8));
                if i % 3 == 0 {
                    let at = next(&mut seed) % all.len();
                    all.swap_remove(at);
                }
            }
            let mut at: Vec<_> = all
                .iter()
                .map(|(b, _)| (b.as_ptr() as usize, b.len()))
                .collect();
            for &(at, n) in &at {
                let slab = SIZES[p.slabs[p.part(n).unwrap()]];
                assert!(at % slab >= PARTS_AT && at % slab + n <= slab, "{n} bytes");
            }
            at.sort_unstable();
            assert!(at.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0));
            assert!(all.iter().all(|(b, i)| b.iter().all(|x| x == i)));
            let held: usize = at.iter().map(|&(_, n)| n).sum();
            let stand: usize = slabs().sum();
            assert_eq!(p.slack_bytes(), stand - held);
            // A third of each length came back and was given out again.
            assert!(stand < held + held / 4, "{stand} bytes of slabs for {held}");
            while !all.is_empty() {
                let at = next(&mut seed) % all.len();
                all.swap_remove(at);
            }
            assert!(slabs().all(|n| n == 0) && p.slack_bytes() == 0);
            // The blocks' own class alone was cut from: each block a slab was
            // of is idle again, and the next round maps no more for as many.
            assert!(p.idle_bytes() >= stand, "the slabs, blocks again");
            most = most.max(stand);
            assert!(p.idle_bytes() <= 2 * most, "{} idle", p.idle_bytes());
            let mapped = p.bytes().mapped;
            assert!(mapped <= 2 * most, "{mapped} bytes mapped for {most}");
        }
        assert_eq!(p.heap_bytes(), 0);
    }

    /// A child forked with the pool takes nothing of it and gives nothing
    /// back, whoever holds its locks.
    #[test]
    fn a_child_touches_no_lock_of_the_pools() {
        let mut p = FormPool::new();
        Arc::get_mut(&mut p).unwrap().forks = forked::forks_now().wrapping_add(1);
        let holds: Vec<_> = p.classes.iter().map(|k| k.free.lock().unwrap()).collect();
        let small: Vec<_> = p.parts.iter().map(|k| k.lock()).collect();
        let pool = Some(p.clone());
        let mut b = FormBuf::<u8>::with_capacity(SIZES[3], &pool);
        assert!(b.pool.is_none(), "the allocator's");
        assert!(FormBuf::<u8>::with_capacity(PARTS[0], &pool).pool.is_none());
        assert!(FormBuf::<u8>::with_capacity(1 << 20, &pool).pool.is_none());
        b.extend_from_slice(&[7; 1 << 20]);
        assert!(b.iter().all(|&x| x == 7));
        assert_eq!((p.look(), p.release()), (0, 0));
        // One the parent's had: left as it is.
        let c = p.class(SIZES[0]).unwrap_or(0);
        let block = NonNull::from(Box::leak(Box::new([0u8; 64])));
        p.put(c, block.cast());
        p.put_part(0, block.cast());
        drop((holds, small));
        assert_eq!((p.idle_bytes(), p.paged_bytes()), (0, 0));
    }
}
