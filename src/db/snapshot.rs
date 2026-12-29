//! The ordered snapshot of the memtable's keys that scans walk.

use super::*;

#[cfg(test)]
thread_local! {
    /// A test's: the entries this thread's extensions copied out of the
    /// runs they carried forward.
    pub(super) static ENTRIES_CARRIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// One key of the unsealed snapshot a scan merges: where the key sits in
/// the snapshot's arena, and which entry of its table it is, so emitting it
/// is an indexed chain walk and not a hash probe per table. The table is
/// the run's: the live one's in a snapshot's own runs, a frozen one's in a
/// base's (`Snapshot::bases`), as every reader of an entry knows by where
/// it read it. Written into the entry, a slot and a run for either table,
/// it was eight bytes of the twenty-four that said nothing, in every
/// version of the order and in every copy and merge of it.
#[derive(Clone, Copy)]
pub(super) struct SnapKey {
    pub(super) off: u32,
    pub(super) len: u32,
    pub(super) slot: u32,
    /// The key's chain copied into the snapshot's arena when the snapshot
    /// was built, or `NO_RUN`: a filed key carries none, and a key written
    /// again since the copy is read from its chain.
    pub(super) run: u32,
}

/// A run of a snapshot's entries in key order, shared by every version of
/// the snapshot that holds it: a version trimmed of a base, or filed into,
/// takes the run and copies none of it. A version a handle filed its own
/// keys into was a copy of every entry, sixty-four handles each their own.
///
/// The entries' address and count stand beside their owner, so a walk that
/// reads a run at every key reads it as it does a vector of its own, with
/// no step through the owner.
#[derive(Clone)]
pub(super) struct SnapRun {
    at: std::ptr::NonNull<SnapKey>,
    n: usize,
    /// None for the run of no entry, which owns nothing.
    pub(super) own: Option<std::sync::Arc<Vec<SnapKey>>>,
}

// SAFETY: a pointer into a vector the run's own count holds and nothing
// writes once it is in a run; its entries are plain data.
unsafe impl Send for SnapRun {}
// SAFETY: as `Send`: what it points at is read alone.
unsafe impl Sync for SnapRun {}

impl Default for SnapRun {
    fn default() -> SnapRun {
        SnapRun {
            at: std::ptr::NonNull::dangling(),
            n: 0,
            own: None,
        }
    }
}

impl From<Vec<SnapKey>> for SnapRun {
    fn from(v: Vec<SnapKey>) -> SnapRun {
        if v.is_empty() {
            return SnapRun::default();
        }
        let own = std::sync::Arc::new(v);
        SnapRun {
            at: std::ptr::NonNull::from(own.as_slice()).cast(),
            n: own.len(),
            own: Some(own),
        }
    }
}

impl std::ops::Deref for SnapRun {
    type Target = [SnapKey];
    #[inline(always)]
    fn deref(&self) -> &[SnapKey] {
        // SAFETY: the `n` entries of the vector `own` holds, or none.
        unsafe { std::slice::from_raw_parts(self.at.as_ptr(), self.n) }
    }
}

/// No copied run for a snapshot key.
pub(super) const NO_RUN: u32 = u32::MAX;

/// What a handle last said of its reads for the read mode
/// (`Reader::note_read`): the commits it last said a scan and a point
/// read at, and the writer's own counts, which it says to no one. A cell
/// a field, since every read of the writer's counts one of them and looks
/// at `quiet_out`: a note held whole in one cell is copied in and out whole
/// at each, a load and a store a word of it.
pub(super) struct ModeNote {
    pub(super) scan_at: std::cell::Cell<(u64, usize)>,
    pub(super) point_at: std::cell::Cell<(u64, usize)>,
    pub(super) scans: std::cell::Cell<u64>,
    pub(super) points: std::cell::Cell<u64>,
    /// The writer's: whether it has published the stretch as quiet and no
    /// read of its own has cleared it since (`Shared::write_quiet`).
    pub(super) quiet_out: std::cell::Cell<bool>,
    /// The writer's: the store reads as near point reads as published
    /// (`Shared::points_far` false), by its last commit's look or by a
    /// point read of its own since. Where it is not, the writer's next
    /// point read says so.
    pub(super) near_out: std::cell::Cell<bool>,
}

impl Default for ModeNote {
    fn default() -> ModeNote {
        ModeNote {
            scan_at: std::cell::Cell::new((0, usize::MAX)),
            point_at: std::cell::Cell::new((0, usize::MAX)),
            scans: std::cell::Cell::new(0),
            points: std::cell::Cell::new(0),
            quiet_out: std::cell::Cell::new(false),
            near_out: std::cell::Cell::new(false),
        }
    }
}

/// The most frozen tables a state may hold, which the fixed arrays a read
/// keeps per frozen table are sized for; `FROZEN_CAP` is how many it does.
pub(super) const MAX_FROZEN: usize = 3;
const _: () = assert!(FROZEN_CAP <= MAX_FROZEN);

/// A key's entries in the unsealed sources, folded from a snapshot's
/// runs: the live table's slot and run, and each frozen table's, oldest
/// first, `u32::MAX` and `NO_RUN` where a table does not hold the key.
#[derive(Clone, Copy, Debug)]
pub(super) struct UKey {
    pub(super) mem: u32,
    pub(super) lrun: u32,
    pub(super) fz: [(u32, u32); MAX_FROZEN],
}

impl UKey {
    /// No table holds the key.
    pub(super) const NONE: UKey = UKey {
        mem: u32::MAX,
        lrun: NO_RUN,
        fz: [(u32::MAX, NO_RUN); MAX_FROZEN],
    };

    /// The live table alone holds it, at `mem` with run `lrun`.
    pub(super) fn live(mem: u32, lrun: u32) -> UKey {
        UKey {
            mem,
            lrun,
            ..UKey::NONE
        }
    }

    /// Frozen table `i` alone holds it, at `slot` with run `run`.
    pub(super) fn frozen(i: usize, slot: u32, run: u32) -> UKey {
        let mut u = UKey::NONE;
        u.fz[i] = (slot, run);
        u
    }

    /// One key's entries from two lists that each name tables the other
    /// does not: each table's from whichever names it.
    pub(super) fn merge(a: UKey, b: UKey) -> UKey {
        let mut out = a;
        if b.mem != u32::MAX {
            debug_assert_eq!(a.mem, u32::MAX, "a live key was created twice");
            out.mem = b.mem;
            out.lrun = b.lrun;
        }
        for (o, &f) in out.fz.iter_mut().zip(&b.fz) {
            if f.0 != u32::MAX {
                debug_assert_eq!(o.0, u32::MAX, "a frozen key named twice");
                *o = f;
            }
        }
        out
    }
}

/// How far ahead of the seal's copy (`Snapshot::from_frozen`) the entry
/// lines are prefetched, how far ahead the key and chunk lines are once
/// the entry is in, and how many bytes of the chunk: its twelve-byte
/// header and the first lines of its value.
pub(super) const SEAL_AHEAD_ENTRY: usize = 32;

/// The records a seal lays before it writes them, in bytes
/// (`Db::seal_lay_runs`): a buffer the cache keeps, written in pieces
/// large enough that a write's own cost is a few bytes' worth of each.
pub(super) const SEAL_LAY_BATCH: usize = 64 << 10;
pub(super) const SEAL_AHEAD_CHAIN: usize = 12;
pub(super) const SEAL_AHEAD_CHUNK_BYTES: usize = 128;

/// A set of live-table slots as a bitset: the stale set, the slots
/// written since the snapshot's runs were copied, which every overlaid
/// key's emit asks twice. It was a hash set, and after a burst over a
/// hundred-thousand-key store it held every key written, so each
/// lookup was a probe into a table of thirty thousand entries that no
/// cache kept: two of them a key, a microsecond and more a block of the
/// pass's walks. A bit a slot is a word the block's keys share, grown as
/// the table does, and cleared by forgetting its words.
#[derive(Default)]
pub(super) struct SlotSet {
    pub(super) bits: Vec<u64>,
    /// How many slots are set.
    pub(super) len: usize,
}

impl SlotSet {
    pub(super) fn insert(&mut self, slot: u32) {
        let (w, b) = ((slot / 64) as usize, slot % 64);
        if w >= self.bits.len() {
            self.bits.resize(w + 1, 0);
        }
        let bit = 1u64 << b;
        if self.bits[w] & bit == 0 {
            self.bits[w] |= bit;
            self.len += 1;
        }
    }
    pub(super) fn contains(&self, slot: &u32) -> bool {
        self.bits
            .get((*slot / 64) as usize)
            .is_some_and(|w| (w >> (*slot % 64)) & 1 == 1)
    }
    pub(super) fn clear(&mut self) {
        self.bits.clear();
        self.len = 0;
    }
}

/// An overlay assembled from a chain alone names no snapshot; this one
/// stands in, and nothing reads a run from it.
pub(super) static NO_SNAPSHOT: std::sync::LazyLock<Snapshot> =
    std::sync::LazyLock::new(Snapshot::default);

/// The arena a snapshot's key bytes and copied runs live in, shared by every
/// version of one snapshot and appended to by whichever thread extends or
/// files into one: the run keeper on its own thread, a handle carrying a
/// published snapshot forward at a scan, a handle filing its own keys. A
/// version names bytes by offset, and an offset once written never moves or
/// changes, so a version is a set of entries over an arena that outlives it
/// -- which is what lets an extension append the batch alone where the
/// version before it copied every key and every run of the base into a fresh
/// pair of vectors first, 1.4 MB at ten thousand keys, for every batch.
///
/// Blocks double from a base sized at the build, so the block an offset
/// falls in is arithmetic and not a search. A reservation is one
/// fetch-add on the tail, retried past a block's end, and the first
/// reservation into a block allocates it: no thread waits on another,
/// which matters because the keeper runs at idle priority and a lock it
/// held while descheduled would hold a scan at that priority too. Bytes
/// are read only through an entry published after they were written.
pub(super) struct SnapArena {
    /// Block `b` holds `1 << (base_shift + b)` bytes and starts at
    /// offset `((1 << b) - 1) << base_shift`.
    pub(super) base_shift: u32,
    pub(super) blocks: [AtomicPtr<u8>; SNAP_BLOCKS],
    pub(super) tail: AtomicUsize,
    /// Whether the blocks are mapped from the kernel (`blocks::alloc`).
    pub(super) mapped: bool,
    /// The blocks the arena holds that came from the allocator for a
    /// mapping refused, one bit a block, so each is freed as it was made:
    /// set by the thread whose block the arena took (`reserve`).
    pub(super) heaped: AtomicU32,
    /// The store's pool, for a test's refusal (`blocks::Refusal`).
    pub(super) pool: Option<std::sync::Arc<blocks::BlockPool>>,
    /// A seal's copy of a frozen table: what the store charged for it
    /// (`CopyCharge`), given back when the arena is freed.
    pub(super) charge: Option<CopyCharge>,
}

pub(super) const SNAP_BLOCKS: usize = 32;
/// The smallest base block, for a snapshot over a handful of keys.
pub(super) const SNAP_BASE_SHIFT: u32 = 12;

impl Default for SnapArena {
    fn default() -> SnapArena {
        SnapArena::with_capacity(0, false, None)
    }
}

/// The refusal of an arena at the end of what its offsets name.
#[cold]
#[inline(never)]
fn past_an_arena() -> std::io::Error {
    std::io::Error::other("a snapshot of the unsealed keys holds more than four gigabytes")
}

impl SnapArena {
    /// An arena whose first block holds `bytes`, so a build of that many
    /// allocates once.
    pub(super) fn with_capacity(
        bytes: usize,
        mapped: bool,
        pool: Option<std::sync::Arc<blocks::BlockPool>>,
    ) -> SnapArena {
        let base_shift = bytes
            .next_power_of_two()
            .trailing_zeros()
            .max(SNAP_BASE_SHIFT);
        SnapArena {
            base_shift,
            blocks: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
            tail: AtomicUsize::new(0),
            mapped,
            heaped: AtomicU32::new(0),
            pool,
            charge: None,
        }
    }

    /// Whether the arena has refused a reservation for want of offsets to
    /// name it by: it gives none again, the tail being past them.
    pub(super) fn spent(&self) -> bool {
        self.tail.load(AtomicOrdering::Relaxed) > u32::MAX as usize
    }

    /// The bytes reserved and the bytes of the blocks allocated for them,
    /// for `Reader::memory_census`.
    pub(super) fn census(&self) -> (u64, u64) {
        let cap: usize = (0..SNAP_BLOCKS)
            .filter(|&b| !self.blocks[b].load(AtomicOrdering::Relaxed).is_null())
            .map(|b| self.cap(b))
            .sum();
        (self.tail.load(AtomicOrdering::Relaxed) as u64, cap as u64)
    }

    /// The block an offset falls in, and the offset within it.
    #[inline]
    pub(super) fn locate(&self, off: usize) -> (usize, usize) {
        let q = (off >> self.base_shift) + 1;
        let b = (usize::BITS - 1 - q.leading_zeros()) as usize;
        let start = ((1usize << b) - 1) << self.base_shift;
        (b, off - start)
    }

    #[inline]
    pub(super) fn cap(&self, b: usize) -> usize {
        1usize << (self.base_shift + b as u32)
    }

    /// `n` contiguous bytes, at the offset returned. Any thread. No bytes
    /// take no block, as `reserve_bytes` answers them: the offset is the
    /// tail, which the next reservation shares, and a read or a write of
    /// no bytes there touches no block. A block neither the kernel nor the
    /// allocator will give is the error (`make`), and so is a byte past
    /// what an offset names: the build that asked answers it, and no
    /// snapshot is made of it.
    pub(super) fn reserve(&self, n: usize) -> std::io::Result<u32> {
        if n == 0 {
            return Ok(self.tail.load(AtomicOrdering::Relaxed) as u32);
        }
        loop {
            let off = self.tail.fetch_add(n, AtomicOrdering::Relaxed);
            if off + n > u32::MAX as usize {
                return Err(past_an_arena());
            }
            let (b, w) = self.locate(off);
            let cap = self.cap(b);
            if w + n > cap {
                // Past this block's end: what is left of the block is
                // left, and the next try lands in the one after.
                continue;
            }
            debug_assert!(b < SNAP_BLOCKS, "blocks for every offset it names");
            if self.blocks[b].load(AtomicOrdering::Acquire).is_null() {
                // Not zeroed: a byte is read only past a write that
                // covered it. Freed by `Drop`, or below when another
                // thread's won.
                let (p, mapped) = self.make(cap)?;
                #[cfg(test)]
                if let Some(f) = BEFORE_TAKEN.take() {
                    f(self);
                }
                let won = self.blocks[b].compare_exchange(
                    std::ptr::null_mut(),
                    p,
                    AtomicOrdering::AcqRel,
                    AtomicOrdering::Acquire,
                );
                if won.is_err() {
                    // SAFETY: allocated just above with this length, and
                    // published nowhere; freed as this thread made it, which
                    // the winner's need not have been.
                    unsafe { blocks::free(p, cap, mapped) };
                } else if self.mapped && !mapped {
                    // Read by `Drop` alone, which every reservation is over
                    // before.
                    self.heaped.fetch_or(1 << b, AtomicOrdering::Relaxed);
                }
            }
            return Ok(off as u32);
        }
    }

    /// A block of `cap` bytes, and whether it is mapped: mapped where the
    /// arena maps, and where the kernel refuses the mapping, the
    /// allocator's: a snapshot is the scans' copy of the unsealed keys, and
    /// a refusal costs it a block of the heap's, never the scan. A null of
    /// the allocator's too is the error, the block left unmade and nothing
    /// said of it, since the next thread to ask may have it mapped.
    #[cold]
    #[inline(never)]
    pub(super) fn make(&self, cap: usize) -> std::io::Result<(*mut u8, bool)> {
        let ask = |way| {
            self.pool
                .as_ref()
                .map_or(Ok(()), |p| p.refusal.ask(blocks::FOR_SNAP, way))
        };
        if self.mapped {
            if let Ok(p) = ask(blocks::BY_MAP).and_then(|()| blocks::alloc(cap, false, true)) {
                return Ok((p, true));
            }
        }
        ask(blocks::BY_HEAP)?;
        Ok((blocks::alloc(cap, false, false)?, false))
    }

    /// The block `len` bytes at `off` lie in, and the offset within it.
    /// For bytes: a reservation of none has no block, so a read or a write
    /// of none never asks (`slice`, `write`). The snapshot built over the
    /// empty key alone reserved its one key's no bytes and the read of them
    /// asked for the block nobody had made.
    pub(super) fn block(&self, off: usize, len: usize) -> (*mut u8, usize) {
        debug_assert!(
            len > 0,
            "snapshot arena: a read of no bytes asks for no block"
        );
        let (b, w) = self.locate(off);
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        assert!(
            !p.is_null(),
            "snapshot arena: an offset past what was written: off {off} len {len} in block {b} at {w}, base_shift {}, tail {}, blocks allocated {}",
            self.base_shift,
            self.tail.load(AtomicOrdering::Relaxed),
            self.blocks
                .iter()
                .take_while(|p| !p.load(AtomicOrdering::Acquire).is_null())
                .count()
        );
        assert!(
            w + len <= self.cap(b),
            "snapshot arena: a read past its block"
        );
        (p, w)
    }

    /// The block `off` lies in: its first offset, its length and its
    /// bytes, for a reader that keeps it across the reads it makes there
    /// (`SnapView`).
    pub(super) fn block_at(&self, off: usize) -> (usize, usize, *const u8) {
        let (b, w) = self.locate(off);
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        assert!(
            !p.is_null(),
            "snapshot arena: an offset past what was written"
        );
        (off - w, self.cap(b), p)
    }

    /// `bytes` into a reserved range at `off`; none touch no block.
    pub(super) fn write(&self, off: u32, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let (p, w) = self.block(off as usize, bytes.len());
        // SAFETY: inside the block, a range this thread reserved and no
        // reader can reach until an entry naming it is published.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.add(w), bytes.len()) };
    }

    /// `bytes` copied in, in a reservation of their own: where they lie.
    #[cfg(test)]
    pub(super) fn append(&self, bytes: &[u8]) -> std::io::Result<u32> {
        let off = self.reserve(bytes.len())?;
        self.write(off, bytes);
        Ok(off)
    }

    /// `n` contiguous bytes reserved at once: the offset of the first,
    /// and the range to write them into. For a build that copies many
    /// keys at a time, one atomic for all of them and not one a key.
    #[allow(clippy::mut_from_ref)]
    pub(super) fn reserve_bytes(&self, n: usize) -> std::io::Result<(u32, &mut [u8])> {
        if n == 0 {
            return Ok((self.tail.load(AtomicOrdering::Relaxed) as u32, &mut []));
        }
        let off = self.reserve(n)?;
        let (p, w) = self.block(off as usize, n);
        // SAFETY: as in `write`: inside the block, a range this thread
        // reserved and no reader can reach until an entry naming it is
        // published; the caller writes it before publishing any.
        Ok((off, unsafe { std::slice::from_raw_parts_mut(p.add(w), n) }))
    }

    /// Published bytes at `off`; none touch no block.
    #[inline]
    pub(super) fn slice(&self, off: u32, len: u32) -> &[u8] {
        if len == 0 {
            return &[];
        }
        let (p, w) = self.block(off as usize, len as usize);
        // SAFETY: inside a block that lives as long as the arena, bytes
        // written before the entry that names them was published.
        unsafe { std::slice::from_raw_parts(p.add(w), len as usize) }
    }

    /// Bytes reserved so far, the left-over tails of blocks included.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.tail.load(AtomicOrdering::Relaxed)
    }

    /// The whole chain of `e` appended, oldest chunk first, as a count and
    /// then each chunk's memtable offset, its length and, for a value, its
    /// bytes, in one contiguous reservation. Returns where the run starts.
    pub(super) fn copy_run(
        &self,
        mem: &MemTable,
        e: Entry<'_>,
        scratch: &mut Vec<(u64, u32)>,
    ) -> std::io::Result<u32> {
        scratch.clear();
        let mut at = MemTable::head(e);
        let mut bytes = 0usize;
        while at != NO_CHUNK {
            let len = mem.chunk_len(at);
            bytes += 12 + if len == TOMB_LEN { 0 } else { len as usize };
            scratch.push((at, len));
            at = mem.chunk_prev(at);
        }
        // The count and then the records' length, so a read slices the
        // run once and parses plain bytes: a copy that read every word
        // through the block lookup and its bounds checks, twice a key,
        // cost 11 µs a block against 8 from the chains.
        let off = self.reserve(8 + bytes)?;
        self.write(off, &(scratch.len() as u32).to_le_bytes());
        self.write(off + 4, &(bytes as u32).to_le_bytes());
        let mut p = off + 8;
        for &(at, len) in scratch.iter().rev() {
            self.write(p, &at.to_le_bytes());
            self.write(p + 8, &len.to_le_bytes());
            p += 12;
            if len != TOMB_LEN {
                self.write(p, mem.value_at(at as usize));
                p += len;
            }
        }
        Ok(off)
    }

    /// The key of `e` and then its whole chain, laid out as `copy_run`
    /// lays a run out, written at the start of `buf`: the bytes written.
    /// For the seal's build over a whole table, which reserves the arena
    /// once and writes it through, where `copy_run` reserves per key and
    /// looks the block up for every word.
    pub(super) fn write_key_run(
        mem: &MemTable,
        e: Entry<'_>,
        scratch: &mut Vec<(u64, u32)>,
        buf: &mut [u8],
    ) -> usize {
        scratch.clear();
        let key = mem.key_of(e);
        let mut at = MemTable::head(e);
        let mut bytes = 0usize;
        while at != NO_CHUNK {
            let len = mem.chunk_len(at);
            bytes += 12 + if len == TOMB_LEN { 0 } else { len as usize };
            scratch.push((at, len));
            at = mem.chunk_prev(at);
        }
        let (kb, run) = buf.split_at_mut(key.len());
        kb.copy_from_slice(key);
        run[0..4].copy_from_slice(&(scratch.len() as u32).to_le_bytes());
        run[4..8].copy_from_slice(&(bytes as u32).to_le_bytes());
        let mut p = 8usize;
        for &(at, len) in scratch.iter().rev() {
            run[p..p + 8].copy_from_slice(&at.to_le_bytes());
            run[p + 8..p + 12].copy_from_slice(&len.to_le_bytes());
            p += 12;
            if len != TOMB_LEN {
                let v = mem.value_at(at as usize);
                run[p..p + v.len()].copy_from_slice(v);
                p += v.len();
            }
        }
        key.len() + p
    }

    /// The run at `off`: its chunk count and its records.
    #[inline]
    pub(super) fn run(&self, off: u32) -> (u32, &[u8]) {
        let head = self.slice(off, 8);
        let n = u32::from_le_bytes(head[..4].try_into().expect("four bytes"));
        let bytes = u32::from_le_bytes(head[4..].try_into().expect("four bytes"));
        (n, self.slice(off + 8, bytes))
    }
}

