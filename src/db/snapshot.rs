//! The ordered snapshot of the memtable's keys that scans walk.

use super::*;

/// One key of the unsealed snapshot a scan merges: where the key sits in
/// the snapshot's arena, and where it sits in the live and the frozen
/// memtable (`u32::MAX` for absent), so emitting it is an indexed chain
/// walk and not a hash probe per table.
#[derive(Clone, Copy)]
pub(super) struct SnapKey {
    pub(super) off: u32,
    pub(super) len: u32,
    pub(super) mem: u32,
    pub(super) frozen: u32,
    /// The key's live and frozen chains copied into `Snapshot::vals` when
    /// the snapshot was built, or `NO_RUN`: a filed key carries none, and
    /// a key written again since the copy is read from its chain.
    pub(super) lrun: u32,
    pub(super) frun: u32,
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

/// PROTOTYPE: the arena a snapshot's key bytes and copied runs live in,
/// shared by every version of one snapshot and appended to by whichever
/// thread extends or files into one: the run keeper on its own thread, a
/// handle carrying a published snapshot forward at a scan, a handle
/// filing its own keys. A version names bytes by offset, and an offset
/// once written never moves or changes, so a version is a set of entries
/// over an arena that outlives it -- which is what lets an extension
/// append the batch alone where the version before it copied every key
/// and every run of the base into a fresh pair of vectors first, 1.4 MB
/// at ten thousand keys, for every batch.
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

    pub(super) fn append(&self, bytes: &[u8]) -> std::io::Result<u32> {
        let off = self.reserve(bytes.len())?;
        self.write(off, bytes);
        Ok(off)
    }
    /// `n` contiguous bytes reserved at once: the offset of the first,
    /// and the range to write them into. For a build that appends many
    /// keys at a time, one atomic where `append` takes one a key.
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

