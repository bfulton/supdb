//! Where the engine's large blocks come from: a memtable's arena blocks,
//! its entry slabs and its hash index, and a scan snapshot's arena blocks.
//!
//! A table's or a snapshot's block of `MAP_FROM` bytes or more is
//! mapped from the kernel (`mmap`, anonymous and private) and unmapped at
//! its drop, so what a store frees goes back at once. From the global
//! allocator instead, a freed block stays in the allocator's heap for the
//! next allocation of its size: glibc raises its mmap threshold to the
//! size of the first large chunk it frees, so every arena block after the
//! first came from the heap and stayed there when its table dropped, and
//! across the lag sweep at ten million keys the process held 150-620 MB
//! beyond the bytes in use -- page cache the store cannot have under a
//! memory bound, and memory the compact form's budget subtracts -- where
//! glibc told to map every allocation of a megabyte or more held 0-135.
//! A mapped block's pages are fresh at their first touch, where a heap's
//! retained pages were touched before; a block below `MAP_FROM` comes from
//! the allocator whatever the source, since a mapping costs a system call
//! and a fault a page that a small block does not earn.
//!
//! The bytes mapped and not yet unmapped are counted (`mapped_bytes`): the
//! leak test holds the count to zero past every store's close, and the
//! suite prints them beside the allocator's bytes in use. The blocks alive
//! are kept by address as well (`LIVE`), so the resident count beyond the
//! allocator's use can take out what of them the kernel has resident
//! (`mapped_resident_bytes`, by `mincore`) and not the blocks whole: a
//! mapped page never touched is resident nowhere, and a store's tables in
//! flight map tens of megabytes they have barely written -- subtracted
//! whole, they read a dead arena of thirty-two megabytes as seven, and the
//! trim that counts by the resident bytes never fired on it.

// The door (scripts/door/clippy.toml, tests/data/door.txt): the engine's anonymous blocks.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// A block of at least this many bytes is mapped where its source maps;
/// glibc's own threshold starts here, before its first large free raises
/// it.
pub(crate) const MAP_FROM: usize = 128 << 10;

/// Every block's alignment, mapped or not: a cache line.
pub(crate) const ALIGN: usize = 64;

static MAPPED: AtomicUsize = AtomicUsize::new(0);

/// Which of a job's arrays a `BigVec` is: the count of those that became
/// mappings is kept by it, so a test holds a store's jobs to
/// having reached each array it names and not only some.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    /// A seal's sort of its table: the records it sorts, the sort's
    /// scratch, and the order it answers.
    SortRecs,
    SortScratch,
    SortOrder,
    /// A segment writer's copy of every key, the keys' spans in it, the
    /// records' offsets and the keys' hashes.
    WriterKeys,
    WriterSpans,
    WriterOffs,
    WriterHashes,
    /// The records a segment writer holds while its blocks stream.
    WriterRecs,
    /// A segment writer's buffer of the piece it writes next.
    WriterBuf,
    /// The trailer a finish composes: the directory and the hash slots.
    Trailer,
    /// An ordered index builder's copy of the keys and where each starts.
    IndexKeys,
    IndexStarts,
    /// An ordered index as it is composed: a head a key.
    IndexHeads,
    /// A merge's key list: the keys cut short and where each starts.
    ListKeys,
    ListOffs,
    /// A unit test's.
    #[cfg(test)]
    Test,
}

impl Site {
    /// The sites a store's jobs have, in the order `big_maps` answers.
    pub(crate) const ALL: [(Site, &'static str); 15] = [
        (Site::SortRecs, "sort records"),
        (Site::SortScratch, "sort scratch"),
        (Site::SortOrder, "sort order"),
        (Site::WriterKeys, "writer keys"),
        (Site::WriterSpans, "writer spans"),
        (Site::WriterOffs, "writer offsets"),
        (Site::WriterHashes, "writer hashes"),
        (Site::WriterRecs, "writer records"),
        (Site::WriterBuf, "writer buffer"),
        (Site::Trailer, "trailer"),
        (Site::IndexKeys, "index keys"),
        (Site::IndexStarts, "index starts"),
        (Site::IndexHeads, "index heads"),
        (Site::ListKeys, "list keys"),
        (Site::ListOffs, "list offsets"),
    ];
}

/// The `BigVec` buffers whose mapping the kernel refused, which went on
/// as the allocator's (`BigVec::fell_back`), process-wide, ever.
static FALLBACKS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
thread_local! {
    /// A unit test's: the next mappings of a `BigVec` on this thread
    /// refused, as many as it holds; a thread's own, so no other test's
    /// arrays meet it.
    static REFUSE_JOB_MAPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A `BigVec`'s mapping asked of a unit test's refusal on this thread
/// (`REFUSE_JOB_MAPS`); nothing outside the unit tests.
#[inline]
fn job_map_refused() -> bool {
    #[cfg(test)]
    {
        let n = REFUSE_JOB_MAPS.with(|c| c.get());
        if n > 0 {
            REFUSE_JOB_MAPS.with(|c| c.set(n - 1));
            return true;
        }
    }
    false
}

/// The count of `BigVec` buffers that went on as the allocator's for a
/// mapping refused.
#[cfg(test)]
pub(crate) fn job_fallbacks() -> usize {
    FALLBACKS.load(Ordering::Relaxed)
}

/// The `BigVec` buffers that became mappings, by site, process-wide,
/// ever: what a test holds a store's jobs to having done.
static BIG_MAPS: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

/// The bytes of the `BigVec` mappings standing now, by site, process-wide:
/// whose a large mapping is, read beside the blocks by length.
static BIG_LIVE: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

/// The bytes the jobs' mappings hold standing now, by site, as `Site::ALL`
/// names them.
pub(crate) fn big_live() -> Vec<(&'static str, usize)> {
    Site::ALL
        .iter()
        .map(|&(s, name)| (name, BIG_LIVE[s as usize].load(Ordering::Relaxed)))
        .collect()
}

/// The count of `BigVec` buffers that have become mappings, by site, as
/// `Site::ALL` names them.
#[cfg(feature = "testing")]
pub(crate) fn big_maps() -> Vec<(&'static str, usize)> {
    Site::ALL
        .iter()
        .map(|&(s, name)| (name, BIG_MAPS[s as usize].load(Ordering::Relaxed)))
        .collect()
}

/// The mapped blocks alive but the forms' (`LENT`), each by its address and
/// length, for the resident count and the census by length (`by_length`). A
/// block comes and goes once per megabytes written, each a system call or two
/// beside which the lock is short.
static LIVE: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

pub(crate) fn live() -> std::sync::MutexGuard<'static, Vec<(usize, usize)>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `LIVE`, `REFUSED` and `LENT` held across a `fork` (`db::forked`), so that
/// a child gives its copies of the mapped blocks back, and makes forms of its
/// own, as its parent would: whichever thread had a list lets it go first.
/// Nothing else is taken or waited for under any, nor one under another but
/// here, so they are taken last.
pub(crate) struct Live {
    _refused: std::sync::MutexGuard<'static, Vec<(usize, usize)>>,
    _live: std::sync::MutexGuard<'static, Vec<(usize, usize)>>,
    _lent: std::sync::MutexGuard<'static, Vec<Lent>>,
}

pub(crate) fn hold_live() -> Live {
    Live {
        _refused: held(&REFUSED),
        _live: held(&LIVE),
        _lent: held(&LENT),
    }
}

/// A list of `Live`'s, taken for a fork.
fn held<T>(list: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    #[cfg(test)]
    if !is_free(list) {
        WAITED_FOR.store(list as *const _ as usize, Ordering::SeqCst);
    }
    list.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether no thread holds any of `Live`'s lists.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn lists_are_free() -> bool {
    is_free(&LIVE) && is_free(&REFUSED) && is_free(&LENT)
}

#[cfg(test)]
fn is_free<T>(list: &Mutex<T>) -> bool {
    !matches!(list.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

/// The list `hold_live` last found held, by its address: a test's thread
/// that holds them as another forks knows by it which the fork waits for.
#[cfg(test)]
pub(crate) static WAITED_FOR: AtomicUsize = AtomicUsize::new(0);

/// `WAITED_FOR` of `REFUSED`, `LIVE` and `LENT`.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn lists_at() -> [usize; 3] {
    [
        &REFUSED as *const _ as usize,
        &LIVE as *const _ as usize,
        &LENT as *const _ as usize,
    ]
}

/// The stores' block pools, for the census to ask which blocks they hold
/// idle (`by_length`), each joined where it is made (`BlockPool::joined`).
/// Asked at the census alone: a pool's give and take touch nothing of it,
/// where marking each block idle or taken in the list above was a search
/// of every block alive at each of them, which the landing's and the
/// merge's counts paid (`scripts/cost.sh`).
static POOLS: Mutex<Vec<std::sync::Weak<BlockPool>>> = Mutex::new(Vec::new());

/// The blocks every pool the census knows holds idle, by address and
/// length: each pool read under its own lock and let go before the next.
fn idle_blocks() -> std::collections::HashSet<(usize, usize)> {
    let pools: Vec<std::sync::Arc<BlockPool>> = {
        let mut list = POOLS.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(std::sync::Weak::upgrade).collect()
    };
    pools.iter().flat_map(|p| p.held().blocks()).collect()
}

/// One length of the mapped blocks alive (`by_length`): the length, how
/// many blocks have it, the bytes of them the kernel has resident, and how
/// many a pool holds idle.
pub(crate) type LengthCount = (usize, usize, usize, usize);

/// The mapped blocks alive by length, the most bytes first: what owns the
/// mapped bytes, since a structure's blocks are of the lengths it asks for
/// (a table's arena blocks four megabytes each, its index a power of two,
/// a job's arrays what they grew to). Read beside the process's anonymous
/// mappings, which the kernel merges where two lie side by side, so that
/// what of the process's anonymous memory is the engine's, and in which
/// structure, can be told from what is the allocator's. Each block's
/// resident bytes are read from the kernel (`resident_of`), every byte of
/// it where the kernel cannot be asked.
pub(crate) fn by_length() -> Vec<LengthCount> {
    let idle = idle_blocks();
    let mut blocks: Vec<(usize, usize)> = live().clone();
    blocks.extend(lent().iter().map(|m| (m.at, m.len)));
    let mut by: std::collections::BTreeMap<usize, (usize, usize, usize)> = Default::default();
    for (p, len) in blocks {
        let e = by.entry(len).or_default();
        e.0 += 1;
        e.1 += block_resident(p, len);
        e.2 += usize::from(idle.contains(&(p, len)));
    }
    let mut out: Vec<LengthCount> = by
        .into_iter()
        .map(|(len, (n, res, idle))| (len, n, res, idle))
        .collect();
    out.sort_by_key(|&(len, n, _, _)| std::cmp::Reverse(len * n));
    out
}

/// A live block's resident bytes: the kernel's count where it can be
/// asked, the block whole where not.
fn block_resident(p: usize, len: usize) -> usize {
    #[cfg(target_os = "linux")]
    {
        resident_of(p as *mut u8, len)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = p;
        len
    }
}

/// The bytes of the blocks mapped and not yet unmapped, process-wide.
pub(crate) fn mapped_bytes() -> usize {
    MAPPED.load(Ordering::Relaxed)
}

/// The bytes of the mapped blocks alive that the kernel has resident, in
/// whole pages: what the resident count beyond the allocator's use takes
/// out, since these are anonymous bytes the allocator knows nothing of. Read
/// from the kernel for each block (`resident_of`), but the forms', which are
/// as many as the caches hold and are counted (`forms_paged`). A block that
/// goes between the listing and its read counts nothing.
#[cfg(target_os = "linux")]
pub(crate) fn mapped_resident_bytes() -> usize {
    let blocks: Vec<(usize, usize)> = live().clone();
    let read = |&(p, len): &(usize, usize)| resident_of(p as *mut u8, len);
    let read: usize = blocks.iter().map(read).sum();
    read + forms_paged(0)
}

/// The bytes of the forms' pools that may be resident, process-wide.
static FORMS_PAGED: AtomicUsize = AtomicUsize::new(0);

/// So many bytes more of a forms' pool with pages, or fewer; answers what
/// there were.
pub(crate) fn forms_paged(bytes: isize) -> usize {
    FORMS_PAGED.fetch_add(bytes as usize, Ordering::Relaxed)
}

/// A mapping of a forms' pool's, by address and length: a buffer's own where
/// `buffer`, and one blocks are cut from where not.
pub(crate) struct Lent {
    at: usize,
    len: usize,
    // `coming_bytes` alone asks.
    #[cfg_attr(
        not(any(
            feature = "cipher",
            all(test, target_os = "linux", target_env = "gnu", not(supdb_emulated))
        )),
        allow(dead_code)
    )]
    buffer: bool,
}

/// The forms' pools' mappings alive (`alloc_lent`), in place of `LIVE`: as
/// many as the caches hold, and counted by what may be resident of them
/// (`FORMS_PAGED`).
static LENT: Mutex<Vec<Lent>> = Mutex::new(Vec::new());

pub(crate) fn lent() -> std::sync::MutexGuard<'static, Vec<Lent>> {
    LENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// A mapping of `len` bytes for a forms' pool, freed by `free_lent`: for one
/// buffer, or to cut blocks from. A block of the latter's is counted by its
/// own pages, so no page past it is to come with them.
pub(crate) fn alloc_lent(len: usize, buffer: bool) -> std::io::Result<*mut u8> {
    debug_assert!(maps(len, true), "a pool's mapping");
    let p = mapping(len)?;
    #[cfg(target_os = "linux")]
    if !buffer {
        // SAFETY: advice over the mapping just made. Not checked: a kernel
        // without it has no larger page to give.
        unsafe { libc::madvise(p as *mut libc::c_void, len, libc::MADV_NOHUGEPAGE) };
    }
    let at = p as usize;
    lent().push(Lent { at, len, buffer });
    Ok(p)
}

/// A mapping of `alloc_lent`'s given back.
///
/// # Safety
/// As `free`.
pub(crate) unsafe fn free_lent(p: *mut u8, len: usize) {
    {
        let mut l = lent();
        if let Some(i) = l.iter().rposition(|m| m.at == p as usize) {
            l.swap_remove(i);
        }
    }
    // SAFETY: the caller's.
    unsafe { let_go(p, len) };
}

/// The bytes the process is about to take: those of the mapped blocks whose
/// pages the kernel has not given yet. The forms' pools' mappings are left
/// out: a pool's block has no pages where nobody has asked for it, and is
/// written as it is taken.
#[cfg(any(
    feature = "cipher",
    all(test, target_os = "linux", target_env = "gnu", not(supdb_emulated))
))]
pub(crate) fn coming_bytes() -> usize {
    let mut blocks: Vec<(usize, usize)> = live().clone();
    let of = |m: &Lent| m.buffer.then_some((m.at, m.len));
    blocks.extend(lent().iter().filter_map(of));
    blocks
        .iter()
        .map(|&(p, len)| len.saturating_sub(block_resident(p, len)))
        .sum()
}

/// Where the kernel cannot be asked, every mapped byte is taken as
/// resident, which is the count before this one.
#[cfg(not(target_os = "linux"))]
pub(crate) fn mapped_resident_bytes() -> usize {
    mapped_bytes()
}

/// The bytes of the `len` at `p` that are resident, in whole pages, by
/// `mincore`; none where the range is not a mapping any more.
#[cfg(target_os = "linux")]
pub(crate) fn resident_of(p: *mut u8, len: usize) -> usize {
    // SAFETY: a constant's read.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as usize;
    let pages = len.div_ceil(page);
    let mut vec = vec![0u8; pages];
    // SAFETY: `mincore` reads the mapping's state and writes one byte a
    // page into `vec`, which has a byte for every page of `len`; a range
    // that is no mapping fails and writes nothing.
    let r = unsafe { libc::mincore(p as *mut libc::c_void, len, vec.as_mut_ptr()) };
    if r != 0 {
        return 0;
    }
    vec.iter().filter(|&&b| b & 1 != 0).count() * page
}

/// Whether a block of `len` bytes is mapped under `mapped`: the one rule
/// `alloc` and `free` share, so a block is freed the way it was made.
#[inline]
fn maps(len: usize, mapped: bool) -> bool {
    mapped && len >= MAP_FROM
}

/// `len` bytes, aligned to a cache line, zeroed where `zeroed` (a mapping
/// is zero already), from a mapping where `maps(len, mapped)` and from the
/// global allocator otherwise. A mapping the kernel refuses is the
/// kernel's error (`vm.max_map_count`, `RLIMIT_AS`, the overcommit policy,
/// each with memory free), and an allocator's null is `OutOfMemory`: the
/// caller's to answer, with nothing taken. Freed by `free` with the same
/// `len` and `mapped`.
pub(crate) fn alloc(len: usize, zeroed: bool, mapped: bool) -> std::io::Result<*mut u8> {
    assert!(len > 0, "a block of no bytes");
    if maps(len, mapped) {
        let p = mapping(len)?;
        live().push((p as usize, len));
        return Ok(p);
    }
    heap(len, zeroed)
}

/// A mapping of `len` bytes, counted and on no list yet.
#[inline(always)]
fn mapping(len: usize) -> std::io::Result<*mut u8> {
    let p = match take_refused(len) {
        Some(p) => p,
        None => map(len).ok_or_else(refused)?,
    };
    MAPPED.fetch_add(len, Ordering::Relaxed);
    Ok(p)
}

/// `len` bytes from the global allocator, aligned to a cache line and
/// zeroed where asked; its null an error.
fn heap(len: usize, zeroed: bool) -> std::io::Result<*mut u8> {
    let layout = std::alloc::Layout::from_size_align(len, ALIGN).expect("block layout");
    // SAFETY: a non-zero layout.
    let p = unsafe {
        if zeroed {
            std::alloc::alloc_zeroed(layout)
        } else {
            std::alloc::alloc(layout)
        }
    };
    if p.is_null() {
        return Err(out_of_memory());
    }
    Ok(p)
}

/// The error of a mapping the kernel refused, read off `errno` where the
/// refusal left it.
#[cold]
fn refused() -> std::io::Error {
    let e = std::io::Error::last_os_error();
    super::vault::reworded(&e, format!("block: a mapping refused: {e}"))
}

/// The error a test's refusal answers (`Refusal`): the kernel's for a
/// mapping it will not make, `ENOMEM`, as `refused` reads it.
#[cold]
fn injected() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::OutOfMemory,
        "block: a mapping refused (injected)",
    )
}

/// What a block is for, as a test's refusal names it (`Refusal::arm`):
/// a table's arena, a table's slab, a table's index, a scan's snapshot,
/// a segment's heads.
pub(crate) const FOR_ARENA: u8 = 1 << 0;
pub(crate) const FOR_SLAB: u8 = 1 << 1;
pub(crate) const FOR_INDEX: u8 = 1 << 2;
pub(crate) const FOR_SNAP: u8 = 1 << 3;
/// The ordered index's heads copied out of their mapping (`own_heads`).
pub(crate) const FOR_HEADS: u8 = 1 << 4;
/// How a block is made, as a test's refusal names it: mapped (`map`),
/// mapped on huge pages (`map_huge`), from the allocator (`heap`).
pub(crate) const BY_MAP: u8 = 1 << 0;
pub(crate) const BY_HUGE: u8 = 1 << 1;
pub(crate) const BY_HEAP: u8 = 1 << 2;

/// A test's: the makings of one store's blocks refused, as the kernel
/// refuses a mapping with memory free (`vm.max_map_count`, `RLIMIT_AS`,
/// the overcommit policy) -- of the roles and the ways asked, the first
/// `after` let through, the `times` after them refused. The store's own,
/// in its pool (`BlockPool::refusal`), so a test's arming fails no other
/// store of the binary. Asked only where a block is made, a branch no
/// operation takes but the one that grows a structure.
#[derive(Default)]
pub(crate) struct Refusal {
    armed: Mutex<Option<(u8, u8, u64, u64)>>,
    refused: AtomicUsize,
}

impl Refusal {
    /// Of the blocks for `roles` made by `ways`, the first `after` made and
    /// the next `times` refused; nothing refused from then on.
    #[cfg(feature = "testing")]
    pub(crate) fn arm(&self, roles: u8, ways: u8, after: u64, times: u64) {
        *self.armed.lock().unwrap_or_else(|e| e.into_inner()) = Some((roles, ways, after, times));
    }

    /// The makings refused so far.
    #[cfg(feature = "testing")]
    pub(crate) fn refused(&self) -> usize {
        self.refused.load(Ordering::Relaxed)
    }