#[cfg(test)]
thread_local! {
    /// A test's: run once by this thread's next `reserve` that makes a
    /// block, after the block is made and before the arena takes it, as
    /// another thread's reservation may run there.
    pub(super) static BEFORE_TAKEN: std::cell::Cell<Option<fn(&SnapArena)>> =
        const { std::cell::Cell::new(None) };
}

impl Drop for SnapArena {
    fn drop(&mut self) {
        let heaped = self.heaped.load(AtomicOrdering::Relaxed);
        for (b, slot) in self.blocks.iter().enumerate() {
            let p = slot.load(AtomicOrdering::Relaxed);
            if !p.is_null() {
                let mapped = self.mapped && heaped & (1 << b) == 0;
                // SAFETY: allocated by `reserve` with this length, and freed
                // as it was made (`heaped`).
                unsafe { blocks::free(p, self.cap(b), mapped) };
            }
        }
    }
}

/// The sorted keys of the unsealed sources, built lazily by `Db::scan` and
/// kept until the next commit or seal. Keys live in one arena rather than
/// one allocation each, which is what makes the build a sort of small
/// records instead of a pointer chase.
#[derive(Clone, Default)]
pub(super) struct Snapshot {
    /// The keys' bytes, and the runs: each key's whole chain from the live
    /// table and from the frozen one, copied here when the snapshot is built
    /// or extended -- oldest chunk first, each with the arena offset it has
    /// in the memtable and its length, a tombstone by `TOMB_LEN` -- so a read
    /// of an overlaid key streams the copy instead of chasing the entry, the
    /// chain and the value through the memtable's own layout, two or three
    /// dependent misses a key that were a third of a block's build and of a
    /// wide walk on the store the lag sweep's last point leaves. A reader
    /// under a watermark honours it here as it does on the chain, by the
    /// chunk offsets; a key written again after the copy is found through the
    /// handle's stale set, fed from the write log past `log_at`, and read
    /// from the chain as before.
    pub(super) arena: std::sync::Arc<SnapArena>,
    /// Whether the runs were copied at all; a filed key has none either way.
    pub(super) runs: bool,
    /// The frozen tables' own snapshots (`FrozenSnaps`), where the state
    /// this one is of has frozen tables -- one a table, oldest first --
    /// and then this one's runs hold the live table's entries alone: a
    /// read folds each base's run in beside the live runs, and a base's
    /// run offsets name the base's arena. A snapshot of both tables in
    /// one run copied every frozen entry into every extension and every
    /// handle's build while the seal ran, and lost the live run at the
    /// seal's landing with the frozen keys it had to shed. A base has no
    /// base of its own and no live entry.
    pub(super) bases: Vec<std::sync::Arc<Snapshot>>,
    pub(super) ents: SnapRun,
    /// The write log's length when the runs were copied: every log entry
    /// from here on may have moved a chain past its copy.
    pub(super) log_at: usize,
    /// The live memtable prefix `ents` was built over, which with the
    /// frozen table is everything it holds. A handle that adopts this
    /// snapshot rather than building its own reads it to know which of
    /// its logged slots the snapshot already has.
    pub(super) live_len: usize,
    /// Keys created since the build, on the merge paths: filed here by the
    /// first scan past them, in key order, so the snapshot outlives a
    /// write (`TableOrder`). A rebuild after every write batch was the
    /// whole cost of ycsb-E at thirty million keys without the block cache:
    /// 2,500 rebuilds over two million unsealed keys. `fresh` takes each
    /// filing and is folded into `side` past a few hundred (`fold`), so a
    /// filing moves a few hundred entries and not every key filed so far.
    pub(super) side: SnapRun,
    pub(super) fresh: SnapRun,
    /// How many entries `side` and `fresh` hold: the live table's next
    /// after the first `live_len`.
    pub(super) filed: usize,
    /// Where the main run's positions fall against a partition's block
    /// boundaries, by the partition's blob id. The main run is fixed
    /// once built -- a filing goes to the side runs -- so the bounds
    /// are a function of the run and the partition, taken once and
    /// shared: by the writer's table and every handle that adopts the
    /// snapshot, and across the copy a filing makes of a shared one,
    /// whose run is the same. A handle's first scan after the mixes
    /// walked the run against every boundary for 280 us at three
    /// hundred thousand keys.
    pub(super) bounds: std::sync::Arc<SnapById>,
}

