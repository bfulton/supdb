//! Where the forms' buffers live (`FormVec`): the store's own mapped
//! memory, in page runs and slabs, and given back to the system by the
//! store itself.
//!
//! From the global allocator a freed form went back to the arena its
//! thread took it from. An arena gives memory to the system from its top
//! alone, so the forms a burst's patches built on the upkeep thread and
//! the scans after it shed stayed as small free chunks in an arena nothing
//! allocated from any more, resident beside a cache that had shrunk; the
//! store trimmed the host's heap (`malloc_trim`) to get them back, every
//! arena's pages under that arena's lock.
//!
//! Here the heap maps chunks of `CHUNK` bytes (`blocks::map_aligned`) and
//! hands out runs of `GRANULE`-byte granules from them (`Runs`): a buffer
//! of more than `SLAB_MAX` bytes is a run of its own, rounded up by less
//! than a granule, and the smaller ones are slots of a slab, a run cut
//! into slots of one size class (`Class`). Runs of whole pages left the
//! sparse forms' buffers of two to eight kilobytes rounded up by 46% where
//! glibc packs them to sixteen bytes. A run freed
//! joins the free runs beside it, so any later buffer of any size takes
//! its pages: a form that grows leaves its old pages to the next build
//! whatever size that build asks, where classes that each kept their own
//! pages stranded them (the upkeep thread faulted forty to eighty
//! thousand pages more than glibc's arenas over the lag sweep's full
//! rewrite, with a hundred megabytes free in classes nobody allocated
//! from).
//!
//! How free memory goes back:
//! - a run freed is dirty: resident, kept for the next runs, which take
//!   the best-fitting free run holding a dirty granule before a clean
//!   one, so pages already faulted in are taken again before fresh ones;
//! - a slab whose slots have all gone is a run freed, one empty slab of
//!   each class kept for the next slot;
//! - `purge` gives back every whole page inside a free run
//!   (`MADV_DONTNEED`, in runs of adjacent pages) under the runs' lock,
//!   and unmaps every chunk with no granule handed out but one; a page a
//!   free run shares with a run handed out stays, its free granules dirty,
//!   as glibc's trim leaves a free chunk's edges; the store asks it when its forms have freed a
//!   stride and the dirty pages are a stride (`Options::forms_trim_bytes`),
//!   on the trim thread. The heap is the process's: a purge one store's
//!   stride asks for gives back every store's dirty pages.
//!
//! What stays resident beyond the bytes in use is then the dirty pages,
//! under a stride between purges, the free slots of slabs with a live slot
//! (`Census::slack`), the pages free runs share with runs handed out, and
//! each chunk's first granules, its bookkeeping: all counted. A buffer of more than `MAX_RUN` bytes is a mapping of its own,
//! unmapped at its free.

use super::blocks;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// A chunk's bytes, and its alignment: a run finds its chunk's
/// bookkeeping by its address.
const CHUNK: usize = 1 << 20;

/// A run's unit, and every run's alignment.
const GRANULE: usize = 256;

/// The granules of a chunk.
const GRANULES: usize = CHUNK / GRANULE;

/// The largest slot of a slab; a buffer above it is a run of its own.
pub(crate) const SLAB_MAX: usize = 224;

/// The largest run carved from a chunk; a buffer above it is a mapping
/// of its own.
pub(crate) const MAX_RUN: usize = 512 << 10;

/// The slab classes: 16 to 64 bytes by 16, then four to each doubling up
/// to `SLAB_MAX`, so a slot is at most a quarter larger than its buffer.
const CLASSES: usize = 4 + 4 + 3;