    /// A block for `role` made by `way`: refused, or let through.
    #[cold]
    #[inline(never)]
    pub(crate) fn ask(&self, role: u8, way: u8) -> std::io::Result<()> {
        let mut armed = self.armed.lock().unwrap_or_else(|e| e.into_inner());
        let Some((roles, ways, after, times)) = armed.as_mut() else {
            return Ok(());
        };
        if *roles & role == 0 || *ways & way == 0 {
            return Ok(());
        }
        if *after > 0 {
            *after -= 1;
            return Ok(());
        }
        if *times == 0 {
            *armed = None;
            return Ok(());
        }
        *times -= 1;
        self.refused.fetch_add(1, Ordering::Relaxed);
        Err(injected())
    }
}

/// The error of an allocation the allocator could not make.
#[cold]
fn out_of_memory() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::OutOfMemory,
        "block: the allocator is out of memory",
    )
}

/// The pages of the `len` bytes at `p`, a fresh mapping, populated for
/// writing: each mapped to a page of its own, so that a load before the
/// first store finds the page and not the kernel's shared zero page,
/// whose replacement at that store is a copy-on-write fault and a flush of
/// the TLB on every CPU the process runs on, an IPI beside a thread on
/// another core. `MADV_POPULATE_WRITE` does it in one call where the
/// kernel has it, and a store of a zero on each page does it where not;
/// zeroed bytes stay zero either way.
///
/// # Safety
/// `[p, p + len)` is a writable mapping nobody else reads or writes yet,
/// and none of its bytes is one anybody wrote and still wants.
pub(crate) unsafe fn populate_write(p: *mut u8, len: usize) {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: the caller's range; the advice changes no byte's value.
        let r = unsafe { libc::madvise(p as *mut libc::c_void, len, libc::MADV_POPULATE_WRITE) };
        if r == 0 {
            return;
        }
    }
    let mut off = 0;
    while off < len {
        // SAFETY: inside the caller's range, over a byte nobody wants.
        unsafe { std::ptr::write_volatile(p.add(off), 0) };
        off += 4096;
    }
}

/// A block from `alloc(len, _, mapped)` given back.
///
/// # Safety
/// `p` came from `alloc` with this `len` and `mapped`, and nothing reads
/// it after.
pub(crate) unsafe fn free(p: *mut u8, len: usize, mapped: bool) {
    if maps(len, mapped) {
        {
            // From the end, where what was mapped last stands.
            let mut l = live();
            if let Some(i) = l.iter().rposition(|&(a, n)| a == p as usize && n == len) {
                l.swap_remove(i);
            }
        }
        // SAFETY: the caller's.
        unsafe { let_go(p, len) };
        return;
    }
    let layout = std::alloc::Layout::from_size_align(len, ALIGN).expect("block layout");
    // SAFETY: allocated by `alloc` with this layout.
    unsafe { std::alloc::dealloc(p, layout) };
}

/// A mapping taken off its list unmapped, or put by.
///
/// # Safety
/// As `free`, of a mapping of `map`'s.
#[inline(always)]
unsafe fn let_go(p: *mut u8, len: usize) {
    // SAFETY: mapped by `map` with this length.
    if !unsafe { unmap(p, len) } {
        // SAFETY: the caller has done with it.
        if !unsafe { keep_refused(p, len) } {
            // Resident still, and so counted still.
            live().push((p as usize, len));
            return;
        }
    } else if !REFUSED_NONE.load(Ordering::Relaxed) {
        unmap_refused();
    }
    MAPPED.fetch_sub(len, Ordering::Relaxed);
}

/// The mappings freed that the kernel would not unmap, by address and
/// length. Of a process at `vm.max_map_count` it refuses to take one out of
/// the middle of a run of neighbours it keeps as one, which would make two of
/// it. Their pages have gone back, so they are in neither `LIVE` nor
/// `MAPPED`: addresses alone, for the next block of their length, or
/// unmapped once the kernel unmaps another.
static REFUSED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Whether `REFUSED` holds none, so that no other block asks for its lock.
static REFUSED_NONE: AtomicBool = AtomicBool::new(true);

pub(crate) fn refused_ones() -> std::sync::MutexGuard<'static, Vec<(usize, usize)>> {
    REFUSED.lock().unwrap_or_else(|e| e.into_inner())
}

/// A mapping the kernel would not unmap put by without its pages: false
/// where it would not take those either, as of a process that locks its
/// memory.
///
/// # Safety
/// A mapping of `map`'s of this length that nobody reads or writes again.
#[cold]
unsafe fn keep_refused(p: *mut u8, len: usize) -> bool {
    // Elsewhere the advice may leave the bytes, and a new block is zeroes.
    // SAFETY: the caller's.
    if cfg!(not(target_os = "linux")) || !unsafe { give_pages(p, len) } {
        return false;
    }
    let mut kept = refused_ones();
    kept.push((p as usize, len));
    REFUSED_NONE.store(false, Ordering::Relaxed);
    true
}

/// A mapping of `len` bytes put by, zeroed as a new one is.
fn take_refused(len: usize) -> Option<*mut u8> {
    if REFUSED_NONE.load(Ordering::Relaxed) {
        return None;
    }
    let mut kept = refused_ones();
    let i = kept.iter().position(|&(_, n)| n == len)?;
    let (p, _) = kept.swap_remove(i);
    REFUSED_NONE.store(kept.is_empty(), Ordering::Relaxed);
    Some(p as *mut u8)
}

/// What was put by unmapped, now that the kernel has unmapped a block, as
/// far as it goes.
#[cold]
fn unmap_refused() {
    let mut kept = refused_ones();
    // SAFETY: mappings of `map`'s, which nobody but this list has.
    while let Some((p, len)) = kept.pop() {
        if !unsafe { unmap(p as *mut u8, len) } {
            kept.push((p, len));
            break;
        }
    }
    REFUSED_NONE.store(kept.is_empty(), Ordering::Relaxed);
}

/// The kernel's page, in bytes.
pub(crate) fn page_size() -> usize {
    #[cfg(unix)]
    {
        // SAFETY: a constant's read.
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as usize
    }
    #[cfg(not(unix))]
    {
        4096
    }
}