/// The bit of a block walk's count that says it stopped at the last key of
/// a window cut short of its sources (`Overlay::cut`) and not at its limit
/// or the store's end (`Reader::scan_blocks`): the top one, which no count
/// of keys held in memory reaches.
pub(super) const WALK_CUT: usize = 1 << (usize::BITS - 1);

/// Entries a filing may leave in `fresh` before it is folded into `side`.
pub(super) const SNAP_FRESH: usize = 256;

/// Entries the folds of `fresh` may leave in `side` before a fold takes them
/// into a main run that is short (`Snapshot::fold`).
pub(super) const SNAP_SIDE: usize = 4096;

/// The most keys put in order by comparing their prefix words rather than by
/// a radix over them (`Snapshot::ordered`).
pub(super) const SNAP_FEW: usize = 64;

/// A scan's position in a snapshot: one index per run, and the key at
/// the front is the least of the runs' heads, folded when the base's run
/// and a live one hold it -- a key in the frozen table written again
/// live, whose frozen slot only the base knows and whose live slot only
/// the live runs do.
#[derive(Clone, Copy)]
pub(super) struct SnapCursor {
    pub(super) b: [usize; MAX_FROZEN],
    pub(super) i: usize,
    pub(super) j: usize,
    pub(super) k: usize,
}