/// The class of a buffer of `n` bytes, `0 < n <= SLAB_MAX`.
#[inline]
fn class_of(n: usize) -> usize {
    debug_assert!(n > 0 && n <= SLAB_MAX);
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

/// The granules of a slab, a page's worth at the smallest page.
const SLAB_GRANULES: usize = 16;

/// A chunk's bookkeeping, in its first granules (`META`), which no run
/// takes.
#[repr(C)]
struct Meta {
    /// Each granule of a slab: one more than its class and place
    /// (`slab_tag`), read by a free without the runs' lock; zero for every
    /// other granule.
    tag: [AtomicU32; GRANULES],
    /// At a free run's first granule, its length in granules; zero
    /// elsewhere.
    free_len: [u16; GRANULES],
    /// At a free run's last granule, one more than its first granule's
    /// index; zero elsewhere.
    free_head: [u16; GRANULES],
    /// The free granules possibly resident, a bit each.
    dirty: [u64; GRANULES / 64],
    /// At the first granule of a free run of at most `BINNED` granules,
    /// the next and the previous run of its bin (`Runs::bins`), by id
    /// (`Runs::id`), `NIL` at a list's end.
    next: [u32; GRANULES],
    prev: [u32; GRANULES],
    /// The chunk's place among the heap's (`Runs::slots`), a run id's
    /// high bits.
    slot: u32,
    /// The chunk's free granules.
    free_granules: u32,
}

/// The longest free run kept in an exact-length bin; a longer one is kept
/// in an ordered set (`Runs::dirty`, `Runs::clean`).
const BINNED: usize = 64;

/// No run: a bin's end.
const NIL: u32 = u32::MAX;

/// The bits of a run id that name its first granule.
const ID_GRANULE_BITS: u32 = GRANULES.trailing_zeros();

/// The granules the bookkeeping takes at each chunk's start.
const META: usize = std::mem::size_of::<Meta>().div_ceil(GRANULE);

/// A free run, ordered by length, then chunk, then first granule: the
/// first of a set at or past `(n, 0, 0)` is the best fit for `n`
/// granules, the lowest address among the runs of that length.
type Run = (u32, usize, u32);

/// The free runs of every chunk and their counts.
///
/// A free run of at most `BINNED` granules is in the bin of its length,
/// one list of the runs holding a dirty granule and one of the clean ones,
/// linked through the chunks' bookkeeping (`Meta::next`, `Meta::prev`),
/// the run freed last at a list's head; a take of `n` granules finds the
/// shortest non-empty bin at or past `n` by a word's bits, and a free or a
/// join links and unlinks a run in a few stores. A longer run is in an
/// ordered set of its own kind, best fit first. A take of `n` tries the
/// dirty bins, then the dirty set, then the clean bins and the clean set:
/// the shortest free run holding a dirty granule before any clean one,
/// and of the runs of one length in a bin, the one freed last.
pub(crate) struct Runs {
    /// Free runs longer than `BINNED` holding a dirty granule, and the
    /// others.
    dirty: BTreeSet<Run>,
    clean: BTreeSet<Run>,
    /// The bins' heads, dirty (`[0]`) and clean (`[1]`), by length (the
    /// index one less), and the non-empty bins of each, a bit a length.
    bins: [[u32; BINNED]; 2],
    binned: [u64; 2],
    /// Each chunk's start by its slot (`Meta::slot`), zero for a slot no
    /// chunk holds, and the slots free.
    slots: Vec<usize>,
    free_slots: Vec<u32>,
    /// The chunks mapped, by their start.
    chunks: Vec<usize>,
    /// Dirty granules, and granules handed out (slabs' and buffers').
    dirty_granules: usize,
    used_granules: usize,
}

static RUNS: Mutex<Runs> = Mutex::new(Runs::new());

fn runs() -> std::sync::MutexGuard<'static, Runs> {
    RUNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Process-wide counts of what changes rarely.
static LARGE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PURGES: AtomicU64 = AtomicU64::new(0);
static PURGED_BYTES: AtomicU64 = AtomicU64::new(0);
static CHUNKS_MAPPED: AtomicU64 = AtomicU64::new(0);
static CHUNKS_UNMAPPED: AtomicU64 = AtomicU64::new(0);

/// The bookkeeping of the chunk at `base`.
///
/// # Safety
/// `base` is a chunk `Runs` mapped and has not unmapped.
#[inline]
unsafe fn meta<'a>(base: usize) -> &'a mut Meta {
    // SAFETY: the caller's: the chunk's first page, mapped with it, zero
    // at the map, and reached mutably only under the runs' lock, but for
    // `tag`, whose words are atomic.
    unsafe { &mut *(base as *mut Meta) }
}

/// The bits `lo..hi` of a bitmap, word by word: each word's mask of the
/// range, and the word's index.
#[inline]
fn masks(lo: usize, hi: usize) -> impl Iterator<Item = (usize, u64)> {
    (lo / 64..hi.div_ceil(64)).map(move |w| {
        let a = lo.max(w * 64) - w * 64;
        let b = hi.min(w * 64 + 64) - w * 64;
        let m = if b - a == 64 {
            u64::MAX
        } else {
            ((1u64 << (b - a)) - 1) << a
        };
        (w, m)
    })
}

/// How many of the bits `lo..hi` are set.
#[inline]
fn count_range(words: &[u64], lo: usize, hi: usize) -> usize {
    masks(lo, hi)
        .map(|(w, m)| (words[w] & m).count_ones() as usize)
        .sum()
}

/// The bits `lo..hi` cleared; how many were set.
#[inline]
fn clear_range(words: &mut [u64], lo: usize, hi: usize) -> usize {
    let mut n = 0;
    for (w, m) in masks(lo, hi) {
        n += (words[w] & m).count_ones() as usize;
        words[w] &= !m;
    }
    n
}

/// The bits `lo..hi` set; how many were set before.
#[inline]
fn set_range(words: &mut [u64], lo: usize, hi: usize) -> usize {
    let mut n = 0;
    for (w, m) in masks(lo, hi) {
        n += (words[w] & m).count_ones() as usize;
        words[w] |= m;
    }
    n
}

#[cfg(test)]
#[inline]
fn bit(words: &[u64], k: usize) -> bool {
    words[k / 64] & (1 << (k % 64)) != 0
}

impl Runs {
    pub(crate) const fn new() -> Runs {
        Runs {
            dirty: BTreeSet::new(),
            clean: BTreeSet::new(),
            bins: [[NIL; BINNED]; 2],
            binned: [0; 2],
            slots: Vec::new(),
            free_slots: Vec::new(),
            chunks: Vec::new(),
            dirty_granules: 0,
            used_granules: 0,
        }
    }

    /// The id of the run whose first granule is `start` of the chunk at
    /// `base`.
    #[inline]
    fn id(base: usize, start: usize) -> u32 {
        // SAFETY: a chunk this heap mapped.
        let slot = unsafe { meta(base) }.slot;
        slot << ID_GRANULE_BITS | start as u32
    }

    /// The chunk and first granule of the run with id `id`.
    #[inline]
    fn at(&self, id: u32) -> (usize, usize) {
        (
            self.slots[(id >> ID_GRANULE_BITS) as usize],
            (id & ((1 << ID_GRANULE_BITS) - 1)) as usize,
        )
    }

    /// The free run `(len, base, start)` put at the head of its bin, of
    /// the dirty runs' (`kind` 0) or the clean ones' (1).
    fn link(&mut self, kind: usize, base: usize, start: usize, len: usize) {
        debug_assert!(len <= BINNED);
        let id = Runs::id(base, start);
        let head = self.bins[kind][len - 1];
        // SAFETY: a chunk this heap mapped.
        let m = unsafe { meta(base) };
        m.next[start] = head;
        m.prev[start] = NIL;
        if head != NIL {
            let (hb, hs) = self.at(head);
            // SAFETY: the head's chunk, mapped.
            unsafe { meta(hb) }.prev[hs] = id;
        }
        self.bins[kind][len - 1] = id;
        self.binned[kind] |= 1 << (len - 1);
    }

    /// The free run `(len, base, start)` taken out of its bin.
    fn unlink(&mut self, kind: usize, base: usize, start: usize, len: usize) {
        debug_assert!(len <= BINNED);
        // SAFETY: a chunk this heap mapped.
        let m = unsafe { meta(base) };
        let (next, prev) = (m.next[start], m.prev[start]);
        m.next[start] = NIL;
        m.prev[start] = NIL;
        if prev == NIL {
            debug_assert_eq!(
                self.bins[kind][len - 1],
                Runs::id(base, start),
                "a run with no previous one heads its bin"
            );
            self.bins[kind][len - 1] = next;
            if next == NIL {
                self.binned[kind] &= !(1 << (len - 1));
            }
        } else {
            let (pb, ps) = self.at(prev);
            // SAFETY: the previous run's chunk, mapped.
            unsafe { meta(pb) }.next[ps] = next;
        }
        if next != NIL {
            let (nb, ns) = self.at(next);
            // SAFETY: the next run's chunk, mapped.
            unsafe { meta(nb) }.prev[ns] = prev;
        }
    }

    /// The free run `(len, base, start)` recorded: its tags written and,
    /// by whether it holds a dirty granule, its bin's list or its set.
    fn put(&mut self, base: usize, start: usize, len: usize) {
        // SAFETY: a chunk this heap mapped.
        let m = unsafe { meta(base) };
        m.free_len[start] = len as u16;
        m.free_head[start + len - 1] = start as u16 + 1;
        let kind = usize::from(count_range(&m.dirty, start, start + len) == 0);
        self.file(kind, base, start, len);
    }

    /// The free run, its tags written, into its list or set of `kind`.
    fn file(&mut self, kind: usize, base: usize, start: usize, len: usize) {
        if len <= BINNED {
            self.link(kind, base, start, len);
        } else {
            let run = (len as u32, base, start as u32);
            if kind == 0 {
                self.dirty.insert(run);
            } else {
                self.clean.insert(run);
            }
        }
    }

    /// The free run out of its list or set of `kind`, its tags kept.
    fn unfile(&mut self, kind: usize, base: usize, start: usize, len: usize) {
        if len <= BINNED {
            self.unlink(kind, base, start, len);
        } else {
            let run = (len as u32, base, start as u32);
            let was = if kind == 0 {
                self.dirty.remove(&run)
            } else {
                self.clean.remove(&run)
            };
            debug_assert!(was, "a free run is in the set its dirt names");
        }
    }

    /// The free run `(len, base, start)` taken out of its list or set and
    /// its tags. Its granules' dirt is as it was at its `put`: nothing
    /// changes a free run's but the purge, which refiles what it cleans.
    fn unput(&mut self, base: usize, start: usize, len: usize) {
        // SAFETY: a chunk this heap mapped.
        let m = unsafe { meta(base) };
        let kind = usize::from(count_range(&m.dirty, start, start + len) == 0);
        self.unfile(kind, base, start, len);
        // SAFETY: as above.
        let m = unsafe { meta(base) };
        m.free_len[start] = 0;
        m.free_head[start + len - 1] = 0;
    }

    /// A chunk mapped, its granules past the bookkeeping one clean free
    /// run.
    #[cold]
    #[inline(never)]
    fn map_chunk(&mut self) {
        let base = blocks::map_aligned(CHUNK, CHUNK) as usize;
        CHUNKS_MAPPED.fetch_add(1, Ordering::Relaxed);
        let slot = match self.free_slots.pop() {
            Some(s) => {
                self.slots[s as usize] = base;
                s
            }
            None => {
                self.slots.push(base);
                (self.slots.len() - 1) as u32
            }
        };
        assert!(
            (slot as u64) < 1u64 << (32 - ID_GRANULE_BITS),
            "form heap: more chunks than a run's id names"
        );
        // SAFETY: the chunk just mapped, zero, nobody's yet.
        let m = unsafe { meta(base) };
        m.free_granules = (GRANULES - META) as u32;
        m.slot = slot;
        self.chunks.push(base);
        self.put(base, META, GRANULES - META);
    }

    /// The free run of `kind` a take of `n` granules takes: the head of the
    /// shortest non-empty bin at or past `n`, else the best fit of the
    /// set. Its chunk, first granule and length.
    #[inline]
    fn fit(&self, kind: usize, n: usize) -> Option<(usize, usize, usize)> {
        if n <= BINNED {
            let open = self.binned[kind] >> (n - 1);
            if open != 0 {
                let len = n + open.trailing_zeros() as usize;
                let (base, start) = self.at(self.bins[kind][len - 1]);
                return Some((base, start, len));
            }
        }
        let set = if kind == 0 { &self.dirty } else { &self.clean };
        set.range((n as u32, 0, 0)..)
            .next()
            .map(|&(len, base, start)| (base, start as usize, len as usize))
    }

    /// A run of `n` granules, `0 < n <= GRANULES - META`: of the free runs
    /// at least that long, the shortest holding a dirty granule, else the
    /// shortest clean one, else a chunk mapped for it; the rest of the run
    /// it is cut from stays free. Its address.
    pub(crate) fn take(&mut self, n: usize) -> usize {
        debug_assert!(n > 0 && n <= GRANULES - META);
        let (base, start, len) = match self.fit(0, n).or_else(|| self.fit(1, n)) {
            Some(r) => r,
            None => {
                self.map_chunk();
                return self.take(n);
            }
        };
        self.unput(base, start, len);
        if len > n {
            self.put(base, start + n, len - n);
        }
        // SAFETY: a chunk this heap mapped.
        let m = unsafe { meta(base) };
        let cleaned = clear_range(&mut m.dirty, start, start + n);
        m.free_granules -= n as u32;
        self.dirty_granules -= cleaned;
        self.used_granules += n;
        base + start * GRANULE
    }

    /// The run of `n` granules at `p`, from `take`, freed: dirty, and
    /// joined with the free runs on either side of it.
    pub(crate) fn give(&mut self, p: usize, n: usize) {
        let base = p & !(CHUNK - 1);
        let mut start = (p - base) / GRANULE;
        let mut len = n;
        // SAFETY: a chunk this heap mapped, the run's.
        let m = unsafe { meta(base) };
        debug_assert!(start >= META && start + n <= GRANULES);
        let was = set_range(&mut m.dirty, start, start + n);
        debug_assert_eq!(was, 0, "a free granule freed again");
        m.free_granules += n as u32;
        let (prev_head, next_len) = (
            if start > META {
                m.free_head[start - 1]
            } else {
                0
            },
            if start + n < GRANULES {
                m.free_len[start + n]
            } else {
                0
            },
        );
        self.dirty_granules += n;
        self.used_granules -= n;
        if prev_head != 0 {
            let ps = prev_head as usize - 1;
            // SAFETY: as above.
            let pl = unsafe { meta(base) }.free_len[ps] as usize;
            self.unput(base, ps, pl);
            start = ps;
            len += pl;
        }
        if next_len != 0 {
            self.unput(base, start + len, next_len as usize);
            len += next_len as usize;
        }
        self.put(base, start, len);
    }

    /// The run of `n` granules at `p` made `more` granules longer where it
    /// stands, from the free run that begins where it ends, if that is
    /// long enough; whether it was. The granules taken leave the dirty
    /// count as a take's do.
    pub(crate) fn extend(&mut self, p: usize, n: usize, more: usize) -> bool {
        let base = p & !(CHUNK - 1);
        let next = (p - base) / GRANULE + n;
        if next >= GRANULES {
            return false;
        }
        // SAFETY: a chunk this heap mapped, the run's.
        let len = unsafe { meta(base) }.free_len[next] as usize;
        if len < more {
            return false;
        }
        self.unput(base, next, len);
        if len > more {
            self.put(base, next + more, len - more);
        }
        // SAFETY: as above.
        let m = unsafe { meta(base) };
        let cleaned = clear_range(&mut m.dirty, next, next + more);
        m.free_granules -= more as u32;
        self.dirty_granules -= cleaned;
        self.used_granules += more;
        true
    }

    /// The whole pages inside each free run holding a dirty granule given
    /// back (`MADV_DONTNEED`), in runs of adjacent pages, their granules
    /// clean after; a page the run shares with a run handed out, or with
    /// the bookkeeping, keeps its dirty granules, resident. Then every
    /// chunk with no granule handed out unmapped, but the last where
    /// `keep_one`. The granules given, the unmapped chunks' included.
    pub(crate) fn purge(&mut self, keep_one: bool) -> usize {
        let page = blocks::page_size();
        let per = page / GRANULE;
        let mut given = 0;
        // The dirty runs in the order the purge takes them: the bins by
        // length, each from its head, then the set, best fit first.
        let mut dirty: Vec<Run> = Vec::new();
        for len in 1..=BINNED {
            let mut id = self.bins[0][len - 1];
            while id != NIL {
                let (base, start) = self.at(id);
                dirty.push((len as u32, base, start as u32));
                // SAFETY: a chunk this heap mapped.
                id = unsafe { meta(base) }.next[start];
            }
        }
        dirty.extend(self.dirty.iter().copied());
        for (len, base, start) in dirty {
            let (len, start) = (len as usize, start as usize);
            // The pages wholly inside the run.
            let (lo, hi) = (start.div_ceil(per), (start + len) / per);
            // SAFETY: a chunk this heap mapped.
            let m = unsafe { meta(base) };
            let mut q = lo;
            while q < hi {
                let s = q;
                while q < hi && count_range(&m.dirty, q * per, (q + 1) * per) > 0 {
                    given += clear_range(&mut m.dirty, q * per, (q + 1) * per);
                    q += 1;
                }
                if q > s {
                    // SAFETY: whole pages inside a free run of this chunk,
                    // under the runs' lock, so none is handed out
                    // meanwhile; the bookkeeping is in the chunk's first
                    // granules, outside every run.
                    unsafe { blocks::drop_pages((base + s * page) as *mut u8, (q - s) * page) };
                } else {
                    q += 1;
                }
            }
            // A run the purge cleaned whole moves to the clean runs, at its
            // bin's head; one that keeps a dirty granule stays where it is.
            if count_range(&m.dirty, start, start + len) == 0 {
                self.unfile(0, base, start, len);
                self.file(1, base, start, len);
            }
        }
        self.dirty_granules -= given;
        let mut i = 0;
        while i < self.chunks.len() {
            let base = self.chunks[i];
            // SAFETY: a chunk this heap mapped.
            let m = unsafe { meta(base) };
            let empty = m.free_granules as usize == GRANULES - META;
            if empty && (!keep_one || self.chunks.len() > 1) {
                let left = count_range(&m.dirty, META, GRANULES);
                self.dirty_granules -= left;
                given += left;
                self.unput(base, META, GRANULES - META);
                self.chunks.swap_remove(i);
                let slot = m.slot;
                self.slots[slot as usize] = 0;
                self.free_slots.push(slot);
                CHUNKS_UNMAPPED.fetch_add(1, Ordering::Relaxed);
                // SAFETY: mapped by `map_aligned` with these, and no
                // granule of it handed out.
                unsafe { blocks::unmap_aligned(base as *mut u8, CHUNK, CHUNK) };
                continue;
            }
            i += 1;
        }
        given
    }

    /// The bytes of the pages of each chunk that hold a granule handed out
    /// or the bookkeeping: what the kernel may hold of the chunks once
    /// they are purged.
    fn held_pages(&self) -> usize {
        let per = blocks::page_size() / GRANULE;
        let mut pages = 0;
        for &base in &self.chunks {
            // SAFETY: a chunk this heap mapped.
            let m = unsafe { meta(base) };
            let mut used = vec![true; GRANULES];
            let mut k = META;
            while k < GRANULES {
                let len = m.free_len[k] as usize;
                if len == 0 {
                    k += 1;
                    continue;
                }
                used[k..k + len].iter_mut().for_each(|u| *u = false);
                k += len;
            }
            pages += used.chunks(per).filter(|g| g.iter().any(|&u| u)).count();
        }
        pages * blocks::page_size()
    }

    /// The chunks' bytes mapped, and the granules free in them and dirty.
    fn counts(&self) -> (usize, usize) {
        (self.chunks.len() * CHUNK, self.dirty_granules)
    }
}

/// A slab: a run cut into slots of one class, its live bitmap in its own
/// first slots (`header_slots`), which are live for good.
#[derive(Clone, Copy)]
struct Slab {
    base: usize,
    slots: usize,
    used: usize,
    /// No free slot below this one.
    hint: usize,
    header_slots: usize,
}

/// No slab: a class's `cur` with none open.
const NONE: u32 = u32::MAX;

/// A class's slabs, by the place each slab's pages' tags name, and its
/// counts.
struct Class {
    slabs: Vec<Option<Slab>>,
    /// Places of the list no slab holds, for the next slab.
    spare: Vec<u32>,
    /// The slabs with a free slot, a bit a place, and the lowest of them,
    /// the one a slot is taken from.
    open: Vec<u64>,
    cur: u32,
    /// The slabs, the empty ones among them, and the live slots' bytes.
    count: usize,
    empty: usize,
    live: usize,
}

static CLASS: [Mutex<Class>; CLASSES] = [const {
    Mutex::new(Class {
        slabs: Vec::new(),
        spare: Vec::new(),
        open: Vec::new(),
        cur: NONE,
        count: 0,
        empty: 0,
        live: 0,
    })
}; CLASSES];

fn class(c: usize) -> std::sync::MutexGuard<'static, Class> {
    CLASS[c].lock().unwrap_or_else(|e| e.into_inner())
}