/// The pages of the `len` bytes at `p` given back to the kernel, and the
/// range still mapped: fresh pages stand there at the next touch. False where
/// the kernel left them, as of a process that locks its memory.
///
/// # Safety
/// `[p, p + len)` is whole pages inside a block mapped by `alloc`, whose
/// bytes nobody reads or writes until this returns nor reads after it.
pub(crate) unsafe fn give_pages(p: *mut u8, len: usize) -> bool {
    #[cfg(target_os = "linux")]
    let how = libc::MADV_DONTNEED;
    #[cfg(all(unix, not(target_os = "linux")))]
    let how = libc::MADV_FREE;
    #[cfg(unix)]
    {
        // SAFETY: the caller's range.
        unsafe { libc::madvise(p as *mut libc::c_void, len, how) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = (p, len);
        true
    }
}

/// The most ranges one call of `give_runs` names, which is the most the
/// kernel takes, and the most bytes of them, past which a call has one range:
/// a mapping made or let go meanwhile waits for the call.
const RUNS_MOST: usize = 1024;
const RUNS_BYTES: usize = 4 << 20;

/// `give_pages` of many ranges, each an address and a length, in as few calls
/// as the kernel has for it. A call tells every processor that runs a thread
/// of this process to forget the pages, and each stops for it; one that names
/// many ranges tells them once. Answers the places in `runs` of those the
/// kernel left.
///
/// # Safety
/// `give_pages`'s, of every range.
pub(crate) unsafe fn give_runs(runs: &[(usize, usize)]) -> Vec<usize> {
    give_runs_by(runs, advise_runs, |p, len| {
        #[cfg(test)]
        GIVEN_ALONE.set(GIVEN_ALONE.get() + 1);
        // SAFETY: the caller's range.
        unsafe { give_pages(p as *mut u8, len) }
    })
}

/// Whether a call for many ranges is answered here, asked for one page by a
/// call of the tests' own: a kernel has it or not, and a container's filter
/// lets it through or not.
#[cfg(all(test, target_os = "linux", not(supdb_emulated)))]
pub(crate) fn many_go_at_once() -> bool {
    let page = crate::bytes::os_page_size();
    let p = alloc_lent(1 << 20, true).unwrap();
    let v = libc::iovec {
        iov_base: p.cast(),
        iov_len: page,
    };
    const PIDFD_SELF: libc::c_int = -10_000;
    // SAFETY: a page of the mapping made above, which nobody else has.
    let gave = unsafe {
        p.write_bytes(7, page);
        libc::syscall(
            libc::SYS_process_madvise,
            PIDFD_SELF,
            &v as *const libc::iovec,
            1usize,
            libc::MADV_DONTNEED,
            0u32,
        )
    };
    // SAFETY: made above with this length, and done with.
    unsafe { free_lent(p, 1 << 20) };
    if gave != page as libc::c_long {
        eprintln!("skipped: no call for many ranges here");
    }
    gave == page as libc::c_long
}

#[cfg(test)]
thread_local! {
    /// The ranges `give_runs` has given by a call of their own.
    pub(crate) static GIVEN_ALONE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// `give_runs`, by `many`, which answers the bytes it gave from the first
/// range on, and by `one` for a range `many` did not come to the end of: a
/// kernel without the call gives none by it, and one that refuses a range
/// stops there.
fn give_runs_by(
    runs: &[(usize, usize)],
    many: impl Fn(&[(usize, usize)]) -> usize,
    one: impl Fn(usize, usize) -> bool,
) -> Vec<usize> {
    let (mut left, mut at) = (Vec::new(), 0);
    while at < runs.len() {
        let mut bytes = 0;
        let fits = |r: &&(usize, usize)| {
            bytes += r.1;
            bytes <= RUNS_BYTES
        };
        let n = runs[at..].iter().take(RUNS_MOST).take_while(fits).count();
        let call = &runs[at..at + n.max(1)];
        // One range is the plain call's, which every kernel has.
        let mut gave = if n > 1 { many(call) } else { 0 };
        for (i, &(p, len)) in call.iter().enumerate() {
            if gave >= len {
                gave -= len;
                continue;
            }
            gave = 0;
            if !one(p, len) {
                left.push(at + i);
            }
        }
        at += call.len();
    }
    left
}

/// One call for the pages of all of `runs`, no more than `RUNS_MOST`, in
/// their order: the bytes given before the kernel stopped, none where it has
/// no such call. It takes this process by that name from Linux 6.15 on, and
/// tells the processors once for the whole call from 6.16 on.
#[cfg(target_os = "linux")]
fn advise_runs(runs: &[(usize, usize)]) -> usize {
    // The calling thread's process, by the kernel's name for it and no
    // descriptor: a forked child's would be its parent's.
    const PIDFD_SELF: libc::c_int = -10_000;
    let v: Vec<libc::iovec> = runs
        .iter()
        .map(|&(p, len)| libc::iovec {
            iov_base: p as *mut libc::c_void,
            iov_len: len,
        })
        .collect();
    static NONE: AtomicBool = AtomicBool::new(false);
    // SAFETY: a vector of `v.len()` ranges, which `give_runs`'s caller vouches
    // for; a kernel that does not know the call or the name answers an error.
    let call = || unsafe {
        libc::syscall(
            libc::SYS_process_madvise,
            PIDFD_SELF,
            v.as_ptr(),
            v.len(),
            libc::MADV_DONTNEED,
            0 as libc::c_uint,
        )
    };
    unless_none(&NONE, || {
        usize::try_from(call()).map_err(|_| std::io::Error::last_os_error().raw_os_error())
    })
}

/// What `call` gave, none where it failed, and `none` set by a failure that
/// says no later one will do better: no such call (`ENOSYS`), no such name of
/// a process (`EBADF`), or a filter's refusal (`EPERM`). `EINVAL` is a range's,
/// of locked pages, and the next ranges are others. Set, `none` is the answer
/// without a call.
#[cfg(target_os = "linux")]
fn unless_none(none: &AtomicBool, call: impl FnOnce() -> Result<usize, Option<i32>>) -> usize {
    if none.load(Ordering::Relaxed) {
        return 0;
    }
    call().unwrap_or_else(|e| {
        if matches!(e, Some(libc::ENOSYS | libc::EBADF | libc::EPERM)) {
            none.store(true, Ordering::Relaxed);
        }
        0
    })
}

#[cfg(not(target_os = "linux"))]
fn advise_runs(_: &[(usize, usize)]) -> usize {
    0
}

/// The ordering of a store-buffering pair's accesses (`Charge::add`,
/// `Charge::set_mark`): sequentially consistent, or relaxed in the bare
/// copy a litmus runs to show what the ordering is for.
#[inline(always)]
const fn pair_order<const FENCED: bool>() -> Ordering {
    if FENCED {
        Ordering::SeqCst
    } else {
        Ordering::Relaxed
    }
}

/// What a table's blocks cost while they are out, in the allocator's bytes:
/// the table's own count, the store's count over every table it has made
/// and not yet freed, and the table's top (`Options::room_top`), which is
/// no bound on what a block may take: the table is sealed at the next
/// commit, never refused a block.
#[derive(Debug)]
pub(crate) struct Charge {
    bytes: AtomicUsize,
    /// Of the bytes, the copies' (`copy_held`).
    copy: AtomicUsize,
    /// The top as read from the room, and the count that marks the table
    /// `full`: the top, or a step short of it where the room is to be read
    /// again on the way (`set_room`).
    top: AtomicUsize,
    mark: AtomicUsize,
    /// What the room the top was read from left out for a merge's cuts
    /// (`merge_reserve`), for the census.
    reserve: std::sync::atomic::AtomicU64,
    full: std::sync::atomic::AtomicBool,
    store: std::sync::Arc<AtomicUsize>,
}

impl Charge {
    /// A table's charge, its top none, counted into `store` beside it.
    pub(crate) fn new(store: &std::sync::Arc<AtomicUsize>) -> Charge {
        Charge {
            bytes: AtomicUsize::new(0),
            copy: AtomicUsize::new(0),
            top: AtomicUsize::new(usize::MAX),
            mark: AtomicUsize::new(usize::MAX),
            reserve: std::sync::atomic::AtomicU64::new(0),
            full: std::sync::atomic::AtomicBool::new(false),
            store: store.clone(),
        }
    }

    /// `len` bytes taken to the table: a block handed out, or the seal's
    /// copy of the table as it is made (`SnapArena::charged`).
    ///
    /// The count is written and then the mark read, and `set_mark` writes the
    /// mark and then reads the count, from another thread -- a landing's, or
    /// the seal's that made a copy: the store-buffering shape, and with
    /// each side's read free to pass its own write a block could take the
    /// table past a top set beside it with neither marking it full, until
    /// its next block, megabytes on. Both sides' writes and reads are
    /// sequentially consistent, so one of the two reads the other's write
    /// (`a_block_past_a_top_set_beside_it_marks_the_table_full`).
    pub(crate) fn add(&self, len: usize) {
        self.add_in::<true>(len)
    }

    /// `add`, its count and its read of the top sequentially consistent
    /// where `FENCED`, and relaxed where not: the bare pair its litmus runs
    /// to show what the ordering is for.
    #[inline(always)]
    fn add_in<const FENCED: bool>(&self, len: usize) {
        self.store.fetch_add(len, Ordering::Relaxed);
        let now = self.bytes.fetch_add(len, pair_order::<FENCED>()) + len;
        if now >= self.mark.load(pair_order::<FENCED>()) {
            self.full.store(true, Ordering::Release);
        }
    }

    /// `len` bytes given back.
    pub(crate) fn sub(&self, len: usize) {
        self.store.fetch_sub(len, Ordering::Relaxed);
        self.bytes.fetch_sub(len, Ordering::Relaxed);
    }

    /// The bytes the table holds now, its blocks' and its copies'.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    /// A copy, `len` bytes, taken to the table: its seal's of the table, or
    /// its flush's of the segments (`LandingCopy`).
    pub(crate) fn add_copy(&self, len: usize) {
        self.copy.fetch_add(len, Ordering::Relaxed);
        self.add(len);
    }

    /// And given back.
    pub(crate) fn sub_copy(&self, len: usize) {
        self.sub(len);
        self.copy.fetch_sub(len, Ordering::Relaxed);
    }

    /// Of `bytes`, the copies'.
    pub(crate) fn copy_held(&self) -> usize {
        self.copy.load(Ordering::Relaxed)
    }

    /// The top set, `usize::MAX` for none.
    pub(crate) fn top(&self) -> usize {
        self.top.load(Ordering::Relaxed)
    }

    /// What the table's blocks may take before they come to its top.
    pub(crate) fn left(&self) -> usize {
        self.top()
            .saturating_sub(self.bytes.load(Ordering::Relaxed))
    }

    /// The table's top set to `top`, read from a room that left `reserve`
    /// out for a merge's cuts, and the table marked full an eighth of it on
    /// from here, four megabytes at least: the commit that finds the mark
    /// and not the top reached reads the room again (`Db::room_floor`). The
    /// table takes minutes to fill at a slow writer's pace, and what others
    /// take of the memory meanwhile no landing comes to read.
    pub(crate) fn set_room(&self, top: usize, reserve: u64) {
        self.reserve.store(reserve, Ordering::Relaxed);
        self.top.store(top, Ordering::Relaxed);
        // Down before the mark moves, which raises it where the count is
        // there: a block's own raise is lost to neither.
        self.full.store(false, Ordering::SeqCst);
        let step = (top / 8).max(4 << 20);
        let on = self.bytes.load(Ordering::Relaxed).saturating_add(step);
        self.set_mark(on.min(top));
    }

    /// Whether the table's blocks have come to the top itself.
    pub(crate) fn spent(&self) -> bool {
        self.bytes.load(Ordering::Relaxed) >= self.top.load(Ordering::Relaxed)
    }

    /// What the room the top was read from left out for a merge's cuts.
    pub(crate) fn reserve(&self) -> u64 {
        self.reserve.load(Ordering::Relaxed)
    }

    /// Whether the table's blocks have come to its mark (`set_room`).
    pub(crate) fn marked(&self) -> bool {
        self.bytes() >= self.mark.load(Ordering::Relaxed)
    }

    /// The table marked full whatever its blocks take, for the commit that
    /// takes the mark (`asked`) to look.
    pub(crate) fn ask(&self) {
        self.full.store(true, Ordering::Release);
    }

    /// The top of a table in use set again (`set_room`): the next commit
    /// looks, since it may have come down over a doubling of the index it
    /// held when the table last asked (`MemTable::note_doubling`).
    pub(crate) fn moved(&self) {
        if self.top() != usize::MAX {
            self.ask();
        }
    }

    /// The commit's own: the mark taken before it looks, so that an ask from
    /// another thread stands for the look it was made after, or for the next;
    /// and left where the table's blocks have come to it.
    pub(crate) fn asked(&self) {
        self.full.swap(false, Ordering::AcqRel);
        if self.marked() {
            self.ask();
        }
    }

    /// The mark set to `at`: full at once where the table's blocks are
    /// there already, so that the commit that takes the flag (`asked`) reads
    /// this mark or a later one.
    fn set_mark(&self, at: usize) {
        self.set_mark_in::<true>(at)
    }

    /// `set_mark`, its write of the mark and its read of the count
    /// sequentially consistent where `FENCED` -- the fence of `add`'s: the
    /// mark written, then the count read -- and relaxed where not.
    #[inline(always)]
    fn set_mark_in<const FENCED: bool>(&self, at: usize) {
        self.mark.store(at, pair_order::<FENCED>());
        if self.bytes.load(pair_order::<FENCED>()) >= at {
            self.full.store(true, Ordering::Release);
        }
    }

    /// Whether a block took the table to its mark, or a look was asked for.
    #[inline]
    pub(crate) fn full(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }
}

/// Where a structure's blocks come from and go back to: mapped from the
/// kernel or not, and for a mapped block the
/// store's pool first, where it has one. A
/// table's arenas, slabs and index each keep one, so a block goes back to
/// the pool it could have come from, whichever thread drops the table.
#[derive(Clone)]
pub(crate) struct Source {
    pub(crate) mapped: bool,
    pool: Option<std::sync::Arc<BlockPool>>,
    /// The table whose blocks these are, charged each block's bytes while
    /// it is out (`Charge`); none for a structure nobody counts.
    charge: Option<std::sync::Arc<Charge>>,
    /// A zeroed block mapped fresh is populated for writing before it is
    /// handed out (`Options::index_populated`, `populate_write`).
    populate: bool,
    /// A mapped block of `HUGE` bytes or more is mapped on huge pages
    /// (`map_huge`), and neither taken from the pool nor given to it, whose
    /// blocks of its length are not, but for those made there for a run's
    /// table (`BlockPool::stock`).
    huge: bool,
    /// What its blocks are for (`FOR_ARENA` and the rest), as a test's
    /// refusal names them (`Refusal`).
    role: u8,
}

impl Source {
    pub(crate) fn new(mapped: bool, pool: Option<std::sync::Arc<BlockPool>>) -> Source {
        Source {
            mapped,
            pool,
            charge: None,
            populate: false,
            huge: false,
            role: 0,
        }
    }

    /// The store's pool, where the source has one.
    pub(crate) fn pool(&self) -> Option<&std::sync::Arc<BlockPool>> {
        self.pool.as_ref()
    }

    /// This source with its blocks named as for `role` (`FOR_ARENA` and
    /// the rest).
    pub(crate) fn role(mut self, role: u8) -> Source {
        self.role = role;
        self
    }

    /// A block made `way` asked of the store's refusal, where a test armed
    /// one (`Refusal`).
    #[inline]
    fn ask(&self, way: u8) -> std::io::Result<()> {
        match &self.pool {
            Some(pool) => pool.refusal.ask(self.role, way),
            None => Ok(()),
        }
    }

    /// This source with every block it hands out charged to `charge` until
    /// it is given back.
    pub(crate) fn charged(mut self, charge: &std::sync::Arc<Charge>) -> Source {
        self.charge = Some(charge.clone());
        self
    }

    /// This source with its mapped blocks of `HUGE` bytes or more mapped on
    /// huge pages, or not.
    pub(crate) fn huge(mut self, on: bool) -> Source {
        self.huge = on;
        self
    }

    /// Whether a block of `len` bytes from this source is mapped on huge
    /// pages.
    fn maps_huge(&self, len: usize) -> bool {
        self.huge && maps(len, self.mapped) && len >= HUGE
    }

    /// This source with its zeroed mapped blocks populated for writing or
    /// not (`Options::index_populated`); a clone keeps the setting, so an
    /// index's next doubling takes its source's.
    pub(crate) fn populated(mut self, on: bool) -> Source {
        self.populate = on;
        self
    }

    /// Whether the table charged for these blocks is at its top.
    pub(crate) fn spent(&self) -> bool {
        self.charge.as_ref().is_some_and(|c| c.spent())
    }

    /// Whether this source populates its zeroed mapped blocks.
    #[cfg(test)]
    pub(crate) fn populates(&self) -> bool {
        self.populate
    }

    /// `alloc(len, zeroed, mapped)`, a pooled block of the length first:
    /// its pages touched already, and zeroed here where asked, since a
    /// pooled block holds what its last table wrote. A block the kernel or
    /// the allocator will not give is `alloc`'s error, and nothing is
    /// taken or charged.
    pub(crate) fn alloc(&self, len: usize, zeroed: bool) -> std::io::Result<*mut u8> {
        let p = self.alloc_uncharged(len, zeroed)?;
        if let Some(c) = &self.charge {
            c.add(len);
        }
        Ok(p)
    }

    /// `alloc(len, false)`, and whether the block's pages are still to be
    /// made: one the pool held is taken to have them, made there whole
    /// (`BlockPool::stock`) or given back by a table that filled it. Of the
    /// last block a table came to, which it left part full, the rest are each
    /// a fault at the first touch. One the pool holds none for is mapped for
    /// a huge page where the caller will fill it (`whole`) and the pool's
    /// writers take theirs (`BlockPool::large`).
    pub(crate) fn alloc_told(&self, len: usize, whole: bool) -> std::io::Result<(*mut u8, bool)> {
        let Some(pool) = self.pool.as_ref().filter(|_| maps(len, self.mapped)) else {
            return Ok((self.alloc(len, false)?, true));
        };
        let large = whole && self.large(len);
        self.ask(if large { BY_HUGE } else { BY_MAP })?;
        let (p, fresh) = match pool.take(len) {
            Some(p) => (p, false),
            None => {
                pool.missed(len);
                let p = if large {
                    alloc_huge(len)?
                } else {
                    alloc(len, false, true)?
                };
                (p, true)
            }
        };
        if let Some(c) = &self.charge {
            c.add(len);
        }
        Ok((p, fresh))
    }

    /// Whether a writer that maps a block of `len` bytes to fill it takes a
    /// huge page for it (`BlockPool::large`).
    pub(crate) fn large(&self, len: usize) -> bool {
        len >= HUGE && maps(len, self.mapped) && self.pool.as_ref().is_some_and(|pool| pool.large())
    }

    /// Whether all of `p`, a block of `len` bytes mapped fresh, came into
    /// memory with the first of it that was touched, which took `took`: it
    /// does where the kernel gives it one page (`BlockPool::large`).
    pub(crate) fn came_whole(&self, p: *mut u8, len: usize, took: std::time::Duration) -> bool {
        #[cfg(target_os = "linux")]
        let whole = resident_of(p, len) == len;
        #[cfg(not(target_os = "linux"))]
        let whole = {
            let _ = (p, len);
            false
        };
        if let Some(pool) = &self.pool {
            pool.large_took(took, whole);
        }
        whole
    }

    fn alloc_uncharged(&self, len: usize, zeroed: bool) -> std::io::Result<*mut u8> {
        if self.maps_huge(len) {
            self.ask(BY_HUGE)?;
            let p = alloc_huge(len)?;
            if zeroed && self.populate {
                // SAFETY: the `len` bytes just mapped, nobody's yet.
                unsafe { populate_write(p, len) };
            }
            return Ok(p);
        }
        if maps(len, self.mapped) {
            // Asked before the pool, so a test's refusal meets every block
            // a structure asks for, pooled or not.
            self.ask(BY_MAP)?;
            if let Some(pool) = &self.pool {
                if let Some(p) = pool.take(len) {
                    if zeroed {
                        // SAFETY: a block of `len` bytes the pool held, no
                        // reader's since it was given back.
                        unsafe { std::ptr::write_bytes(p, 0, len) };
                    }
                    return Ok(p);
                }
                pool.missed(len);
            }
            let p = alloc(len, zeroed, true)?;
            if zeroed && self.populate {
                // SAFETY: the `len` bytes just mapped, nobody's yet.
                unsafe { populate_write(p, len) };
            }
            return Ok(p);
        }
        self.ask(BY_HEAP)?;
        alloc(len, zeroed, self.mapped)
    }

    /// `free(p, len, mapped)`, to the pool where it has room.
    ///
    /// # Safety
    /// As `free`: `p` came from this source's `alloc` with this `len`, and
    /// nothing reads it after.
    pub(crate) unsafe fn free(&self, p: *mut u8, len: usize) {
        if let Some(c) = &self.charge {
            c.sub(len);
        }
        if maps(len, self.mapped) && !self.maps_huge(len) {
            if let Some(pool) = &self.pool {
                if pool.give(p, len) || pool.give_for_longer(p, len) {
                    return;
                }
            }
        }
        // SAFETY: the caller's.
        unsafe { free(p, len, self.mapped) };
    }
}

/// A store's mapped blocks given back by the tables it dropped, kept for
/// its next tables' blocks of the same lengths instead of unmapped; and the
/// next blocks of a run's table, made ahead of it by the run's helper
/// (`stock`). A table's blocks are mapped fresh, and
/// every page of them is a fault at its first touch -- a microsecond and
/// more on this guest, half of an update's time where the writer faulted
/// once every dozen updates -- and the table after it asks for the same
/// lengths: arena blocks of four megabytes, slab blocks, an index that
/// doubles from a thousand slots. The pool keeps at most `cap` bytes, the
/// rest unmapped but where a longer block than any an arena is made of
/// can go for it (`BlockPool::give_for_longer`); and none while it is off
/// (`set_on`): what it holds is resident memory the store's other tenants, the page cache's
/// among them, cannot have, so the store turns it off out of core. Its
/// blocks stay mapped and counted (`mapped_bytes`, `LIVE`), and go back to
/// the kernel when it is turned off or dropped, which is the last table's
/// drop or the store's, whichever is later.
pub(crate) struct BlockPool {
    held: Mutex<Held>,
    bytes: AtomicUsize,
    cap: AtomicUsize,
    on: std::sync::atomic::AtomicBool,
    /// Blocks given out of the pool, and given back to it, over its life.
    takes: AtomicUsize,
    gives: AtomicUsize,
    /// Blocks made for it (`stock`), kept or not, over its life.
    made: AtomicUsize,
    /// Blocks its tables asked for that it held none of the length of, so
    /// mapped fresh, and their bytes, over its life: the blocks whose
    /// pages are each a fault at the first touch.
    misses: AtomicUsize,
    missed_bytes: AtomicUsize,
    /// Whether the writer of a run maps its table's blocks for huge pages
    /// (`large`).
    large: std::sync::atomic::AtomicBool,
    /// Whether the last page of them a writer waited for was slow to come
    /// (`large_took`).
    slow: std::sync::atomic::AtomicBool,
    /// A test's: `large` stays as it was set, however long a page takes.
    #[cfg(all(test, target_os = "linux"))]
    pinned: std::sync::atomic::AtomicBool,
    /// A test's: the store's blocks refused (`Refusal`).
    pub(crate) refusal: Refusal,
}

impl BlockPool {
    /// A pool `new` makes, in the census's list of pools (`by_length`).
    pub(crate) fn joined(cap: usize, on: bool) -> std::sync::Arc<BlockPool> {
        let pool = std::sync::Arc::new(BlockPool::new(cap, on));
        let mut list = POOLS.lock().unwrap_or_else(|e| e.into_inner());
        // The pools of stores since closed leave the list here, where one
        // is made: a process that opened stores and never took a census
        // kept a word and an allocation for each for its life.
        list.retain(|w| w.strong_count() > 0);
        list.push(std::sync::Arc::downgrade(&pool));
        drop(list);
        pool
    }

    pub(crate) fn new(cap: usize, on: bool) -> BlockPool {
        BlockPool {
            held: Mutex::new(Held::default()),
            bytes: AtomicUsize::new(0),
            cap: AtomicUsize::new(cap),
            on: std::sync::atomic::AtomicBool::new(on),
            takes: AtomicUsize::new(0),
            gives: AtomicUsize::new(0),
            made: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
            missed_bytes: AtomicUsize::new(0),
            large: std::sync::atomic::AtomicBool::new(huge_is_cheap()),
            slow: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(test, target_os = "linux"))]
            pinned: std::sync::atomic::AtomicBool::new(false),
            refusal: Refusal::default(),
        }
    }

    /// Whether a writer that fills a block of `HUGE` bytes maps it for a huge
    /// page (`Source::alloc_told`), which the kernel zeroes whole at its first
    /// touch, inside one commit: on a processor that is quick about it
    /// (`huge_is_cheap`), until the kernel has not been (`large_took`).
    pub(crate) fn large(&self) -> bool {
        self.large.load(Ordering::Relaxed)
    }

    /// `large` set, for a test of either, and kept: a test's thread that
    /// loses its processor while a page is made is no slow kernel.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn set_large(&self, on: bool) {
        self.pinned.store(true, Ordering::Relaxed);
        self.large.store(on, Ordering::Relaxed);
    }

    /// The first touch of a block mapped for a huge page took `took`, and
    /// brought all of it (`whole`) or not: after two in a row past `HUGE_WAIT`
    /// the writers of this pool's store map no more of them. A kernel with no
    /// such page free moves others out of its way to make one, on the time of
    /// whoever asked, and does so again at the next; one slow page alone may
    /// be a thread that lost its processor meanwhile.
    pub(crate) fn large_took(&self, took: std::time::Duration, whole: bool) {
        #[cfg(all(test, target_os = "linux"))]
        if self.pinned.load(Ordering::Relaxed) {
            return;
        }
        if took > HUGE_WAIT {
            if self.slow.swap(true, Ordering::Relaxed) {
                self.large.store(false, Ordering::Relaxed);
            }
        } else if whole {
            self.slow.store(false, Ordering::Relaxed);
        }
    }

    /// A block of `len` bytes asked for and not held, mapped fresh.
    fn missed(&self, len: usize) {
        self.misses.fetch_add(1, Ordering::Relaxed);
        self.missed_bytes.fetch_add(len, Ordering::Relaxed);
    }

    /// The blocks asked for that the pool held none of the length of, and
    /// their bytes, over its life.
    pub(crate) fn misses(&self) -> (usize, usize) {
        (
            self.misses.load(Ordering::Relaxed),
            self.missed_bytes.load(Ordering::Relaxed),
        )
    }

    /// The pool's lock held, as `hold_live` holds the list's.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn hold(&self) -> impl Sized + '_ {
        self.held()
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A held block of exactly `len` bytes, the most recently given first,
    /// whose pages are the likeliest still in the core's caches.
    fn take(&self, len: usize) -> Option<*mut u8> {
        let p = self.held().take(len)?;
        self.bytes.fetch_sub(len, Ordering::Relaxed);
        self.takes.fetch_add(1, Ordering::Relaxed);
        Some(p as *mut u8)
    }

    /// A held block for a buffer of `len` bytes whose length need not be
    /// the block's (`PieceBuf`): the smallest held that is `len` or more,
    /// or where none is the largest held, which its taker grows; with the
    /// block's own length.
    fn take_least(&self, len: usize) -> Option<(*mut u8, usize)> {
        let (p, n) = self.held().take_least(len)?;
        self.bytes.fetch_sub(n, Ordering::Relaxed);
        self.takes.fetch_add(1, Ordering::Relaxed);
        Some((p as *mut u8, n))
    }

    /// Whether the pool, its lock held, keeps one more block of `len`
    /// bytes: it is on, asked under the lock its blocks leave under as it is
    /// turned off, and has the room.
    fn keeps(&self, len: usize) -> bool {
        self.on.load(Ordering::Relaxed) && self.bytes.load(Ordering::Relaxed) + len <= self.cap()
    }

    /// Blocks of `len` bytes made until the pool holds `ready` of them, or
    /// keeps no more, or the kernel refuses one, each mapped on huge pages
    /// (`map_huge`) and all of it in memory: by a thread beside the writer
    /// that is to fill them, whose writes would else wait for every page in
    /// turn. `wanted` is asked before each.
    pub(crate) fn stock(&self, len: usize, ready: usize, wanted: impl Fn() -> bool) {
        let short = || {
            let mut held = self.held();
            self.keeps(len) && held.stack(len).len() < ready
        };
        while wanted() && short() {
            let asked = self.refusal.ask(FOR_ARENA, BY_HUGE);
            let Ok(p) = asked.and_then(|()| alloc_huge(len)) else {
                return;
            };
            self.made.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the `len` bytes just mapped, nobody's yet.
            unsafe { populate_write(p, len) };
            if !self.keep(p, len) {
                // SAFETY: mapped above with this length, and nobody's still.
                return unsafe { free(p, len, true) };
            }
        }
    }

    /// `p`, a mapped block of `len` bytes a table gives back, kept where the
    /// pool is on and has room for it; false, and nothing kept, otherwise.
    fn give(&self, p: *mut u8, len: usize) -> bool {
        let kept = self.keep(p, len);
        if kept {
            self.gives.fetch_add(1, Ordering::Relaxed);
        }
        kept
    }

    /// `give`'s keeping, and `stock`'s, whose block no table had.
    #[inline(always)]
    fn keep(&self, p: *mut u8, len: usize) -> bool {
        let mut held = self.held();
        if !self.keeps(len) {
            return false;
        }
        held.give(p as usize, len);
        self.bytes.fetch_add(len, Ordering::Relaxed);
        true
    }

    /// `give` for a table's block where the pool is on and at its cap: kept
    /// in the place of longer blocks past an arena's own length, the
    /// longest first, which go back to the kernel; false, and nothing
    /// moved, where those held leave no room. A length past an arena's
    /// block that is no doubling, as an index's is, is one value's own, which
    /// the next table asks for only where it is given a value of that very
    /// length, and the lengths every table
    /// asks for are the shorter ones: with each kept in the order it came,
    /// a dozen such values were the pool's for the store's life and every
    /// table after them mapped its blocks fresh.
    #[cold]
    #[inline(never)]
    fn give_for_longer(&self, p: *mut u8, len: usize) -> bool {
        if !self.on.load(Ordering::Relaxed) {
            return false;
        }
        let mut held = self.held();
        let over = (self.bytes.load(Ordering::Relaxed) + len).saturating_sub(self.cap());
        let Some(out) = held.take_longest(len.max(1 << super::ARENA_SHIFT), over) else {
            return false;
        };
        held.give(p as usize, len);
        let gone: usize = out.iter().map(|&(_, n)| n).sum();
        self.bytes.fetch_add(len, Ordering::Relaxed);
        self.bytes.fetch_sub(gone, Ordering::Relaxed);
        self.gives.fetch_add(1, Ordering::Relaxed);
        drop(held);
        for (p, n) in out {
            // SAFETY: a block a source mapped with this length and gave
            // here, read by nobody since.
            unsafe { free(p as *mut u8, n, true) };
        }
        true
    }

    /// The blocks made for the pool over its life, and not given back to it
    /// (`stock`).
    pub(crate) fn made(&self) -> usize {
        self.made.load(Ordering::Relaxed)
    }

    /// The pool on or off: off, it keeps nothing more and gives back to
    /// the kernel what it holds.
    pub(crate) fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
        if !on {
            self.release();
        }
    }

    /// The most bytes the pool keeps.
    pub(crate) fn cap(&self) -> usize {
        self.cap.load(Ordering::Relaxed)
    }

    /// The most bytes the pool keeps from here on, and what it holds given
    /// back to the kernel where it is more.
    pub(crate) fn set_cap(&self, cap: usize) {
        let held = self.held();
        self.cap.store(cap, Ordering::Relaxed);
        let over = self.bytes.load(Ordering::Relaxed) > cap;
        drop(held);
        if over {
            self.release();
        }
    }

    /// Whether the pool keeps blocks now.
    pub(crate) fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Every held block unmapped, outside the lock.
    fn release(&self) {
        let blocks = self.held().drain();
        for (p, len) in blocks {
            self.bytes.fetch_sub(len, Ordering::Relaxed);
            // SAFETY: a block a source mapped with this length and gave
            // here, read by nobody since.
            unsafe { free(p as *mut u8, len, true) };
        }
    }

    /// The bytes held, and the blocks given out and given back over the
    /// pool's life.
    pub(crate) fn counts(&self) -> (usize, usize, usize) {
        (
            self.bytes.load(Ordering::Relaxed),
            self.takes.load(Ordering::Relaxed),
            self.gives.load(Ordering::Relaxed),
        )
    }
}

/// A pool's held blocks, by length: each length the pool was asked for or
/// given, in the class of its bit length (`class`) and within its class in
/// the order it first came, with its blocks in the order given. A length
/// stays once emptied, so its stack's room is kept for the next table's
/// blocks. An ask goes to its length's class and walks only the lengths
/// there, one where a store's lengths are an arena's block, a slab's and
/// an index's doublings, and never the blocks.
///
/// A length is entered at its first ask where it was not given before:
/// a source's block is asked for before it is given back, so where each
/// of a source's lengths stands, and whether an ask finds it, follows the
/// asks alone. Entered at its first give, both followed when the store's
/// other threads gave their tables' blocks back, and the walk to it with
/// them, which moved the merge's count of `Source::alloc` between runs of
/// one binary.
struct Held {
    classes: [Class; CLASSES],
    /// A bit a class that holds a length: what a walk over every length
    /// visits.
    used: u128,
}

/// The lengths of a class: its first in place, so that entering it takes
/// no allocation, and any others after it.
#[derive(Default)]
struct Class {
    /// The first length entered and its stack; a length of none while the
    /// class holds no length.
    first: (usize, Vec<usize>),
    rest: Vec<(usize, Vec<usize>)>,
}

impl Class {
    fn entries(&self) -> impl Iterator<Item = &(usize, Vec<usize>)> {
        std::iter::once(&self.first).chain(&self.rest)
    }

    fn entry_mut(&mut self, i: usize) -> &mut (usize, Vec<usize>) {
        match i {
            0 => &mut self.first,
            i => &mut self.rest[i - 1],
        }
    }
}

/// One class a bit length, a length of one byte the first (`class`).
const CLASSES: usize = usize::BITS as usize + 1;

/// The class of a length: the bits of its greatest byte offset, so a
/// power of two and the lengths above the power below it share one.
fn class(len: usize) -> usize {
    (usize::BITS - len.saturating_sub(1).leading_zeros()) as usize
}

impl Default for Held {
    fn default() -> Held {
        Held {
            classes: std::array::from_fn(|_| Class::default()),
            used: 0,
        }
    }
}