impl Snapshot {
    /// What this snapshot holds, added into `out` for `Reader::memory_census`:
    /// snapshots, the arena's bytes reserved and allocated, the entries'
    /// bytes in use and allocated, and the bounds taken against partitions.
    /// The arena, the runs, the bounds and the bases are shared between
    /// versions, so each is counted once, by `seen`.
    pub(super) fn census(&self, seen: &mut CensusSeen, out: &mut [u64; 6]) {
        out[0] += 1;
        if seen
            .arenas
            .insert(std::sync::Arc::as_ptr(&self.arena) as usize)
        {
            let (written, cap) = self.arena.census();
            out[1] += written;
            out[2] += cap;
        }
        for run in [&self.ents, &self.side, &self.fresh] {
            let Some(own) = run.own.as_ref() else {
                continue;
            };
            if seen.runs.insert(std::sync::Arc::as_ptr(own) as usize) {
                let sz = std::mem::size_of::<SnapKey>();
                out[3] += (own.len() * sz) as u64;
                out[4] += (own.capacity() * sz) as u64;
            }
        }
        if seen
            .caches
            .insert(std::sync::Arc::as_ptr(&self.bounds) as usize)
        {
            self.bounds.each(|b: &SnapBounds| {
                out[5] += (b.at.capacity() * 4 + b.cuts.len() * 4 + b.ready.len()) as u64;
            });
        }
        for base in &self.bases {
            if seen.snaps.insert(std::sync::Arc::as_ptr(base) as usize) {
                base.census(seen, out);
            }
        }
    }