/// A slab page's tag: class `c`, place `idx`.
#[inline]
fn slab_tag(c: usize, idx: u32) -> u32 {
    1 + ((c as u32) << 24 | idx)
}

impl Slab {
    /// The live bitmap, in the slab's header slots.
    #[inline]
    fn live(&mut self) -> &mut [u64] {
        // SAFETY: the slab's first bytes, its header slots, which no slot
        // handed out overlaps, reached only under its class's lock, which
        // `&mut self` stands for.
        unsafe { std::slice::from_raw_parts_mut(self.base as *mut u64, self.slots.div_ceil(64)) }
    }

    fn is_empty(&self) -> bool {
        self.used == self.header_slots
    }

    /// The lowest free slot taken; the slab has one.
    fn take(&mut self) -> usize {
        let hint = self.hint;
        let live = self.live();
        let mut w = hint / 64;
        while live[w] == u64::MAX {
            w += 1;
        }
        let i = w * 64 + (!live[w]).trailing_zeros() as usize;
        live[w] |= 1 << (i % 64);
        debug_assert!(i < self.slots);
        self.used += 1;
        self.hint = i + 1;
        i
    }

    fn give(&mut self, i: usize) {
        debug_assert!(i >= self.header_slots && i < self.slots);
        let live = self.live();
        debug_assert!(live[i / 64] & (1 << (i % 64)) != 0, "a slot freed twice");
        live[i / 64] &= !(1 << (i % 64));
        self.used -= 1;
        self.hint = self.hint.min(i);
    }
}