impl Held {
    /// The stack of `len`'s blocks, entered empty where the length is new.
    /// A length of none is the empty class's mark, and no block has it:
    /// a pool is given only mappings, which `alloc` makes of no fewer than
    /// one byte, and asked only for lengths of `MAP_FROM` up (`maps`).
    fn stack(&mut self, len: usize) -> &mut Vec<usize> {
        debug_assert!(len > 0, "a pool's block of no bytes");
        let c = class(len);
        let k = &mut self.classes[c];
        if k.first.0 == len {
            return &mut k.first.1;
        }
        if k.first.0 == 0 {
            self.used |= 1 << c;
            k.first.0 = len;
            return &mut k.first.1;
        }
        match k.rest.iter().position(|(n, _)| *n == len) {
            Some(i) => &mut k.rest[i].1,
            None => {
                k.rest.push((len, Vec::new()));
                &mut k.rest.last_mut().expect("a length just entered").1
            }
        }
    }

    fn give(&mut self, p: usize, len: usize) {
        self.stack(len).push(p);
    }

    /// The most recently given block of `len` bytes; its length entered
    /// where it is new.
    fn take(&mut self, len: usize) -> Option<usize> {
        self.stack(len).pop()
    }

    /// The classes that hold a length, in order.
    fn used(&self) -> impl Iterator<Item = usize> {
        let mut m = self.used;
        std::iter::from_fn(move || {
            (m != 0).then(|| {
                let c = m.trailing_zeros() as usize;
                m &= m - 1;
                c
            })
        })
    }

    /// Every length entered, with its stack.
    fn lens(&self) -> impl Iterator<Item = &(usize, Vec<usize>)> {
        self.used().flat_map(move |c| self.classes[c].entries())
    }

    /// The smallest held length that is `len` or more, its block given
    /// first; or where none is, the largest held length, its block given
    /// last: the order the list's walk took them in.
    fn take_least(&mut self, len: usize) -> Option<(usize, usize)> {
        let mut fit: Option<(usize, usize, usize)> = None;
        let mut most: Option<(usize, usize, usize)> = None;
        for c in self.used() {
            for (i, (n, q)) in self.classes[c].entries().enumerate() {
                if q.is_empty() {
                    continue;
                }
                if *n >= len && fit.is_none_or(|f| *n < f.2) {
                    fit = Some((c, i, *n));
                }
                if most.is_none_or(|m| *n > m.2) {
                    most = Some((c, i, *n));
                }
            }
        }
        let ((c, i, n), first) = match fit {
            Some(f) => (f, true),
            None => (most?, false),
        };
        let q = &mut self.classes[c].entry_mut(i).1;
        let p = if first { q.remove(0) } else { q.pop()? };
        Some((p, n))
    }

    /// Blocks of `bytes` bytes or more together, taken from the lengths
    /// above `len` that are no power of two, the longest first; `None`, and nothing taken, where
    /// those hold fewer.
    fn take_longest(&mut self, len: usize, bytes: usize) -> Option<Vec<(usize, usize)>> {
        let mut lens: Vec<(usize, usize)> = self
            .lens()
            .filter(|(n, q)| *n > len && !n.is_power_of_two() && !q.is_empty())
            .map(|(n, q)| (*n, q.len()))
            .collect();
        if lens.iter().map(|&(n, k)| n * k).sum::<usize>() < bytes {
            return None;
        }
        lens.sort_unstable();
        let (mut out, mut got) = (Vec::new(), 0);
        while got < bytes {
            let (n, _) = *lens.last()?;
            match self.stack(n).pop() {
                Some(p) => {
                    out.push((p, n));
                    got += n;
                }
                None => {
                    lens.pop();
                }
            }
        }
        Some(out)
    }

    /// How many blocks are held: a test's.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.lens().map(|(_, q)| q.len()).sum()
    }

    /// Every held block, by address and length.
    fn blocks(&self) -> Vec<(usize, usize)> {
        self.lens()
            .flat_map(|(n, q)| q.iter().map(move |&p| (p, *n)))
            .collect()
    }

    /// Every held block, by address and length, taken out: the lengths'
    /// stacks keep their room.
    fn drain(&mut self) -> Vec<(usize, usize)> {
        let mut out = Vec::with_capacity(self.lens().map(|(_, q)| q.len()).sum());
        let mut m = self.used;
        while m != 0 {
            let c = m.trailing_zeros() as usize;
            m &= m - 1;
            let k = &mut self.classes[c];
            for (n, q) in std::iter::once(&mut k.first).chain(&mut k.rest) {
                let n = *n;
                out.extend(q.drain(..).map(|p| (p, n)));
            }
        }
        out
    }
}

impl Drop for BlockPool {
    fn drop(&mut self) {
        self.release();
    }
}

// SAFETY: the held blocks are addresses, owned by the pool and handed to
// one owner at a time under its lock.
unsafe impl Send for BlockPool {}
// SAFETY: as `Send`'s.
unsafe impl Sync for BlockPool {}

/// A block from `alloc(old, _, mapped)` made `new` bytes long, its first
/// `used` bytes kept and the rest unwritten: a mapping moved by the kernel
/// where both lengths are mappings (`mremap`, the pages changing address
/// and never copied), and otherwise a new block, the bytes copied and the
/// old one freed. A block the kernel or the allocator will not give is
/// `alloc`'s error, with `p` left as it was, still the caller's.
///
/// Copied under the thread sanitizer (`supdb_tsan`), which does not see a
/// mapping moved: it takes the first write of one that lands where a file's
/// was unmapped for a race with that mapping.
///
/// # Safety
/// `p` came from `alloc` or `regrow` with `old` and this `mapped`, `used`
/// is no more than `old`, and nothing reads `p` after a success.
pub(crate) unsafe fn regrow(
    p: *mut u8,
    old: usize,
    new: usize,
    used: usize,
    mapped: bool,
) -> std::io::Result<*mut u8> {
    debug_assert!(new > old && used <= old, "a block grown");
    #[cfg(all(target_os = "linux", not(supdb_tsan)))]
    {
        if maps(old, mapped) && maps(new, mapped) {
            // SAFETY: `p` is a mapping of `old` bytes made by `map` or by
            // this; the kernel moves it where it cannot grow in place, and
            // leaves it where it was where it refuses.
            let q = unsafe { libc::mremap(p as *mut libc::c_void, old, new, libc::MREMAP_MAYMOVE) };
            if q == libc::MAP_FAILED {
                return Err(refused());
            }
            {
                let mut l = live();
                if let Some(i) = l.iter().position(|&(a, n)| a == p as usize && n == old) {
                    l[i] = (q as usize, new);
                }
            }
            MAPPED.fetch_add(new - old, Ordering::Relaxed);
            return Ok(q as *mut u8);
        }
    }
    let q = alloc(new, false, mapped)?;
    // SAFETY: `used` bytes of `p` are the caller's to read, `q` is `new`
    // bytes just allocated and apart from `p`, and `p` is freed as it was
    // made.
    unsafe {
        std::ptr::copy_nonoverlapping(p, q, used);
        free(p, old, mapped);
    }
    Ok(q)
}

/// Where a job's large array gets its buffer once the buffer is large
/// (`BigVec`): from the allocator, or from a mapping of its own, unmapped
/// at its drop, as a store's jobs have it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Maps {
    Heap,
    Fresh,
}

/// Where a piece's own buffer gets its block (`PieceBuf`): as `Maps` has
/// it, or a mapping taken from the store's kept ones and given back to
/// them at the drop (`Kept`), its pages touched already, as the
/// allocator's would be, and the store's to give back to the kernel, as
/// the allocator's are not.
#[derive(Clone)]
pub(crate) enum PieceMaps {
    Heap,
    Fresh,
    Kept(std::sync::Arc<BlockPool>),
}

impl From<Maps> for PieceMaps {
    fn from(maps: Maps) -> PieceMaps {
        match maps {
            Maps::Heap => PieceMaps::Heap,
            Maps::Fresh => PieceMaps::Fresh,
        }
    }
}

impl From<bool> for Maps {
    /// A mapping of its own where `mapped`, the allocator's otherwise.
    fn from(mapped: bool) -> Maps {
        if mapped {
            Maps::Fresh
        } else {
            Maps::Heap
        }
    }
}

/// A job's large array: a vector of plain values that is a `Vec` and
/// nothing else until, where `mapped` says so, its buffer would be
/// `MAP_FROM` bytes or more, and from there a mapping of the engine's
/// own, unmapped at its drop. A seal's sort, a
/// segment's writer, an ordered index's builder and a merge's key list
/// each hold tens of bytes a key for as long as the job runs and nothing
/// after it, on a thread that ends with the job: from the allocator they
/// stay in that thread's arena, whose top glibc keeps up to twice the
/// largest chunk the process has mapped and freed, resident and
/// nobody's, tens of megabytes an arena under a memory bound that has
/// page cache to hold with them (`docs/measurements.md`, the engine's
/// blocks and jobs' arrays mapped from the kernel). With `mapped` off it
/// is the `Vec` it was, the allocator asked for exactly what a `Vec`
/// asks. A mapping grows by `mremap`, its pages moved and never copied,
/// and what of it was never written is resident nowhere.
pub(crate) struct BigVec<T: Copy> {
    /// The buffer while it is the allocator's; empty, with no buffer,
    /// once `map` holds the values.
    heap: Vec<T>,
    /// The buffer once it is a mapping, of `cap` values with the first
    /// `len` written; null until then.
    map: *mut T,
    len: usize,
    cap: usize,
    /// The mapping's length in bytes: `cap` values. Zero with `map` set
    /// where the buffer is the allocator's after all (`on_heap`).
    bytes: usize,
    mapped: bool,
    site: Site,
}

// SAFETY: a `BigVec` owns its buffer of plain values, as a `Vec` does.
unsafe impl<T: Copy + Send> Send for BigVec<T> {}
// SAFETY: as above; a shared borrow reads only.
unsafe impl<T: Copy + Sync> Sync for BigVec<T> {}

impl<T: Copy> BigVec<T> {
    /// A value with a size, aligned within a block's alignment.
    const FITS: () = assert!(std::mem::size_of::<T>() > 0 && std::mem::align_of::<T>() <= ALIGN);

    /// No buffer yet; `mapped` is whether a large one will be a mapping,
    /// and `site` which of a job's arrays this is.
    pub(crate) fn new(site: Site, maps: impl Into<Maps>) -> BigVec<T> {
        let () = Self::FITS;
        BigVec {
            heap: Vec::new(),
            map: std::ptr::null_mut(),
            len: 0,
            cap: 0,
            bytes: 0,
            mapped: maps.into() != Maps::Heap,
            site,
        }
    }

    /// Room for `n` values, none of it touched: a mapping from the start
    /// where that is large and `mapped`.
    pub(crate) fn with_capacity(n: usize, site: Site, maps: impl Into<Maps>) -> BigVec<T> {
        let mut v = BigVec::new(site, maps);
        if !v.become_mapping(n) {
            v.heap = Vec::with_capacity(n);
        }
        v
    }

    /// The values the buffer has room for.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        if self.map.is_null() {
            self.heap.capacity()
        } else {
            self.cap
        }
    }

    /// Whether the buffer is a mapping as it stands.
    #[cfg(test)]
    pub(crate) fn is_mapped(&self) -> bool {
        !self.map.is_null() && !self.on_heap()
    }

    /// Whether the buffer `map` points at is the allocator's after all: a
    /// growth the kernel refused moved the values there (`leave_for_heap`),
    /// and the vector goes on through the same pointer, freed as a `Vec`
    /// at its drop. Said by `bytes`, zero for no mapping, so the vector
    /// carries no word more than it did.
    #[inline]
    fn on_heap(&self) -> bool {
        self.bytes == 0
    }

    /// The allocator's buffer left for a mapping of `cap` values, where
    /// `mapped` says so and that many are `MAP_FROM` bytes or more:
    /// whether it was. The values move once, here; the mapping's own
    /// growths after this copy nothing. A mapping the kernel refuses
    /// leaves the values where they are, and the vector the allocator's
    /// from then on (`fell_back`).
    #[cold]
    fn become_mapping(&mut self, cap: usize) -> bool {
        debug_assert!(self.map.is_null());
        let size = std::mem::size_of::<T>();
        let bytes = cap.checked_mul(size).expect("BigVec: capacity overflow");
        if !maps(bytes, self.mapped) {
            return false;
        }
        let made = if job_map_refused() {
            Err(injected())
        } else {
            alloc(bytes, false, true)
        };
        let Ok(p) = made else {
            self.fell_back();
            return false;
        };
        let p = p as *mut T;
        // SAFETY: `p` is `cap` values mapped, `cap` at least the `Vec`'s
        // length by every caller's choice of it, and apart from the
        // `Vec`'s buffer.
        unsafe { std::ptr::copy_nonoverlapping(self.heap.as_ptr(), p, self.heap.len()) };
        self.len = self.heap.len();
        self.cap = cap;
        self.bytes = bytes;
        self.map = p;
        self.heap = Vec::new();
        BIG_MAPS[self.site as usize].fetch_add(1, Ordering::Relaxed);
        BIG_LIVE[self.site as usize].fetch_add(bytes, Ordering::Relaxed);
        true
    }

    /// Before the `Vec` grows to hold `more` values past its length: the
    /// mapping in its place where the buffer it would grow to is large,
    /// sized as the `Vec` would size it, twice what it held or what is
    /// asked. Whether the values are in a mapping now.
    #[cold]
    fn outgrow(&mut self, more: usize) -> bool {
        let want = self
            .heap
            .len()
            .checked_add(more)
            .expect("BigVec: capacity overflow");
        self.become_mapping(want.max(self.heap.capacity().saturating_mul(2)))
    }

    /// The mapping grown to hold at least `want` values, and at least
    /// twice what it held, so pushes are amortised as a `Vec`'s are. Where
    /// the kernel refuses the growth, the values move to a buffer of the
    /// allocator's of that size and the mapping is given back
    /// (`leave_for_heap`): a job's array is a mapping to give its pages
    /// back at its drop, never to be had at all, so a refusal costs the job
    /// a copy and the store nothing. glibc's allocator takes its large
    /// chunks from `brk` where `mmap` is refused, so the heap can answer
    /// where the mapping could not; a null there is the `Vec`'s own abort,
    /// as for any `Vec` of the library's.
    #[cold]
    #[inline(never)]
    fn grow_map(&mut self, want: usize) {
        let size = std::mem::size_of::<T>();
        let cap = want.max(self.cap.saturating_mul(2));
        if self.on_heap() {
            return self.grow_heap(cap);
        }
        let bytes = cap.checked_mul(size).expect("BigVec: capacity overflow");
        let grown = if job_map_refused() {
            Err(injected())
        } else {
            // SAFETY: the mapping is `self.bytes` bytes from `alloc` or
            // `regrow`, mapped, its first `self.len` values written, and
            // `self.map` is replaced below; where the growth is refused it
            // is left as it was.
            unsafe {
                regrow(
                    self.map as *mut u8,
                    self.bytes,
                    bytes,
                    self.len * size,
                    true,
                )
            }
        };
        match grown {
            Ok(p) => {
                self.map = p as *mut T;
                self.cap = cap;
                BIG_LIVE[self.site as usize].fetch_add(bytes - self.bytes, Ordering::Relaxed);
                self.bytes = bytes;
            }
            Err(_) => self.leave_for_heap(cap),
        }
    }

    /// The values moved out of the mapping into a buffer of the
    /// allocator's of `cap` values, the mapping given back, and the vector
    /// on through the buffer (`on_heap`), its `bytes` zero.
    #[cold]
    #[inline(never)]
    fn leave_for_heap(&mut self, cap: usize) {
        let mut heap: Vec<T> = Vec::with_capacity(cap);
        heap.extend_from_slice(&self[..]);
        BIG_LIVE[self.site as usize].fetch_sub(self.bytes, Ordering::Relaxed);
        // SAFETY: the mapping is `self.bytes` bytes from `alloc` or
        // `regrow`, mapped, and its values are copied out above.
        unsafe { free(self.map as *mut u8, self.bytes, true) };
        let mut heap = std::mem::ManuallyDrop::new(heap);
        self.map = heap.as_mut_ptr();
        self.cap = heap.capacity();
        self.bytes = 0;
        self.fell_back();
    }

    /// The allocator's buffer `on_heap` names, grown to `cap` values.
    #[cold]
    #[inline(never)]
    fn grow_heap(&mut self, cap: usize) {
        // SAFETY: `map` is a `Vec`'s buffer of `self.cap` values, the
        // first `self.len` written (`leave_for_heap`), given up here and
        // taken back below.
        let mut heap = unsafe { Vec::from_raw_parts(self.map, self.len, self.cap) };
        heap.reserve_exact(cap - self.len);
        let mut heap = std::mem::ManuallyDrop::new(heap);
        self.map = heap.as_mut_ptr();
        self.cap = heap.capacity();
    }

    /// A mapping refused: the vector is the allocator's from here, and the
    /// refusal counted (`job_fallbacks`).
    #[cold]
    fn fell_back(&mut self) {
        self.mapped = false;
        FALLBACKS.fetch_add(1, Ordering::Relaxed);
    }

    /// Room for `more` values past the length.
    pub(crate) fn reserve(&mut self, more: usize) {
        if self.map.is_null() {
            let full = self.heap.capacity() - self.heap.len() < more;
            if !(self.mapped && full && self.outgrow(more)) {
                self.heap.reserve(more);
                return;
            }
        }
        let want = self
            .len
            .checked_add(more)
            .expect("BigVec: capacity overflow");
        if want > self.cap {
            self.grow_map(want);
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, v: T) {
        if self.map.is_null() {
            let full = self.heap.len() == self.heap.capacity();
            if !(self.mapped && full && self.outgrow(1)) {
                self.heap.push(v);
                return;
            }
        }
        if self.len == self.cap {
            self.grow_map(self.len + 1);
        }
        // SAFETY: `self.len < self.cap`, inside the mapping.
        unsafe { self.map.add(self.len).write(v) };
        self.len += 1;
    }

    #[inline]
    pub(crate) fn extend_from_slice(&mut self, s: &[T]) {
        if self.map.is_null() {
            let full = self.heap.capacity() - self.heap.len() < s.len();
            if !(self.mapped && full && self.outgrow(s.len())) {
                self.heap.extend_from_slice(s);
                return;
            }
        }
        if self.cap - self.len < s.len() {
            self.grow_map(self.len + s.len());
        }
        // SAFETY: room for `s.len()` values past the length, and `s`
        // borrows nothing of this buffer mutably.
        unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), self.map.add(self.len), s.len()) };
        self.len += s.len();
    }

    /// `n` values long: cut short, or filled out with `v`.
    pub(crate) fn resize(&mut self, n: usize, v: T) {
        if self.map.is_null() {
            let full = n > self.heap.capacity();
            if !(self.mapped && full && self.outgrow(n - self.heap.len())) {
                self.heap.resize(n, v);
                return;
            }
        }
        if n > self.len {
            if n > self.cap {
                self.grow_map(n);
            }
            for i in self.len..n {
                // SAFETY: `i < n <= self.cap`.
                unsafe { self.map.add(i).write(v) };
            }
        }
        self.len = n;
    }

    /// No values, the buffer kept.
    pub(crate) fn clear(&mut self) {
        self.heap.clear();
        self.len = 0;
    }
}

impl<T: Copy> std::ops::Deref for BigVec<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        if self.map.is_null() {
            return &self.heap;
        }
        // SAFETY: the mapping's first `self.len` values are written.
        unsafe { std::slice::from_raw_parts(self.map, self.len) }
    }
}

impl<T: Copy> std::ops::DerefMut for BigVec<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        if self.map.is_null() {
            return &mut self.heap;
        }
        // SAFETY: as `deref`, and the borrow is exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.map, self.len) }
    }
}

impl<T: Copy> Drop for BigVec<T> {
    fn drop(&mut self) {
        if !self.map.is_null() {
            if self.on_heap() {
                // SAFETY: a `Vec`'s buffer of `self.cap` values, the first
                // `self.len` written (`leave_for_heap`), dropped once.
                drop(unsafe { Vec::from_raw_parts(self.map, self.len, self.cap) });
                return;
            }
            BIG_LIVE[self.site as usize].fetch_sub(self.bytes, Ordering::Relaxed);
            // SAFETY: the mapping is `self.bytes` bytes from `alloc` or
            // `regrow`, mapped, and nothing reads it after.
            unsafe { free(self.map as *mut u8, self.bytes, true) }
        }
    }
}