    pub(super) fn len(&self) -> usize {
        self.ents.len()
    }
    pub(super) fn key_of(&self, e: &SnapKey) -> &[u8] {
        self.arena.slice(e.off, e.len)
    }
    /// What a publish and a handle's choice of base compare: the frozen
    /// runs first, then how much of the live memtable the snapshot
    /// covers, then how late its runs were copied. Two snapshots over one
    /// state with the frozen runs alike order by the live table; one
    /// whose base carries every frozen entry's run outranks any whose
    /// base does not, whatever its live length, since without them each
    /// frozen key is read through the memtable's chains for as long as
    /// the seal runs.
    pub(super) fn rank(&self) -> (bool, usize, usize) {
        self.rank_over(&self.bases)
    }
    /// `rank` of this snapshot's live runs over `bases` (`with_bases`).
    pub(super) fn rank_over(&self, bases: &[std::sync::Arc<Snapshot>]) -> (bool, usize, usize) {
        (self.copied_over(bases), self.live_len, self.log_at)
    }
    /// Whether the live runs are `other`'s, neither with a key filed since:
    /// the two differ in their bases at most.
    pub(super) fn live_as(&self, other: &Snapshot) -> bool {
        std::sync::Arc::ptr_eq(&self.arena, &other.arena)
            && std::sync::Arc::ptr_eq(&self.bounds, &other.bounds)
            && (self.live_len, self.log_at) == (other.live_len, other.log_at)
            && (self.filed, other.filed) == (0, 0)
    }
    /// Whether every frozen entry a read meets carries its run: every
    /// base's, or for a snapshot with none its own.
    pub(super) fn frozen_copied(&self) -> bool {
        self.copied_over(&self.bases)
    }
    fn copied_over(&self, bases: &[std::sync::Arc<Snapshot>]) -> bool {
        if bases.is_empty() {
            self.runs
        } else {
            bases.iter().all(|b| b.runs)
        }
    }
    /// A snapshot of `ents`, whose keys are in `arena`, and of nothing else.
    /// Each field named, where a default's arena and bounds were allocated
    /// to be dropped.
    fn of(arena: std::sync::Arc<SnapArena>, runs: bool, ents: SnapRun) -> Snapshot {
        Snapshot {
            arena,
            runs,
            bases: Vec::new(),
            ents,
            log_at: 0,
            live_len: 0,
            side: SnapRun::default(),
            fresh: SnapRun::default(),
            filed: 0,
            bounds: Default::default(),
        }
    }
    /// A snapshot of none of `mem`'s entries, whose arena's first block is
    /// sized to the keys the table holds.
    pub(super) fn empty_of(mem: &MemTable) -> Snapshot {
        let arena = SnapArena::with_capacity(mem.key_bytes(), true, mem.block_pool());
        Snapshot::of(std::sync::Arc::new(arena), false, SnapRun::default())
    }
    /// The first `n` entries of `mem`, sorted.
    pub(super) fn first_of(mem: &MemTable, n: usize) -> std::io::Result<Snapshot> {
        let mut snap = Snapshot::empty_of(mem);
        snap.ents = Snapshot::ordered(&snap.arena, mem, 0..n)?.into();
        Ok(snap)
    }
    /// How many of the live table's entries the snapshot holds, which are
    /// the first ones: those of its main run, and those filed since.
    #[inline(always)]
    pub(super) fn covers(&self) -> usize {
        self.live_len + self.filed
    }
    /// This snapshot as its table's own, now that the table is frozen: the
    /// same run under the same bounds, with no live entry and no base. Only
    /// of one that holds every entry of the table and nothing filed.
    pub(super) fn of_frozen(&self) -> Snapshot {
        debug_assert!(
            self.side.is_empty() && self.fresh.is_empty(),
            "a frozen table's own is one run"
        );
        Snapshot {
            bounds: self.bounds.clone(),
            ..Snapshot::of(self.arena.clone(), self.runs, self.ents.clone())
        }
    }
    /// This snapshot's live runs over `bases`, the frozen tables' own,
    /// oldest first: what a state with those frozen tables reads.
    pub(super) fn with_bases(&self, bases: Vec<std::sync::Arc<Snapshot>>) -> Snapshot {
        debug_assert!(bases.len() <= MAX_FROZEN, "a base a frozen table");
        debug_assert!(
            bases.iter().all(|b| b.bases.is_empty() && b.live_len == 0),
            "a base is a frozen table's own"
        );
        Snapshot {
            bases,
            ..self.clone()
        }
    }
    /// A snapshot of no live entry over `bases`: the start of every state
    /// whose live table the freeze that made the newest base emptied.
    /// `runs` is what its live runs, none yet, say of their chains: what
    /// the snapshot it stands in for said, since an extension sets its
    /// own.
    pub(super) fn over_bases(bases: Vec<std::sync::Arc<Snapshot>>, runs: bool) -> Snapshot {
        Snapshot {
            runs,
            ..Snapshot::default()
        }
        .with_bases(bases)
    }
    /// The seal's snapshot over the frozen table it is writing: every
    /// entry of `mem` in the key order `order` gives, its key and then
    /// its whole chain appended to an arena of its own in that order, so
    /// the arena reads sequentially in key order -- for the records the
    /// seal writes from it and for every scan over the store while the
    /// seal runs, where the walk through the entry, the chain and the
    /// value was three dependent misses a key. No live entry and a log
    /// position of zero: the live table is the fresh one the freeze made,
    /// so a handle's extension files every key written since the freeze
    /// and marks none of these stale.
    ///
    /// None for a table the arena cannot address: it addresses `u32`, and
    /// a table past that seals from its chains as before, a cost and not
    /// a fault.
    ///
    /// `charge`: what the store charged for the copy as the seal was handed
    /// off (`Db::charge_copy`), kept by the arena and given back with it.
    pub(super) fn from_frozen(
        mem: &MemTable,
        order: &[u32],
        charge: Option<CopyCharge>,
    ) -> Option<Snapshot> {
        let n = order.len();
        // The keys, the values with their chunk headers, and a run
        // header a key: exactly what the copy writes, since every chunk
        // in the table is in one chain -- or more, where a chunk was
        // reserved and never linked -- so the arena is reserved once and
        // written through, and its first block holds it all.
        let bytes = Snapshot::copy_bytes(mem, n)?;
        let mut arena = SnapArena::with_capacity(bytes, true, mem.block_pool());
        arena.charge = charge;
        // A block refused: no copy, and the seal writes from the chains;
        // the arena's drop gives the copy's charge back.
        let (base, buf) = arena.reserve_bytes(bytes).ok()?;
        let mut p = 0usize;
        let mut ents: Vec<SnapKey> = Vec::with_capacity(n);
        let mut scratch: Vec<(u64, u32)> = Vec::new();
        for (at, &i) in order.iter().enumerate() {
            // The order is known, so the misses are issued ahead of the
            // copy that would take them one at a time: an entry's line
            // well ahead, and once that line is in, its key's line and
            // its newest chunk's header and first value bytes. The
            // older chunks of a chain are found through the header and
            // are not prefetched; the common chain is one chunk.
            if let Some(&j) = order.get(at + SEAL_AHEAD_ENTRY) {
                mem.prefetch_entry(j as usize);
            }
            if let Some(&j) = order.get(at + SEAL_AHEAD_CHAIN) {
                let f = mem.entry(j as usize);
                mem.prefetch_key(f.key_off, f.key_len());
                mem.prefetch_chunk(MemTable::head(f), SEAL_AHEAD_CHUNK_BYTES);
            }
            let e = mem.entry(i as usize);
            let wrote = SnapArena::write_key_run(mem, e, &mut scratch, &mut buf[p..]);
            ents.push(SnapKey {
                off: base + p as u32,
                len: e.key_len(),
                slot: i,
                run: base + p as u32 + e.key_len(),
            });
            p += wrote;
        }
        debug_assert!(p <= bytes, "the seal's copy outgrew its reservation");
        Some(Snapshot {
            arena: std::sync::Arc::new(arena),
            runs: true,
            ents: ents.into(),
            ..Snapshot::default()
        })
    }
    /// The bytes `from_frozen` writes for a table of `n` keys: the keys,
    /// the values with their chunk headers, and a run header a key --
    /// exactly what the copy writes, since every chunk in the table is in
    /// one chain, or more, where a chunk was reserved and never linked --
    /// so the arena is reserved once and written through, and its first
    /// block holds it all. None past what the arena addresses.
    pub(super) fn copy_bytes(mem: &MemTable, n: usize) -> Option<usize> {
        let bytes = mem.key_bytes() + mem.value_bytes() + 8 * n;
        (bytes <= u32::MAX as usize).then_some(bytes)
    }