impl Class {
    fn set_open(&mut self, idx: u32, on: bool) {
        let w = idx as usize / 64;
        if w >= self.open.len() {
            self.open.resize(w + 1, 0);
        }
        if on {
            self.open[w] |= 1 << (idx % 64);
        } else {
            self.open[w] &= !(1 << (idx % 64));
        }
    }

    fn first_open(&self) -> u32 {
        self.open
            .iter()
            .position(|&w| w != 0)
            .map_or(NONE, |w| (w * 64) as u32 + self.open[w].trailing_zeros())
    }

    /// A slab of class `c` made from a run, its pages tagged and its
    /// header slots taken; its place.
    #[cold]
    #[inline(never)]
    fn make_slab(&mut self, c: usize) -> u32 {
        let idx = match self.spare.pop() {
            Some(i) => i,
            None => {
                if self.slabs.len() == self.slabs.capacity() {
                    self.slabs.reserve(self.slabs.len().max(8));
                }
                self.slabs.push(None);
                (self.slabs.len() - 1) as u32
            }
        };
        let size = class_size(c);
        let base = runs().take(SLAB_GRANULES);
        let slots = SLAB_GRANULES * GRANULE / size;
        let header = (slots.div_ceil(64) * 8).div_ceil(size);
        // SAFETY: the run just taken, nobody's but this class's: its
        // bitmap zeroed, since a run taken again holds its last holder's
        // bytes.
        unsafe { std::ptr::write_bytes(base as *mut u8, 0, header * size) };
        let chunk = base & !(CHUNK - 1);
        let first = (base - chunk) / GRANULE;
        for k in first..first + SLAB_GRANULES {
            // SAFETY: the chunk the run is of.
            unsafe { meta(chunk) }.tag[k].store(slab_tag(c, idx), Ordering::Release);
        }
        let mut s = Slab {
            base,
            slots,
            used: 0,
            hint: 0,
            header_slots: header,
        };
        for _ in 0..header {
            s.take();
        }
        self.slabs[idx as usize] = Some(s);
        self.count += 1;
        self.empty += 1;
        self.set_open(idx, true);
        self.cur = self.cur.min(idx);
        idx
    }

    /// The slab at `idx`, empty, given back as a run and its place made
    /// spare.
    #[cold]
    #[inline(never)]
    fn drop_slab(&mut self, c: usize, idx: u32) {
        let s = self.slabs[idx as usize].take().expect("a slab");
        debug_assert!(s.is_empty());
        self.set_open(idx, false);
        if self.cur == idx {
            self.cur = self.first_open();
        }
        self.spare.push(idx);
        self.count -= 1;
        self.empty -= 1;
        let chunk = s.base & !(CHUNK - 1);
        let first = (s.base - chunk) / GRANULE;
        for k in first..first + SLAB_GRANULES {
            // SAFETY: the chunk the slab's run is of.
            unsafe { meta(chunk) }.tag[k].store(0, Ordering::Release);
        }
        let _ = c;
        runs().give(s.base, SLAB_GRANULES);
    }
}

/// A buffer of `n` bytes, `0 < n`: a slot of a slab where it fits one, a
/// run of whole pages where it fits one, a mapping of its own otherwise.
/// Out of line, as the global allocator's calls are: inlined, it grew
/// every function that drops or grows a form, the scan's walk among them,
/// by its locks and its bookkeeping, on paths that never run it.
#[inline(never)]
pub(crate) fn alloc(n: usize) -> *mut u8 {
    debug_assert!(n > 0);
    if n > SLAB_MAX {
        return alloc_pages(n);
    }
    let c = class_of(n);
    let size = class_size(c);
    let mut cl = class(c);
    let idx = if cl.cur != NONE {
        cl.cur
    } else {
        cl.make_slab(c)
    };
    let s = cl.slabs[idx as usize].as_mut().expect("an open slab");
    let was_empty = s.is_empty();
    let i = s.take();
    let full = s.used == s.slots;
    let base = s.base;
    if was_empty {
        cl.empty -= 1;
    }
    cl.live += size;
    if full {
        cl.set_open(idx, false);
        cl.cur = cl.first_open();
    }
    (base + i * size) as *mut u8
}