/// A job's buffer of bytes whose size is known as it is made -- a segment
/// writer's of the piece it writes next, an ordered index's as it is
/// composed: one block, a
/// mapping of its own where the store maps its jobs' arrays and that many
/// bytes are a mapping's, and the allocator's otherwise. A `BigVec` asks at
/// every append and every read which of its two forms it is in, twelve
/// instructions a record of a seal's (`cost`, `seal`); this is a pointer, a
/// length and a capacity as a `Vec` is, in one form from its making.
pub(crate) struct PieceBuf {
    p: *mut u8,
    len: usize,
    cap: usize,
    mapped: bool,
    /// The store's kept mappings this buffer's block came from and goes
    /// back to (`PieceMaps::Kept`); none for a block of its own.
    kept: Option<std::sync::Arc<BlockPool>>,
    site: Site,
}

// SAFETY: a `PieceBuf` owns its block of bytes, as a `Vec<u8>` does.
unsafe impl Send for PieceBuf {}
// SAFETY: as above; a shared borrow reads only.
unsafe impl Sync for PieceBuf {}

impl PieceBuf {
    /// Room for `cap` bytes, none of it touched, counted at `site` where
    /// it is a mapping.
    pub(crate) fn with_capacity(cap: usize, site: Site, maps: impl Into<PieceMaps>) -> PieceBuf {
        let cap = cap.max(ALIGN);
        let (mapped, kept) = match maps.into() {
            PieceMaps::Heap => (false, None),
            PieceMaps::Fresh => (true, None),
            // A block too small to be a mapping is the allocator's, as a
            // fresh one of its length is.
            PieceMaps::Kept(pool) => (true, self::maps(cap, true).then_some(pool)),
        };
        let made = match &kept {
            Some(pool) => PieceBuf::kept_block(pool, cap),
            None => alloc(cap, false, mapped).map(|p| (p, cap)),
        };
        // A mapping refused: the allocator's block in its place, as a
        // `BigVec` goes on (`BigVec::fell_back`).
        let (p, cap, mapped, kept) = match made {
            Ok((p, cap)) => (p, cap, mapped, kept),
            Err(_) => (PieceBuf::heap_block(cap), cap, false, None),
        };
        PieceBuf::count(site, 0, cap, mapped);
        PieceBuf {
            p,
            len: 0,
            cap,
            mapped,
            kept,
            site,
        }
    }

    /// A mapping of `cap` bytes or more out of `pool`, with its length: a
    /// held block that long, or the largest held grown to it, its pages
    /// kept, or where the pool holds none a fresh one.
    #[cold]
    #[inline(never)]
    fn kept_block(pool: &BlockPool, cap: usize) -> std::io::Result<(*mut u8, usize)> {
        match pool.take_least(cap) {
            Some((p, have)) if have >= cap => Ok((p, have)),
            // SAFETY: a mapped block of `have` bytes the pool held, no
            // reader's since it was given back, and none of it kept.
            Some((p, have)) => match unsafe { regrow(p, have, cap, 0, true) } {
                Ok(p) => Ok((p, cap)),
                Err(e) => {
                    // Refused, the held block is left as it was: back to
                    // the pool, or given back to the kernel.
                    if !pool.give(p, have) {
                        // SAFETY: a mapped block of `have` bytes, no one's.
                        unsafe { free(p, have, true) };
                    }
                    Err(e)
                }
            },
            None => {
                pool.missed(cap);
                alloc(cap, false, true).map(|p| (p, cap))
            }
        }
    }

    /// The allocator's block of `cap` bytes in place of a mapping refused,
    /// the refusal counted (`job_fallbacks`); the allocator's own refusal
    /// is a `Vec`'s.
    #[cold]
    #[inline(never)]
    fn heap_block(cap: usize) -> *mut u8 {
        FALLBACKS.fetch_add(1, Ordering::Relaxed);
        alloc(cap, false, false).unwrap_or_else(|_| {
            std::alloc::handle_alloc_error(
                std::alloc::Layout::from_size_align(cap, ALIGN).expect("block layout"),
            )
        })
    }

    /// The census's count of the site's buffers that are mappings, moved
    /// from `old` bytes to `new`.
    fn count(site: Site, old: usize, new: usize, mapped: bool) {
        let site = site as usize;
        if maps(old, mapped) {
            BIG_LIVE[site].fetch_sub(old, Ordering::Relaxed);
        }
        if maps(new, mapped) {
            if old == 0 {
                BIG_MAPS[site].fetch_add(1, Ordering::Relaxed);
            }
            BIG_LIVE[site].fetch_add(new, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(crate) fn extend_from_slice(&mut self, s: &[u8]) {
        if self.cap - self.len < s.len() {
            self.grow(s.len());
        }
        // SAFETY: room for `s.len()` bytes past the length, and `s` borrows
        // nothing of this buffer mutably.
        unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), self.p.add(self.len), s.len()) };
        self.len += s.len();
    }

    /// Room for `more` bytes past the length, and at least twice what the
    /// buffer held.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, more: usize) {
        let want = self
            .len
            .checked_add(more)
            .expect("PieceBuf: capacity overflow");
        let cap = want.max(self.cap.saturating_mul(2));
        // SAFETY: the block is `self.cap` bytes from `alloc` or `regrow`
        // with this `mapped`, its first `self.len` written, and `self.p`
        // is replaced below.
        match unsafe { regrow(self.p, self.cap, cap, self.len, self.mapped) } {
            Ok(p) => {
                self.p = p;
                PieceBuf::count(self.site, self.cap, cap, self.mapped);
                self.cap = cap;
            }
            Err(_) => self.leave_for_heap(cap),
        }
    }

    /// A growth refused: the bytes moved into the allocator's block of
    /// `cap` bytes, the block left given back as a drop gives it, and the
    /// buffer the allocator's from here.
    #[cold]
    #[inline(never)]
    fn leave_for_heap(&mut self, cap: usize) {
        let p = PieceBuf::heap_block(cap);
        // SAFETY: `p` is `cap` bytes, at least the length, apart from the
        // block whose first `self.len` bytes are written.
        unsafe { std::ptr::copy_nonoverlapping(self.p, p, self.len) };
        PieceBuf::count(self.site, self.cap, 0, self.mapped);
        let given = self
            .kept
            .take()
            .is_some_and(|pool| pool.give(self.p, self.cap));
        if !given {
            // SAFETY: the block is `self.cap` bytes from `alloc` or
            // `regrow` with this `mapped`, and nothing reads it after.
            unsafe { free(self.p, self.cap, self.mapped) };
        }
        self.p = p;
        self.cap = cap;
        self.mapped = false;
    }

    /// `n` bytes long, the bytes past the length zero: a buffer laid out
    /// whole before its bytes are stored into it.
    pub(crate) fn resize_zeroed(&mut self, n: usize) {
        if n > self.len {
            if n > self.cap {
                self.grow(n - self.len);
            }
            // SAFETY: `n` is within the capacity, and the bytes from the
            // length to `n` are this buffer's alone.
            unsafe { std::ptr::write_bytes(self.p.add(self.len), 0, n - self.len) };
        }
        self.len = n;
    }

    /// Cut to `n` bytes where it holds more.
    pub(crate) fn truncate(&mut self, n: usize) {
        self.len = self.len.min(n);
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }
}

impl std::ops::Deref for PieceBuf {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: the block's first `self.len` bytes are written.
        unsafe { std::slice::from_raw_parts(self.p, self.len) }
    }
}

impl std::ops::DerefMut for PieceBuf {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `deref`, and the borrow is exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.p, self.len) }
    }
}

impl Drop for PieceBuf {
    fn drop(&mut self) {
        if maps(self.cap, self.mapped) {
            BIG_LIVE[self.site as usize].fetch_sub(self.cap, Ordering::Relaxed);
        }
        if let Some(pool) = &self.kept {
            if pool.give(self.p, self.cap) {
                return;
            }
        }
        // SAFETY: the block is `self.cap` bytes from `alloc` or `regrow`
        // with this `mapped`, and nothing reads it after.
        unsafe { free(self.p, self.cap, self.mapped) }
    }
}

/// What a sort or a fill asks of the vector it is handed, so one body
/// serves a `Vec` and a `BigVec` (`radix_by_prefix`).
pub(crate) trait Plain<T: Copy>: std::ops::DerefMut<Target = [T]> {
    fn clear(&mut self);
    fn resize(&mut self, n: usize, v: T);
}

impl<T: Copy> Plain<T> for Vec<T> {
    fn clear(&mut self) {
        Vec::clear(self)
    }
    fn resize(&mut self, n: usize, v: T) {
        Vec::resize(self, n, v)
    }
}

impl<T: Copy> Plain<T> for BigVec<T> {
    fn clear(&mut self) {
        BigVec::clear(self)
    }
    fn resize(&mut self, n: usize, v: T) {
        BigVec::resize(self, n, v)
    }
}

/// The cells slabs have handed out, process-wide, ever: what a test holds
/// `Options::zpages_memo_slab` to having done.
static SLAB_CELLS: AtomicUsize = AtomicUsize::new(0);

/// The count of cells slabs have handed out.
#[cfg(feature = "testing")]
pub(crate) fn slab_cells() -> usize {
    SLAB_CELLS.load(Ordering::Relaxed)
}

/// Cells of one size in one block, handed out and taken back: where a
/// reader handle's memo keeps its decoded groups
/// (`Options::zpages_memo_slab`). From the allocator each group's buffer
/// is a chunk of its own in whole pages, twice the group, and a handle
/// dropped leaves them all in its thread's arena, which glibc keeps the
/// top of: eighteen megabytes a handle for a memo budgeted at eight,
/// resident after the thread that read through it has gone. A slab is
/// one block of `cell * cells` bytes, a mapping where that is
/// `MAP_FROM` or more, its pages touched as its cells are first written
/// and all of it unmapped when the slab and the last cell of it have
/// dropped.
pub(crate) struct Slab {
    inner: std::sync::Arc<SlabInner>,
}

struct SlabInner {
    p: *mut u8,
    bytes: usize,
    cell: usize,
    cells: usize,
    state: Mutex<SlabState>,
}

/// The cells never yet handed out begin at `made`; `free` are the ones
/// handed back.
struct SlabState {
    made: usize,
    free: Vec<u32>,
}

// SAFETY: the block is the slab's own, and its cells are disjoint ranges
// of it, each handed to one holder at a time under the lock.
unsafe impl Send for SlabInner {}
// SAFETY: as above; the lock is what the handing out goes through.
unsafe impl Sync for SlabInner {}

impl SlabInner {
    fn state(&self) -> std::sync::MutexGuard<'_, SlabState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Slab {
    /// The bytes of a slab of `cells` cells of `cell` bytes.
    pub(crate) fn bytes(cell: usize, cells: usize) -> usize {
        let cell = cell.max(1).next_multiple_of(ALIGN);
        cell.checked_mul(cells.max(1)).expect("slab: size overflow")
    }

    /// `cells` cells of `cell` bytes, the size rounded up to a cache line
    /// so that every cell is aligned to one; zeroed, nothing touched.
    /// A block the kernel or the allocator will not give is `alloc`'s
    /// error.
    pub(crate) fn new(cell: usize, cells: usize) -> std::io::Result<Slab> {
        let bytes = Slab::bytes(cell, cells);
        let cell = cell.max(1).next_multiple_of(ALIGN);
        let cells = cells.max(1);
        Ok(Slab {
            inner: std::sync::Arc::new(SlabInner {
                p: alloc(bytes, true, true)?,
                bytes,
                cell,
                cells,
                state: Mutex::new(SlabState {
                    made: 0,
                    free: Vec::new(),
                }),
            }),
        })
    }

    /// The block's bytes, for a test.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn held(&self) -> usize {
        self.inner.bytes
    }

    /// A cell: one handed back before, else the next never handed out,
    /// else none, every cell being out.
    pub(crate) fn take(&self) -> Option<SlabCell> {
        let i = {
            let mut s = self.inner.state();
            match s.free.pop() {
                Some(i) => i,
                None if s.made < self.inner.cells => {
                    s.made += 1;
                    (s.made - 1) as u32
                }
                None => return None,
            }
        };
        SLAB_CELLS.fetch_add(1, Ordering::Relaxed);
        Some(SlabCell {
            slab: self.inner.clone(),
            i,
        })
    }
}

impl Drop for SlabInner {
    fn drop(&mut self) {
        // SAFETY: from `alloc` with this length, mapped, and every cell
        // of it has dropped, each holding this alive until it did.
        unsafe { free(self.p, self.bytes, true) };
    }
}

/// One cell of a slab, its holder's until it drops, which hands it back.
pub(crate) struct SlabCell {
    slab: std::sync::Arc<SlabInner>,
    i: u32,
}

impl SlabCell {
    /// The cell's bytes, a whole number of cache lines.
    pub(crate) fn len(&self) -> usize {
        self.slab.cell
    }

    /// Where the cell begins, aligned to a cache line: `len` bytes, zero
    /// at the cell's first use and whatever its last holder left after.
    pub(crate) fn as_ptr(&self) -> *mut u8 {
        // SAFETY: `i < cells`, so the offset is inside the block.
        unsafe { self.slab.p.add(self.i as usize * self.slab.cell) }
    }
}

impl Drop for SlabCell {
    fn drop(&mut self) {
        self.slab.state().free.push(self.i);
    }
}

impl crate::flatindex::TrailerBuf for BigVec<u8> {
    fn resize(&mut self, n: usize, v: u8) {
        BigVec::resize(self, n, v)
    }
    fn extend_from_slice(&mut self, s: &[u8]) {
        BigVec::extend_from_slice(self, s)
    }
}

/// `len` bytes, an anonymous private mapping; `None` where the kernel
/// refuses it, with `errno` left for the caller.
#[cfg(unix)]
fn map(len: usize) -> Option<*mut u8> {
    // SAFETY: an anonymous private mapping of `len` bytes, no file, no
    // address asked for; the kernel rounds the length up to its pages
    // and `unmap` gives it the same length.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    (p != libc::MAP_FAILED).then_some(p as *mut u8)
}

/// A transparent huge page's bytes, the alignment `map_huge` maps at.
pub(crate) const HUGE: usize = 2 << 20;

/// What a writer's first touch of a huge page may take, twice in a row, before
/// its store's writers ask for no more (`BlockPool::large_took`): longer than
/// the 512 small pages in its place take on any processor `huge_is_cheap` was
/// read on.
pub(crate) const HUGE_WAIT: std::time::Duration = std::time::Duration::from_millis(1);

/// Whether this processor zeroes a huge page soon enough for a commit to wait
/// for it (`BlockPool::large`), by its maker: AMD's take 75 to 112
/// microseconds, where the small pages in its place take 560 to 840, and
/// Intel's 198 to 225, where they take 370 to 505 (`python3
/// scripts/pageprobe.py`), which made a load's longest commit longer
/// (`segment_writer::RUN_STOCKS_FROM`).
fn huge_is_cheap() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "x86_64", not(miri)))]
    {
        static CHEAP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *CHEAP.get_or_init(|| zeroes_soon(&maker()))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64", not(miri))))]
    false
}

/// `huge_is_cheap` of a processor by its maker's name.
#[cfg(any(test, all(target_os = "linux", target_arch = "x86_64", not(miri))))]
fn zeroes_soon(maker: &[u8; 12]) -> bool {
    maker == b"AuthenticAMD"
}

/// The name this processor's maker gave it.
#[cfg(all(target_os = "linux", target_arch = "x86_64", not(miri)))]
fn maker() -> [u8; 12] {
    let r = std::arch::x86_64::__cpuid(0);
    let mut name = [0; 12];
    for (at, word) in name
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([r.ebx, r.edx, r.ecx])
    {
        *at = word.to_le_bytes();
    }
    name
}

/// `len` bytes mapped as `map` maps them, at an address a multiple of
/// `HUGE` and advised `MADV_HUGEPAGE`, so that the kernel can back every
/// whole `HUGE` of it with one page, which a mapping at an address the
/// kernel chose leaves to the extents that happen to be aligned. Mapped
/// `HUGE` longer and the excess on either side unmapped, so the mapping is
/// exactly `[p, p + len)` and `unmap` gives it back as `map`'s. The advice
/// is advice: a kernel without huge pages leaves the pages small. `None`
/// where the kernel refuses the mapping, with `errno` left for the caller.
#[cfg(unix)]
fn map_huge(len: usize) -> Option<*mut u8> {
    // SAFETY: an anonymous private mapping of `len + HUGE` bytes, no file,
    // no address asked for.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len + HUGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return None;
    }
    let (a, head, tail) = huge_trim(p as usize);
    // SAFETY: the parts of the mapping just made outside `[a, a + len)`,
    // which nothing has seen, and the advice over the rest.
    unsafe {
        if head > 0 {
            libc::munmap(p, head);
        }
        if tail > 0 {
            libc::munmap((a + len) as *mut libc::c_void, tail);
        }
        #[cfg(target_os = "linux")]
        libc::madvise(a as *mut libc::c_void, len, libc::MADV_HUGEPAGE);
    }
    Some(a as *mut u8)
}

/// Of a mapping `HUGE` bytes longer than the block it is cut for at `p`, the
/// block's start at the first multiple of `HUGE`, and the bytes before the
/// block and after it to unmap. A kernel from 6.7 on puts an anonymous
/// mapping of `HUGE` or more at such a multiple already, and one before it
/// anywhere a page lands.
fn huge_trim(p: usize) -> (usize, usize, usize) {
    let a = p.next_multiple_of(HUGE);
    let head = a - p;
    (a, head, HUGE - head)
}

#[cfg(not(unix))]
fn map_huge(len: usize) -> Option<*mut u8> {
    map(len)
}

/// `alloc(len, true, true)`'s mapping by `map_huge`, counted as `alloc`
/// counts a mapping and freed by `free` as one.
fn alloc_huge(len: usize) -> std::io::Result<*mut u8> {
    let p = map_huge(len).ok_or_else(refused)?;
    MAPPED.fetch_add(len, Ordering::Relaxed);
    live().push((p as usize, len));
    Ok(p)
}

/// Whether the kernel unmapped it.
#[cfg(unix)]
unsafe fn unmap(p: *mut u8, len: usize) -> bool {
    // SAFETY: the caller's, see `free`.
    unsafe { libc::munmap(p as *mut libc::c_void, len) == 0 }
}

#[cfg(not(unix))]
fn map(len: usize) -> Option<*mut u8> {
    let layout = std::alloc::Layout::from_size_align(len, ALIGN).expect("block layout");
    // SAFETY: a non-zero layout.
    let p = unsafe { std::alloc::alloc_zeroed(layout) };
    (!p.is_null()).then_some(p)
}

#[cfg(not(unix))]
unsafe fn unmap(p: *mut u8, len: usize) -> bool {
    let layout = std::alloc::Layout::from_size_align(len, ALIGN).expect("block layout");
    // SAFETY: the caller's, see `free`.
    unsafe { std::alloc::dealloc(p, layout) };
    true
}

/// `vm_flags` where it must not be asked: qemu-user dies of the file's read
/// while another thread maps, naming no test.
#[cfg(all(test, target_os = "linux", supdb_emulated))]
pub(crate) fn vm_flags(_: *const u8) -> String {
    panic!("a mapping's flags read under qemu-user");
}

/// The flags the kernel keeps for the mapping that holds `p`, from
/// `/proc/self/smaps`: `hg` where it was advised onto huge pages.
#[cfg(all(test, target_os = "linux", not(supdb_emulated)))]
pub(crate) fn vm_flags(p: *const u8) -> String {
    let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut inside = false;
    for line in smaps.lines() {
        if let Some((range, _)) = line.split_once(' ') {
            if let Some((lo, hi)) = range.split_once('-') {
                if let (Ok(lo), Ok(hi)) =
                    (usize::from_str_radix(lo, 16), usize::from_str_radix(hi, 16))
                {
                    inside = (lo..hi).contains(&(p as usize));
                    continue;
                }
            }
        }
        if inside {
            if let Some(f) = line.strip_prefix("VmFlags:") {
                return f.to_string();
            }
        }
    }
    panic!("no mapping holds {p:?}");
}

/// The machine's memory and what the process holds of it that the kernel
/// cannot take back (its footprint: anonymous and compressed pages, and no
/// clean page of a file), in bytes; `None` where either is refused.
#[cfg(target_os = "macos")]
pub(crate) fn machine_memory() -> Option<(u64, u64)> {
    let mut total = 0u64;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: the name is a C string, `total` has the `len` bytes the call
    // may write, and nothing is set.
    let said = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            std::ptr::from_mut(&mut total).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if said != 0 || len != std::mem::size_of::<u64>() || total == 0 {
        return None;
    }
    // SAFETY: a structure of integers, for which zeroes are a value.
    let mut usage: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: the flavour names the structure `usage` is, which the call
    // fills for this process.
    let said = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            std::ptr::from_mut(&mut usage).cast(),
        )
    };
    (said == 0).then_some((total, usage.ri_phys_footprint))
}

/// Nothing reads it elsewhere.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn machine_memory() -> Option<(u64, u64)> {
    None
}