    pub(super) fn seek_in(&self, run: &[SnapKey], from: &[u8]) -> usize {
        run.partition_point(|e| self.key_of(e) < from)
    }
    pub(super) fn cursor(&self, from: &[u8]) -> SnapCursor {
        let mut b = [0usize; MAX_FROZEN];
        for (at, base) in b.iter_mut().zip(&self.bases) {
            *at = base.seek(from);
        }
        SnapCursor {
            b,
            i: self.seek(from),
            j: self.seek_in(&self.side, from),
            k: self.seek_in(&self.fresh, from),
        }
    }
    /// The key at the cursor and a bit for each run whose head stands on
    /// it -- the bases' first, then main, side, fresh -- from one ordered
    /// compare a head past the first. Each head's key is read from its own
    /// run's arena; a caller takes the key returned here. The entries are
    /// not folded here but read from the heads the mask names
    /// (`entries`): folded into one value a head at a time and returned,
    /// its fields went to the stack in stores of four, eight and sixteen
    /// bytes and came back out in loads of eight and sixteen that spanned
    /// them, so no load was forwarded from its stores, and the cursor of
    /// a lag point's scans spent four times what the same instructions
    /// had cost folding a copy of one entry. The key and the mask are two
    /// scalars, and inlined they never leave registers.
    #[inline(always)]
    pub(super) fn front<'s>(&'s self, c: SnapCursor) -> Option<(&'s [u8], u32)> {
        let mut best: &'s [u8] = &[];
        let mut at = 0u32;
        let mut head = |k: &'s [u8], bit: usize| {
            if at == 0 {
                best = k;
                at = 1 << bit;
                return;
            }
            match k.cmp(best) {
                Ordering::Less => {
                    best = k;
                    at = 1 << bit;
                }
                Ordering::Equal => at |= 1 << bit,
                Ordering::Greater => {}
            }
        };
        for (i, b) in self.bases.iter().enumerate() {
            if let Some(e) = b.ents.get(c.b[i]) {
                head(b.key_of(e), i);
            }
        }
        if let Some(e) = self.ents.get(c.i) {
            head(self.key_of(e), MAX_FROZEN);
        }
        if let Some(e) = self.side.get(c.j) {
            head(self.key_of(e), MAX_FROZEN + 1);
        }
        if let Some(e) = self.fresh.get(c.k) {
            head(self.key_of(e), MAX_FROZEN + 2);
        }
        (at != 0).then_some((best, at))
    }
    /// The entries of the heads `at` names at the cursor, folded: each
    /// frozen table's slot and run from its base's head, and the live
    /// table's from whichever live run holds the key.
    #[inline(always)]
    pub(super) fn entries(&self, c: SnapCursor, at: u32) -> UKey {
        let mut u = UKey::NONE;
        for (i, b) in self.bases.iter().enumerate() {
            if at >> i & 1 == 1 {
                let e = &b.ents[c.b[i]];
                u.fz[i] = (e.slot, e.run);
            }
        }
        let live = [(&self.ents, c.i), (&self.side, c.j), (&self.fresh, c.k)];
        for (n, (run, pos)) in live.into_iter().enumerate() {
            if at >> (MAX_FROZEN + n) & 1 == 1 {
                let e = &run[pos];
                u.mem = e.slot;
                u.lrun = e.run;
            }
        }
        u
    }
    /// The key at the cursor and its entries, folded across the runs.
    #[inline(always)]
    pub(super) fn peek(&self, c: SnapCursor) -> Option<(&[u8], UKey)> {
        let (k, at) = self.front(c)?;
        Some((k, self.entries(c, at)))
    }
    /// Past the key at the cursor, in every run that holds it: the runs
    /// `front` found on it, with no compare of its own. It peeked again
    /// and compared each head to the key, four compares a key with a base
    /// and a live run where `front` makes one.
    #[inline(always)]
    pub(super) fn advance(&self, c: &mut SnapCursor) {
        let Some((_, at)) = self.front(*c) else {
            return;
        };
        for (i, b) in c.b.iter_mut().enumerate() {
            *b += (at >> i & 1) as usize;
        }
        c.i += (at >> MAX_FROZEN & 1) as usize;
        c.j += (at >> (MAX_FROZEN + 1) & 1) as usize;
        c.k += (at >> (MAX_FROZEN + 2) & 1) as usize;
    }
    /// The entries `slots` of `mem` in key order, their keys copied into
    /// `arena` back to back, in one reservation made before any is copied:
    /// a block the arena cannot be given is the error, with nothing copied.
    ///
    /// The order is taken from the keys' prefix words (`key_prefix`): the
    /// sort that compared the keys through the arena was two block lookups
    /// a compare, a millisecond for five thousand keys at a hundred
    /// thousand, where the words touch the arena only for keys alike
    /// through sixteen bytes. By a radix over them, but for a batch of a
    /// commit or two: the radix sums a histogram for every byte that
    /// varies, two keys or two thousand.
    pub(super) fn ordered(
        arena: &SnapArena,
        mem: &MemTable,
        slots: std::ops::Range<usize>,
    ) -> std::io::Result<Vec<SnapKey>> {
        let bytes: usize = slots.clone().map(|i| mem.entry(i).key_len() as usize).sum();
        let (mut at, mut room) = arena.reserve_bytes(bytes)?;
        // An entry's place is one offset word, its length the next offset
        // less its own and its slot its place in the batch.
        let mut offs: Vec<u32> = Vec::with_capacity(slots.len() + 1);
        let mut recs: Vec<(u64, u64, u32)> = Vec::with_capacity(slots.len());
        for i in slots.clone() {
            let key = mem.key_of(mem.entry(i));
            let (a, b) = key_prefix(key);
            recs.push((a, b, offs.len() as u32));
            let (head, rest) = std::mem::take(&mut room).split_at_mut(key.len());
            head.copy_from_slice(key);
            room = rest;
            offs.push(at);
            at += key.len() as u32;
        }
        offs.push(at);
        let entry = |r: &(u64, u64, u32)| {
            let j = r.2 as usize;
            SnapKey {
                off: offs[j],
                len: offs[j + 1] - offs[j],
                slot: (slots.start + j) as u32,
                run: NO_RUN,
            }
        };
        let by_key = |x: &(u64, u64, u32), y: &(u64, u64, u32)| {
            let (x, y) = (entry(x), entry(y));
            arena.slice(x.off, x.len).cmp(arena.slice(y.off, y.len))
        };
        if recs.len() <= SNAP_FEW {
            recs.sort_unstable_by(|x, y| (x.0, x.1).cmp(&(y.0, y.1)).then_with(|| by_key(x, y)));
        } else {
            let mut scratch: Vec<(u64, u64, u32)> = Vec::new();
            radix_by_prefix(&mut recs, &mut scratch);
            drop(scratch);
            for alike in recs.chunk_by_mut(|x, y| (x.0, x.1) == (y.0, y.1)) {
                if alike.len() > 1 {
                    alike.sort_unstable_by(by_key);
                }
            }
        }
        Ok(recs.iter().map(entry).collect())
    }
    /// The live table's entries `slots`, the ones after those this snapshot
    /// holds, put in order (`ordered`) and filed: merged into `fresh`, or
    /// made the main run of a snapshot that holds none. In an arena that is
    /// used up the snapshot is begun again (`again`). A block the arena
    /// cannot be given is the error, with nothing filed.
    pub(super) fn file(
        &mut self,
        mem: &MemTable,
        slots: std::ops::Range<usize>,
    ) -> std::io::Result<()> {
        debug_assert_eq!(slots.start, self.covers(), "an entry is filed once");
        let (n, end) = (slots.len(), slots.end);
        let batch = match Snapshot::ordered(&self.arena, mem, slots) {
            Ok(batch) => batch,
            Err(_) if self.arena.spent() => {
                let mut again = self.again(mem);
                again.ents = Snapshot::ordered(&again.arena, mem, 0..end)?.into();
                again.live_len = end;
                *self = again;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if self.covers() == 0 {
            self.ents = batch.into();
            self.live_len = n;
            self.bounds = Default::default();
            return Ok(());
        }
        self.fresh = self.merged(&self.fresh, &batch).into();
        self.filed += n;
        Ok(())
    }
    /// What a snapshot of `mem`'s entries in an arena that is used up
    /// (`SnapArena::spent`) begins again as: none of them, over the same
    /// bases, in an arena that holds all their keys in its first block. The
    /// arena of a table's order lives as long as the table, and keys a
    /// handle filed for itself alone are copied there too, so its offsets
    /// can run out under a table whose keys they would name many times
    /// over; and every scan met the refusal until the table was sealed.
    #[cold]
    #[inline(never)]
    fn again(&self, mem: &MemTable) -> Snapshot {
        Snapshot {
            bases: self.bases.clone(),
            ..Snapshot::empty_of(mem)
        }
    }
    /// Whether enough has been filed that the runs are due to be folded
    /// together (`fold`).
    pub(super) fn wants_fold(&self) -> bool {
        self.fresh.len() > SNAP_FRESH
    }
    /// This snapshot with `fresh` folded into `side`; and with all that was
    /// filed folded into the main run, once it is an eighth of it, since a
    /// scan merges the runs over its whole length, or where `whole` asks it.
    /// So a filing moves a few hundred entries, a fold of those the keys
    /// filed since the main run was made, and the main run is made again
    /// each time it has grown by an eighth.
    pub(super) fn fold(&self, whole: bool) -> Snapshot {
        let mut out = self.clone();
        let filed = self.merged(&self.side, &self.fresh);
        out.fresh = SnapRun::default();
        if whole || filed.len() > (self.ents.len() / 8).max(SNAP_SIDE) {
            out.ents = self.merged(&self.ents, &filed).into();
            out.side = SnapRun::default();
            out.live_len = self.covers();
            out.filed = 0;
            out.bounds = Default::default();
        } else {
            out.side = filed.into();
        }
        out
    }
    /// `now` with this fold of an earlier version of it in place of the runs
    /// folded: the entries filed since stay filed. None where `now` has a
    /// main run past everything in the fold.
    pub(super) fn carried_to(
        self: &std::sync::Arc<Snapshot>,
        now: &Snapshot,
    ) -> Option<std::sync::Arc<Snapshot>> {
        let n = self.covers();
        if now.covers() == n {
            return Some(self.clone());
        }
        if now.live_len > n {
            return None;
        }
        debug_assert!(
            now.side.iter().all(|e| (e.slot as usize) < n),
            "one fold of an order at a time"
        );
        let since: Vec<SnapKey> = now
            .fresh
            .iter()
            .filter(|e| e.slot as usize >= n)
            .copied()
            .collect();
        debug_assert_eq!(since.len(), now.covers() - n, "what was filed since");
        let mut out = Snapshot::clone(self);
        out.filed = now.covers() - out.live_len;
        out.fresh = since.into();
        Some(std::sync::Arc::new(out))
    }
    /// This snapshot with every entry of `mem`, which nothing writes any
    /// more, in its main run.
    pub(super) fn brought_to_the_end(
        self: std::sync::Arc<Snapshot>,
        mem: &MemTable,
    ) -> std::io::Result<std::sync::Arc<Snapshot>> {
        let mut out = self;
        let (from, n) = (out.covers(), mem.len());
        if from < n {
            std::sync::Arc::make_mut(&mut out).file(mem, from..n)?;
        }
        if out.filed > 0 {
            out = std::sync::Arc::new(out.fold(true));
        }
        Ok(out)
    }
    /// This snapshot with the live table's first `n` entries and no more.
    pub(super) fn cut_to(&self, n: usize) -> Snapshot {
        let kept = |run: &SnapRun| -> SnapRun {
            let kept: Vec<SnapKey> = run
                .iter()
                .filter(|e| (e.slot as usize) < n)
                .copied()
                .collect();
            kept.into()
        };
        let mut out = self.clone();
        if n < self.live_len {
            out.ents = kept(&self.ents);
            out.live_len = n;
            out.bounds = Default::default();
        }
        out.side = kept(&self.side);
        out.fresh = kept(&self.fresh);
        out.filed = n - out.live_len;
        out
    }
    /// This snapshot with the live slots from where it stops up to `to`
    /// folded in: their keys and runs appended to the shared arena, that
    /// batch sorted on its own, the two runs merged by a search and a
    /// block copy per batch key, and every run written again since this
    /// snapshot's copy -- the write log from `log_at` to the mark taken
    /// here names their slots -- copied again from its chain as it
    /// stands now. A committed batch cannot change, so its order is
    /// settled once and the run it joins never has to be sorted again --
    /// the build it replaces sorts every unsealed key afresh, which at
    /// 63,242 of them is 9 ms, and the organiser paid that fifteen times
    /// over one burst of writes. Only for a run with nothing filed into
    /// it: a handle's side runs are that handle's own and are not what
    /// gets published.
    ///
    /// In an arena that is used up it is begun again (`again`), every live
    /// key and run copied. A block the arena cannot be given is the error,
    /// and no snapshot.
    pub(super) fn extend(
        &self,
        mem: &MemTable,
        to: usize,
        runs: bool,
    ) -> std::io::Result<Snapshot> {
        match self.extended(mem, to, runs) {
            Err(_) if self.arena.spent() => self.again(mem).extended(mem, to, runs),
            done => done,
        }
    }

    fn extended(&self, mem: &MemTable, to: usize, runs: bool) -> std::io::Result<Snapshot> {
        debug_assert!(
            self.live_len > 0 || self.ents.is_empty(),
            "an extension is of live runs; a frozen table's own is a base"
        );
        #[cfg(test)]
        ENTRIES_CARRIED.with(|n| n.set(n.get() + self.ents.len() as u64));
        let from = self.live_len;
        // The log's length first, then the chains: a write that lands
        // between is logged past this mark and read from its chain.
        let log_at = mem.log_len();
        let arena = &self.arena;
        let mut scratch: Vec<(u64, u32)> = Vec::new();
        let mut batch = Snapshot::ordered(arena, mem, from..to)?;
        if runs {
            for e in &mut batch {
                e.run = arena.copy_run(mem, mem.entry(e.slot as usize), &mut scratch)?;
            }
        }
        // The runs hold the live table's entries alone and the table gives
        // a key one slot, so no batch key meets a key of the run.
        let mut ents = self.merged(&self.ents, &batch);
        // A run written again since this snapshot copied it, found by
        // its key; a slot in the batch was copied above. The set is the
        // log's, not a handle's: a handle's stale set is relative to the
        // snapshot it holds, and the base here may be one it adopted.
        if runs {
            let mut again: Vec<u32> = (self.log_at..log_at)
                .map(|i| mem.log_at(i).0 as u32)
                .filter(|&id| (id as usize) < from)
                .collect();
            again.sort_unstable();
            again.dedup();
            for id in again {
                let e = mem.entry(id as usize);
                let key = mem.key_of(e);
                let at = ents.partition_point(|a| self.key_of(a) < key);
                if ents
                    .get(at)
                    .is_some_and(|a| a.slot == id && a.run != NO_RUN)
                {
                    ents[at].run = arena.copy_run(mem, e, &mut scratch)?;
                }
            }
        }
        Ok(Snapshot {
            bases: self.bases.clone(),
            log_at,
            live_len: to,
            ..Snapshot::of(self.arena.clone(), runs, ents.into())
        })
    }

    /// Two runs of this snapshot's as one. No key is in both: the runs are
    /// one table's, and a table gives a key one slot.
    ///
    /// The longer between two keys of the shorter is in order already, and
    /// is copied whole: the merge that compared every pair was a compare an
    /// entry for a batch of a hundred. Each key's place is found from the
    /// last one's: by walking the longer where the shorter is dense in it,
    /// since a build's keys lie in key order in the arena and a walk streams
    /// them, and by a gallop where it is sparse, the log of the gap a key. A
    /// binary search over the rest of the run was its whole log of cold
    /// lines a key -- fourteen for a thousand keys over ten thousand, two
    /// milliseconds of a scan pass of four at a hundred thousand -- and the
    /// gallop alone still seven.
    pub(super) fn merged(&self, a: &[SnapKey], b: &[SnapKey]) -> Vec<SnapKey> {
        let (long, short) = if a.len() < b.len() { (b, a) } else { (a, b) };
        let mut out = Vec::with_capacity(long.len() + short.len());
        let sparse = long.len() > 64 * short.len();
        let mut i = 0usize;
        for (j, e) in short.iter().enumerate() {
            // With the longer walked to its end no key is read: what is
            // left of the shorter follows it whole.
            if i == long.len() {
                out.extend_from_slice(&short[j..]);
                break;
            }
            let key = self.key_of(e);
            let below = |x: &SnapKey| self.key_of(x) <= key;
            let at = if sparse {
                i + gallop_point(&long[i..], below)
            } else {
                let mut at = i;
                while at < long.len() && below(&long[at]) {
                    at += 1;
                }
                at
            };
            out.extend_from_slice(&long[i..at]);
            i = at;
            // What a checked build holds of the two runs: one entry a key.
            debug_assert!(
                out.last().is_none_or(|l| self.key_of(l) < key),
                "a key in two runs of one table"
            );
            out.push(*e);
        }
        out.extend_from_slice(&long[i..]);
        out
    }
    pub(super) fn get(&self, i: usize) -> Option<(&[u8], &SnapKey)> {
        self.ents
            .get(i)
            .map(|e| (self.arena.slice(e.off, e.len), e))
    }
    /// The first index at or past `from` whose key is not below `key`, or
    /// `end`, or the length where that is less: a table's walk over the main
    /// run against a partition's block boundaries, a few keys per boundary.
    pub(super) fn advance_below(&self, from: usize, end: usize, key: &[u8]) -> usize {
        let mut i = from;
        while let Some(e) = self.ents[..end.min(self.ents.len())].get(i) {
            if self.arena.slice(e.off, e.len) >= key {
                break;
            }
            i += 1;
        }
        i
    }
    /// First index whose key is not below `from`.
    ///
    /// The ends first: a start below every unsealed key -- every scan of a
    /// store whose inserts land past its loaded range, the YCSB shape -- is
    /// answered by one compare instead of a binary search over the snapshot,
    /// and a start above them all by two. A start inside the range pays
    /// those two compares on top of the search.
    pub(super) fn seek(&self, from: &[u8]) -> usize {
        let key = |e: &SnapKey| self.arena.slice(e.off, e.len);
        match self.ents.first() {
            None => return 0,
            Some(e) if from <= key(e) => return 0,
            _ => {}
        }
        if self.ents.last().is_some_and(|e| from > key(e)) {
            return self.ents.len();
        }
        self.ents.partition_point(|e| key(e) < from)
    }

    /// The run at `off` as a read under `wm` sees it, the way
    /// `MemTable::live_offs_into` sees a chain: chunks at or past the
    /// mark are not there, and everything older than the newest visible
    /// tombstone is dead. Returns the arena range of the live values'
    /// records and whether a visible tombstone was met.
    pub(super) fn run_visible(n: u32, v: &[u8], wm: u64) -> (std::ops::Range<usize>, bool) {
        let word = |p: usize| u32::from_le_bytes(v[p..p + 4].try_into().expect("four bytes"));
        let mut p = 0usize;
        let mut start = 0usize;
        let mut tomb = false;
        for _ in 0..n {
            let at = u64::from_le_bytes(v[p..p + 8].try_into().expect("eight bytes"));
            if at >= wm {
                break;
            }
            let len = word(p + 8) as usize;
            p += 12;
            if len == TOMB_LEN as usize {
                tomb = true;
                start = p;
            } else {
                p += len;
            }
        }
        (start..p, tomb)
    }

    pub(super) fn run_values<F: FnMut(&[u8])>(&self, off: u32, wm: u64, mut f: F) {
        let (n, v) = self.arena.run(off);
        let (range, _) = Snapshot::run_visible(n, v, wm);
        let mut p = range.start;
        while p < range.end {
            let len = u32::from_le_bytes(v[p + 8..p + 12].try_into().expect("four bytes")) as usize;
            p += 12;
            f(&v[p..p + len]);
            p += len;
        }
    }

    pub(super) fn run_has_tomb(&self, off: u32, wm: u64) -> bool {
        let (n, v) = self.arena.run(off);
        Snapshot::run_visible(n, v, wm).1
    }

    /// `run_values` for frozen table `i`'s run, which is its base's.
    pub(super) fn frozen_run_values<F: FnMut(&[u8])>(&self, i: usize, off: u32, wm: u64, f: F) {
        self.bases[i].run_values(off, wm, f)
    }

    /// `run_has_tomb` for frozen table `i`'s run, which is its base's.
    pub(super) fn frozen_run_has_tomb(&self, i: usize, off: u32, wm: u64) -> bool {
        self.bases[i].run_has_tomb(off, wm)
    }
}

/// Records ordered by their two prefix words as `(a, b)` compare, stably:
/// an LSD radix over only the bytes that differ somewhere among them, so
/// keys sharing a long prefix -- the suite's are sixteen digits whose
/// first ten are the same -- take a pass per byte that varies and none
/// for the rest.
pub(super) fn radix_by_prefix<V: blocks::Plain<(u64, u64, u32)>>(v: &mut V, scratch: &mut V) {
    // A run of one or none is sorted, and over an empty run the masks
    // below read every byte as varying: sixteen passes of a histogram
    // zeroed and summed for no records, 18,000 instructions of the first
    // scan over a store just drained, whose snapshot is built over the
    // empty table.
    if v.len() < 2 {
        return;
    }
    let (mut and_a, mut or_a, mut and_b, mut or_b) = (u64::MAX, 0u64, u64::MAX, 0u64);
    for r in v.iter() {
        and_a &= r.0;
        or_a |= r.0;
        and_b &= r.1;
        or_b |= r.1;
    }
    let varying = [and_b ^ or_b, and_a ^ or_a];
    scratch.clear();
    scratch.resize(v.len(), (0, 0, 0));
    for (word, vary) in varying.into_iter().enumerate() {
        let pick = |r: &(u64, u64, u32)| if word == 0 { r.1 } else { r.0 };
        for shift in (0..64).step_by(8) {
            if (vary >> shift) & 0xFF == 0 {
                continue;
            }
            let mut counts = [0usize; 256];
            for r in v.iter() {
                counts[((pick(r) >> shift) & 0xFF) as usize] += 1;
            }
            let mut sum = 0usize;
            for c in counts.iter_mut() {
                let n = *c;
                *c = sum;
                sum += n;
            }
            for &r in v.iter() {
                let b = ((pick(&r) >> shift) & 0xFF) as usize;
                scratch[counts[b]] = r;
                counts[b] += 1;
            }
            std::mem::swap(v, scratch);
        }
    }
}

/// `run.partition_point(below)` for a run whose answer is expected near
/// its start: probes at 1, 3, 7, ... from the start, each twice as far as
/// the last, until one fails, then a binary search inside the last span,
/// so the answer at distance `d` costs about two log `d` compares: fewer
/// than the run's log where `d` is well short of its length, twice it for
/// an answer at the end, which is why the caller walks a dense batch
/// instead.
pub(super) fn gallop_point(run: &[SnapKey], below: impl Fn(&SnapKey) -> bool) -> usize {
    let n = run.len();
    if n == 0 || !below(&run[0]) {
        return 0;
    }
    let mut lo = 0usize;
    let mut step = 1usize;
    let hi = loop {
        let probe = lo + step;
        if probe >= n {
            break n;
        }
        if below(&run[probe]) {
            lo = probe;
            step *= 2;
        } else {
            break probe;
        }
    };
    // `run[lo]` is below and `run[hi]` is not (or `hi` is the end).
    lo + 1 + run[lo + 1..hi].partition_point(below)
}

/// The first sixteen bytes of a key as two big-endian words, zero-padded,
/// so that comparing the words compares the keys wherever they differ
/// inside that prefix.
pub(super) fn key_prefix(k: &[u8]) -> (u64, u64) {
    let mut b = [0u8; 16];
    let n = k.len().min(16);
    b[..n].copy_from_slice(&k[..n]);
    (
        u64::from_be_bytes(b[..8].try_into().unwrap()),
        u64::from_be_bytes(b[8..].try_into().unwrap()),
    )
}

/// A settle's key for its resolve: rebuilt in `short` from the prefix
/// words the batch was sorted by where the key is no longer than they are,
/// which reads nothing of the table, and the
/// table's own bytes otherwise. `key_prefix` pads a short key with zeros,
/// so the words cut to the key's length are the key.
#[inline]
pub(super) fn settle_key<'a>(
    src: &'a MemTable,
    (a, b): (u64, u64),
    (off, len): (u32, u32),
    short: &'a mut [u8; 16],
) -> &'a [u8] {
    if len <= 16 {
        short[..8].copy_from_slice(&a.to_be_bytes());
        short[8..].copy_from_slice(&b.to_be_bytes());
        debug_assert_eq!(
            &short[..len as usize],
            src.key_at(off, len),
            "a short key's prefix words are not its bytes"
        );
        &short[..len as usize]
    } else {
        src.key_at(off, len)
    }
}