/// A buffer past `SLAB_MAX`: a run of granules, or past `MAX_RUN` a
/// mapping of its own in whole pages.
#[cold]
#[inline(never)]
fn alloc_pages(n: usize) -> *mut u8 {
    let len = n.next_multiple_of(GRANULE);
    if len > MAX_RUN {
        let page = blocks::page_size();
        let len = n.next_multiple_of(page);
        LARGE_BYTES.fetch_add(len, Ordering::Relaxed);
        return blocks::map_aligned(len, page);
    }
    runs().take(len / GRANULE) as *mut u8
}

/// A buffer from `alloc` given back: `bytes` is any count whose slot
/// (`slot_bytes`) is the one `alloc` answered.
///
/// # Safety
/// `p` came from `alloc`, nothing reads it after, and it is freed once.
#[inline(never)]
pub(crate) unsafe fn free(p: *mut u8, bytes: usize) {
    if bytes > SLAB_MAX {
        // SAFETY: the caller's.
        unsafe { free_pages(p, bytes) };
        return;
    }
    let chunk = p as usize & !(CHUNK - 1);
    let g = (p as usize - chunk) / GRANULE;
    // SAFETY: the caller's slot is live, so its slab's granules are tagged
    // and its chunk mapped.
    let tag = unsafe { meta(chunk) }.tag[g].load(Ordering::Acquire) - 1;
    let (c, idx) = ((tag >> 24) as usize, tag & 0xff_ffff);
    let size = class_size(c);
    let mut cl = class(c);
    let s = cl.slabs[idx as usize].as_mut().expect("a live slot's slab");
    let was_full = s.used == s.slots;
    s.give((p as usize - s.base) / size);
    let empty = s.is_empty();
    cl.live -= size;
    if was_full {
        cl.set_open(idx, true);
        cl.cur = cl.cur.min(idx);
    }
    if empty {
        cl.empty += 1;
        // One empty slab kept for the class's next slot while a store is
        // open; the others given back as runs, dirty, to any size.
        let last = TENANTS.load(Ordering::Acquire) == 0;
        if cl.empty > 1 || last {
            cl.drop_slab(c, idx);
        }
        // With no store open, the chunk the slab leaves empty goes too.
        if last {
            runs().purge(false);
        }
    }
}

/// The run at `p`, given for `old` bytes, made the run for `new` bytes
/// where it stands: its tail given back, or the free run after it taken
/// for its growth where that is long enough; whether it was. Runs alone,
/// both lengths past `SLAB_MAX` and within `MAX_RUN`.
///
/// # Safety
/// `p` came from `alloc` for `old` bytes and is live.
#[inline(never)]
unsafe fn resize_in_place(p: *mut u8, old: usize, new: usize) -> bool {
    let run = |n: usize| n > SLAB_MAX && n.next_multiple_of(GRANULE) <= MAX_RUN;
    if !run(old) || !run(new) {
        return false;
    }
    let (from, to) = (old.div_ceil(GRANULE), new.div_ceil(GRANULE));
    let mut r = runs();
    if to < from {
        r.give(p as usize + to * GRANULE, from - to);
        true
    } else {
        r.extend(p as usize, from, to - from)
    }
}

/// A buffer `alloc_pages` handed out given back.
///
/// # Safety
/// As `free`'s.
#[cold]
#[inline(never)]
unsafe fn free_pages(p: *mut u8, bytes: usize) {
    let len = bytes.next_multiple_of(GRANULE);
    if len > MAX_RUN {
        let page = blocks::page_size();
        let len = bytes.next_multiple_of(page);
        LARGE_BYTES.fetch_sub(len, Ordering::Relaxed);
        // SAFETY: mapped by `map_aligned` with this length, whole pages of
        // the bytes asked, which `bytes` rounds to again.
        unsafe { blocks::unmap_aligned(p, len, page) };
        return;
    }
    let mut r = runs();
    r.give(p as usize, len / GRANULE);
    if TENANTS.load(Ordering::Acquire) == 0 {
        r.purge(false);
    }
}

/// The stores open, the heap's tenants (`Tenant`).
static TENANTS: AtomicUsize = AtomicUsize::new(0);

/// A store counted as the heap's tenant from its making to its drop.
/// While any is, a class keeps an empty slab and the runs keep their free
/// chunks for the purge; once none is, every empty slab and every chunk
/// with no page handed out is given back, at the last tenant's drop and at
/// any free after it, so a process whose stores have all closed holds
/// nothing of the heap.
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

/// Every empty slab given back, then every chunk with no page handed out
/// unmapped.
fn release_empty() {
    for c in 0..CLASSES {
        let mut cl = class(c);
        if cl.empty == 0 {
            continue;
        }
        let empty: Vec<u32> = cl
            .slabs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.as_ref().is_some_and(Slab::is_empty))
            .map(|(i, _)| i as u32)
            .collect();
        for idx in empty {
            cl.drop_slab(c, idx);
        }
    }
    runs().purge(false);
}

/// The bytes a buffer of `n` bytes is given: what a buffer asked for `n`
/// gets.
pub(crate) fn slot_bytes(n: usize) -> usize {
    if n == 0 {
        0
    } else if n.next_multiple_of(GRANULE) > MAX_RUN {
        n.next_multiple_of(blocks::page_size())
    } else if n > SLAB_MAX {
        n.next_multiple_of(GRANULE)
    } else {
        class_size(class_of(n))
    }
}

/// The dirty pages' bytes: free, resident or possibly so, kept for the
/// next runs.
pub(crate) fn dirty_bytes() -> usize {
    runs().dirty_granules * GRANULE
}

/// Every dirty page given back to the system (`MADV_DONTNEED`) and every
/// chunk with no page handed out unmapped but one, under the runs' lock;
/// the bytes given. The heap is the process's, so a purge one store's
/// stride asks for (`Options::forms_trim_bytes`, on that store's trim
/// thread) gives back every store's dirty pages, the asking store's and
/// the others'.
pub(crate) fn purge() -> usize {
    let bytes = runs().purge(true) * GRANULE;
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
    /// Live slots' and runs' bytes, as given (slots rounded to their class,
    /// runs to their pages).
    pub(crate) live: usize,
    /// Dirty pages' bytes.
    pub(crate) dirty: usize,
    /// Free bytes of slabs with a live slot, and their headers: resident,
    /// and taken back only by a slot of the class.
    pub(crate) slack: usize,
    /// The bytes of the pages holding a granule handed out or the chunks'
    /// bookkeeping: all the kernel holds of the chunks once they are
    /// purged.
    pub(crate) held: usize,
    /// Buffers above `MAX_RUN`, mapped each on its own.
    pub(crate) large: usize,
    pub(crate) purges: u64,
    pub(crate) purged: u64,
    pub(crate) chunks_mapped: u64,
    pub(crate) chunks_unmapped: u64,
}

/// The heap counted: every class under its lock, then the runs under
/// theirs, and the chunks' residency read from the kernel
/// (`blocks::resident_of`).
pub(crate) fn census() -> Census {
    let mut out = Census::default();
    let mut slab_bytes = 0;
    let mut slab_live = 0;
    for c in 0..CLASSES {
        let cl = class(c);
        slab_bytes += cl.count * SLAB_GRANULES * GRANULE;
        slab_live += cl.live;
    }
    let r = runs();
    let (mapped, dirty) = r.counts();
    out.mapped = mapped;
    #[cfg(target_os = "linux")]
    for &b in &r.chunks {
        out.resident += blocks::resident_of(b as *mut u8, CHUNK);
    }
    out.dirty = dirty * GRANULE;
    out.held = r.held_pages();
    let run_bytes = (r.used_granules * GRANULE).saturating_sub(slab_bytes);
    drop(r);
    out.live = slab_live + run_bytes;
    out.slack = slab_bytes.saturating_sub(slab_live);
    out.large = LARGE_BYTES.load(Ordering::Relaxed);
    out.purges = PURGES.load(Ordering::Relaxed);
    out.purged = PURGED_BYTES.load(Ordering::Relaxed);
    out.chunks_mapped = CHUNKS_MAPPED.load(Ordering::Relaxed);
    out.chunks_unmapped = CHUNKS_UNMAPPED.load(Ordering::Relaxed);
    out
}