/// `bytes` in a mapping of memory, read as a mapped file is: outside what a
/// store counts of its blocks.
#[cold]
#[inline(never)]
pub(crate) fn map_of(bytes: &[u8]) -> std::io::Result<crate::bytes::MmapBytes> {
    let mut m = memmap2::MmapMut::map_anon(bytes.len())?;
    m.copy_from_slice(bytes);
    Ok(crate::bytes::MmapBytes::from_memory(m.make_read_only()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::litmus;

    /// Every range is given once: by the call for many as far as it came, and
    /// one at a time past there, a range it gave a part of among them. A call
    /// has as many ranges and bytes as it may and no more, a range longer
    /// than that a call of its own.
    #[test]
    fn what_the_call_for_many_leaves_is_given_a_range_at_a_time() {
        // The longest call, the calls, and what `one` was asked for.
        let run = |runs: &[(usize, usize)], came: &dyn Fn(usize) -> usize, refuse: usize| {
            let (calls, ones) = (std::cell::RefCell::default(), std::cell::RefCell::default());
            let left = give_runs_by(
                runs,
                |r| {
                    let bytes = r.iter().map(|r| r.1).sum();
                    let calls: &mut Vec<(usize, usize)> = &mut calls.borrow_mut();
                    calls.push((r.len(), bytes));
                    came(bytes)
                },
                |p, _| {
                    let ones: &mut Vec<usize> = &mut ones.borrow_mut();
                    ones.push(p);
                    p != refuse
                },
            );
            (calls.into_inner(), ones.into_inner(), left)
        };
        let short: Vec<_> = (1..=2500).map(|i| (i, 1024)).collect();
        let (calls, ones, left) = run(&short, &|all| all, 0);
        assert_eq!(
            calls.iter().map(|c| c.0).collect::<Vec<_>>(),
            [1024, 1024, 452]
        );
        assert!(ones.is_empty() && left.is_empty(), "{ones:?} {left:?}");
        // A kernel without the call.
        let (_, ones, left) = run(&short, &|_| 0, 2000);
        assert!(ones.iter().eq(short.iter().map(|r| &r.0)), "{}", ones.len());
        assert_eq!(left, [1999]);
        // One that stops inside the third range of each call.
        let few = [(1, 1024), (2, 1024), (3, 1024), (4, 256), (5, 256)];
        let (_, ones, left) = run(&few, &|_| 2 * 1024 + 512, 4);
        assert_eq!((ones, left), (vec![3, 4, 5], vec![3]));
        let long: Vec<_> = (1..=7).map(|i| (i, RUNS_BYTES / 2)).collect();
        let (calls, ones, _) = run(&long, &|all| all, 0);
        assert_eq!(calls, vec![(2, RUNS_BYTES); 3]);
        assert_eq!(ones, [7], "one range alone is the plain call's");
        let past = [(1, 2 * RUNS_BYTES), (2, 1024), (3, 1024)];
        let (calls, ones, _) = run(&past, &|all| all, 0);
        assert_eq!((calls, ones), (vec![(2, 2048)], vec![1]));
    }

    /// A kernel without the call for many ranges is asked once, and one that
    /// refused a range is asked again for the next.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_kernel_without_the_call_for_many_is_asked_once() {
        for (e, again) in [
            (libc::ENOSYS, false),
            (libc::EBADF, false),
            (libc::EPERM, false),
            (libc::EINVAL, true),
        ] {
            let none = AtomicBool::new(false);
            assert_eq!(unless_none(&none, || Err(Some(e))), 0);
            let mut asked = false;
            let gave = unless_none(&none, || {
                asked = true;
                Ok(8)
            });
            assert_eq!((asked, gave), (again, if again { 8 } else { 0 }), "{e}");
        }
    }

    /// The pages of ranges with memory between them: each range is the
    /// kernel's fresh page after, what lies between keeps what it held, and a
    /// range the kernel will not take is told by its place.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn many_ranges_go_in_one_call_and_what_is_between_stays() {
        let (page, n) = (crate::bytes::os_page_size(), 9);
        let len = (2 * n * page).max(1 << 20);
        let p = alloc_lent(len, true).unwrap();
        // SAFETY: a mapping of `len` bytes, this test's alone.
        let all = |at: usize| unsafe { p.add(at * page).read() };
        // SAFETY: as `all`'s.
        let fill = || unsafe { p.write_bytes(7, len) };
        let runs: Vec<_> = (0..n).map(|i| (p as usize + 2 * i * page, page)).collect();
        let fresh = |i: usize| (0..n).filter(|r| *r != i).all(|r| all(2 * r) == 0);
        let kept = || (0..n).all(|r| all(2 * r + 1) == 7);
        fill();
        // SAFETY: pages of the mapping, which nobody else has.
        assert!(unsafe { give_runs(&runs) }.is_empty());
        assert!(fresh(n) && kept());
        // The one call by itself, where it is let through.
        if many_go_at_once() {
            fill();
            assert_eq!(advise_runs(&runs), n * page, "the call gave none");
            assert!(fresh(n) && kept());
        }
        fill();
        let locked = runs[4].0 as *const libc::c_void;
        // SAFETY: a page of the mapping.
        if unsafe { libc::mlock(locked, page) } == 0 {
            // SAFETY: as above.
            assert_eq!(unsafe { give_runs(&runs) }, [4]);
            assert!(fresh(4) && kept() && all(8) == 7);
        }
        // SAFETY: made above with this length, and done with.
        unsafe { free_lent(p, len) };
    }

    /// At `vm.max_map_count` the kernel refuses to unmap a block that lies
    /// between others. Its pages go back all the same and nothing counts it;
    /// the next block of its length is that one, zeroed; and once there is
    /// room for a mapping more, freeing any block unmaps what was put by. It
    /// runs in a process of its own, whose mappings it uses up.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn a_block_the_kernel_will_not_unmap_gives_its_pages_back() {
        const ALONE: &str = "SUPDB_TEST_BLOCKS_ALONE";
        if std::env::var_os(ALONE).is_none() {
            let name = "db::blocks::tests::a_block_the_kernel_will_not_unmap_gives_its_pages_back";
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--test-threads=1", "--nocapture"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success() && text.contains("1 passed"),
                "in a process of its own: {text}"
            );
            return;
        }
        const LEN: usize = 4 << 20;
        let block = || {
            let p = alloc(LEN, false, true).unwrap();
            // SAFETY: a block just made.
            unsafe { p.write_bytes(7, LEN) };
            p as usize
        };
        // Eight that lie together, of more: the first may fill holes.
        let mut all: Vec<usize> = (0..40).map(|_| block()).collect();
        all.sort_unstable();
        let from = all
            .windows(8)
            .position(|w| w[7] - w[0] == 7 * LEN)
            .expect("premise: eight neighbours");
        let at: Vec<usize> = all.drain(from..from + 8).collect();
        for p in all {
            // SAFETY: made by `block`, and read no more.
            unsafe { free(p as *mut u8, LEN, true) };
        }
        let mapped = mapped_bytes();
        let mut pages = Vec::with_capacity(1 << 20);
        let mut full = false;
        while pages.len() < pages.capacity() {
            let prot = [libc::PROT_NONE, libc::PROT_READ][pages.len() % 2];
            // SAFETY: a page of nothing, anywhere.
            let p = unsafe {
                let how = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                libc::mmap(std::ptr::null_mut(), 4096, prot, how, -1, 0)
            };
            if p == libc::MAP_FAILED {
                full = true;
                break;
            }
            pages.push(p);
        }
        for &p in &at[2..6] {
            // SAFETY: made by `block`, and read no more.
            unsafe { free(p as *mut u8, LEN, true) };
        }
        let left: usize = at[2..6]
            .iter()
            .map(|&p| resident_of(p as *mut u8, LEN))
            .sum();
        let put_by = refused_ones().len();
        let counted = mapped_bytes();
        let listed = live().iter().filter(|b| at[2..6].contains(&b.0)).count();
        let again = alloc(LEN, true, true).map(|p| p as usize);
        for p in pages {
            // SAFETY: a page mapped above.
            unsafe { libc::munmap(p, 4096) };
        }
        assert!(full, "premise: a kernel that counts mappings");
        assert!(put_by > 0, "premise: an unmapping refused");
        assert_eq!((left, listed), (0, 0));
        assert_eq!(counted, mapped - 4 * LEN);
        let again = again.expect("a block put by needs no mapping more");
        assert!(at[2..6].contains(&again));
        // SAFETY: a block of `LEN` bytes, just given.
        let bytes = unsafe { std::slice::from_raw_parts(again as *const u8, LEN) };
        assert!(bytes.iter().all(|&b| b == 0));
        for p in [at[0], at[1], at[6], at[7], again] {
            // SAFETY: made by `alloc`, and read no more.
            unsafe { free(p as *mut u8, LEN, true) };
        }
        assert!(refused_ones().is_empty() && REFUSED_NONE.load(Ordering::Relaxed));
        assert_eq!(mapped_bytes(), mapped - 8 * LEN);
        let mut byte = 0u8;
        for &p in &at {
            // SAFETY: a question of an address, which writes `byte` alone.
            let r = unsafe { libc::mincore(p as *mut libc::c_void, 4096, &mut byte) };
            assert_eq!(r, -1, "unmapped");
        }
    }

    /// The machine's reading moves with what the process writes, and is
    /// under the machine's memory.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_machines_memory_and_the_footprint_are_read() {
        let (total, before) = machine_memory().expect("both are read");
        let held = std::hint::black_box(vec![1u8; 64 << 20]);
        let (_, after) = machine_memory().expect("both are read");
        assert!(after >= before + (32 << 20), "{before} then {after}");
        assert!(after < total, "{after} of {total}");
        drop(held);
    }

    /// Memory with no file behind it keeps its bytes under both advices to
    /// drop its pages, and a mapped file lets its pages go to the same ones.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn memory_with_no_file_keeps_its_bytes_under_an_advice_to_drop_them() {
        use crate::bytes::{Bytes, MmapBytes};
        let bytes = vec![7u8; 4 * crate::bytes::os_page_size()];
        let path = std::env::temp_dir().join(format!("supdb-next-fileless-{}", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        for whole in [false, true] {
            let drop_in = |m: &MmapBytes| {
                assert_eq!(m.slice_at(0, bytes.len()).unwrap(), &bytes[..]);
                assert_eq!(m.mapped_share(0, bytes.len()), Some(1.0));
                match whole {
                    true => m.advise_dontneed(),
                    false => m.advise_dontneed_range(0, bytes.len()),
                }
                m.mapped_share(0, bytes.len())
            };
            let file = MmapBytes::open_store(&path).unwrap();
            assert_eq!(drop_in(&file), Some(0.0), "premise: the advice is taken");
            let m = map_of(&bytes).unwrap();
            assert_eq!(drop_in(&m), Some(1.0));
            assert_eq!(m.slice_at(0, bytes.len()).unwrap(), &bytes[..]);
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// An index's block, whose length is a doubling the next table of that
    /// size asks for, keeps its place in a full pool.
    #[test]
    fn a_full_pool_keeps_an_indexs_block() {
        const LEN: usize = 1 << 20;
        let pool = std::sync::Arc::new(BlockPool::new(16 * LEN, true));
        let src = Source::new(true, Some(pool.clone()));
        let round = |n: usize| {
            let p = src.alloc(n * LEN, false).unwrap();
            // SAFETY: from this source's `alloc` with this length.
            unsafe { src.free(p, n * LEN) };
        };
        round(16);
        assert_eq!(pool.counts().0, 16 * LEN, "premise: the index's, held");
        round(1);
        let takes = pool.counts().1;
        round(16);
        assert_eq!(pool.counts().1, takes + 1, "the next index's, taken");
    }

    /// A table's block finds room in a pool at its cap where longer blocks
    /// than an arena's stand, and as few of them as make it go, the longest first; a block
    /// longer than all held, or one the longer ones together leave no room,
    /// is not kept and moves nothing; and a pool that is off keeps none.
    #[test]
    fn a_full_pool_gives_up_its_longer_blocks_for_a_shorter() {
        const LEN: usize = 1 << 20;
        assert_eq!(4 * LEN, 1 << super::super::ARENA_SHIFT);
        let pool = std::sync::Arc::new(BlockPool::new(16 * LEN, true));
        let src = Source::new(true, Some(pool.clone()));
        let held = || {
            let mut l: Vec<usize> = pool.held().blocks().iter().map(|b| b.1 / LEN).collect();
            l.sort_unstable();
            l
        };
        let round = |lens: &[usize]| {
            let ps: Vec<_> = lens
                .iter()
                .map(|&n| (src.alloc(n * LEN, false).unwrap(), n * LEN))
                .collect();
            for (p, len) in ps {
                // SAFETY: from this source's `alloc` with this length.
                unsafe { src.free(p, len) };
            }
        };
        round(&[5, 6, 4]);
        assert_eq!(held(), [4, 5, 6], "premise: one short of the cap");
        round(&[7]);
        assert_eq!(held(), [4, 5, 6], "a longer block takes no place");
        round(&[1, 2]);
        assert_eq!(held(), [1, 2, 4, 5], "the longest went, and it alone");
        round(&[3, 3]);
        assert_eq!(held(), [1, 2, 3, 3, 4], "the next longest");
        assert_eq!(pool.counts().0, 13 * LEN, "the bytes held");
        round(&[2]);
        assert_eq!(held(), [1, 2, 3, 3, 4], "one of its own length is taken");
        round(&[3, 3, 3, 3]);
        let full = held();
        assert_eq!(full, [1, 2, 3, 3, 3, 4], "an arena's block stays");
        round(&[3; 6]);
        assert_eq!(held(), full, "no longer block stands, and nothing moves");
        pool.on.store(false, Ordering::Relaxed);
        round(&[1, 1]);
        assert!(held().len() < full.len(), "off, a pool keeps none");
        pool.on.store(true, Ordering::Relaxed);
    }

    /// The pool's held blocks by length (`Held`) answer every ask as the
    /// list they replaced did: the list kept here as the model, given and
    /// asked the same draws. `take` is the list's last block of the length
    /// (`rposition`), `take_least` its smallest fitting length's first
    /// block (`min_by_key` keeps the first of a tie) or else its largest
    /// length's last (`max_by_key` keeps the last), and a drain gives back
    /// every block once.
    #[test]
    fn the_held_blocks_by_length_answer_as_the_list_did() {
        #[derive(Default)]
        struct List(Vec<(usize, usize)>);
        impl List {
            fn take(&mut self, len: usize) -> Option<usize> {
                let i = self.0.iter().rposition(|&(_, n)| n == len)?;
                Some(self.0.remove(i).0)
            }
            fn take_least(&mut self, len: usize) -> Option<(usize, usize)> {
                let fits = self
                    .0
                    .iter()
                    .enumerate()
                    .filter(|&(_, &(_, n))| n >= len)
                    .min_by_key(|&(_, &(_, n))| n)
                    .map(|(i, _)| i);
                let i = fits.or_else(|| {
                    self.0
                        .iter()
                        .enumerate()
                        .max_by_key(|&(_, &(_, n))| n)
                        .map(|(i, _)| i)
                })?;
                Some(self.0.remove(i))
            }
        }
        // A few lengths, as a store has (an arena's block, a slab's, an
        // index's doublings), and asks of lengths no block has.
        const LENS: [usize; 6] = [4096, 8192, 65536, 1 << 20, 3 << 20, 4 << 20];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut draw = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n) as usize
        };
        let (mut held, mut list) = (Held::default(), List::default());
        let mut next = 0x1000usize;
        let (mut takes, mut leasts, mut misses) = (0, 0, 0);
        for step in 0..20_000 {
            match draw(10) {
                0..=3 => {
                    let len = LENS[draw(LENS.len() as u64)];
                    next += 0x1000;
                    held.give(next, len);
                    list.0.push((next, len));
                }
                4..=6 => {
                    let len = LENS[draw(LENS.len() as u64)] + draw(3) * 17;
                    let (a, b) = (held.take(len), list.take(len));
                    assert_eq!(a, b, "take({len}) at step {step}");
                    if a.is_some() {
                        takes += 1
                    } else {
                        misses += 1
                    }
                }
                7..=8 => {
                    let len = LENS[draw(LENS.len() as u64)] + draw(3) * 17;
                    let (a, b) = (held.take_least(len), list.take_least(len));
                    assert_eq!(a, b, "take_least({len}) at step {step}");
                    if a.is_some() {
                        leasts += 1
                    } else {
                        misses += 1
                    }
                }
                _ => {
                    let mut a = held.blocks();
                    let mut b = list.0.clone();
                    a.sort_unstable();
                    b.sort_unstable();
                    assert_eq!(a, b, "the blocks held at step {step}");
                    assert_eq!(held.len(), list.0.len());
                }
            }
            if step % 5_000 == 4_999 {
                let mut a = held.drain();
                let mut b = std::mem::take(&mut list.0);
                a.sort_unstable();
                b.sort_unstable();
                assert_eq!(a, b, "the drain at step {step}");
                assert_eq!(held.len(), 0);
            }
        }
        // The premise: each kind of answer was given, many times.
        assert!(
            takes > 1_000 && leasts > 1_000 && misses > 100,
            "{takes} {leasts} {misses}"
        );
    }

    /// A block of no bytes given to a pool is refused where assertions
    /// run: its length is the empty class's mark (`Held::stack`).
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a pool's block of no bytes")]
    fn a_pools_block_of_no_bytes_is_refused() {
        Held::default().give(0x1000, 0);
    }

    /// A length stands where its first ask put it, whatever was given
    /// first: two lengths of one class, the one asked for and missed
    /// before the other is given stays its class's first, and a length
    /// asked for and never given is entered all the same. Entered at a
    /// give, the given length was first.
    #[test]
    fn a_length_stands_where_its_first_ask_put_it() {
        let (asked, given) = (3 << 20, 4 << 20);
        assert_eq!(class(asked), class(given), "the premise: one class");
        let mut held = Held::default();
        assert_eq!(held.take(asked), None);
        held.give(0x1000, given);
        let k = &held.classes[class(asked)];
        assert_eq!(k.first.0, asked, "the length asked for first");
        assert_eq!(k.rest.len(), 1);
        assert_eq!(k.rest[0].0, given);
        assert_eq!(held.take(given), Some(0x1000));
        let lone = 1 << 17;
        assert_eq!(held.take(lone), None);
        assert_eq!(
            held.classes[class(lone)].first.0,
            lone,
            "entered at its ask"
        );
        assert_eq!(held.used.count_ones(), 2);
    }

    /// The store-buffering litmus of `Charge`: a block's bytes are added
    /// and the top read (`Charge::add`) while a landing sets the top and
    /// reads the bytes (`Charge::set_mark`), the two started together round
    /// after round, the block taking the table from under the new top to
    /// past it. The outcome the ordering forbids is a table past its top
    /// that neither marked full. Those missed of `rounds`. `FENCED` false is
    /// the pair relaxed (`Charge::add_in`, `Charge::set_mark_in`).
    fn charge_rounds<const FENCED: bool>(rounds: u64) -> u64 {
        use std::sync::atomic::AtomicPtr;
        use std::sync::Arc;
        const STOP: usize = usize::MAX;
        let store = Arc::new(AtomicUsize::new(0));
        // A round's charge, made fresh by the round and read by both sides
        // once the round is named.
        let cur: Arc<AtomicPtr<Charge>> = Arc::new(AtomicPtr::new(std::ptr::null_mut()));
        let go = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        let spin_to = |go: &AtomicUsize, r: usize| {
            let mut g = 0;
            litmus::until(|| {
                g = go.load(Ordering::Acquire);
                g == r || g == STOP
            });
            g
        };
        let side = |adds: bool| {
            let (cur, go, done) = (cur.clone(), go.clone(), done.clone());
            std::thread::spawn(move || {
                for r in 1.. {
                    if spin_to(&go, r) == STOP {
                        break;
                    }
                    // SAFETY: the round's charge, freed only once both
                    // sides have said they are done with it.
                    let c = unsafe { &*cur.load(Ordering::Acquire) };
                    if adds {
                        c.add_in::<FENCED>(8);
                    } else {
                        c.set_mark_in::<FENCED>(8);
                    }
                    done.fetch_add(1, Ordering::AcqRel);
                }
            })
        };
        let (adder, setter) = (side(true), side(false));
        let mut missed = 0;
        for r in 1..=rounds as usize {
            let c = Box::into_raw(Box::new(Charge::new(&store)));
            cur.store(c, Ordering::Release);
            done.store(0, Ordering::Relaxed);
            go.store(r, Ordering::Release);
            litmus::until(|| done.load(Ordering::Acquire) >= 2);
            // SAFETY: made above, and both sides are done with it.
            let c = unsafe { Box::from_raw(c) };
            assert_eq!(
                (c.bytes(), c.mark.load(Ordering::Relaxed)),
                (8, 8),
                "the round's premise"
            );
            missed += u64::from(!c.full());
            c.sub(8);
        }
        go.store(STOP, Ordering::Release);
        adder.join().unwrap();
        setter.join().unwrap();
        missed
    }

    #[test]
    fn a_block_past_a_top_set_beside_it_marks_the_table_full() {
        let _alone = litmus::alone();
        let missed = charge_rounds::<true>(litmus::ROUNDS);
        litmus::line(&format!(
            "charge: {} rounds, {missed} missed",
            litmus::ROUNDS
        ));
        // Not under qemu-user (`supdb_emulated`): it runs a guest's
        // sequentially consistent store as the host's plain one, with no
        // barrier before the load that follows, so on an x86 host the
        // top's setter reads past its own store: 125 to 391,958 rounds
        // missed in a million with the test alone under qemu-user 8.2,
        // and none on arm64 itself, where the store and the load are
        // ordered by the machine.
        if cfg!(supdb_emulated) {
            return;
        }
        assert_eq!(
            missed, 0,
            "a table past its top that neither its block nor the top's setter marked full"
        );
    }

    /// The pair relaxed: the setter's write of the top a plain store and its
    /// read of the count a plain load, which x86-64 and aarch64 both let pass
    /// the store, so the processors show a table past its top that neither
    /// side marked full. Rounds until some show it (`litmus::missed_of`).
    /// Under qemu-user and the cover and tsan groups' instrumentation the
    /// outcome is not asked for (`supdb_emulated`, `supdb_cover`,
    /// `supdb_tsan`), and the rounds still run.
    #[test]
    fn a_block_and_a_top_set_relaxed_can_miss_each_other() {
        let _alone = litmus::alone();
        let (ran, missed) = litmus::missed_of(20_000_000, charge_rounds::<false>);
        litmus::line(&format!("charge bare: {ran} rounds, {missed} missed"));
        #[cfg(not(any(supdb_emulated, supdb_cover, supdb_tsan)))]
        assert!(missed > 0, "the processors never showed the pair's outcome");
    }

    /// A source that populates hands out a zeroed block it maps with every
    /// page resident and zero, the pages made by writes before anything
    /// reads them; one that does not hands it out with no page touched, as
    /// a mapping is, so a probe's load maps the zero page; and a block not
    /// asked zeroed, or under `MAP_FROM`, is no business of the population.
    /// Read off `mincore`, which counts a page the mapping has a page for.
    /// Not under qemu-user (`supdb_emulated`), which answers
    /// `madvise(MADV_POPULATE_WRITE)` with success and passes nothing to
    /// the kernel: a populated block of 512 KiB read every page resident
    /// natively and none emulated. The native ARM leg runs it.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn a_populating_source_maps_a_zeroed_block_written_and_no_other() {
        let len = 4 * MAP_FROM;
        for (populate, zeroed, resident) in [(true, true, len), (false, true, 0), (true, false, 0)]
        {
            let src = Source::new(true, None).populated(populate);
            assert_eq!(src.clone().populates(), populate, "a clone keeps it");
            let p = src.alloc(len, zeroed).unwrap();
            assert_eq!(
                resident_of(p, len),
                resident,
                "populate {populate}, zeroed {zeroed}"
            );
            if zeroed {
                // SAFETY: `len` bytes just allocated.
                let s = unsafe { std::slice::from_raw_parts(p, len) };
                assert!(s.iter().all(|&b| b == 0), "populate {populate}: not zeroed");
            }
            // SAFETY: from this source's `alloc` with this length.
            unsafe { src.free(p, len) };
        }
        let small = Source::new(true, None).populated(true);
        let p = small.alloc(MAP_FROM / 2, true).unwrap();
        // SAFETY: the bytes just allocated, from the heap under `MAP_FROM`.
        let s = unsafe { std::slice::from_raw_parts(p, MAP_FROM / 2) };
        assert!(s.iter().all(|&b| b == 0), "a heap block zeroed");
        // SAFETY: as above.
        unsafe { small.free(p, MAP_FROM / 2) };
    }

    /// The mapping a huge block is cut from is trimmed to the first multiple
    /// of `HUGE` in it, whatever address the kernel gave: the bytes kept
    /// start there, and the bytes before and after them are the excess,
    /// none past the mapping's end.
    #[test]
    fn a_huge_mapping_is_cut_at_the_first_multiple_of_a_huge_page() {
        let len = 2 * HUGE;
        for p in [0x4000_0000usize, 0x4000_1000, 0x401f_f000, 0x4010_0000] {
            let (a, head, tail) = huge_trim(p);
            assert_eq!(a % HUGE, 0, "{p:#x}");
            assert!(a >= p && a < p + HUGE, "{p:#x}: the first multiple");
            assert_eq!(head, a - p, "{p:#x}");
            assert_eq!(head + len + tail, len + HUGE, "{p:#x}: the whole mapping");
        }
    }

    /// A huge source maps a block of `HUGE` bytes or more at an address a
    /// multiple of `HUGE`, advised onto huge pages, writable to its last
    /// byte, and neither takes such a block from its pool nor gives one to
    /// it; a block under `HUGE` from it, and every block of a source that is
    /// not huge, are as they were. Where the kernel has no huge pages the
    /// advice is refused and the flag absent, and under qemu-user
    /// (`supdb_emulated`) the advice is answered and passed to no kernel,
    /// so the flag is read only where a kernel keeps the setting; where
    /// the block is cut and what the pool holds are the source's own and
    /// are held everywhere.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_huge_source_maps_its_large_blocks_aligned_and_advised_and_pools_none() {
        let thp = !cfg!(supdb_emulated)
            && std::path::Path::new("/sys/kernel/mm/transparent_hugepage/enabled").exists();
        let len = 2 * HUGE;
        let pool = std::sync::Arc::new(BlockPool::new(4 * len, true));
        let huge = Source::new(true, Some(pool.clone())).huge(true);
        let plain = Source::new(true, Some(pool.clone()));
        // A plain block given to the pool, which a huge source must not take.
        let q = plain.alloc(len, false).unwrap();
        // SAFETY: from this source's `alloc` with this length.
        unsafe { plain.free(q, len) };
        assert_eq!(pool.held().len(), 1, "a plain block pooled");
        let p = huge.alloc(len, false).unwrap();
        assert_ne!(p, q, "a huge block taken from the pool");
        assert_eq!(p as usize % HUGE, 0, "a huge block aligned");
        if thp {
            assert!(vm_flags(p).split_whitespace().any(|f| f == "hg"), "advised");
        }
        // SAFETY: `len` bytes just mapped.
        let s = unsafe { std::slice::from_raw_parts_mut(p, len) };
        s[0] = 1;
        s[len - 1] = 2;
        assert_eq!((s[0], s[len - 1]), (1, 2));
        // SAFETY: from this source's `alloc` with this length.
        unsafe { huge.free(p, len) };
        assert_eq!(pool.held().len(), 1, "a huge block given to the pool");
        // A block under `HUGE` from the huge source is the pool's as any.
        let small = huge.alloc(HUGE / 2, false).unwrap();
        if thp {
            assert!(
                !vm_flags(small).split_whitespace().any(|f| f == "hg"),
                "small advised"
            );
        }
        // SAFETY: as above.
        unsafe { huge.free(small, HUGE / 2) };
        assert_eq!(pool.held().len(), 2, "a small block pooled");
        let r = plain.alloc(len, false).unwrap();
        assert_eq!(r, q, "the plain block, from the pool");
        if thp {
            assert!(
                !vm_flags(r).split_whitespace().any(|f| f == "hg"),
                "plain advised"
            );
        }
        // SAFETY: as above.
        unsafe { plain.free(r, len) };
    }

    /// A petabyte: past any process's address space on the machines the
    /// gate runs (47 bits of user space on x86-64, 48 on arm64), so the
    /// kernel refuses a mapping of it and the allocator answers null
    /// whatever the overcommit policy.
    const PAST_ANY: usize = 1 << 50;

    /// A mapping the kernel refuses is `None` from the primitive, with
    /// `errno` left for the caller, and the error of the kernel's kind
    /// from `alloc`, with nothing counted as mapped; a null of the
    /// allocator's is `OutOfMemory`; the refusals are real ones, a size no
    /// kernel maps.
    #[test]
    fn a_refused_mapping_and_a_null_are_errors() {
        assert!(map(PAST_ANY).is_none(), "map");
        let e = std::io::Error::last_os_error();
        assert_eq!(e.raw_os_error(), Some(libc::ENOMEM), "errno left: {e}");
        assert!(map_huge(PAST_ANY).is_none(), "map_huge");
        let e = alloc(PAST_ANY, false, true).expect_err("a mapping refused");
        assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory, "{e}");
        assert!(e.to_string().contains("refused"), "{e}");
        let e = alloc(PAST_ANY, true, false).expect_err("a null");
        assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory, "{e}");
        let e = alloc_huge(PAST_ANY).expect_err("a huge mapping refused");
        assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory, "{e}");
        let src = Source::new(true, None).huge(true);
        assert!(src.alloc(PAST_ANY, false).is_err(), "a source's huge block");
        let src = Source::new(true, None);
        assert!(
            src.alloc(PAST_ANY, false).is_err(),
            "a source's mapped block"
        );
        assert!(Slab::new(64, PAST_ANY / 64).is_err(), "a slab's block");
    }

    /// A growth the kernel refuses leaves the block where it was, the
    /// caller's still, its bytes as they were: `mremap` between mappings,
    /// and a fresh block for one from the allocator.
    #[test]
    fn a_refused_growth_leaves_the_block_as_it_was() {
        for (len, mapped) in [(MAP_FROM, true), (4096, false)] {
            let p = alloc(len, true, mapped).unwrap();
            // SAFETY: `len` bytes just allocated.
            unsafe { p.write(9) };
            // SAFETY: from `alloc` with these arguments, one byte used.
            let r = unsafe { regrow(p, len, PAST_ANY, 1, mapped) };
            assert!(r.is_err(), "{len} {mapped}: refused");
            // SAFETY: the block is still the caller's after a refusal.
            assert_eq!(unsafe { p.read() }, 9, "{len} {mapped}: its bytes kept");
            // SAFETY: as above, freed as it was made.
            unsafe { free(p, len, mapped) };
        }
    }

    /// A job's array whose mapping the kernel refuses goes on as the
    /// allocator's, its values kept, and counts the fallback; refused at
    /// its first mapping and at a growth of one.
    #[test]
    fn a_jobs_array_refused_its_mapping_goes_on_from_the_heap() {
        let before = job_fallbacks();
        // Its first mapping, asked for past any address space: the
        // kernel's own refusal.
        let mut v: BigVec<u8> = BigVec::new(Site::Test, true);
        v.extend_from_slice(&[1, 2, 3]);
        assert!(!v.become_mapping(PAST_ANY), "refused");
        assert!(
            !v.is_mapped() && v[..] == [1, 2, 3],
            "the values where they were"
        );
        v.push(4);
        assert_eq!(v[..], [1, 2, 3, 4], "and it goes on");
        // A growth of a mapping, refused.
        let mut w: BigVec<u64> = BigVec::with_capacity(MAP_FROM / 8, Site::Test, true);
        assert!(w.is_mapped(), "the premise, a mapping");
        w.extend_from_slice(&[5, 6, 7]);
        REFUSE_JOB_MAPS.with(|c| c.set(1));
        w.grow_map(2 * w.cap);
        assert!(
            !w.is_mapped() && w[..] == [5, 6, 7],
            "its values on the heap"
        );
        w.push(8);
        w.resize(5, 9);
        assert_eq!(w[..], [5, 6, 7, 8, 9]);
        assert!(job_fallbacks() >= before + 2, "both counted");
    }

    /// A test's refusal names its roles and ways, lets the first `after`
    /// through, refuses the `times` after them and nothing more, and counts
    /// what it refused; one never armed refuses nothing.
    #[test]
    fn a_refusal_refuses_what_it_names_and_no_more() {
        let r = Refusal::default();
        assert!(r.ask(FOR_ARENA, BY_MAP).is_ok(), "unarmed");
        r.arm(FOR_ARENA, BY_MAP, 1, 2);
        assert!(r.ask(FOR_SLAB, BY_MAP).is_ok(), "another role");
        assert!(r.ask(FOR_ARENA, BY_HEAP).is_ok(), "another way");
        assert!(r.ask(FOR_ARENA, BY_MAP).is_ok(), "the first, let through");
        assert!(r.ask(FOR_ARENA, BY_MAP).is_err(), "the second");
        assert!(r.ask(FOR_ARENA, BY_MAP).is_err(), "the third");
        assert!(r.ask(FOR_ARENA, BY_MAP).is_ok(), "no more");
        assert_eq!(r.refused(), 2);
        let pool = std::sync::Arc::new(BlockPool::new(0, false));
        let src = Source::new(true, Some(pool.clone())).role(FOR_INDEX);
        pool.refusal.arm(FOR_INDEX, BY_HEAP, 0, 1);
        let p = src.alloc(MAP_FROM, false).expect("a mapping, not named");
        // SAFETY: from this source's `alloc` with this length.
        unsafe { src.free(p, MAP_FROM) };
        let e = src.alloc(64, false).expect_err("a heap block, named");
        assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory, "{e}");
        assert_eq!(pool.refusal.refused(), 1);
    }

    /// A block of either kind is cache-line aligned, zero where asked,
    /// writable through, and given back; a block under `MAP_FROM` is never
    /// a mapping, however the option reads. The counter is the process's,
    /// moved by every store the binary's other tests run beside this one,
    /// so it is held in the single-test binary (`tests/mapped.rs`) and not
    /// here.
    #[test]
    fn blocks_of_both_kinds_are_aligned_zeroed_and_freed() {
        for &(len, zeroed, mapped) in &[
            (MAP_FROM, true, true),
            (MAP_FROM + 4096, false, true),
            (MAP_FROM - 64, true, true),
            (64usize, true, false),
            (MAP_FROM, false, false),
        ] {
            let p = alloc(len, zeroed, mapped).unwrap();
            assert_eq!(p as usize % ALIGN, 0, "{len} {zeroed} {mapped}");
            // SAFETY: `len` bytes just allocated.
            let s = unsafe { std::slice::from_raw_parts_mut(p, len) };
            if zeroed {
                assert!(s.iter().all(|&b| b == 0), "{len} {mapped}: not zeroed");
            }
            s[0] = 1;
            s[len - 1] = 2;
            assert_eq!((s[0], s[len - 1]), (1, 2));
            // SAFETY: from `alloc` with these arguments, read no more.
            unsafe { free(p, len, mapped) };
        }
        assert!(maps(MAP_FROM, true));
        assert!(!maps(MAP_FROM - 1, true));
        assert!(!maps(MAP_FROM, false));
    }

    /// A pool gives back a block it holds only for a request of the same
    /// length, the most recently given first, with the bytes its last owner
    /// wrote unless the request asks for zeros, and the same address; it
    /// holds no more than its cap, the block past it unmapped as without a
    /// pool; off, it keeps nothing and has given back what it held; and a
    /// block under `MAP_FROM` or of a source that does not map never
    /// reaches it. Its counts are its own, so they are held exactly here,
    /// where the process's mapped bytes are not (`tests/mapped.rs`).
    /// The census's list of pools holds the pools alive and no more: ten
    /// thousand made and dropped leave it no longer than the tests beside
    /// this one have stores open, where each stayed for the process's life.
    #[test]
    fn a_pool_dropped_leaves_the_list_of_pools() {
        for _ in 0..10_000 {
            drop(BlockPool::joined(4, true));
        }
        let kept = BlockPool::joined(4, true);
        let listed = POOLS.lock().unwrap_or_else(|e| e.into_inner()).len();
        assert!(
            listed < 5_000,
            "{listed} pools listed after ten thousand were dropped"
        );
        drop(kept);
    }

    #[test]
    fn a_pool_gives_a_block_back_to_its_length_and_keeps_its_cap() {
        const LEN: usize = 4 * MAP_FROM;
        let pool = std::sync::Arc::new(BlockPool::new(2 * LEN + MAP_FROM, true));
        let src = Source::new(true, Some(pool.clone()));
        let a = src.alloc(LEN, false).unwrap();
        let b = src.alloc(LEN, false).unwrap();
        let c = src.alloc(MAP_FROM, false).unwrap();
        // SAFETY: blocks of these lengths, just allocated.
        unsafe {
            a.write(7);
            b.write(8);
            c.write(9);
        }
        assert_eq!(pool.counts(), (0, 0, 0), "nothing given yet");
        assert_eq!(
            pool.misses(),
            (3, 2 * LEN + MAP_FROM),
            "an empty pool's three blocks mapped fresh"
        );
        // SAFETY: from this source with these lengths, read no more here.
        unsafe {
            src.free(a, LEN);
            src.free(b, LEN);
            src.free(c, MAP_FROM);
        }
        assert_eq!(pool.counts(), (2 * LEN + MAP_FROM, 0, 3), "all three held");
        // A fourth over the cap: unmapped, not held.
        let d = src.alloc(MAP_FROM, false).unwrap();
        assert_eq!(pool.counts().1, 1, "the third block given back out");
        assert_eq!(pool.misses().0, 3, "a block taken is no miss");
        assert_eq!(d, c, "the same block");
        // SAFETY: as above.
        assert_eq!(unsafe { d.read() }, 9, "what its last owner wrote");
        let e = alloc(MAP_FROM, false, true).unwrap();
        // SAFETY: as above.
        unsafe {
            src.free(d, MAP_FROM);
            src.free(e, MAP_FROM);
        }
        assert_eq!(
            pool.counts(),
            (2 * LEN + MAP_FROM, 1, 4),
            "the pool full, the block past its cap unmapped"
        );
        // The most recent of a length first, and zeroed where asked.
        let f = src.alloc(LEN, true).unwrap();
        assert_eq!(f, b, "the block given last");
        // SAFETY: a block of `LEN` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(f, LEN) };
        assert!(bytes.iter().all(|&x| x == 0), "zeroed where asked");
        // No block of a length it does not hold, longer or shorter: a
        // longer block given out would be freed at the shorter length.
        let g = src.alloc(2 * LEN, false).unwrap();
        assert_eq!(pool.counts().1, 2, "no block of twice the length");
        let short = src.alloc(2 * MAP_FROM, false).unwrap();
        assert_eq!(pool.counts().1, 2, "no block of a shorter length");
        // SAFETY: as above.
        unsafe { src.free(short, 2 * MAP_FROM) };
        assert_eq!(pool.counts().2, 5, "the short block held at its own length");
        let again = src.alloc(2 * MAP_FROM, false).unwrap();
        assert_eq!(again, short, "and given back at it");
        assert_eq!(
            pool.misses(),
            (5, 2 * LEN + MAP_FROM + 2 * LEN + 2 * MAP_FROM),
            "the lengths it held none of, mapped fresh, and none it held"
        );
        // SAFETY: as above.
        unsafe { src.free(again, 2 * MAP_FROM) };
        // A block too small to map, and a source that does not map.
        let small = Source::new(true, Some(pool.clone()));
        let h = small.alloc(64, false).unwrap();
        let unmapped = Source::new(false, Some(pool.clone()));
        let i = unmapped.alloc(LEN, false).unwrap();
        assert_eq!(pool.misses().0, 5, "a block the pool never sees is no miss");
        let held = pool.counts();
        // SAFETY: as above.
        unsafe {
            small.free(h, 64);
            unmapped.free(i, LEN);
        }
        assert_eq!(pool.counts(), held, "neither reaches the pool");
        // A cap that comes down gives back what is past it, and holds the
        // blocks after it to itself; at what is held it gives none back.
        pool.set_cap(held.0);
        assert_eq!(pool.counts().0, held.0, "none past the cap");
        pool.set_cap(held.0 - 1);
        assert_eq!(pool.counts().0, 0, "past the new cap, gone back");
        assert!(held.0 > MAP_FROM, "a block fits the new cap");
        // SAFETY: a block just allocated, read by nobody.
        unsafe { src.free(alloc(MAP_FROM, false, true).unwrap(), MAP_FROM) };
        assert_eq!(pool.counts().0, MAP_FROM, "and one under it is kept");
        // Off: nothing kept, and what it held gone back.
        pool.set_on(false);
        assert!(!pool.is_on());
        assert_eq!(pool.counts().0, 0, "the held blocks unmapped");
        // SAFETY: as above.
        unsafe {
            src.free(f, LEN);
            src.free(g, 2 * LEN);
        }
        assert_eq!(pool.counts().0, 0, "nothing kept while off");
        pool.set_on(true);
        let j = src.alloc(LEN, false).unwrap();
        // SAFETY: as above.
        unsafe { src.free(j, LEN) };
        assert_eq!(pool.counts().0, LEN, "on again, held again");
        drop(src);
        drop(pool);
    }

    /// A block refused ends `stock`, and is no failure: what it was to make is
    /// made at a later ask.
    #[cfg(feature = "testing")]
    #[test]
    fn a_stocked_block_refused_is_made_at_a_later_ask() {
        let pool = BlockPool::new(4 * HUGE, true);
        pool.refusal.arm(FOR_ARENA, BY_HUGE, 1, 1);
        for held in [1, 3] {
            pool.stock(HUGE, 3, || true);
            assert_eq!((pool.counts().0, pool.made()), (held * HUGE, held));
        }
        assert_eq!(pool.refusal.refused(), 1);
    }

    /// A writer waits for two slow huge pages in a row and no more: the next
    /// block is mapped for small ones. One alone is forgotten at the next that
    /// comes soon, and not at a block that came soon because it got none. A
    /// block is told to have come whole where every page of it is in memory,
    /// and not where some are.
    #[cfg(all(target_os = "linux", feature = "testing"))]
    #[test]
    fn two_huge_pages_slow_to_come_are_the_last_a_writer_waits_for() {
        let pool = std::sync::Arc::new(BlockPool::new(4 * HUGE, true));
        let src = Source::new(true, Some(pool.clone())).role(FOR_ARENA);
        pool.large.store(true, Ordering::Relaxed);
        let (p, _) = src.alloc_told(HUGE, true).unwrap();
        // SAFETY: the block just mapped, this test's alone.
        unsafe { populate_write(p, HUGE) };
        let slow = HUGE_WAIT + std::time::Duration::from_nanos(1);
        // Under the emulator no block reads as whole, so the page between the
        // two slow ones begins nothing anew.
        let anew = !cfg!(supdb_emulated);
        for (took, large) in [(slow, true), (HUGE_WAIT, true), (slow, anew)] {
            let whole = src.came_whole(p, HUGE, took);
            assert_eq!((whole, pool.large()), (!cfg!(supdb_emulated), large));
        }
        // One that got no such page says nothing of how long one takes.
        let (none, _) = src.alloc_told(HUGE, false).unwrap();
        assert!(!src.came_whole(none, HUGE, HUGE_WAIT));
        let whole = src.came_whole(p, HUGE, slow);
        assert_eq!((whole, pool.large()), (!cfg!(supdb_emulated), false));
        // SAFETY: from this source with this length, read no more here.
        unsafe { src.free(none, HUGE) };
        pool.refusal.arm(FOR_ARENA, BY_HUGE, 0, u64::MAX);
        let (q, _) = src.alloc_told(HUGE, true).unwrap();
        assert_eq!(pool.refusal.refused(), 0);
        // Small pages whatever the kernel gives unasked
        // (`transparent_hugepage/enabled` at `always`).
        // SAFETY: the block just mapped, advice alone.
        unsafe { libc::madvise(q.cast(), HUGE, libc::MADV_NOHUGEPAGE) };
        for touched in [0, MAP_FROM] {
            // SAFETY: as above.
            unsafe { populate_write(q, touched) };
            assert!(!src.came_whole(q, HUGE, slow), "{touched} bytes touched");
        }
        // SAFETY: from this source with this length, read no more here.
        unsafe {
            src.free(p, HUGE);
            src.free(q, HUGE);
        }
    }

    /// A processor is taken for quick about a huge page by the name of its
    /// maker, which is read as the kernel reads it.
    #[test]
    fn a_processor_is_taken_for_quick_about_a_huge_page_by_its_maker() {
        for (maker, quick) in [
            (b"AuthenticAMD", true),
            (b"GenuineIntel", false),
            (b"HygonGenuine", false),
            (&[0; 12], false),
        ] {
            assert_eq!(zeroes_soon(maker), quick, "{}", maker.escape_ascii());
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64", not(miri)))]
        {
            let said = std::fs::read_to_string("/proc/cpuinfo").unwrap();
            let id = said.lines().find(|l| l.starts_with("vendor_id")).unwrap();
            assert!(id.as_bytes().ends_with(&maker()), "{id}");
            assert_eq!(huge_is_cheap(), id.ends_with("AuthenticAMD"));
            assert_eq!(BlockPool::new(0, true).large(), huge_is_cheap());
        }
    }

    /// `stock` makes the blocks a pool is short of what is asked ready, and
    /// none past those, past what the pool keeps, while it is off, or once
    /// none is wanted. A block it made is handed out as one whose pages are
    /// all there, and one mapped at the ask as one whose are not.
    #[test]
    fn a_pool_is_stocked_to_what_is_asked_and_no_further() {
        const LEN: usize = HUGE;
        let pool = std::sync::Arc::new(BlockPool::new(3 * LEN + MAP_FROM, true));
        for (ready, held) in [(1, 1), (1, 1), (2, 2), (9, 3), (1, 3)] {
            pool.stock(LEN, ready, || true);
            assert_eq!(pool.counts(), (held * LEN, 0, 0), "{ready} asked for");
            assert_eq!(pool.made(), held, "{ready} asked for: made for nothing");
        }
        pool.set_on(false);
        pool.stock(LEN, 2, || true);
        assert_eq!((pool.counts().0, pool.made()), (0, 3), "made while off");
        pool.set_on(true);
        let asked = std::cell::Cell::new(0);
        pool.stock(LEN, 3, || asked.replace(asked.get() + 1) < 2);
        assert_eq!(pool.counts().0, 2 * LEN, "made once none is wanted");
        assert_eq!(pool.made(), 5);
        let src = Source::new(true, Some(pool.clone()));
        let (p, fresh) = src.alloc_told(LEN, false).unwrap();
        assert!(!fresh, "a block made ahead");
        let (q, other) = src.alloc_told(2 * LEN, false).unwrap();
        assert!(other, "a block of a length nobody made");
        assert_eq!((pool.counts().1, pool.misses()), (1, (1, 2 * LEN)));
        #[cfg(all(target_os = "linux", not(supdb_emulated)))]
        assert_eq!((resident_of(p, LEN), resident_of(q, 2 * LEN)), (LEN, 0));
        // SAFETY: from this source with these lengths, read no more here.
        unsafe {
            src.free(p, LEN);
            src.free(q, 2 * LEN);
        }
    }

    /// Whether the pool is on is asked under the lock its blocks leave
    /// under: a give that waits for that lock while the pool is turned off
    /// keeps nothing.
    #[test]
    fn a_pool_turned_off_beside_a_give_keeps_nothing() {
        let pool = BlockPool::new(4 * MAP_FROM, true);
        for round in 0..50 {
            pool.set_on(true);
            let held = pool.held();
            let begun = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|s| {
                let giver = s.spawn(|| {
                    let p = alloc(MAP_FROM, false, true).unwrap();
                    begun.store(true, Ordering::Release);
                    let kept = pool.give(p, MAP_FROM);
                    if !kept {
                        // SAFETY: mapped above, and nobody's but this thread's.
                        unsafe { free(p, MAP_FROM, true) };
                    }
                    kept
                });
                // Until it asks for the lock, as near as another thread can
                // tell: a give that comes later sees the pool off as it is.
                while !begun.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                for _ in 0..200 {
                    std::thread::yield_now();
                }
                // What `set_on` does before it waits for the lock itself.
                pool.on.store(false, Ordering::Relaxed);
                drop(held);
                assert!(!giver.join().unwrap(), "round {round}: kept while off");
            });
            assert_eq!(pool.counts().0, 0, "round {round}");
        }
    }

    /// A `BigVec` holds what a `Vec` fed the same calls holds, through
    /// every growth: a `Vec` itself until its buffer would be `MAP_FROM`
    /// bytes, then a mapping through the mapping's own growths where the
    /// setting says so, and a `Vec` to the end where it does not.
    #[test]
    fn a_bigvec_is_a_vec_through_every_growth() {
        for mapped in [true, false] {
            let mut b: BigVec<(u64, u64, u32)> = BigVec::new(Site::Test, mapped);
            let mut v: Vec<(u64, u64, u32)> = Vec::new();
            assert!(b.is_empty() && !b.is_mapped() && b.capacity() == 0);
            assert_eq!(&b[..], &v[..]);
            let mut was_heap = false;
            let mut grew_mapped = 0;
            for i in 0..40_000u64 {
                let before = (b.capacity(), b.is_mapped());
                b.push((i, !i, i as u32));
                v.push((i, !i, i as u32));
                if b.capacity() != before.0 {
                    if before.1 {
                        grew_mapped += 1;
                    }
                    was_heap |= !b.is_mapped();
                    assert_eq!(&b[..], &v[..], "after a growth to {}", b.capacity());
                    assert_eq!(
                        b.is_mapped(),
                        maps(b.capacity() * 24, mapped),
                        "a mapping from MAP_FROM on, and only there"
                    );
                    if !b.is_mapped() {
                        assert_eq!(b.capacity(), v.capacity(), "a `Vec` while it is one");
                    }
                }
            }
            assert_eq!(&b[..], &v[..]);
            assert_eq!(b.is_mapped(), mapped, "960 KB of values");
            assert_eq!(
                live()
                    .iter()
                    .any(|&(a, n)| a == b.as_ptr() as usize && n == b.capacity() * 24),
                mapped,
                "a mapped buffer is listed for the resident count"
            );
            assert!(was_heap, "the first buffers are the allocator's");
            if mapped {
                // Grown as one, and by doubling: three growths from the
                // eight thousand values it was mapped with to these, where
                // a growth a push would be thirty thousand moves.
                assert!(
                    (2..=4).contains(&grew_mapped),
                    "a mapping grown as one, by doubling: {grew_mapped}"
                );
            }
            b.extend_from_slice(&v[..1000]);
            v.extend_from_within(..1000);
            assert_eq!(&b[..], &v[..]);
            b.resize(120_000, (7, 7, 7));
            v.resize(120_000, (7, 7, 7));
            assert_eq!(&b[..], &v[..], "a resize past the room");
            b.reserve(200_000);
            assert!(b.capacity() >= 320_000 && b.len() == 120_000);
            assert_eq!(&b[..], &v[..], "a reserve keeps the values");
            b[3].0 = 99;
            v[3].0 = 99;
            b.resize(10, (0, 0, 0));
            v.resize(10, (0, 0, 0));
            assert_eq!(&b[..], &v[..], "a resize that cuts short");
            let cap = b.capacity();
            b.clear();
            assert!(
                b.is_empty() && b.capacity() == cap,
                "clear keeps the buffer"
            );
            b.push((1, 2, 3));
            assert_eq!(&b[..], &[(1, 2, 3)]);
        }
        // Room asked for up front is one buffer of that size, a mapping
        // from the start where it is large, and nothing of it is touched;
        // and each way into a mapping from a `Vec` -- a slice appended, a
        // resize, a reserve -- carries the values across.
        let big: BigVec<u64> = BigVec::with_capacity(MAP_FROM / 8, Site::Test, true);
        assert!(big.is_mapped() && big.capacity() == MAP_FROM / 8 && big.is_empty());
        let small: BigVec<u8> = BigVec::with_capacity(100, Site::Test, true);
        assert!(!small.is_mapped() && small.capacity() >= 100);
        let seed: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let mut by_slice: BigVec<u8> = BigVec::new(Site::Test, true);
        by_slice.extend_from_slice(&seed);
        assert!(!by_slice.is_mapped());
        by_slice.extend_from_slice(&vec![9u8; MAP_FROM]);
        assert!(by_slice.is_mapped() && by_slice.len() == 1000 + MAP_FROM);
        assert!(by_slice[..1000] == seed[..] && by_slice[1000..].iter().all(|&x| x == 9));
        let mut by_resize: BigVec<u8> = BigVec::new(Site::Test, true);
        by_resize.extend_from_slice(&seed);
        by_resize.resize(MAP_FROM, 5);
        assert!(by_resize.is_mapped() && by_resize.len() == MAP_FROM);
        assert!(by_resize[..1000] == seed[..] && by_resize[1000..].iter().all(|&x| x == 5));
        let mut by_reserve: BigVec<u8> = BigVec::new(Site::Test, true);
        by_reserve.extend_from_slice(&seed);
        by_reserve.reserve(MAP_FROM);
        assert!(by_reserve.is_mapped() && by_reserve.capacity() >= 1000 + MAP_FROM);
        assert!(by_reserve[..] == seed[..]);
    }

    /// A slab hands out as many cells as it has and no more, each its own
    /// range of the block, aligned and as long as asked or longer; a cell
    /// handed back is the next handed out, with what its holder left in
    /// it; and the block outlives the slab for as long as a cell is held.
    #[test]
    fn a_slabs_cells_are_disjoint_and_come_back() {
        let slab = Slab::new(2240, 300).unwrap();
        let mut cells: Vec<SlabCell> = (0..300).map(|_| slab.take().unwrap()).collect();
        assert!(slab.take().is_none(), "every cell is out");
        let mut at: Vec<usize> = cells.iter().map(|c| c.as_ptr() as usize).collect();
        at.sort_unstable();
        assert!(at.iter().all(|a| a % ALIGN == 0), "aligned to a cache line");
        assert!(
            cells
                .iter()
                .all(|c| c.len() >= 2240 && c.len() % ALIGN == 0),
            "as long as asked, in whole cache lines"
        );
        assert!(
            at.windows(2).all(|w| w[1] - w[0] >= cells[0].len()),
            "no cell overlaps the next"
        );
        for (n, c) in cells.iter().enumerate() {
            // SAFETY: the cell's own `len` bytes, held by this test alone.
            let s = unsafe { std::slice::from_raw_parts_mut(c.as_ptr(), c.len()) };
            assert!(s.iter().all(|&b| b == 0), "zero at its first use");
            s.fill(n as u8);
        }
        for (n, c) in cells.iter().enumerate() {
            // SAFETY: as above.
            let s = unsafe { std::slice::from_raw_parts(c.as_ptr(), c.len()) };
            assert!(s.iter().all(|&b| b == n as u8), "cell {n} kept its bytes");
        }
        let back = cells.pop().unwrap();
        let (was, fill) = (back.as_ptr() as usize, 299usize as u8);
        drop(back);
        let again = slab.take().expect("the cell handed back");
        assert_eq!(again.as_ptr() as usize, was, "handed out again");
        // SAFETY: the cell's own bytes.
        assert_eq!(unsafe { *again.as_ptr() }, fill, "as its holder left it");
        assert!(slab.take().is_none());
        // The slab gone, a held cell still reads and writes its bytes.
        drop(slab);
        // SAFETY: the cell's own bytes, the block alive while it is held.
        unsafe { again.as_ptr().write(7) };
        assert_eq!(unsafe { *again.as_ptr() }, 7);
        drop(again);
        drop(cells);
        // A slab under `MAP_FROM` is the allocator's, and works the same.
        let small = Slab::new(100, 3).unwrap();
        let a = small.take().unwrap();
        let b = small.take().unwrap();
        assert!(a.len() == 128 && b.as_ptr() as usize - a.as_ptr() as usize == 128);
    }

    /// A block grown keeps its bytes, mapping to mapping, allocator to
    /// mapping and allocator to allocator.
    #[test]
    fn a_block_grown_keeps_its_bytes() {
        // Lengths no other test's blocks have, since the registry is the
        // process's and an address a block left is the next one's to take.
        for &(old, new, mapped) in &[
            (MAP_FROM + 3 * 4096, 4 * MAP_FROM + 5 * 4096, true),
            (4096usize + 64, MAP_FROM + 7 * 4096, true),
            (4096 + 128, 8192 + 64, true),
            (MAP_FROM + 9 * 4096, 2 * MAP_FROM + 11 * 4096, false),
        ] {
            let p = alloc(old, false, mapped).unwrap();
            // SAFETY: `old` bytes just allocated.
            let s = unsafe { std::slice::from_raw_parts_mut(p, old) };
            for (i, b) in s.iter_mut().enumerate() {
                *b = (i % 251) as u8;
            }
            // SAFETY: from `alloc` with these arguments, `p` read no more.
            let q = unsafe { regrow(p, old, new, old, mapped).unwrap() };
            assert_eq!(q as usize % ALIGN, 0);
            // The registry the resident count walks names the block as it
            // is now, and no longer as it was.
            assert_eq!(
                live().iter().any(|&(a, n)| a == q as usize && n == new),
                maps(new, mapped),
                "{old} -> {new} {mapped}: the grown block listed"
            );
            assert!(
                !live().iter().any(|&(a, n)| a == p as usize && n == old),
                "{old} -> {new} {mapped}: the old block still listed"
            );
            // SAFETY: `new` bytes, the first `old` written.
            let t = unsafe { std::slice::from_raw_parts_mut(q, new) };
            assert!(
                t[..old]
                    .iter()
                    .enumerate()
                    .all(|(i, &b)| b == (i % 251) as u8),
                "{old} -> {new} {mapped}"
            );
            t[new - 1] = 1;
            // SAFETY: from `regrow` with this length, read no more.
            unsafe { free(q, new, mapped) };
        }
    }

    /// The census by length counts a mapped block at its length while it
    /// lives, its touched pages as its resident bytes, and as idle while a
    /// pool holds it, a store's block pool and the jobs' pool alike; and
    /// not at all once it is unmapped. Lengths no other test's blocks have,
    /// since the registry is the process's.
    #[test]
    fn the_census_by_length_counts_each_block_where_it_stands() {
        let at = |len: usize| {
            by_length()
                .into_iter()
                .find(|e| e.0 == len)
                .map_or((0, 0, 0), |e| (e.1, e.2, e.3))
        };
        let len = MAP_FROM + 13 * 4096;
        assert_eq!(at(len), (0, 0, 0), "no block of the length yet");
        // Joined as a store's pool is, where the store makes it.
        let pool = BlockPool::joined(4 * len, true);
        let src = Source::new(true, Some(pool.clone()));
        let a = src.alloc(len, false).unwrap();
        let b = src.alloc(len, false).unwrap();
        // SAFETY: `len` bytes just mapped, three of their pages written.
        unsafe {
            for i in 0..3 {
                *a.add(i * 4096) = 1;
            }
        }
        let touched = if cfg!(target_os = "linux") {
            3 * 4096
        } else {
            2 * len
        };
        assert_eq!(at(len), (2, touched, 0), "two blocks, three pages touched");
        // SAFETY: from this source with this length, read no more.
        unsafe { src.free(a, len) };
        assert_eq!(pool.counts().0, len, "the pool kept it");
        assert_eq!(at(len), (2, touched, 1), "kept, and so idle");
        let c = src.alloc(len, false).unwrap();
        assert_eq!(c, a, "the kept block taken again");
        assert_eq!(at(len), (2, touched, 0), "in a table's hands again");
        pool.set_on(false);
        // SAFETY: from this source with this length, read no more.
        unsafe {
            src.free(c, len);
            src.free(b, len);
        }
        assert_eq!(at(len), (0, 0, 0), "unmapped, and counted nowhere");
    }

    /// A mapped block's resident bytes are the pages it has touched, read
    /// from the kernel: none fresh, at least the touched ones after, and
    /// never more than the block; and the live blocks' sum counts it while
    /// it lives. The sum is the process's, moved by every other test's
    /// blocks, so it is held to no less than this block's and no more.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mapped_blocks_resident_bytes_are_the_pages_it_touched() {
        let len = 64 * 4096;
        let p = alloc(len, false, true).unwrap();
        assert_eq!(resident_of(p, len), 0, "fresh pages are resident nowhere");
        // SAFETY: `len` bytes just allocated.
        let s = unsafe { std::slice::from_raw_parts_mut(p, len) };
        for i in 0..16 {
            s[i * 4096] = 1;
        }
        let r = resident_of(p, len);
        assert!(
            (16 * 4096..=len).contains(&r),
            "sixteen pages touched: {r} resident"
        );
        assert!(
            mapped_resident_bytes() >= r,
            "the live blocks' sum holds it"
        );
        // SAFETY: from `alloc` with these arguments, read no more.
        unsafe { free(p, len, true) };
        // A range no mapping holds is resident nowhere: the page at address
        // zero, which the kernel gives no mapping (`vm.mmap_min_addr`). Not
        // the range just freed, which another thread of this binary may be
        // given by its next mapping before the count is read -- seventeen
        // pages of someone else's were, once in a gate's stride group.
        assert_eq!(
            resident_of(std::ptr::null_mut(), 4096),
            0,
            "an unmapped range is resident nowhere"
        );
    }
}