#[cfg(test)]
mod radix {
    /// The prefix radix orders as a stable sort by both words does: over
    /// prefixes that vary in a few low bytes (the suite's digits), in
    /// every byte, in the first word only, with ties, and over nothing.
    #[test]
    fn the_prefix_radix_orders_as_a_stable_sort_by_both_words_does() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rng = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let digits = |x: u64| {
            let (a, b) = super::key_prefix(format!("{x:016}").as_bytes());
            (a, b)
        };
        for n in [0usize, 1, 2, 17, 1000, 34_000] {
            for shape in 0..4 {
                let mut v: Vec<(u64, u64, u32)> = (0..n)
                    .map(|i| {
                        let (a, b) = match shape {
                            0 => digits(rng() % 300_000),
                            1 => (rng(), rng()),
                            2 => (rng() & 0xFF00_0000_0000_00FF, 7),
                            _ => (3, rng() % 8),
                        };
                        (a, b, i as u32)
                    })
                    .collect();
                let mut want = v.clone();
                want.sort_by_key(|t| (t.0, t.1));
                let mut scratch = Vec::new();
                super::radix_by_prefix(&mut v, &mut scratch);
                assert_eq!(v, want, "{n} records of shape {shape}");
            }
        }
    }
    /// The gallop answers as `partition_point` does for every monotone
    /// predicate over runs of every length, the answer at every place:
    /// the start, one past it, inside each probe's span, and the end.
    #[test]
    fn the_gallop_finds_the_partition_point() {
        let key = |i: usize| super::SnapKey {
            off: i as u32,
            len: 0,
            slot: i as u32,
            run: super::NO_RUN,
        };
        for n in [0usize, 1, 2, 3, 7, 8, 9, 100, 1000, 1025] {
            let run: Vec<super::SnapKey> = (0..n).map(key).collect();
            for at in 0..=n {
                let below = |e: &super::SnapKey| (e.off as usize) < at;
                assert_eq!(
                    super::gallop_point(&run, below),
                    run.partition_point(below),
                    "run of {n}, answer {at}"
                );
            }
        }
    }
}