    /// PROTOTYPE: the whole chain of `e` appended, oldest chunk first,
    /// as a count and then each chunk's memtable offset, its length and,
    /// for a value, its bytes, in one contiguous reservation. Returns
    /// where the run starts.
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
    /// once and writes it through, where `append` and `copy_run` reserve
    /// per key and `copy_run` looks the block up for every word.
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
    /// The keys' bytes, and the runs. PROTOTYPE, the runs: each key's
    /// whole chain from the live table and from the frozen one, copied
    /// here when the snapshot is built or extended -- oldest chunk
    /// first, each with the arena offset it has in the memtable and its
    /// length, a tombstone by `TOMB_LEN` -- so a read of an overlaid key
    /// streams the copy instead of chasing the entry, the chain and the
    /// value through the memtable's own layout, two or three dependent
    /// misses a key that were a third of a block's build and of a wide
    /// walk on the store the lag sweep's last point leaves. A reader
    /// under a watermark honours it here as it does on the chain, by
    /// the chunk offsets; a key written again after the copy is found
    /// through the handle's stale set, fed from the write log past
    /// `log_at`, and read from the chain as before.
    pub(super) arena: std::sync::Arc<SnapArena>,
    /// PROTOTYPE: whether the runs were copied at all; a filed key has
    /// none either way.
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
    pub(super) ents: Vec<SnapKey>,
    /// The write log's length when the runs were copied: every log entry
    /// from here on may have moved a chain past its copy.
    pub(super) log_at: usize,
    /// The live memtable prefix `ents` was built over, which with the
    /// frozen table is everything it holds. A handle that adopts this
    /// snapshot rather than building its own reads it to know which of
    /// its logged slots the snapshot already has.
    pub(super) live_len: usize,
    /// Keys created since the build, on the merge paths: filed here from
    /// `snap_added` at each scan, in key order, so the snapshot outlives
    /// a write. A rebuild after every write batch was the whole cost of
    /// ycsb-E at thirty million keys without the block cache: 2,500
    /// rebuilds over two million unsealed keys. `fresh` takes each
    /// filing and is folded into `side` past a few hundred, so a filing
    /// moves a few hundred entries and not every key filed so far.
    pub(super) side: Vec<SnapKey>,
    pub(super) fresh: Vec<SnapKey>,
    /// How many of `snap_added` are filed.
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
    /// The arena, the bounds and the bases are shared between versions, so
    /// each is counted once, by `seen`.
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
        let sz = std::mem::size_of::<SnapKey>();
        out[3] += ((self.ents.len() + self.side.len() + self.fresh.len()) * sz) as u64;
        out[4] +=
            ((self.ents.capacity() + self.side.capacity() + self.fresh.capacity()) * sz) as u64;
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
        (self.frozen_copied(), self.live_len, self.log_at)
    }
    /// Whether every frozen entry a read meets carries its run: every
    /// base's, or for a snapshot with none its own.
    pub(super) fn frozen_copied(&self) -> bool {
        if self.bases.is_empty() {
            self.runs
        } else {
            self.bases.iter().all(|b| b.runs)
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
                mem: u32::MAX,
                frozen: i,
                lrun: NO_RUN,
                frun: base + p as u32 + e.key_len(),
            });
            p += wrote;
        }
        debug_assert!(p <= bytes, "the seal's copy outgrew its reservation");
        Some(Snapshot {
            arena: std::sync::Arc::new(arena),
            runs: true,
            bases: Vec::new(),
            ents,
            log_at: 0,
            live_len: 0,
            side: Vec::new(),
            fresh: Vec::new(),
            filed: 0,
            bounds: Default::default(),
        })
    }
    /// The keys `order` names of a table, each once and in key order, copied
    /// without their chains: what `Reader::build_over` makes of the table,
    /// from an order that is taken already. `live` is whether the table is
    /// the live one, and a frozen one otherwise.
    pub(super) fn of_order(mem: &MemTable, order: &[u32], live: bool) -> std::io::Result<Snapshot> {
        let key = |i: u32| mem.key_of(mem.entry(i as usize));
        let bytes = order.iter().map(|&i| key(i).len()).sum();
        let arena = SnapArena::with_capacity(bytes, true, mem.block_pool());
        let (mut off, mut room) = arena.reserve_bytes(bytes)?;
        let mut ents = Vec::with_capacity(order.len());
        for &i in order {
            let k = key(i);
            let (head, rest) = std::mem::take(&mut room).split_at_mut(k.len());
            head.copy_from_slice(k);
            room = rest;
            let (mem, frozen) = if live { (i, u32::MAX) } else { (u32::MAX, i) };
            ents.push(SnapKey {
                off,
                len: k.len() as u32,
                mem,
                frozen,
                lrun: NO_RUN,
                frun: NO_RUN,
            });
            off += k.len() as u32;
        }
        Ok(Snapshot {
            arena: std::sync::Arc::new(arena),
            ents,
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
                u.fz[i] = (e.frozen, e.frun);
            }
        }
        let live = [(&self.ents, c.i), (&self.side, c.j), (&self.fresh, c.k)];
        for (n, (run, pos)) in live.into_iter().enumerate() {
            if at >> (MAX_FROZEN + n) & 1 == 1 {
                let e = &run[pos];
                if e.mem != u32::MAX {
                    u.mem = e.mem;
                    u.lrun = e.lrun;
                }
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
    /// File the live memtable's slots `slots`, created since the build,
    /// as a sorted run: their keys copied into the arena, the batch
    /// sorted, merged into `fresh`, and `fresh` folded into `side` once
    /// it holds more than `SNAP_FRESH`.
    /// The keys copied in one reservation, as the lean builds copy a
    /// table's: a block the arena cannot be given is the error, with
    /// nothing filed.
    pub(super) fn file(&mut self, mem: &MemTable, slots: &[u32]) -> std::io::Result<()> {
        let mut batch: Vec<SnapKey> = Vec::with_capacity(slots.len());
        let total: usize = slots
            .iter()
            .map(|&slot| mem.entry(slot as usize).key_len() as usize)
            .sum();
        let arena = self.arena.clone();
        let (mut at, mut room) = arena.reserve_bytes(total)?;
        for &slot in slots {
            let e = mem.entry(slot as usize);
            let key = mem.key_of(e);
            let (head, rest) = std::mem::take(&mut room).split_at_mut(key.len());
            head.copy_from_slice(key);
            room = rest;
            let off = at;
            at += key.len() as u32;
            batch.push(SnapKey {
                off,
                len: key.len() as u32,
                mem: slot,
                frozen: u32::MAX,
                lrun: NO_RUN,
                frun: NO_RUN,
            });
        }
        batch.sort_by(|a, b| self.key_of(a).cmp(self.key_of(b)));
        let fresh = std::mem::take(&mut self.fresh);
        self.fresh = self.merged(fresh, batch);
        if self.fresh.len() > SNAP_FRESH {
            let (side, fresh) = (
                std::mem::take(&mut self.side),
                std::mem::take(&mut self.fresh),
            );
            self.side = self.merged(side, fresh);
        }
        Ok(())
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
    /// A block the arena cannot be given is the error, and no snapshot.
    pub(super) fn extend(
        &self,
        mem: &MemTable,
        to: usize,
        runs: bool,
    ) -> std::io::Result<Snapshot> {
        debug_assert!(
            self.ents.iter().all(|e| e.frozen == u32::MAX),
            "an extension is of live runs; a frozen table's own is a base"
        );
        let from = self.live_len;
        // The log's length first, then the chains: a write that lands
        // between is logged past this mark and read from its chain.
        let log_at = mem.log_len();
        let arena = self.arena.clone();
        let mut rscratch: Vec<(u64, u32)> = Vec::new();
        // Without the runs a batch key's place is one offset word, its
        // keys back to back in one reservation, its length the next
        // offset less its own and its slot its place in the batch.
        let lean = !runs;
        let mut batch: Vec<SnapKey> = Vec::with_capacity(if lean { 0 } else { to - from });
        let mut offs: Vec<u32> = Vec::with_capacity(if lean { to - from + 1 } else { 0 });
        // The batch's order from its keys' prefix words, as the build
        // takes it: the sort that compared the keys through the arena
        // was two block lookups a compare, a millisecond for five
        // thousand keys at a hundred thousand, where the radix over the
        // words touches the arena only for keys alike through sixteen
        // bytes.
        let mut recs: Vec<(u64, u64, u32)> = Vec::with_capacity(to - from);
        if lean {
            let total: usize = (from..to).map(|i| mem.entry(i).key_len() as usize).sum();
            let (mut at, mut room) = arena.reserve_bytes(total)?;
            for i in from..to {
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
        } else {
            for i in from..to {
                let e = mem.entry(i);
                let key = mem.key_of(e);
                let (a, b) = key_prefix(key);
                recs.push((a, b, batch.len() as u32));
                let lrun = if runs {
                    arena.copy_run(mem, e, &mut rscratch)?
                } else {
                    NO_RUN
                };
                batch.push(SnapKey {
                    off: arena.append(key)?,
                    len: key.len() as u32,
                    mem: i as u32,
                    frozen: u32::MAX,
                    lrun,
                    frun: NO_RUN,
                });
            }
        }
        let batch_at = |j: usize| -> SnapKey {
            if lean {
                SnapKey {
                    off: offs[j],
                    len: offs[j + 1] - offs[j],
                    mem: (from + j) as u32,
                    frozen: u32::MAX,
                    lrun: NO_RUN,
                    frun: NO_RUN,
                }
            } else {
                batch[j]
            }
        };
        let count = to - from;
        let key_at = |e: &SnapKey| arena.slice(e.off, e.len);
        if recs.len() > 1 {
            let mut pscratch: Vec<(u64, u64, u32)> = Vec::new();
            radix_by_prefix(&mut recs, &mut pscratch);
            drop(pscratch);
            let mut i = 0;
            while i < recs.len() {
                let mut j = i + 1;
                while j < recs.len() && (recs[j].0, recs[j].1) == (recs[i].0, recs[i].1) {
                    j += 1;
                }
                if j - i > 1 {
                    // A batch holds each key once, so the index only
                    // settles what the keys cannot, as the build's does.
                    recs[i..j].sort_by(|x, y| {
                        key_at(&batch_at(x.2 as usize))
                            .cmp(key_at(&batch_at(y.2 as usize)))
                            .then(x.2.cmp(&y.2))
                    });
                }
                i = j;
            }
        }
        let mut out = Snapshot {
            arena: self.arena.clone(),
            runs,
            bases: self.bases.clone(),
            ents: Vec::with_capacity(self.ents.len() + count),
            log_at,
            live_len: to,
            side: Vec::new(),
            fresh: Vec::new(),
            filed: 0,
            bounds: Default::default(),
        };
        // The run holds the live table's entries alone and the table
        // gives a key one slot, so no batch key meets a key of the run:
        // `push_sorted` pushes it. The run between two batch keys is
        // sorted already, and is copied whole: the merge that compared
        // every pair was a compare an entry for a batch of a hundred.
        // Each batch key's place is found from the last one's: by walking
        // the run where the batch is dense in it, since the run's keys
        // lie in key order in the arena and a walk streams them, and by a
        // gallop where it is sparse, the log of the gap a key. A binary
        // search over the rest of the run was its whole log of cold lines
        // a key -- fourteen for a thousand keys over ten thousand, two
        // milliseconds of a scan pass of four at a hundred thousand --
        // and the gallop alone still seven.
        let sparse = self.ents.len() > 64 * count;
        let mut i = 0usize;
        for r in &recs {
            let b = batch_at(r.2 as usize);
            // With the run walked to its end the key is not read at all:
            // what is left of the batch follows the run whole.
            let at = if i == self.ents.len() {
                i
            } else {
                let key = key_at(&b);
                let below = |a: &SnapKey| self.key_of(a) <= key;
                if sparse {
                    i + gallop_point(&self.ents[i..], below)
                } else {
                    let mut at = i;
                    while at < self.ents.len() && below(&self.ents[at]) {
                        at += 1;
                    }
                    at
                }
            };
            out.ents.extend_from_slice(&self.ents[i..at]);
            i = at;
            // One table's entries: a key is in one of them, so no fold
            // happens here, and the order the merge made is what a
            // checked build holds.
            debug_assert!(
                out.ents.last().is_none_or(|l| self.key_of(l) < key_at(&b)),
                "an extension's batch key at or below the entry before it"
            );
            out.push_folded(b, false);
        }
        out.ents.extend_from_slice(&self.ents[i..]);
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
                let at = out.ents.partition_point(|a| key_at(a) < key);
                if out
                    .ents
                    .get(at)
                    .is_some_and(|a| a.mem == id && a.lrun != NO_RUN)
                {
                    out.ents[at].lrun = arena.copy_run(mem, e, &mut rscratch)?;
                }
            }
        }
        Ok(out)
    }

    pub(super) fn merged(&self, a: Vec<SnapKey>, b: Vec<SnapKey>) -> Vec<SnapKey> {
        let mut out = Vec::with_capacity(a.len() + b.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < a.len() && j < b.len() {
            if self.key_of(&a[i]) <= self.key_of(&b[j]) {
                out.push(a[i]);
                i += 1;
            } else {
                out.push(b[j]);
                j += 1;
            }
        }
        out.extend_from_slice(&a[i..]);
        out.extend_from_slice(&b[j..]);
        out
    }
    pub(super) fn get(&self, i: usize) -> Option<(&[u8], &SnapKey)> {
        self.ents
            .get(i)
            .map(|e| (self.arena.slice(e.off, e.len), e))
    }
    /// The first index at or past `from` whose key is not below `key`, or
    /// the length: a table's walk over the main run against a partition's
    /// block boundaries, a few keys per boundary.
    pub(super) fn advance_below(&self, from: usize, key: &[u8]) -> usize {
        let mut i = from;
        while let Some(e) = self.ents.get(i) {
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
    /// `push_sorted` with the comparison against the last entry made by
    /// the caller: `same` folds `e` into it.
    pub(super) fn push_folded(&mut self, e: SnapKey, same: bool) {
        if let (true, Some(last)) = (same, self.ents.last_mut()) {
            if e.mem != u32::MAX {
                last.mem = e.mem;
                last.lrun = e.lrun;
            }
            if e.frozen != u32::MAX {
                last.frozen = e.frozen;
                last.frun = e.frun;
            }
            return;
        }
        self.ents.push(e);
    }

    /// PROTOTYPE: the run at `off` as a read under `wm` sees it, the way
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
    // A key that holds them all is read where it lies: the copy below is of
    // as many bytes as the key has, a call of its own.
    let b = match k.first_chunk::<16>() {
        Some(b) => *b,
        None => {
            let mut b = [0u8; 16];
            b[..k.len()].copy_from_slice(k);
            b
        }
    };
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
            mem: u32::MAX,
            frozen: u32::MAX,
            lrun: super::NO_RUN,
            frun: super::NO_RUN,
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