/// The chunks' resident bytes no live buffer holds: the dirty pages the
/// kernel still has, the slabs' free slots and the chunks' first pages:
/// what the resident count beyond the allocator's use adds back, which is
/// glibc's alone (`heap::resident_beyond_use`).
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

    #[inline(never)]
    pub(crate) fn with_capacity(n: usize) -> FormVec<T> {
        let mut v = Self::new();
        if n > 0 {
            v.grow_to(n);
        }
        v
    }

    #[inline(never)]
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
    /// where `cap` is zero. Out of line, as a `Vec`'s growth is, so the
    /// calls that grow stay small where they are inlined.
    #[cold]
    #[inline(never)]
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
        // A run made longer or shorter where it stands, as glibc's
        // `realloc` does a chunk with free memory beside it: a fitted
        // build's last shrink and a patch's growth copied every byte into
        // pages faulted fresh where the old ones were beside them.
        // SAFETY: the buffer `alloc` gave for `cap * sz` bytes, this
        // vector's.
        if self.cap > 0
            && unsafe { resize_in_place(self.ptr.as_ptr() as *mut u8, self.cap * sz, want) }
        {
            self.cap = cap;
            return;
        }
        let p = alloc(want);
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

    /// Room for `n` more where there is not, exactly.
    #[cold]
    #[inline(never)]
    fn grow_exact(&mut self, n: usize) {
        self.grow_to(self.len.checked_add(n).expect("form: capacity overflow"));
    }

    /// Room for `n` more where there is not, by doubling as a `Vec` grows.
    #[cold]
    #[inline(never)]
    fn grow_amortized(&mut self, n: usize) {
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
    #[inline]
    pub(crate) fn reserve(&mut self, n: usize) {
        if self.cap - self.len < n {
            self.grow_amortized(n);
        }
    }

    /// Room for `n` more and no more than a slot rounds it to.
    #[inline]
    pub(crate) fn reserve_exact(&mut self, n: usize) {
        if self.cap - self.len < n {
            self.grow_exact(n);
        }
    }

    /// The buffer moved to the smallest slot that holds what it holds.
    pub(crate) fn shrink_to_fit(&mut self) {
        if self.len < self.cap {
            self.grow_to(self.len);
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, v: T) {
        if self.len == self.cap {
            self.grow_amortized(1);
        }
        // SAFETY: `len < cap`, inside the slot.
        unsafe { self.ptr.as_ptr().add(self.len).write(v) };
        self.len += 1;
    }

    #[inline]
    pub(crate) fn extend_from_slice(&mut self, s: &[T]) {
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
            self.grow_amortized(1);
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
    #[inline(never)]
    fn drop(&mut self) {
        if self.cap > 0 {
            // SAFETY: the slot `alloc` answered, its bytes no fewer than
            // `cap` whole values' and no more than the slot's, and nothing
            // reads it after the drop.
            unsafe {
                free(
                    self.ptr.as_ptr() as *mut u8,
                    self.cap * std::mem::size_of::<T>(),
                )
            };
        }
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
    /// `SLAB_MAX`; no slot is more than a quarter larger than the least
    /// buffer it takes.
    #[test]
    fn a_buffer_takes_the_smallest_slot_that_holds_it() {
        assert_eq!(class_size(CLASSES - 1), SLAB_MAX);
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
        for n in 1..=SLAB_MAX {
            let c = class_of(n);
            assert!(
                class_size(c) >= n && (c == 0 || class_size(c - 1) < n),
                "{n}"
            );
        }
    }

    /// A small deterministic generator.
    fn next(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    /// The model of a `Runs`: each chunk's granules, handed out or free,
    /// and of the free ones the dirty.
    #[derive(Default)]
    struct Model {
        /// By chunk: whether each granule is handed out, the bookkeeping's
        /// included, and whether dirty.
        used: std::collections::BTreeMap<usize, Vec<bool>>,
        dirty: std::collections::BTreeMap<usize, Vec<bool>>,
        /// When each free run, by its chunk and first granule, was last
        /// filed: made by a take's or a growth's cut, a free's join, a
        /// chunk's map, or a purge that cleaned it whole.
        filed: std::collections::BTreeMap<(usize, usize), u64>,
        clock: u64,
    }

    impl Model {
        /// The maximal free run holding granule `k` of the chunk at `base`
        /// stamped as filed now.
        fn stamp(&mut self, base: usize, k: usize) {
            let used = &self.used[&base];
            debug_assert!(!used[k]);
            let mut s = k;
            while s > META && !used[s - 1] {
                s -= 1;
            }
            self.clock += 1;
            self.filed.insert((base, s), self.clock);
        }

        /// When the free run at `(base, start)` was filed.
        fn when(&self, base: usize, start: usize) -> u64 {
            self.filed[&(base, start)]
        }

        /// The dirty runs in the order a purge takes them: the binned by
        /// length, each length's last filed first, then the longer ones
        /// best fit first.
        fn purge_order(&self) -> Vec<Run> {
            let mut binned: Vec<(Run, u64)> = Vec::new();
            let mut set: Vec<Run> = Vec::new();
            for (r, d) in self.runs() {
                if !d {
                    continue;
                }
                if r.0 as usize <= BINNED {
                    binned.push((r, self.when(r.1, r.2 as usize)));
                } else {
                    set.push(r);
                }
            }
            binned.sort_by(|a, b| a.0 .0.cmp(&b.0 .0).then(b.1.cmp(&a.1)));
            set.sort();
            binned.into_iter().map(|x| x.0).chain(set).collect()
        }

        /// The free runs, maximal, as `(len, base, start)`, with whether
        /// each holds a dirty granule.
        fn runs(&self) -> Vec<(Run, bool)> {
            let mut out = Vec::new();
            for (&base, used) in &self.used {
                let dirty = &self.dirty[&base];
                let mut k = META;
                while k < used.len() {
                    if used[k] {
                        k += 1;
                        continue;
                    }
                    let s = k;
                    while k < used.len() && !used[k] {
                        k += 1;
                    }
                    let d = (s..k).any(|j| dirty[j]);
                    out.push((((k - s) as u32, base, s as u32), d));
                }
            }
            out
        }

        /// The run `take(n)` must answer: among the runs holding a dirty
        /// granule, else among the clean ones, the shortest at least `n`
        /// long; of several that long, the one filed last where the length
        /// is binned, the lowest address where it is not. None where a
        /// chunk is to be mapped.
        fn choice(&self, n: usize) -> Option<Run> {
            let runs = self.runs();
            let fit = |want: bool| {
                let fits: Vec<Run> = runs
                    .iter()
                    .filter(|(r, d)| *d == want && r.0 as usize >= n)
                    .map(|(r, _)| *r)
                    .collect();
                let len = fits.iter().map(|r| r.0).min()?;
                if len as usize <= BINNED {
                    fits.into_iter()
                        .filter(|r| r.0 == len)
                        .max_by_key(|r| self.when(r.1, r.2 as usize))
                } else {
                    fits.into_iter().min()
                }
            };
            fit(true).or_else(|| fit(false))
        }
    }

    /// `Runs` against its model after every step: the free runs it keeps
    /// are the maximal free stretches of each chunk, each recorded by its
    /// first granule's length and its last granule's head and in the set
    /// its dirty granules call for, the dirty count is the dirty granules',
    /// and each `take` answers the best-fitting run holding a dirty granule
    /// before the best-fitting clean one, cut from its start.
    fn check(r: &Runs, m: &Model) {
        let runs = m.runs();
        let mut dirty_granules = 0;
        for (&base, used) in &m.used {
            // SAFETY: a chunk `r` mapped.
            let meta = unsafe { super::meta(base) };
            let d = &m.dirty[&base];
            let free = used.iter().filter(|u| !**u).count();
            assert_eq!(
                meta.free_granules as usize, free,
                "chunk {base:x}: free granules"
            );
            for (k, &dk) in d.iter().enumerate().skip(META) {
                assert_eq!(bit(&meta.dirty, k), dk, "chunk {base:x} granule {k}: dirty");
                dirty_granules += usize::from(dk);
            }
        }
        assert_eq!(r.dirty_granules, dirty_granules, "the dirty count");
        let want_dirty: BTreeSet<Run> = runs.iter().filter(|x| x.1).map(|x| x.0).collect();
        let want_clean: BTreeSet<Run> = runs.iter().filter(|x| !x.1).map(|x| x.0).collect();
        for (kind, want, set) in [(0, &want_dirty, &r.dirty), (1, &want_clean, &r.clean)] {
            assert!(
                set.iter().all(|x| x.0 as usize > BINNED),
                "kind {kind}: only runs past the bins in the set"
            );
            let mut got: BTreeSet<Run> = set.clone();
            for len in 1..=BINNED {
                let open = r.binned[kind] & (1 << (len - 1)) != 0;
                assert_eq!(
                    open,
                    r.bins[kind][len - 1] != NIL,
                    "kind {kind} length {len}: the bin's bit is its being non-empty"
                );
                // The bin from its head: each run in it once, of its
                // length, linked both ways, the last filed first.
                let (mut id, mut prev, mut last) = (r.bins[kind][len - 1], NIL, u64::MAX);
                while id != NIL {
                    let (base, start) = r.at(id);
                    // SAFETY: a chunk `r` mapped.
                    let meta = unsafe { super::meta(base) };
                    assert_eq!(
                        meta.prev[start], prev,
                        "kind {kind} length {len}: linked back"
                    );
                    assert_eq!(
                        meta.free_len[start] as usize, len,
                        "a run in its length's bin"
                    );
                    let when = m.when(base, start);
                    assert!(
                        when < last,
                        "kind {kind} length {len}: the last filed first"
                    );
                    last = when;
                    assert!(
                        got.insert((len as u32, base, start as u32)),
                        "a run in a bin once"
                    );
                    prev = id;
                    id = meta.next[start];
                }
            }
            assert_eq!(&got, want, "kind {kind}: the free runs of that kind");
        }
        for ((len, base, start), _) in runs {
            // SAFETY: as above.
            let meta = unsafe { super::meta(base) };
            let (len, start) = (len as usize, start as usize);
            assert_eq!(
                meta.free_len[start] as usize, len,
                "a run's length at its start"
            );
            assert_eq!(
                meta.free_head[start + len - 1] as usize,
                start + 1,
                "a run's head at its end"
            );
            assert!(
                meta.free_len[start + 1..start + len]
                    .iter()
                    .all(|&l| l == 0),
                "no length inside a run"
            );
            assert!(
                meta.free_head[start..start + len - 1]
                    .iter()
                    .all(|&h| h == 0),
                "no head inside a run"
            );
        }
    }

    /// A run allocator driven at random against its model: takes of one to
    /// forty granules, and now and then of up to a hundred and twenty, gives of runs handed out, runs grown and shrunk in
    /// place, each run filled with its own byte and read back whole at its
    /// give, and purges now and then, after which the only dirty granules
    /// are those of pages a free run shares with a granule handed out, and
    /// no page wholly inside a free run is resident. Every step is held to
    /// `check`: coalescing, the tags, the sets and the choice of run.
    #[test]
    fn free_runs_join_their_neighbours_and_the_best_dirty_fit_goes_first() {
        let page = blocks::page_size();
        let per = page / GRANULE;
        let mut r = Runs::new();
        let mut m = Model::default();
        let (mut from_bin, mut from_set) = (0, 0);
        let mut live: Vec<(usize, usize, u8)> = Vec::new();
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        for step in 0..3000u32 {
            match next(&mut s) % 10 {
                0..=4 => {
                    // Mostly binned lengths, now and then one past the
                    // bins, whose fit is the ordered set's.
                    let n = if next(&mut s).is_multiple_of(8) {
                        (next(&mut s) % 120 + 1) as usize
                    } else {
                        (next(&mut s) % 40 + 1) as usize
                    };
                    let want = m.choice(n);
                    match want {
                        Some(w) if w.0 as usize > BINNED => from_set += 1,
                        Some(_) => from_bin += 1,
                        None => {}
                    }
                    let chunks = r.chunks.len();
                    let p = r.take(n);
                    let base = p & !(CHUNK - 1);
                    let start = (p - base) / GRANULE;
                    match want {
                        Some((_, b, st)) => {
                            assert_eq!(
                                (base, start),
                                (b, st as usize),
                                "step {step}: the run taken for {n}"
                            )
                        }
                        None => {
                            assert_eq!(r.chunks.len(), chunks + 1, "step {step}: a chunk mapped");
                            m.used.insert(base, {
                                let mut v = vec![false; GRANULES];
                                v[..META].iter_mut().for_each(|u| *u = true);
                                v
                            });
                            m.dirty.insert(base, vec![false; GRANULES]);
                            assert_eq!(start, META, "step {step}: a fresh chunk's first run");
                        }
                    }
                    for k in start..start + n {
                        let used = m.used.get_mut(&base).unwrap();
                        assert!(!used[k], "step {step}: page {k} handed out twice");
                        used[k] = true;
                        m.dirty.get_mut(&base).unwrap()[k] = false;
                    }
                    if start + n < GRANULES && !m.used[&base][start + n] {
                        m.stamp(base, start + n);
                    }
                    let fill = step as u8;
                    // SAFETY: the run just taken, this test's.
                    unsafe { std::ptr::write_bytes(p as *mut u8, fill, n * GRANULE) };
                    live.push((p, n, fill));
                }
                8 if !live.is_empty() => {
                    // A run made longer or shorter where it stands.
                    let i = (next(&mut s) as usize) % live.len();
                    let (p, n, fill) = live[i];
                    let to = (next(&mut s) % 40 + 1) as usize;
                    let base = p & !(CHUNK - 1);
                    let start = (p - base) / GRANULE;
                    if to < n {
                        r.give(p + to * GRANULE, n - to);
                        for k in start + to..start + n {
                            m.used.get_mut(&base).unwrap()[k] = false;
                            m.dirty.get_mut(&base).unwrap()[k] = true;
                        }
                        m.stamp(base, start + to);
                        live[i] = (p, to, fill);
                    } else if to > n {
                        let used = &m.used[&base];
                        let room = (start + n..GRANULES).take_while(|&k| !used[k]).count();
                        let grew = r.extend(p, n, to - n);
                        assert_eq!(grew, room >= to - n, "step {step}: a run grown in place iff the free run after it is long enough");
                        if grew {
                            for k in start + n..start + to {
                                m.used.get_mut(&base).unwrap()[k] = true;
                                m.dirty.get_mut(&base).unwrap()[k] = false;
                            }
                            if start + to < GRANULES && !m.used[&base][start + to] {
                                m.stamp(base, start + to);
                            }
                            // SAFETY: the pages just added to this test's run.
                            unsafe {
                                std::ptr::write_bytes(
                                    (p + n * GRANULE) as *mut u8,
                                    fill,
                                    (to - n) * GRANULE,
                                )
                            };
                            live[i] = (p, to, fill);
                        }
                    }
                }
                5..=7 if !live.is_empty() => {
                    let i = (next(&mut s) as usize) % live.len();
                    let (p, n, fill) = live.swap_remove(i);
                    // SAFETY: a run this test holds.
                    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, n * GRANULE) };
                    assert!(
                        bytes.iter().all(|&b| b == fill),
                        "step {step}: a live run kept"
                    );
                    r.give(p, n);
                    let base = p & !(CHUNK - 1);
                    let start = (p - base) / GRANULE;
                    for k in start..start + n {
                        m.used.get_mut(&base).unwrap()[k] = false;
                        m.dirty.get_mut(&base).unwrap()[k] = true;
                    }
                    m.stamp(base, start);
                }
                _ => {
                    let before = r.chunks.clone();
                    let order = m.purge_order();
                    // A dirty granule stays dirty where its page holds a
                    // granule handed out or the bookkeeping; the others
                    // are given.
                    let mut want_given = 0;
                    for (base, d) in m.dirty.iter_mut() {
                        let used = &m.used[base];
                        for q in 0..GRANULES / per {
                            let g = q * per..(q + 1) * per;
                            if g.clone().all(|k| !used[k]) {
                                for k in g {
                                    want_given += usize::from(d[k]);
                                    d[k] = false;
                                }
                            }
                        }
                    }
                    let given = r.purge(true);
                    let gone: Vec<usize> = before
                        .into_iter()
                        .filter(|b| !r.chunks.contains(b))
                        .collect();
                    for b in &gone {
                        assert!(
                            m.used[b].iter().skip(META).all(|u| !u),
                            "step {step}: only a chunk with nothing handed out unmapped"
                        );
                        want_given += m.dirty[b].iter().filter(|d| **d).count();
                        m.used.remove(b);
                        m.dirty.remove(b);
                    }
                    assert_eq!(given, want_given, "step {step}: the granules given");
                    // The runs the purge cleaned whole, refiled clean in
                    // the order it took them.
                    for (len, base, start) in order {
                        let (len, start) = (len as usize, start as usize);
                        if m.dirty
                            .get(&base)
                            .is_some_and(|d| !d[start..start + len].iter().any(|x| *x))
                        {
                            m.stamp(base, start);
                        }
                    }
                    #[cfg(target_os = "linux")]
                    for ((len, base, start), _) in m.runs() {
                        let (len, start) = (len as usize, start as usize);
                        let (lo, hi) = (start.div_ceil(per), (start + len) / per);
                        if hi > lo {
                            assert_eq!(
                                blocks::resident_of(
                                    (base + lo * page) as *mut u8,
                                    (hi - lo) * page
                                ),
                                0,
                                "step {step}: a page wholly inside a purged free run resident"
                            );
                        }
                    }
                }
            }
            check(&r, &m);
        }
        for (p, n, _) in live.drain(..) {
            r.give(p, n);
        }
        r.purge(false);
        assert!(
            r.chunks.is_empty(),
            "every chunk unmapped with nothing handed out"
        );
        println!("takes from a bin {from_bin}, from a set {from_set}");
        assert!(
            from_bin > 0 && from_set > 0,
            "the premise: takes from the bins and from the sets ({from_bin}, {from_set})"
        );
    }

    /// A purge gives back the pages wholly inside free runs and no other,
    /// held to the kernel's count (`mincore`) of the very pages: a page a
    /// freed run shares with a run handed out stays resident, its freed
    /// granules dirty, and the runs handed out keep their pages and their
    /// bytes.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_purge_gives_back_the_pages_inside_free_runs_and_no_other() {
        let page = blocks::page_size();
        let per = page / GRANULE;
        let mut r = Runs::new();
        // Runs of a page and a half, so that runs and pages do not line up.
        let n = per + per / 2;
        let runs: Vec<usize> = (0..12).map(|_| r.take(n)).collect();
        for &p in &runs {
            // SAFETY: runs this test holds.
            unsafe { std::ptr::write_bytes(p as *mut u8, 0xa5, n * GRANULE) };
        }
        let base = runs[0] & !(CHUNK - 1);
        let (freed, kept): (Vec<usize>, Vec<usize>) =
            runs.iter()
                .enumerate()
                .fold((Vec::new(), Vec::new()), |(mut f, mut k), (i, &p)| {
                    if i % 3 != 1 {
                        f.push(p)
                    } else {
                        k.push(p)
                    }
                    (f, k)
                });
        for &p in &freed {
            r.give(p, n);
        }
        assert_eq!(r.dirty_granules, freed.len() * n);
        let given = r.purge(true);
        // Which granules are handed out, the bookkeeping's included.
        let mut used = vec![false; GRANULES];
        used[..META].iter_mut().for_each(|u| *u = true);
        for &p in &kept {
            let s = (p - base) / GRANULE;
            used[s..s + n].iter_mut().for_each(|u| *u = true);
        }
        let mut whole = 0;
        let mut stay = 0;
        for &p in &freed {
            let s = (p - base) / GRANULE;
            for k in s..s + n {
                let q = k / per;
                if (q * per..(q + 1) * per).all(|j| !used[j]) {
                    whole += 1;
                } else {
                    stay += 1;
                }
            }
        }
        assert!(
            whole > 0 && stay > 0,
            "the premise: freed runs both fill pages and share them"
        );
        assert_eq!(given, whole, "the granules of pages wholly free given");
        assert_eq!(
            r.dirty_granules, stay,
            "the granules of shared pages stay dirty"
        );
        for q in 0..GRANULES / per {
            let g = q * per..(q + 1) * per;
            let kept_here = g.clone().any(|j| {
                kept.iter().any(|&p| {
                    let s = (p - base) / GRANULE;
                    (s..s + n).contains(&j)
                })
            });
            let any_used = g.clone().any(|j| used[j]);
            let res = blocks::resident_of((base + q * page) as *mut u8, page);
            if kept_here {
                assert_eq!(res, page, "page {q}, which a kept run holds, resident");
            } else if !any_used
                && g.clone().any(|j| {
                    j >= META
                        && freed.iter().any(|&p| {
                            let s = (p - base) / GRANULE;
                            (s..s + n).contains(&j)
                        })
                })
            {
                assert_eq!(res, 0, "page {q}, wholly free, given back");
            }
        }
        for &p in &kept {
            // SAFETY: a run this test holds.
            let b = unsafe { std::slice::from_raw_parts(p as *const u8, n * GRANULE) };
            assert!(b.iter().all(|&x| x == 0xa5), "a kept run's bytes");
            r.give(p, n);
        }
        r.purge(false);
        assert!(r.chunks.is_empty());
    }

    /// A slot of every class, and runs past the slabs, from the heap: each
    /// written whole and read back whole after the others are, and given
    /// back; a slot's page names its class and slab, so a free finds it.
    #[test]
    fn every_class_and_run_holds_its_bytes() {
        let _tenant = Tenant::new();
        let mut held = Vec::new();
        let sizes: Vec<usize> = (0..CLASSES)
            .map(class_size)
            .chain([
                SLAB_MAX + 1,
                GRANULE + 1,
                3 * blocks::page_size() + 5,
                MAX_RUN,
                MAX_RUN + 1,
            ])
            .collect();
        for (i, &n) in sizes.iter().enumerate() {
            for j in 0..20 {
                let p = alloc(n);
                let fill = (i * 31 + j) as u8;
                // SAFETY: a buffer of `n` bytes just given.
                unsafe { std::ptr::write_bytes(p, fill, n) };
                held.push((p, n, fill));
            }
        }
        for &(p, n, fill) in &held {
            // SAFETY: a buffer this test holds.
            let b = unsafe { std::slice::from_raw_parts(p, n) };
            assert!(b.iter().all(|&x| x == fill), "a buffer of {n} kept");
        }
        for (p, n, _) in held {
            // SAFETY: as above, freed once.
            unsafe { free(p, n) };
        }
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
