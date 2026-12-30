//! A segment as the store holds it: its name and fences, its Bloom filter, and
//! what of it is read at first use.

use super::*;

/// The fences a piece over `piece` whose first key is `first`, below its
/// low fence, is read and merged by (`Db::widen_below_fence`): the low
/// fence of the partition of `parts` whose range holds `first` -- the
/// empty fence where none does, which is below every key -- and the
/// piece's own high fence.
pub(super) fn widened_fences(
    parts: &[Fence],
    piece: (&[u8], &Option<Vec<u8>>),
    first: &[u8],
) -> Fence {
    let lo = parts
        .iter()
        .find(|(lo, hi)| {
            (lo.is_empty() || lo.as_slice() <= first)
                && hi.as_ref().is_none_or(|h| first < h.as_slice())
        })
        .map(|p| p.0.clone())
        .unwrap_or_default();
    debug_assert!(
        piece.0.is_empty() || lo.as_slice() < piece.0,
        "a piece widened to a fence not below its own"
    );
    (lo, piece.1.clone())
}

#[cfg(test)]
mod widened_tests {
    use super::*;

    fn f(lo: &str, hi: Option<&str>) -> Fence {
        (lo.as_bytes().to_vec(), hi.map(|h| h.as_bytes().to_vec()))
    }

    /// A piece named over a partition other than the last, its first key
    /// two partitions below: it takes the low fence of the partition that
    /// holds that key and keeps its own high fence, so a merge over it
    /// spans the partitions from there to its own and no further.
    #[test]
    fn a_piece_over_a_middle_partition_takes_the_partition_of_its_first_key() {
        let parts = [
            f("", Some("d")),
            f("d", Some("h")),
            f("h", Some("m")),
            f("m", Some("r")),
            f("r", None),
        ];
        let piece = f("m", Some("r"));
        assert_eq!(
            widened_fences(&parts, (&piece.0, &piece.1), b"e"),
            f("d", Some("r"))
        );
        // At a partition's fence exactly, that partition's.
        assert_eq!(
            widened_fences(&parts, (&piece.0, &piece.1), b"h"),
            f("h", Some("r"))
        );
        // Below every fence but the first's: the first partition's.
        assert_eq!(
            widened_fences(&parts, (&piece.0, &piece.1), b"a"),
            f("", Some("r"))
        );
        // Over the last partition, open above.
        let last = f("r", None);
        assert_eq!(
            widened_fences(&parts, (&last.0, &last.1), b"n"),
            f("m", None)
        );
    }
}

pub(super) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A fence as a segment's name carries it, in hex. The door is told of a
/// fence that could take a name past what a directory holds
/// (`vault::fence_named`), which is what lets its every call ask one
/// question of a path whose names are all short.
pub(super) fn fence_hex(b: &[u8]) -> String {
    vault::fence_named(b.len());
    hex(b)
}

/// The byte a pair of hex digits spells, in either case.
fn hex_byte(&[h, l]: &[u8; 2]) -> Option<u8> {
    let digit = |b: u8| char::from(b).to_digit(16);
    Some((digit(h)? << 4 | digit(l)?) as u8)
}

/// The bytes `s` spells in hex, `None` where it is not pairs of digits.
pub(super) fn unhex(s: &str) -> Option<Vec<u8>> {
    let (pairs, []) = s.as_bytes().as_chunks::<2>() else {
        return None;
    };
    pairs.iter().map(hex_byte).collect()
}

/// `key` against the bytes `s` spells in hex, compared where they stand, and
/// `None` where `unhex` gives none, whatever stands ahead of what is wrong:
/// a landing asks it of every segment it opens.
pub(super) fn cmp_hex(key: &[u8], s: &str) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let (pairs, []) = s.as_bytes().as_chunks::<2>() else {
        return None;
    };
    let mut rest = key.iter();
    let mut ord = Ordering::Equal;
    for pair in pairs {
        let b = hex_byte(pair)?;
        if ord.is_eq() {
            ord = rest.next().map_or(Ordering::Less, |k| k.cmp(&b));
        }
    }
    if ord.is_eq() && rest.next().is_some() {
        ord = Ordering::Greater;
    }
    Some(ord)
}

/// The signature of `BlockedBloom`'s layout: what a stored filter is
/// compared against before its bits are trusted.
///
/// A form file of the z form (`zpages`) stores this filter's words, and a
/// filter answers "absent" for every key whose bits it does not hold. The
/// bits are a function of the segment's key index hash (`Blob::key_hash`:
/// a format quantity, whose change moves the magic, and under a seed the
/// segment carries), of `finalize` (two multipliers and two shifts),
/// of the block a hash chooses, of the probe walk in `slots_of`, and of the
/// blocks `with_capacity` allocates a key. Only the first is format. An edit
/// to any of the others moves no magic, no record version and no checksum,
/// so a form file built before it would attach with every check passing and
/// answer "absent" for keys it holds, with nothing raised. Whoever edits any
/// of them bumps this constant, and `zpages`' pin test -- a CRC of the words
/// of a filter built from fixed keys -- fails when they forget.
/// 2 when the filter took the segment's keyed hash where it took FNV-1a's.
pub(super) const BLOOM_SIG: u64 = 2;
/// Probe bits a key sets in its block, which `BLOOM_SIG` covers.
pub(super) const BLOOM_PROBES: u32 = 4;
/// Filter bits a key, which `BLOOM_SIG` covers.
pub(super) const BLOOM_BITS_PER_KEY: u32 = 10;

/// One 64-byte block per query, four probe bits inside it: the structure
/// measured at 82.1% of a single store when it is the only routing there
/// is. Here it guards only the bounded L0 tail, because every keys-sized
/// global router tried lost to routing by range -- the partitioned levels
/// below are routed by fences that cost two comparisons.
#[derive(Clone)]
pub(crate) struct BlockedBloom {
    pub(super) blocks: Vec<BloomBlock>,
    /// What `block_of` takes a hash's remainder by the block count with
    /// (`BlockedBloom::magic_for`).
    pub(super) magic: u64,
}

/// A filter's block, aligned to the line it is: a query's probes are all in
/// one block, so a block on a line of its own is one line a query. Held as
/// `[u64; 8]` in a `Vec`, the blocks took what the allocator gave, sixteen
/// bytes from glibc's heap and sixteen past a page from its own mappings,
/// so a block lay across two lines unless the allocation fell on a line,
/// and a query took one line or two by where its probes fell. The words a
/// form file stores are the same either way (`BlockedBloom::words`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C, align(64))]
pub(super) struct BloomBlock(pub(super) [u64; 8]);

const _: () =
    assert!(std::mem::size_of::<BloomBlock>() == 64 && std::mem::align_of::<BloomBlock>() == 64);

/// A Bloom built from key index words as they come (`Seg::word`): `add`
/// takes each word,
/// hints the word's block to the core and sets the bits
/// of the word taken `BLOOM_AHEAD` adds before, whose block has arrived
/// meanwhile -- a block is a random line of a filter of three hundred and
/// seventy kilobytes at three hundred thousand keys, and the first store
/// into it was a third of the streamed finish's closure. The filter is
/// the same whatever order its bits are set in.
pub(crate) struct BloomFill {
    pub(super) bloom: BlockedBloom,
    pub(super) ring: [u64; BLOOM_AHEAD],
    pub(super) n: usize,
}

/// Words a lookahead Bloom fill holds before setting their bits.
pub(super) const BLOOM_AHEAD: usize = 16;

impl BloomFill {
    pub(super) fn new(bloom: BlockedBloom) -> BloomFill {
        BloomFill {
            bloom,
            ring: [0; BLOOM_AHEAD],
            n: 0,
        }
    }

    /// One key by its key index word.
    #[inline]
    pub(super) fn add(&mut self, h: u64) {
        self.bloom.prefetch_word(h);
        let at = self.n % BLOOM_AHEAD;
        if self.n >= BLOOM_AHEAD {
            let due = self.ring[at];
            self.bloom.add_word(due);
        }
        self.ring[at] = h;
        self.n += 1;
    }

    /// The filter, every word added set.
    pub(super) fn finish(mut self) -> BlockedBloom {
        let held = self.n.min(BLOOM_AHEAD);
        for k in 0..held {
            let h = self.ring[(self.n - held + k) % BLOOM_AHEAD];
            self.bloom.add_word(h);
        }
        self.bloom
    }
}

impl BlockedBloom {
    /// The blocks a filter for `n` keys has: `BLOOM_BITS_PER_KEY` bits a key
    /// in whole blocks of 512 bits, and one block at the least. The one
    /// definition of the filter's size, which what prices a stored filter
    /// (`zpages::filter_bytes`) asks and does not restate.
    pub(super) fn blocks_for(n: usize) -> usize {
        (n * BLOOM_BITS_PER_KEY as usize).div_ceil(512).max(1)
    }

    /// Out of its caller's line: the aligned blocks are zeroed here, with
    /// the vector registers, and inlined into a walk that calls once a key
    /// (`Seg::bloom_and_tombs`) the compiler cleared those registers before
    /// every call of the walk, an instruction a key for a store made once a
    /// filter.
    #[inline(never)]
    pub(super) fn with_capacity(n: usize) -> BlockedBloom {
        BlockedBloom::of_blocks(vec![BloomBlock([0u64; 8]); BlockedBloom::blocks_for(n)])
    }

    pub(super) fn of_blocks(blocks: Vec<BloomBlock>) -> BlockedBloom {
        let magic = BlockedBloom::magic_for(blocks.len());
        BlockedBloom { blocks, magic }
    }

    /// The multiplier `block_of` reduces by for `n` blocks: the ceiling of
    /// 2^64 over `n`, which for one block wraps to nothing and reduces
    /// every hash to block zero.
    pub(super) fn magic_for(n: usize) -> u64 {
        (u64::MAX / (n as u64).max(1)).wrapping_add(1)
    }

    /// The block a hash's high half names: that half's remainder by the
    /// block count, the mapping `BLOOM_SIG` covers, taken by two
    /// multiplies where it was a divide (Lemire's remainder, exact for a
    /// dividend and a divisor of thirty-two bits each). A point read over
    /// a piece took the divide twice, at the hint for the block and at
    /// the test of it, twenty-odd cycles each behind which the test's
    /// answer waits. A filter of more blocks than thirty-two bits count,
    /// which is more than a quarter of a terabyte of filter, keeps the
    /// half as it is, every value of it being under the count.
    #[inline(always)]
    pub(super) fn block_of(&self, h: u64) -> usize {
        BlockedBloom::reduce(h >> 32, self.blocks.len() as u64, self.magic)
    }

    /// `a`'s remainder by `n`, for `a` under 2^32 and `magic` the
    /// multiplier `magic_for(n)` gives (`block_of`).
    #[inline(always)]
    pub(super) fn reduce(a: u64, n: u64, magic: u64) -> usize {
        if n > u64::from(u32::MAX) {
            return a as usize;
        }
        ((u128::from(magic.wrapping_mul(a)) * u128::from(n)) >> 64) as usize
    }

    /// The hash's second half: the finalizer that spreads a key's word.
    pub(super) fn finalize(h: u64) -> u64 {
        let h = (h ^ (h >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        h ^ (h >> 31)
    }

    /// `key`'s hash in a filter of the segment whose key index hashes by
    /// `kh` (`Blob::key_hash`): the finish of the index's word, so a writer
    /// that kept the index's words has the filter's for every key, and a
    /// read takes one word for the index and the filter. A form file of the
    /// z form stores the filter's words, so this hash is a stored quantity
    /// there: `BLOOM_SIG` moves with any edit to it, and `zpages` pins the
    /// words.
    pub(super) fn hash(kh: &flatindex::KeyHash, key: &[u8]) -> u64 {
        BlockedBloom::finalize(kh.hash(key).bits())
    }

    /// The filter a walk of a segment's keys would build, from the keys'
    /// words the segment writer kept for the index (`Seed::hash`): what
    /// the landing takes instead of walking the records it just wrote,
    /// which was three quarters of the segment work's time over an
    /// ordered load. The fill asks ahead (`BloomFill`).
    pub(super) fn from_key_words(hashes: &[u64]) -> BlockedBloom {
        let mut f = BloomFill::new(BlockedBloom::with_capacity(hashes.len()));
        for &h in hashes {
            f.add(h);
        }
        f.finish()
    }

    /// A hint to fetch the block `add_word(h)` sets bits in; nothing is read.
    #[inline]
    pub(super) fn prefetch_word(&self, h: u64) {
        let bi = self.block_of(BlockedBloom::finalize(h));
        prefetch_lines(self.blocks[bi].0.as_ptr() as *const u8, 64);
    }

    /// One key by its key index word, as `from_key_words` adds each.
    pub(super) fn add_word(&mut self, h: u64) {
        let (bi, probes) = self.slots_of(BlockedBloom::finalize(h));
        for (w, m) in probes {
            self.blocks[bi].0[w] |= m;
        }
    }

    pub(super) fn slots(
        &self,
        kh: &flatindex::KeyHash,
        key: &[u8],
    ) -> (usize, [(usize, u64); BLOOM_PROBES as usize]) {
        self.slots_of(BlockedBloom::hash(kh, key))
    }

    pub(super) fn slots_of(&self, h: u64) -> (usize, [(usize, u64); BLOOM_PROBES as usize]) {
        let bi = self.block_of(h);
        let mut probes = [(0usize, 0u64); BLOOM_PROBES as usize];
        let mut x = h;
        for p in &mut probes {
            x = x.wrapping_mul(0x9e3779b97f4a7c15).wrapping_add(1);
            let bit = (x >> 55) as usize & 511;
            *p = (bit >> 6, 1u64 << (bit & 63));
        }
        (bi, probes)
    }

    pub(super) fn insert(&mut self, kh: &flatindex::KeyHash, key: &[u8]) {
        let (bi, probes) = self.slots(kh, key);
        for (w, m) in probes {
            self.blocks[bi].0[w] |= m;
        }
    }

    #[inline]
    pub(super) fn maybe_contains(&self, kh: &flatindex::KeyHash, key: &[u8]) -> bool {
        self.maybe_contains_hash(BlockedBloom::hash(kh, key))
    }

    /// `maybe_contains` for a key whose word in the segment's key index
    /// (`Seg::word`) the caller has.
    #[inline]
    pub(super) fn maybe_contains_word(&self, fnv: u64) -> bool {
        self.maybe_contains_hash(BlockedBloom::finalize(fnv))
    }

    /// A hint to fetch the block `maybe_contains_hash(h)` reads; nothing
    /// is read.
    #[inline]
    pub(super) fn prefetch_hash(&self, h: u64) {
        let bi = self.block_of(h);
        prefetch_lines(self.blocks[bi].0.as_ptr() as *const u8, 64);
    }

    /// `maybe_contains` for a key whose hash (`BlockedBloom::hash`) the
    /// caller has: a point read through a form file hashes its key once
    /// for the key table and for this.
    #[inline]
    pub(super) fn maybe_contains_hash(&self, h: u64) -> bool {
        let (bi, probes) = self.slots_of(h);
        let b = &self.blocks[bi].0;
        probes.iter().all(|&(w, m)| b[w] & m != 0)
    }

    /// The words as a form file stores them: every block's eight words
    /// little-endian, block after block. The one encoding, which
    /// `from_words` reverses and the layout's pin test hashes.
    pub(super) fn words(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.blocks.len() * 64);
        for b in &self.blocks {
            for w in &b.0 {
                v.extend_from_slice(&w.to_le_bytes());
            }
        }
        v
    }

    /// A filter from the words `words` wrote, or `None` for a length that
    /// is not whole blocks or is nothing.
    pub(super) fn from_words(bytes: &[u8]) -> Option<BlockedBloom> {
        if bytes.is_empty() || !bytes.len().is_multiple_of(64) {
            return None;
        }
        let blocks = bytes
            .as_chunks::<64>()
            .0
            .iter()
            .map(|c| {
                let mut b = [0u64; 8];
                for (w, x) in b.iter_mut().zip(c.as_chunks::<8>().0) {
                    *w = u64::from_le_bytes(*x);
                }
                BloomBlock(b)
            })
            .collect();
        Some(BlockedBloom::of_blocks(blocks))
    }
}

/// A partition merge in flight (`Maint::compacting`): the input names it
/// will retire, the fences it rewrites (`None` for the first
/// partitioning, which takes every segment), the thread producing the
/// outputs, and for `SUPDB_MERGE_TRACE` the planner it started from and
/// when.
pub(super) struct Merging {
    pub(super) inputs: Vec<String>,
    /// The inputs' bytes at the merge's start (`Shared::in_merge_bytes`).
    pub(super) bytes: u64,
    pub(super) fences: Option<Vec<Fence>>,
    pub(super) handle: MergeHandle,
    pub(super) why: (usize, bool),
    /// A join of small partitions (`Maint::join_ranges`).
    pub(super) join: bool,
    /// Begun by the store's open and by nobody's ask (`Maint::unasked`).
    pub(super) unasked: bool,
    pub(super) began: std::time::Instant,
    /// The ids the merge's outputs took (`Emitter::take_id`), for the
    /// removal of what it wrote where it lands nothing
    /// (`Maint::merge_failed`).
    pub(super) taken: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
    /// The merge's job has returned or unwound (`MergeEnd`): what a wait
    /// for its end reads, since its handle reads finished only after the
    /// thread's exit, which the wake made from the thread precedes.
    pub(super) ended: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// A merge thread's end, returned or unwound, said where it is dropped:
/// `Merging::ended` set, then the segment work's thread and whoever waits
/// for the merge's end woken (`Shared::merge_wakers`).
pub(super) struct MergeEnd {
    pub(super) ended: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) wake: Option<std::thread::Thread>,
    pub(super) shared: std::sync::Arc<Shared>,
}

impl Drop for MergeEnd {
    fn drop(&mut self) {
        self.ended.store(true, AtomicOrdering::Release);
        self.shared.merge_wakers.wake();
        if let Some(t) = &self.wake {
            t.unpark();
        }
    }
}

impl Merging {
    /// Whether this merge holds any of `inputs`, or a range any of
    /// `fences` overlaps (`merges_meet`).
    pub(super) fn holds(&self, inputs: &[String], fences: Option<&[Fence]>) -> bool {
        merges_meet(&self.inputs, self.fences.as_deref(), inputs, fences)
    }
}

/// Whether two merges, each its inputs and its fences, would touch the
/// same thing: an input both take, or a range both rewrite. The first
/// partitioning (no fences) takes every segment and meets everything. The
/// fences are each merge's own, disjoint and in key order, and one side's
/// names and ranges are searched for each of the other's: two merges of
/// small partitions hold thousands each.
pub(super) fn merges_meet(
    a_inputs: &[String],
    a_fences: Option<&[Fence]>,
    b_inputs: &[String],
    b_fences: Option<&[Fence]>,
) -> bool {
    let (Some(a), Some(b)) = (a_fences, b_fences) else {
        return true;
    };
    let among = Among::of(a_inputs);
    b_inputs.iter().any(|n| among.has(n))
        || a.iter().any(|(lo, hi)| !fences_met(b, lo, hi).is_empty())
}

/// A form file build in flight on the builder's thread (`Maint::z_step`):
/// its target, its thread, the flag that stops it, and whether the file
/// under the form file's name was one an attach refused, which the build
/// replaces or, declined, removes.
pub(super) struct ZBuild {
    pub(super) seg: std::sync::Arc<Seg>,
    pub(super) job: ZJob,
    /// When the job was spawned, for the trace's account of a build's
    /// collect against its own wall (`SUPDB_ZPAGES_TRACE`).
    pub(super) started: std::time::Instant,
    pub(super) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) refused: bool,
    /// A build ahead of the controller's decision: its file is left on disk unattached
    /// unless the controller wants builds by the time it is collected, and
    /// a decision that wants none does not cancel it.
    pub(super) dormant: bool,
    /// A re-code of a served partition into the other form
    /// (`ZKind::Convert`): collected by a swap of the cell, and a build that
    /// installs nothing leaves the partition as it was served.
    pub(super) convert: bool,
}

/// What the record of the form files' codings keeps for a file `plan`
/// builds in the block body (`Maint::z_ahead_coding`,
/// `Shared::z_finish_coded`): the plan's raw tails. One predicate for both
/// sites that record it, since `Maint::z_file_refused` holds an entry from
/// either to one pick, and a record two sites take two ways gives a file
/// built by one a verdict the other's file of the same plan does not get. A
/// stride file is on no record (`z_on_record`): the pick is between the block body's two codings, and a stride
/// file on record under the plan's flag was given back at its attach and
/// built again into the same bytes whenever the pick moved, and read as
/// covering nothing meanwhile.
pub(super) fn z_coded_record(plan: &zfile::BuildPlan) -> bool {
    plan.raw_tails
}

/// Whether the record of the codings holds an entry for the file `b`: one
/// in the block body, whose coding a pick may refuse, and not a stride file.
pub(super) fn z_on_record(b: &zfile::Built) -> bool {
    b.coding != zfile::FileCoding::Stride
}

/// The record's entry for the file a build of `plan` made as `b`: the
/// plan's coding where it is on record (`z_on_record`), none otherwise.
pub(super) fn z_coded_entry(plan: &zfile::BuildPlan, b: &zfile::Built) -> Option<bool> {
    z_on_record(b).then(|| z_coded_record(plan))
}

/// A form file `b` built under `name` and left on disk for a later attach:
/// its trailer's word kept for that attach where it is a stride file whose
/// read-back read the device (`zfile::Built::left_seal`,
/// `Shared::z_left_seals`), and any word an earlier build left under the
/// name dropped where this one leaves none, so that the record names what
/// the name holds. Two builds of one partition write the same trailer, so
/// an earlier build's word stands for a later build's file wherever the
/// later one leaves it: a build whose read-back read the cache would be
/// trusted by the word of one that read the device. No such pair is made
/// by the paths that start builds -- a build at a merge's output finish
/// names a file no build has named before, every other build of a
/// partition's form passes through the attach of the file on disk first
/// (`Maint::z_attach_on_disk`), which takes the name's word, and none
/// starts while another build of the same form file is in flight
/// (`zfile::same_zpg`) -- and the drop here is what keeps the record true
/// should one be.
pub(super) fn z_leave_seal(shared: &Shared, name: String, b: &zfile::Built) {
    let mut seals = shared
        .z_left_seals
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match b.left_seal() {
        Some(seal) => {
            seals.insert(name, seal);
        }
        None => {
            seals.remove(&name);
        }
    }
}

/// A build at a merge's output finish as the segment work takes it in
/// (`Shared::z_finish_coded`): its form file's name, whether the file is on
/// the codings' record and raw-tailed (`z_coded_entry`), and what it said
/// of the stride form (`zfile::Outcome::stride_code`).
pub(super) type FinishCoded = (String, Option<bool>, Option<u8>);

/// What a merge's thread is given to build each output's form file as the
/// output is finished (`Options::zpages_build_at_finish`): the builder's
/// plan as the builds ahead would have it, the store's counters and holds,
/// and how many builds may run at once.
pub(super) struct ZFinish {
    pub(super) dir: PathBuf,
    pub(super) plan: zfile::BuildPlan,
    pub(super) shared: std::sync::Arc<Shared>,
    pub(super) slots: usize,
    /// `SUPDB_ZPAGES_TRACE`: one line a build, its wall, CPU and major
    /// faults, which say whether it read the output warm.
    pub(super) trace: bool,
    pub(super) epoch: std::time::Instant,
}

impl ZFinish {
    /// `name`'s form file built on a thread of its own once a slot is
    /// free; the merge's thread waits for the slot. The count of builds in
    /// flight is bumped before the thread exists, so that a wait for every
    /// build to end reads it whole.
    pub(super) fn build(&self, name: &str) {
        let (Some(id), Some(end)) = (Db::name_id(name), Db::name_end_seq(name)) else {
            return;
        };
        let path = self.dir.join(name);
        let out = self.dir.join(zfile::zpg_name(id, end));
        let shared = self.shared.clone();
        // Woken at each build's end (`Shared::z_finish_wakers`).
        let mut waiting = None;
        loop {
            if let Some(w) = &waiting {
                Waiting::arm(w);
            }
            let n = shared.z_finish_live.load(AtomicOrdering::Acquire);
            if n < self.slots
                && shared
                    .z_finish_live
                    .compare_exchange(n, n + 1, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
                    .is_ok()
            {
                break;
            }
            if n < self.slots {
                // Lost the slot to another merge's take: look again.
                continue;
            }
            match &waiting {
                Some(w) => {
                    zfile::ZEvents::add(&shared.z.finish_waits, 1);
                    Waiting::park(w);
                }
                None => waiting = Some(shared.z_finish_wakers.enter()),
            }
        }
        drop(waiting);
        zfile::ZEvents::add(&shared.z.finish_starts, 1);
        shared
            .z_finish_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name.to_string());
        let plan = self.plan.clone();
        let hold = shared.zbuild_hold.clone();
        let (trace, epoch, label) = (self.trace, self.epoch, name.to_string());
        // The slot given back once, wherever the closure is dropped: after
        // the job's return, through its unwind, or unrun where the spawn
        // fails, which drops the closure it could not start
        // (`ZFinishEnd`).
        let ended = ZFinishEnd {
            shared: shared.clone(),
            name: label.clone(),
        };
        let builder = thread_named("supdb-zbuild");
        // A test's: a stack no address space holds, so that the kernel
        // refuses the thread and the spawn fails as it would out of memory.
        #[cfg(test)]
        let builder = if shared.fail_finish_spawn.swap(false, AtomicOrdering::AcqRel) {
            builder.stack_size(1 << 50)
        } else {
            builder
        };
        let spawned = shared.life.clone().thread(builder, move || {
            // Dropped past everything else the build holds, so that whoever
            // it wakes finds nothing of the store left here (`spent`).
            let _ended = ended;
            spent(move || {
                #[cfg(test)]
                if shared.panic_finish.swap(false, AtomicOrdering::AcqRel) {
                    panic!("a test's panic of a build at a merge's finish");
                }
                let r = if zbuild_hold_wait(&hold, ZHOLD_START, Some(&shared.life)) {
                    Ok(zfile::Outcome::Cancelled)
                } else {
                    zfile::open_seg(&path)
                        .and_then(|f| zfile::build_file(f, &path, &out, id, end, &plan))
                };
                let ev = &shared.z;
                let stride = r.as_ref().ok().and_then(zfile::Outcome::stride_code);
                match r {
                    Ok(zfile::Outcome::Built(b)) => {
                        if trace {
                            eprintln!(
                                "zfinish t={:.1} {label} wall_ms {} cpu_ms {} majflt {} file_mb {:.1} drop {}",
                                epoch.elapsed().as_secs_f64(),
                                b.wall_us / 1000,
                                b.cpu_us / 1000,
                                b.majflt,
                                b.file_bytes as f64 / 1e6,
                                plan.drop_output
                            );
                        }
                        // The record and the word first, the counts after
                        // them: a count is what a waiter reads, and one read
                        // before the word is in reads a build whose word is
                        // not yet kept.
                        shared
                            .z_finish_coded
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((zfile::zpg_name(id, end), z_coded_entry(&plan, &b), stride));
                        z_leave_seal(&shared, zfile::zpg_name(id, end), &b);
                        ev.built(&b);
                        zfile::ZEvents::add(&ev.prebuilt, 1);
                        zfile::ZEvents::add(&ev.finish_builds, 1);
                    }
                    Ok(zfile::Outcome::Declined(d)) => ev.declined(d),
                    Ok(zfile::Outcome::Cancelled) => zfile::ZEvents::add(&ev.build_cancelled, 1),
                    // Only a conversion asks for the stride form alone, and
                    // an output at its finish is no conversion: nothing was
                    // written, and nothing serves the output yet.
                    Ok(zfile::Outcome::NotStride(why)) => ev.stride_declined(why),
                    // The build's failed sync kept, as the collectors of
                    // the controller's builds keep one (`Db::z_collect`):
                    // no collector takes this build in.
                    Err(e) => {
                        if vault::is_sync_failure(&e) {
                            shared.wedge(KEPT_SYNC, &e);
                        }
                        zfile::ZEvents::add(&ev.finish_failed, 1);
                    }
                }
            })
        });
        match spawned {
            Ok(h) => {
                let mut kept = self
                    .shared
                    .z_finish_threads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let (done, running): (Vec<_>, Vec<_>) =
                    kept.drain(..).partition(|h| h.is_finished());
                *kept = running;
                kept.push(h);
                drop(kept);
                for d in done {
                    let _ = d.join();
                }
            }
            // The slot is given back by the closure's drop.
            Err(_) => zfile::ZEvents::add(&self.shared.z.finish_failed, 1),
        }
    }
}

/// Whether the store reads as out of core for the mechanisms that are for
/// one: the compact form installed (`zselect::GATE_Z`), the controller's
/// verdict, under `Options::out_of_core_installed`; the gate anywhere past
/// the raw form, its census among them, without it.
pub(super) fn out_of_core(opts: &Options, gate: u8) -> bool {
    if opts.out_of_core_installed {
        gate == zselect::GATE_Z
    } else {
        gate != zselect::GATE_RAW
    }
}

/// A build's end at a merge's finish, returned or unwound, said where it
/// is dropped: its name taken off the builds in flight, its slot given
/// back, then whoever waits for a slot or for every build woken
/// (`Shared::z_finish_wakers`). A build that panicked skipped all three
/// while they were the closure's last lines, and its detached thread left
/// the count up for good: the waits at a settle and a close never ended.
pub(super) struct ZFinishEnd {
    pub(super) shared: std::sync::Arc<Shared>,
    pub(super) name: String,
}

impl Drop for ZFinishEnd {
    fn drop(&mut self) {
        z_finish_release(&self.shared, &self.name);
        self.shared
            .z_finish_live
            .fetch_sub(1, AtomicOrdering::AcqRel);
        self.shared.z_finish_wakers.wake();
        #[cfg(test)]
        while self.shared.finish_end_pause.load(AtomicOrdering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// `name` no longer being built at its merge's output finish: one entry
/// taken out, since an output is built once.
pub(super) fn z_finish_release(shared: &Shared, name: &str) {
    let mut names = shared
        .z_finish_names
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(i) = names.iter().position(|n| n == name) {
        names.swap_remove(i);
    }
}

/// The live partitions against the form files on disk, by the sample's rule
/// (`Maint::z_files_cover`).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ZCover {
    /// Partitions counted: not declined (a refused coding aside) and not a
    /// merge's input.
    pub(super) counted: usize,
    /// Of them, with a form file on disk or attached.
    pub(super) on_disk: usize,
    /// Their keys, and the keys of those on disk, missing a file, and
    /// uncovered: missing with no build in flight and no resident records
    /// to stand in.
    pub(super) nkeys: u64,
    pub(super) on_disk_keys: u64,
    pub(super) missing_keys: u64,
    pub(super) uncovered_keys: u64,
}

impl ZCover {
    /// Whether the files on disk cover the keys the install needs
    /// (`zselect::COVERED_ENOUGH`).
    pub(super) fn covers(&self) -> bool {
        self.on_disk > 0
            && self.uncovered_keys as f64 <= (1.0 - zselect::COVERED_ENOUGH) * self.nkeys as f64
    }
}

/// What a sampler's reading is refreshed from (`Maint::z_sample_refresh`):
/// its costs, the fill's time a record, and the attach's price a file.
#[derive(Clone, Copy, Debug)]
pub(super) struct ZReading {
    pub(super) costs: zselect::Costs,
    pub(super) fill_per_record: f64,
    pub(super) attach_per_file: f64,
}

/// The form file builder's job, a build or a warm, said ended on its
/// thread as this drops, whichever way it ends: counted first, so that a
/// turn the wake brings finds it ended
/// (`ZCounts::job_ends`), then the second form's settle woken
/// (`Shared::z_job_wakers`), then the segment work's thread, after the
/// wait, which an unpark of the thread first could end before the wake
/// read its slot. A job that unwound past the count left the ends one short
/// of the starts for the store's life, and a settle waiting out its long
/// floor.
pub(super) struct ZJobEnd {
    pub(super) shared: std::sync::Arc<Shared>,
    pub(super) wake: Option<std::thread::Thread>,
}

#[cfg(test)]
impl ZJobEnd {
    /// A test's: a job of `kind` panics here where one is asked to
    /// (`Shared::panic_zjob`).
    pub(super) fn panics(&self, kind: u8) {
        let (acq, rel) = (AtomicOrdering::Relaxed, AtomicOrdering::AcqRel);
        let asked = &self.shared.panic_zjob;
        if asked.compare_exchange(kind, 0, rel, acq).is_ok() {
            panic!("a test's panic of a form file's job");
        }
    }
}

impl Drop for ZJobEnd {
    fn drop(&mut self) {
        zfile::ZEvents::add(&self.shared.z.job_ends, 1);
        self.shared.z_job_wakers.wake();
        if let Some(t) = self.wake.take() {
            t.unpark();
        }
    }
}

/// `f` run and gone, with everything it captured, when this returns: for a
/// thread whose guards have to outlive what its body holds. A closure
/// called where it is written is a temporary of its caller's last
/// expression, dropped after the caller's locals, its guards among them;
/// handed here by value, it is dropped here.
pub(super) fn spent<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Waits for every build at a merge's output finish to end.
///
/// Inline, the look alone where nothing builds; the wait out of line,
/// woken at each build's end (`Shared::z_finish_wakers`).
#[inline]
pub(super) fn z_finish_wait(shared: &Shared) {
    if shared.z_finish_live.load(AtomicOrdering::Acquire) != 0 {
        z_finish_wait_slow(shared);
    }
}

#[cold]
#[inline(never)]
pub(super) fn z_finish_wait_slow(shared: &Shared) {
    let w = shared.z_finish_wakers.enter();
    loop {
        w.arm();
        if shared.z_finish_live.load(AtomicOrdering::Acquire) == 0 {
            return;
        }
        w.park();
    }
}

/// What the builder's thread is running: a build, or a warm of an attached
/// form file (`Options::zpages_warm`).
pub(super) enum ZJob {
    Build(crate::bytes::ThreadHandle<Result<zfile::Outcome>>),
    Warm(crate::bytes::ThreadHandle<Result<zfile::Warm>>),
}

impl ZJob {
    pub(super) fn is_finished(&self) -> bool {
        match self {
            ZJob::Build(h) => h.is_finished(),
            ZJob::Warm(h) => h.is_finished(),
        }
    }

    /// Joined, with the failure of a build that had one.
    pub(super) fn join(self) -> Option<std::io::Error> {
        match self {
            ZJob::Build(h) => thread_joined("joins a build of a form", h).ok()?.err(),
            ZJob::Warm(h) => {
                let _ = thread_joined("joins a build of a form", h);
                None
            }
        }
    }
}

/// Why a partition is given a job: it has no form file, its last build
/// failed and the backoff has passed, or its form file failed a check; or its
/// form file is attached and cold to this process, and is to be warmed; or
/// its form file serves and is to be built again in the other form.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ZKind {
    Build,
    Retry,
    Rebuild,
    Warm,
    /// The served form file built again in the other form, the stride form
    /// for a block file and the block form for a stride file, and swapped
    /// in (`Options::zpages_stride_convert`).
    Convert,
}

/// `seg`'s form file taken out of its cell and retired through the epoch --
/// a reader pinned before the take may be walking it, and the sweep frees
/// it past every such pin -- and its file renamed to a dead name: the path
/// of the dead name, for the caller to unlink where nobody waits, or
/// `None` where there was nothing to retire or nothing is left to unlink.
pub(super) fn z_retire_cell(shared: &Shared, dir: &Path, seg: &Seg) -> Option<PathBuf> {
    if !z_take_cell(shared, seg, false) {
        return None;
    }
    z_dead_rename(shared, dir, seg)
}

/// The take of `z_retire_cell`, with the file left under its name: whether
/// there was a form file to take. With `drop`, the taken files' pages go out
/// of the page cache (`ZFile::drop_cache`), which a reader still walking one
/// faults back, for a release under the hot-raw policy, whose raw pages take
/// the room.
pub(super) fn z_take_cell(shared: &Shared, seg: &Seg, drop: bool) -> bool {
    let p = seg.z.take();
    if p.is_null() {
        return false;
    }
    if drop {
        // SAFETY: taken from the cell above and owned here until the push;
        // the retire list frees it past every pinned reader.
        unsafe { &*p }.drop_cache();
    }
    z_retire(shared, seg, p, drop.then(|| seg.blob.id()));
    true
}

/// `old`, which its caller has just taken or replaced in `seg`'s cell,
/// retired: as published when the segment was, since the cell is a word a
/// snapshot that holds the segment may read at any time. `back` is
/// `RetiredZ::back`.
pub(super) fn z_retire(shared: &Shared, seg: &Seg, old: *mut zfile::ZFile, back: Option<u64>) {
    let born = seg.born.load(AtomicOrdering::Relaxed);
    let old = RetiredZ { z: old, back };
    retire_in(&shared.readers, &shared.retired_z, born, old);
    shared.owe();
}

/// The form file a release took out of `seg`'s cell (`z_take_cell`) put in
/// it again, where a snapshot has kept it since: whether one was. Attached
/// from its name instead, each release and way back under one snapshot left
/// it one more file open and mapped. One the same file's reader before this
/// one gave up (`Seg::returned`) stays where it waits, and this one's is
/// attached from the name: a snapshot older than `seg` walks it, and what
/// `seg` retires waits for no such snapshot (`Seg::born`).
pub(super) fn z_take_back(shared: &Shared, seg: &Seg) -> bool {
    let id = seg.blob.id();
    let waits = |r: &RetiredZ| {
        // SAFETY: in the list's hands, which free it last.
        r.back == Some(id) && !unsafe { &*r.z }.damaged()
    };
    let born = seg.born.load(AtomicOrdering::Relaxed);
    let Some(old) = shared.retired_z.take_back(&shared.readers, born, waits) else {
        return false;
    };
    let p = old.into_raw();
    if seg.z.put_back(p) {
        return true;
    }
    z_retire(shared, seg, p, Some(id));
    false
}

/// `seg`'s copy of its heads given back, by `z_retire`'s rule, for a later
/// look's sweep: whether it had one.
pub(super) fn heads_retire(shared: &Shared, seg: &Seg) -> bool {
    let Some(buf) = seg.disown_heads() else {
        return false;
    };
    let born = seg.born.load(AtomicOrdering::Relaxed);
    retire_bumped(&shared.readers, &shared.retired_heads, born, buf);
    true
}

/// `seg`'s form file on disk taken out of service: renamed to a dead name
/// for the idle sweep to unlink, the dead name's path, or removed here, with
/// `None`, where it cannot wait under another name (`vault::put_aside`).
pub(super) fn z_dead_rename(shared: &Shared, dir: &Path, seg: &Seg) -> Option<PathBuf> {
    let (id, end) = (Db::name_id(&seg.name)?, Db::name_end_seq(&seg.name)?);
    let n = shared.next_dead.fetch_add(1, AtomicOrdering::Relaxed);
    let dead = dir.join(zfile::zpg_dead_name(n));
    vault::put_aside(dir.join(zfile::zpg_name(id, end)), &dead).then_some(dead)
}

/// A segment's raw form behind one door. `Seg::blob` was the `Blob` itself
/// and every reader of a partition could read its records through it, with a
/// form file attached or not. The type forwards only what has no raw
/// footprint -- the key count, the id, the index size, the advice -- so the
/// compiler lists every read of the records, and each goes through `Seg::raw`
/// on purpose or through the form file's dispatch (`part_read_z`,
/// `part_count_z`, `part_scan_z`, `part_seek_z`, `part_cut_z`,
/// `part_values_z`, `PWalk`). `grep -rn '\.raw()' src/db` is the list of the
/// deliberate reads, in these groups: the raw side of each dispatch, which
/// the form file's answer (none, out of service, a check failed, a record no
/// page holds) falls to; the pieces' cursors and the tombstone pre-pass over
/// them, since a piece has no form file; the raw side of the block cache's
/// reads of a partition (`Reader::cache_scan`, `cache_values`, `cache_cut`,
/// `cache_seek_exact`, `cache_key_at`), which the form file's dispatch serves
/// where a form file is in service and the door serves otherwise, and the
/// piece's side of every join the cache makes (`table_bounds`,
/// `patch_block`'s piece reads); and the segment work's own passes at a
/// landing, a promotion or the open (a piece's ranks and bounds against its
/// partition, `same_blocks` one key a block of the partition a merge retires,
/// a segment's first or last key, the recovery's walk of a pending segment).
/// Under debug assertions a touch through `Seg::raw` on a segment with a form
/// file installed counts (`Seg::raw_touches`), and so does a read a cursor
/// over a stride file makes through the form file's door
/// (`ZFile::raw_reads`), which holds no value in a block for the door to be
/// for; `tests/zpages.rs` holds the sum to zero over a covered partition's
/// reads and scans.
pub(super) struct SegBlob(pub(super) Blob<MmapBytes>);

impl SegBlob {
    /// Keys in the segment.
    pub(super) fn keys(&self) -> usize {
        self.0.keys()
    }

    /// The mapping the segment is read through.
    pub(super) fn source(&self) -> &MmapBytes {
        self.0.source()
    }

    /// The bytes of the segment's record region.
    pub(super) fn record_region_bytes(&self) -> usize {
        self.0.record_region_bytes()
    }

    /// The segment's blob id.
    pub(super) fn id(&self) -> u64 {
        self.0.id()
    }

    /// The index section's size.
    pub(super) fn index_bytes(&self) -> usize {
        self.0.index_bytes()
    }

    /// The most the segment's data blocks take of its file.
    pub(super) fn block_region_most(&self) -> u64 {
        self.0.block_region_most()
    }

    /// Whether any run lies in a data block: where none does, each is in
    /// its record and no longer than `Options::inline_bytes`.
    pub(super) fn has_blocks(&self) -> bool {
        self.0.blocks() > 0
    }

    pub(super) fn advise_random(&self) {
        self.0.advise_random();
    }

    pub(super) fn advise_normal(&self) {
        self.0.advise_normal();
    }

    pub(super) fn advise_dontneed(&self) {
        self.0.advise_dontneed();
    }

    /// The raw form for the form file: `ZFile` reads a run that lies in a
    /// block through it, as the raw form reads one, and at the attach the
    /// identity the form file is bound by; nothing of the records' region
    /// for an inline value, which is why it is not a touch. A stride file
    /// has no value in a block, so a read its cursor makes through here is
    /// one of the records', and is counted on the file (`ZFile::raw_reads`).
    pub(super) fn for_zfile(&self) -> &Blob<MmapBytes> {
        &self.0
    }
}

/// A live segment: the mapped store, where it sits in the level structure,
/// and whatever routing it carries. L0 segments come straight from a seal,
/// overlap each other freely, and are gated by a Bloom; L1 segments come
/// from a partitioning merge, are disjoint, and are gated by their fence.
/// The identity of a partition's key sequence (`Seg::keyseq`): what a copy's
/// claim to its entries' ranks is held to. A type of its own because a
/// blob's id is the same word and names another thing: a check written
/// against the file's id compiled against the keys' and declined every
/// copy a merge had carried, with every answer right and nothing raised.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct KeySeq(pub(super) u64);

/// What a segment opened under `KeyCheck::AtFirstRead` keeps of the checks
/// its open left to its reads: its key section's pieces
/// (`Blob::check_as_read`), none where the open verified them; and whether
/// the open walked its records for its Bloom and tombstone flags, its
/// ordered index carrying none that checked out (`Seg::open_first_read`).
pub(super) struct SegLazy {
    pub(super) keys: Option<std::sync::Arc<crate::flatindex::PieceChecks>>,
    #[cfg(feature = "testing")]
    pub(super) facts_walked: bool,
    /// Set where its return to the plain mapping failed: kept, never
    /// retried, the segment read through its checks for the open's life.
    pub(super) no_return: std::sync::atomic::AtomicBool,
    /// The segment this one was returned as, over the same mapping: whose
    /// it is, from then on, to say how the mapping is advised
    /// (`Maint::advice_follows`). Set under the lock of `Shared::near`.
    pub(super) heir: std::sync::OnceLock<std::sync::Weak<Seg>>,
    /// Whether nothing holds the key section to its checksum row: an open
    /// under `KeyCheck::Never` of a file this process did not write, or a
    /// promotion of one. What a form build that copies the section's
    /// records verifies first (`Seg::build_verify`). Kept here, where a
    /// segment that needs none of it pays nothing to drop it.
    pub(super) unverified: bool,
    /// The piece checks a form build of an `unverified` segment verifies
    /// through, made at its first build and kept for the segment's life,
    /// so that a build again -- a retry, a rebuild -- hashes no piece twice
    /// and meets a failed piece as failed.
    pub(super) build_checks: std::sync::OnceLock<std::sync::Arc<crate::flatindex::PieceChecks>>,
}

impl SegLazy {
    /// What a segment nothing checks keeps (`SegLazy::unverified`).
    pub(super) fn unverified() -> SegLazy {
        SegLazy {
            keys: None,
            #[cfg(feature = "testing")]
            facts_walked: false,
            no_return: Default::default(),
            heir: Default::default(),
            unverified: true,
            build_checks: Default::default(),
        }
    }

    /// What a segment its open verified whole keeps, under
    /// `KeyCheck::AtFirstRead`.
    pub(super) fn verified() -> SegLazy {
        SegLazy {
            unverified: false,
            ..SegLazy::unverified()
        }
    }
}

/// What an open of a segment knows of the bytes it opens.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyRow {
    /// Nothing: the key index's checksum row is read back.
    Verify,
    /// That this process has just verified them, or written them.
    Known,
    /// Nothing, and nothing is asked of them: an ordered index is composed
    /// from no key of theirs.
    Unread,
    /// As `Unread`, of a file this process reads under another name: its
    /// ordered index was held to its keys as that name was opened, and keys
    /// damaged since are their reads' to answer.
    Reopened,
    /// That this process has just written them and their sync has not
    /// answered: the ordered index may stand under its temp name
    /// (`sync_landing`).
    Landing,
    /// `Landing`, the segment and its index read back into memory and lent
    /// from there until their syncs have answered (`Seg::open_copied`), with
    /// the writer's checksum of the blocks where the file has none.
    Copied(Option<u32>),
}

/// A segment's reader lies at the segment's start, so that a read hands it
/// on with no sum made: behind the other fields, where the compiler lays
/// it once the fields of the reader's source have no more spare values than
/// theirs (`bytes::Own`), a read through a form file adds the reader's
/// place two and a half times and a scan once an entry.
const _: () = assert!(std::mem::offset_of!(Seg, blob) == 0);

pub(super) struct Seg {
    pub(super) blob: SegBlob,
    /// The identity of this partition's key sequence: its own blob's id,
    /// or the key sequence of the partition a merge rewrote it from where
    /// the merge wrote that partition's keys and no others
    /// (`Options::identity_by_keys`, `Maint::join_merge`). Two partitions
    /// of one key sequence hold the same key at every rank, which is what
    /// a copy's claim to its entries' ranks is of
    /// (`CachedBlock::identity_for`). In memory alone: a store opened
    /// again holds no copy to claim anything.
    pub(super) keyseq: KeySeq,
    /// Touches of the raw form through `Seg::raw` while a form file is
    /// installed, under debug assertions; `Reader::raw_touches` sums it.
    #[cfg(feature = "testing")]
    pub(super) raw_touches: AtomicU64,
    pub(super) name: String,
    /// Whether this mapping was left the kernel's advice by a long scan
    /// (`Reader::scan_enters`) or in a stretch of commits with nobody
    /// reading (`Reader::quiet_begins`), each of which lists it: written
    /// under the lock of the scans' list, and handed on with the mapping or
    /// the form file (`Maint::advice_follows`).
    pub(super) near: std::sync::atomic::AtomicBool,
    /// For a level-0 piece aligned to a partition, each of its keys' rank in
    /// that partition, shifted left one, with the low bit set when the
    /// partition holds the key: where the key cuts a block's walk, found once
    /// when the piece is published instead of by a search over the block's
    /// records at every build. Keyed by the partition's blob id: a piece
    /// sealed while a merge of its range ran is kept across the merge's
    /// publish, under a new partition, and ranks taken against the old one
    /// are behind by every key the merge folded in below. Taken once per
    /// table made, which clones the shared vector and reads it at every block
    /// build after: a lookup per block build and piece, when it was a lock,
    /// bounced the lock's word between a builder's thread and the scan's,
    /// twenty-two pieces a block at three million keys. No path ranks a piece
    /// whole now, the shape that stalled the first scan after a full rewrite;
    /// a piece without them has each key's cut found at the build, where the
    /// walk stops at the key.
    pub(super) ranks: IdCache<Vec<u32>>,
    /// Where this piece's positions fall against a partition's block
    /// boundaries, by the partition's blob id: a function of two sealed
    /// files, so taken once and shared by every table made over the
    /// pair. Every table -- the writer's at each state a seal or a merge
    /// published, the builder's, and each handle's at its first scan --
    /// walked the piece against the boundaries again: a handle's first
    /// scan after the mixes at three hundred thousand keys walked one
    /// piece for 360 us of a pass of 7 ms, and the writer walked every
    /// piece for each new one. Keyed by the partition's identity for the
    /// reason `ranks` is.
    pub(super) bounds: BoundsById,
    pub(super) level: u8,
    /// The WAL sequence the segment's name carries: what orders the
    /// level-0 pieces that meet oldest to newest, which a read's tombstone
    /// rule and a merge's value order both rest on (`sort_segs`). Ordered by
    /// name alone, a piece sealed before the first partitioning, named
    /// `seg-`, came after a newer `pcs-` piece over the same empty fence,
    /// and a read took the older piece's tombstone as the newest source:
    /// a reader thread saw a version go backwards, and the writer's own
    /// reads would have too.
    pub(super) seq: u64,
    pub(super) lo: Vec<u8>,
    pub(super) hi: Option<Vec<u8>>,
    pub(super) bloom: Option<BlockedBloom>,
    /// The segment's ordered index, mapped. Not optional: it is written
    /// before its segment is renamed into place, so a segment a reader can
    /// see always has one, and one missing or damaged at open is rebuilt
    /// from the segment's keys and written back (`Seg::open_ord`) rather
    /// than sending the seek to `Blob::seek`. A fallback would be the slow
    /// path taken silently, which is the shape of every gate this
    /// repository has broken; the rebuild is the fast path restored, and
    /// `ord_rebuilt` says it happened.
    pub(super) ord: crate::ordindex::OrdIndex,
    /// Whether `open` rebuilt the index, for `Db::ord_rebuilt`.
    pub(super) ord_rebuilt: bool,
    /// What an open that left the segment's checks to its reads keeps of
    /// them (`KeyCheck::AtFirstRead`), and what a segment nothing checks
    /// keeps for its form builds (`KeyCheck::Never`, `SegLazy::unverified`);
    /// none where the open checked it.
    pub(super) lazy: Option<Box<SegLazy>>,
    /// Whether any extent here carries the tombstone flag. A read consults
    /// it before paying the newest-first pass that tombstones require.
    ///
    /// False for every partition, and `Seg::open` assumes that for a `par-`
    /// name rather than walking the keys to find out. A merge earns it by
    /// writing the bottom level and dropping them. A promotion does not --
    /// it renames the file as it stands -- but it does not need to: the
    /// partitions tile the key space, so a promoted piece is the only and
    /// therefore the oldest source over its own range, and a tombstone with
    /// nothing older beneath it masks nothing. What the flag would still
    /// have bought is the reclaim, which is why `promote_unpartitioned`
    /// leaves a lone piece holding one to the merge.
    pub(super) tombs: bool,
    /// Whether any record here holds no value: a delete of a key nothing
    /// was written to after it, which a seal writes so that the key's older
    /// values stay masked.
    ///
    /// False for a partition this release made, and `Seg::open` assumes
    /// that for a `par-` name as it does `tombs`. A merge leaves such a key
    /// out, and a promotion takes no piece that holds one
    /// (`promotion_chain`), so a partition's records are the keys a scan of
    /// it answers, one a rank, and its walks -- the raw records', a form
    /// file's -- count ranks where a scan's limit counts keys. A release
    /// from before the rule promoted such pieces; the open walks every
    /// partition a slot names without saying it holds none
    /// (`Seg::walk_bare`), and while one that does stands the scans take
    /// the merge paths (`State::segs_bare`).
    pub(super) bare: bool,
    /// How many records here hold no value: what makes a range due by its
    /// deletes (`dead_due`).
    pub(super) dels: usize,
    /// The key and value bytes the segment holds, as its writer recorded
    /// them; for a segment that recorded none, two thirds of its file,
    /// the ratio `seal_threshold` is calibrated at.
    pub(super) data: u64,
    /// Set by the landing of the merge that replaces it, ahead of its
    /// publish: its file goes with the last state that holds it, and is
    /// counted with the first of them that is handed over to be freed, which
    /// takes this (`State::kept_alone`).
    pub(super) left: std::sync::atomic::AtomicBool,
    /// The epoch the segment was opened at, before any state named it,
    /// where a landing says so (`Maint::count_install`) or a return to the
    /// plain mapping does (`Maint::key_check_return`), and zero where the
    /// store's open found it: what is replaced in its own words is retired
    /// as published then, since a snapshot may read those words at any time
    /// but reaches the segment only if it ends no earlier (`Slot::upto`).
    pub(super) born: AtomicU64,
    /// The partition's form file (`Options::zpages`), once one is attached:
    /// taken out where it leaves service, and given up with the segment. A
    /// segment over the same bytes as the one it replaces -- one returned to
    /// the plain mapping, a promotion's re-open -- holds the same form file
    /// (`Seg::take_over`); a merge's output is another file and starts with
    /// an empty cell, its reads the raw form's until one is attached.
    pub(super) z: zfile::ZCell,
    /// Why a partition was given no form file, for the life of the segment,
    /// as `zfile::Decline::code` numbers the reasons (`zfile::DECLINED_FAILED`
    /// a build that failed), or zero: what keeps a settle from looking
    /// again at a partition it has declined, and what `Db::zpage_counts`
    /// reads to tell a sliver left raw for its size from one that could not
    /// be covered.
    pub(super) z_declined: std::sync::atomic::AtomicU8,
    /// Which of this partition's pages the hot-raw policy had asked the
    /// kernel for and not yet acted on at its last look: `HOT_ASKED_RAW`
    /// its raw records, ahead of a release, `HOT_ASKED_FILE` its form file,
    /// ahead of the way back, or zero (`Maint::z_hot_asks_say`). Read by
    /// nothing in the engine: `Db::zpage_hot_asks_in` answers a test from
    /// it, which waits there for the kernel in its own time before it moves
    /// an injected clock toward the policy's wait.
    pub(super) z_hot_asked: std::sync::atomic::AtomicU8,
    /// Set where this partition's raw file and ordered index were dropped
    /// from the page cache (`drop_raw_pages`) and the segment work has not
    /// yet noted the drop: its look takes the flag and owes the ordered
    /// index a second drop (`Options::zpages_drop_again`,
    /// `Maint::z_redrop_look`).
    pub(super) z_drop_noted: std::sync::atomic::AtomicBool,
    /// Why the stride form does not hold this partition, for the life of
    /// the segment, as `zfile::StrideNo::code` numbers the reasons, or zero
    /// (`zfile::Outcome::note_stride`). Never `z_declined`: every code there
    /// but a refusal's and a failure's stops all builds of the partition,
    /// and a partition the stride form declines is one the block form
    /// serves.
    pub(super) z_stride_no: std::sync::atomic::AtomicU8,
    /// The first key's length: with the key count, what the partition's
    /// values alone come to where its keys are one width, as the stride
    /// form asks (`Seg::stride_bytes`).
    pub(super) key0_len: u32,
    /// The last key as it read at the open, or as the segment was published:
    /// the greatest the segment holds, whatever its file has become since
    /// (`Db::recount_max_key`).
    pub(super) last: Box<[u8]>,
    /// A `pcs-` piece whose first key lies below the low fence its name
    /// gives: a run of ordered ingest a writer before `Db::run_opens_at`
    /// opened below the last partition's fence and laid over it. Found
    /// where the open reads the first key anyway, and answered by the
    /// store's open (`Db::widen_below_fence`).
    pub(super) below_fence: bool,
    /// The key index's slot table, the address of its first slot and the
    /// mask a hash takes a slot by (`Blob::slot_table`), or zeros for an
    /// index without one: taken at the open, so a read's ask for its slot
    /// (`Seg::prefetch_slot`) is an add and a mask where finding the
    /// section through the blob at every read was thirty-two instructions
    /// of a get. An address and not a pointer: the mapping lives as long
    /// as the segment, and a hint faults on no address anyway.
    pub(super) slot_ask: [usize; 2],
    /// How the segment's key index hashes a key (`Blob::key_hash`).
    pub(super) key_hash: flatindex::KeyHash,
    /// Reads of the raw form while the hot-raw policy holds this partition
    /// there (`zfile::DECLINED_HOT_RAW`), one in sixteen per thread
    /// (`Seg::hot_read`): the partition's heat, as a form file's opens are
    /// a raw-tailed partition's.
    pub(super) hot_reads16: AtomicU64,
    /// Form files of this segment built again after a page of one failed a
    /// check, up to `zfile::ZREBUILDS`.
    pub(super) z_rebuilds: std::sync::atomic::AtomicU8,
    /// When a build that failed is tried again, and the backoff the next
    /// failure doubles (`Options::zpages_retry_ms`).
    pub(super) z_retry: std::sync::Mutex<Option<std::time::Instant>>,
    pub(super) z_backoff: AtomicU64,
    /// The form file warmed into the page cache by this process, or a
    /// warm of it started (`Options::zpages_warm`).
    pub(super) z_warmed: std::sync::atomic::AtomicBool,
    /// Found with its records out of the page cache when a build ahead at
    /// landing looked at it (`Options::zpages_land_pct`), and so left to the
    /// controller's build: looked at once, since a partition the load has
    /// pushed out does not come back.
    pub(super) z_ahead_cold: std::sync::atomic::AtomicBool,
    /// The copy of the ordered index's heads the index reads through while
    /// the store reads as out of core and the raw form serves this
    /// partition (`Options::heads_owned`); none otherwise. Set and taken
    /// by the segment work's thread alone.
    pub(super) heads: std::sync::Mutex<Option<std::sync::Arc<HeadsBuf>>>,
}

/// Whether `dels` deletes in the pieces over a partition of `keys` keys
/// make it due a merge whatever the count of pieces: a quarter of the keys.
/// The deletes of a queue or of a bulk delete come in one or two seals,
/// which are too few pieces to be due by, and their values stand, and are
/// stepped over by every scan, until a merge. At a quarter a merge writes
/// at most four keys for each delete it settles, and three more. The bound
/// is of keys and not of bytes, and a delete of a key the partition does not
/// hold counts as any other, since a seal looks for no older value: one
/// delete has a partition of a few large values written again whole.
pub(super) fn dead_due(dels: usize, keys: usize) -> bool {
    dels > 0 && dels >= keys / 4
}

/// A merge's fences from the ranges `given` to it: the partitions standing
/// (`parts`, which tile the key space) that any given range overlaps, and
/// then every partition a level-0 segment over them also overlaps, until
/// none reaches outside, in key order. A given range that is a partition's
/// resolves to that partition; one a landing old, over a range the
/// partitions since cut, resolves to the ones that tile it, where it had
/// been taken as it was and stood beside them, two fences open at the same
/// key. A piece is cut at the fences of the partitions standing when its
/// table froze, and a merge landing before it lands leaves it over ranges
/// it was not cut at: the growth takes those ranges in, since a key of an
/// input past every fence belonged to no output. The result is a sorted
/// run of disjoint partition ranges, which is what the merge cuts its one
/// key list by.
pub(super) fn resolve_fences(parts: &[Fence], pieces: &[Fence], given: &[Fence]) -> Vec<Fence> {
    let mut taken = vec![false; parts.len()];
    for (lo, hi) in given {
        taken[fences_met(parts, lo, hi)].fill(true);
    }
    // A piece over one partition, which is every piece cut at the standing
    // fences, reaches into no other and grows nothing.
    let mut wide: Vec<_> = pieces
        .iter()
        .map(|(lo, hi)| fences_met(parts, lo, hi))
        .filter(|r| r.len() > 1)
        .collect();
    // The wide ones that reach into each other are one run of partitions,
    // however long the chain of them, and any of it taken takes it all: one
    // pass over them from the lowest partition up.
    wide.sort_unstable_by_key(|r| r.start);
    let mut wide = wide.into_iter().peekable();
    while let Some(mut run) = wide.next() {
        while let Some(r) = wide.next_if(|r| r.start < run.end) {
            run.end = run.end.max(r.end);
        }
        let over = &mut taken[run];
        if over.contains(&true) {
            over.fill(true);
        }
    }
    let fences: Vec<Fence> = parts
        .iter()
        .zip(&taken)
        .filter(|(_, t)| **t)
        .map(|(p, _)| p.clone())
        .collect();
    debug_assert!(
        fences
            .windows(2)
            .all(|w| w[0].1.as_ref().is_some_and(|h| h <= &w[1].0)),
        "a merge's fences overlap or are out of order: {:?}",
        fences
            .iter()
            .map(|(lo, hi)| {
                (
                    String::from_utf8_lossy(lo).into_owned(),
                    hi.as_ref().map(|h| String::from_utf8_lossy(h).into_owned()),
                )
            })
            .collect::<Vec<_>>()
    );
    fences
}

#[cfg(test)]
mod fence_words {
    use super::*;

    /// The words of `fences`, as a state's are made.
    fn words(fences: &[&[u8]]) -> std::sync::Arc<[(u128, u8)]> {
        let w = fence_words_of(fences.iter().map(|&h| Some(h)));
        assert_eq!(w.len() + 1, (fences.len() + 1).next_power_of_two());
        w
    }

    /// The search by the fences' words places every key where the search
    /// by their bytes does: random sorted fences of up to sixteen bytes, as
    /// many as take the search from no step to five,
    /// over an alphabet of zeros, ones and the bytes at the ends, so that
    /// prefixes, padding and ties are common, and keys of up to twenty
    /// bytes, the fences themselves and each fence with a zero after it
    /// among them.
    #[test]
    fn the_search_by_words_places_a_key_where_the_bytes_do() {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let alphabet = [0u8, 0, 1, 0x7f, 0x80, 0xfe, 0xff];
        let word = |n: u64, next: &mut dyn FnMut() -> u64| -> Vec<u8> {
            (0..n)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect()
        };
        let mut placed = 0usize;
        for _ in 0..400 {
            let nf = (next() % 20) as usize;
            let mut fences: Vec<Vec<u8>> = (0..nf)
                .map(|_| {
                    let n = 1 + next() % 16;
                    word(n, &mut next)
                })
                .collect();
            fences.sort();
            fences.dedup();
            let words = words(&fences.iter().map(Vec::as_slice).collect::<Vec<_>>());
            let mut keys: Vec<Vec<u8>> = (0..40)
                .map(|_| {
                    let n = next() % 21;
                    word(n, &mut next)
                })
                .collect();
            for h in &fences {
                keys.push(h.clone());
                let mut z = h.clone();
                z.push(0);
                keys.push(z);
                keys.push(h[..h.len() - 1].to_vec());
                let mut zz = h.clone();
                zz.resize(20, 0);
                keys.push(zz);
            }
            for k in &keys {
                let by_bytes = fences.partition_point(|h| h.as_slice() <= k.as_slice());
                assert_eq!(
                    place_by_words(&words, k),
                    by_bytes,
                    "key {k:?} over fences {fences:?}"
                );
                placed += by_bytes;
            }
        }
        assert!(placed > 0, "every key placed below every fence");
    }

    /// Every count of fences to a few past a power of two, each fence and
    /// what stands on either side of it placed, and the greatest key there
    /// is placed after the last fence and no further: what fills the words
    /// up is above every key, one that ties with it included.
    #[test]
    fn the_words_are_filled_up_with_what_no_key_reaches() {
        for n in 0..70u8 {
            let mut fences: Vec<[u8; 2]> = (0..n).map(|i| [i, 1]).collect();
            for last in [[n, 1], [0xff, 0xff]] {
                fences.truncate(n.into());
                fences.push(last);
                let w = words(&fences.iter().map(|h| &h[..]).collect::<Vec<_>>());
                for (i, h) in fences.iter().enumerate() {
                    assert_eq!(place_by_words(&w, h), i + 1, "{h:?} of {n}");
                    assert_eq!(place_by_words(&w, &[h[0], 0]), i, "below {h:?} of {n}");
                }
                for len in [2, 15, 16, 17, 20] {
                    assert_eq!(
                        place_by_words(&w, &[0xff; 20][..len]),
                        fences.len(),
                        "{len} of {n}"
                    );
                }
            }
        }
        let top = [0xffu8; 16];
        let w = words(&[b"a", &top]);
        assert_eq!(w.len(), 3);
        assert_eq!(
            place_by_words(&w, &top[..15]),
            1,
            "below the greatest fence"
        );
        assert_eq!(place_by_words(&w, &top), 2, "the greatest fence itself");
        assert_eq!(place_by_words(&w, &[0xff; 20]), 2, "past it");
    }

    /// A fence longer than a word leaves the state no words, and a state
    /// with none searches the fences' bytes.
    #[test]
    fn a_fence_past_a_word_leaves_the_search_to_the_bytes() {
        let long = [7u8; 17];
        let w = fence_words_of([Some(&b"b"[..]), Some(&long[..])].into_iter());
        assert!(w.is_empty(), "a fence past a word");
        let w = fence_words_of([Some(&b"b"[..]), None].into_iter());
        assert!(w.is_empty(), "a partition before the last with no fence");
        let w = fence_words_of([Some(&b"b"[..]), Some(&b"d"[..])].into_iter());
        assert_eq!(w.len(), 3);
        assert_eq!(part_by(Some(&w), 3, b"c", || 99), 1, "by the words");
        assert_eq!(part_by(Some(&[]), 3, b"c", || 99), 99, "no words");
        assert_eq!(part_by(None, 3, b"c", || 99), 99, "words not asked for");
    }

    /// A fence and a key that tie in their word order by their lengths:
    /// the shorter is a prefix of the other's first sixteen bytes and the
    /// rest of those are zeros.
    #[test]
    fn a_tie_of_the_words_is_ordered_by_length() {
        let h = b"ab".as_slice();
        assert_eq!(place_by_words(&words(&[h]), b"ab"), 1, "the fence itself");
        assert_eq!(
            place_by_words(&words(&[h]), b"ab\0"),
            1,
            "the fence and a zero"
        );
        assert_eq!(
            place_by_words(&words(&[h]), b"a"),
            0,
            "a prefix of the fence"
        );
        assert_eq!(
            place_by_words(&words(&[b"a\0"]), b"a"),
            0,
            "the fence less its zero"
        );
        let long = [b'a'; 20];
        assert_eq!(
            place_by_words(&words(&[&long[..16]]), &long),
            1,
            "a key past a word"
        );
        assert_eq!(
            place_by_words(&words(&[&long[..16]]), &long[..15]),
            0,
            "one short of it"
        );
    }
}

#[cfg(test)]
mod fence_cuts {
    use super::*;

    /// The fence that opens at a key above the one before it is a prefix
    /// of the key that sorts above the other: sixteen bytes where the two
    /// part within them, one past what they share where they agree for
    /// longer, and none where the key is not above, or where they agree
    /// for a fence's cap.
    #[test]
    fn a_fence_opens_one_byte_past_what_two_keys_share() {
        let f = |p: &[u8], k: &[u8]| fence_above(p, k).map(<[u8]>::to_vec);
        assert_eq!(f(b"", b"a"), Some(b"a".to_vec()));
        assert_eq!(f(b"", b""), None, "the empty key above nothing");
        assert_eq!(f(b"a", b"a"), None);
        assert_eq!(f(b"b", b"a"), None);
        assert_eq!(f(b"ab", b"a"), None, "a prefix of the key before");
        assert_eq!(f(b"a", b"ab"), Some(b"ab".to_vec()));
        assert_eq!(f(b"a", b"a\0"), Some(b"a\0".to_vec()));
        let p = b"0123456789abcdef/0001";
        let k = b"0123456789abcdef/0002";
        assert_eq!(f(p, k), Some(k.to_vec()));
        assert_eq!(
            f(p, b"0123456789abcdeg/0002"),
            Some(b"0123456789abcdeg".to_vec())
        );
        assert_eq!(
            f(&p[..16], k),
            Some(k[..17].to_vec()),
            "a key of a word, then longer"
        );
        assert_eq!(f(&[0xff; 20], &[0xff; 21]), Some(vec![0xff; 21]));
        // Keys as long as a key can be, apart at their last byte: the
        // fence is the whole key, as a fence of any length is made.
        let mut long = vec![7u8; MAX_KEY_LEN];
        let before = long.clone();
        *long.last_mut().unwrap() = 8;
        assert_eq!(
            f(&before, &long),
            Some(long.clone()),
            "a fence of a key's whole length"
        );
        assert_eq!(
            f(&before[..1030], &long[..1031]),
            Some(long[..1031].to_vec())
        );
    }

    /// The slicer's cuts over random keys, whole, with fences and with
    /// none: the slices take every rank once in order, their fences tile
    /// the range given, and every key lies inside the fence of the slice
    /// that takes it. Keys of every length from none to past a word,
    /// behind shared prefixes of sixteen bytes and more, and in runs no
    /// fence parts, so that a key held by its word, by a longer prefix and
    /// by the run before it all meet a bound.
    #[test]
    fn the_slicer_cuts_between_any_two_keys_a_fence_parts() {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let past_a_kib = vec![b'c'; 1027];
        let prefixes: [&[u8]; 5] = [
            b"",
            b"0123456789abcdef",
            b"https://example.com/u/",
            &[0xff; 18],
            &past_a_kib,
        ];
        let alphabet = [0u8, 1, b'a', b'b', 0xfe, 0xff];
        let (mut cut_long, mut slices_made) = (0usize, 0usize);
        for round in 0..300 {
            let n = 1 + (next() % 400) as usize;
            let mut keys: Vec<Vec<u8>> = (0..n)
                .map(|_| {
                    let mut k = prefixes[(next() % 5) as usize].to_vec();
                    let m = next() % 5;
                    k.extend((0..m).map(|_| alphabet[(next() % 6) as usize]));
                    k
                })
                .collect();
            keys.sort();
            keys.dedup();
            let max_keys = 1 + (next() % 9) as usize;
            // Given fences: none, or a tiling drawn from the keys' own
            // fences, with a hole before one of them some rounds.
            let given: Option<Vec<Fence>> = (round % 3 != 0).then(|| {
                let mut bounds: Vec<Vec<u8>> = (1..keys.len())
                    .filter(|_| next() % 7 == 0)
                    .filter_map(|i| fence_above(&keys[i - 1], &keys[i]).map(<[u8]>::to_vec))
                    .collect();
                bounds.dedup();
                let mut fs: Vec<Fence> = Vec::new();
                let mut lo = Vec::new();
                for b in bounds {
                    fs.push((std::mem::replace(&mut lo, b.clone()), Some(b)));
                }
                fs.push((lo, None));
                if round % 3 == 2 && fs.len() > 2 {
                    fs.remove(1);
                }
                fs
            });
            let mut sl = Slicer::new(
                given.as_deref(),
                1 + (next() % 6) as usize,
                max_keys,
                blocks::Maps::Heap,
            );
            for k in &keys {
                sl.push(k);
            }
            let (slices, fences, total) = sl.finish().expect("keys were pushed");
            assert_eq!(total, keys.len());
            assert_eq!(slices.len(), fences.len());
            let inside = |k: &[u8], f: &Fence| {
                (f.0.is_empty() || k >= f.0.as_slice())
                    && f.1.as_ref().is_none_or(|h| k < h.as_slice())
            };
            let mut taken = vec![false; keys.len()];
            for (&(a, b), f) in slices.iter().zip(&fences) {
                assert!(
                    f.1.as_ref().is_none_or(|h| f.0 < *h),
                    "a fence of no width: {f:?}"
                );
                assert!(
                    f.0.len() <= MAX_KEY_LEN && f.1.as_ref().is_none_or(|h| h.len() <= MAX_KEY_LEN)
                );
                for r in a..b {
                    assert!(!std::mem::replace(&mut taken[r], true), "rank {r} twice");
                    assert!(inside(&keys[r], f), "key {:?} outside {f:?}", keys[r]);
                }
                cut_long += usize::from(f.0.len() > FENCE_MAX);
            }
            slices_made += slices.len();
            for w in fences.windows(2) {
                assert!(
                    w[0].1.as_ref().is_some_and(|h| *h <= w[1].0),
                    "fences out of order"
                );
            }
            match &given {
                // Every key inside a given fence is taken, and the
                // slices' fences tile each given fence.
                Some(g) => {
                    for (r, k) in keys.iter().enumerate() {
                        assert_eq!(taken[r], g.iter().any(|f| inside(k, f)), "key {k:?}");
                    }
                    for f in g {
                        let subs: Vec<&Fence> = fences
                            .iter()
                            .filter(|s| inside(&s.0, f) || (s.0.is_empty() && f.0.is_empty()))
                            .collect();
                        assert_eq!(subs.first().map(|s| &s.0), Some(&f.0), "{f:?}");
                        assert_eq!(subs.last().map(|s| &s.1), Some(&f.1), "{f:?}");
                        for w in subs.windows(2) {
                            assert_eq!(w[0].1.as_ref(), Some(&w[1].0));
                        }
                    }
                }
                None => {
                    assert!(taken.iter().all(|&t| t));
                    assert!(fences[0].0.is_empty() && fences[fences.len() - 1].1.is_none());
                    for w in fences.windows(2) {
                        assert_eq!(w[0].1.as_ref(), Some(&w[1].0));
                    }
                }
            }
            // A sub-slice holds no more than a cut could keep it to: past
            // `max_keys` twice over only where no fence parts its keys.
            if given.is_some() {
                for &(a, b) in &slices {
                    if b - a > 2 * max_keys + 1 {
                        let parted = (a + 1..b)
                            .filter(|&r| fence_above(&keys[r - 1], &keys[r]).is_some())
                            .count();
                        assert!(
                            parted < b - a - 1,
                            "a slice of {} keys every fence parts",
                            b - a
                        );
                    }
                }
            }
        }
        assert!(
            cut_long > 500 && slices_made > 2000,
            "{cut_long} of {slices_made}"
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod long_names {
    use super::*;

    /// An ordered load of keys that agree for three hundred bytes, sealed
    /// piece by piece: the pieces promoted, the partitions' fences, and
    /// whether every key reads its value.
    fn load(name: &str, collide: bool) -> (u64, Vec<PartitionRange>, bool) {
        let dir = crate::scratch::path(name);
        let dir = dir.canonicalize().unwrap_or(dir);
        let _ = std::fs::remove_dir_all(&dir);
        if collide {
            *vault::ONE_NAME_IN.lock().unwrap() = Some(dir.clone());
        }
        let mut db = Db::create(
            &dir,
            Options {
                seal_bytes: 64 << 10,
                partition_bytes: Some(64 << 10),
                l0_trigger: 2,
                promote: true,
                ..Options::default()
            },
        )
        .unwrap();
        let prefix = b"tenant-00000042/".repeat(19)[..300].to_vec();
        let key = |i: u32| [prefix.as_slice(), format!("{i:08}").as_bytes()].concat();
        for round in 0..6u32 {
            for i in 0..400u32 {
                db.put(&key(round * 400 + i), b"v");
            }
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
        }
        db.flush().unwrap();
        db.settle().unwrap();
        let whole = (0..2400u32).all(|i| {
            let mut n = 0;
            db.read_all(&key(i), |_: &[u8]| n += 1).unwrap();
            n == 1
        });
        let out = (db.promotions().0, db.partition_ranges(), whole);
        drop(db);
        if collide {
            *vault::ONE_NAME_IN.lock().unwrap() = None;
        }
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    /// A promotion whose segment's old and new names are one name in the
    /// directory -- two past what a directory takes whose short forms
    /// collide -- is refused before anything is linked, and the range is
    /// merged: every key reads, the partitions tile, and no piece is
    /// promoted between two long names. The collision is a seam's
    /// (`vault::ONE_NAME_IN`), since two names with one hash cannot be
    /// made; the same load without it promotes, which is the premise.
    #[test]
    fn a_promotion_between_two_names_that_are_one_in_the_directory_is_left_to_the_merge() {
        let (promoted, parts, whole) = load("long-names-free", false);
        assert!(
            promoted >= 3 && whole,
            "premise: the load promotes: {promoted}"
        );
        assert!(parts.iter().skip(1).all(|p| p.lo.len() > 300));
        let (collided, parts, whole) = load("long-names-collide", true);
        assert!(whole, "a key lost where a promotion was refused");
        assert!(
            collided < promoted,
            "promotions between long names went on: {collided} of {promoted}"
        );
        assert!(parts.len() >= 2 && parts[0].lo.is_empty() && parts[parts.len() - 1].hi.is_none());
        for w in parts.windows(2) {
            assert_eq!(w[0].hi.as_ref(), Some(&w[1].lo), "the partitions tile");
        }
    }
}

#[cfg(test)]
mod merge_fences {
    use super::*;

    /// Two merges meet where they share an input or a range, and not where
    /// their ranges only touch at a fence; the first partitioning meets
    /// every merge.
    #[test]
    fn merges_over_disjoint_ranges_do_not_meet() {
        let s = |n: &str| n.to_string();
        let a = vec![f("", Some("key-00750"))];
        let b = vec![f("key-00750", Some("key-01500"))];
        let c = vec![f("key-00500", Some("key-01000"))];
        let (ai, bi) = (vec![s("par-1"), s("pcs-3")], vec![s("par-2"), s("pcs-4")]);
        assert!(!merges_meet(&ai, Some(&a), &bi, Some(&b)));
        assert!(!merges_meet(&bi, Some(&b), &ai, Some(&a)));
        assert!(merges_meet(&ai, Some(&a), &bi, Some(&c)));
        assert!(merges_meet(&bi, Some(&b), &bi, Some(&c)));
        assert!(merges_meet(
            &ai,
            Some(&a),
            &[s("pcs-3")],
            Some(&[f("key-02000", None)])
        ));
        assert!(merges_meet(&ai, None, &bi, Some(&b)));
        assert!(merges_meet(&ai, Some(&a), &bi, None));
    }

    fn f(lo: &str, hi: Option<&str>) -> Fence {
        (lo.as_bytes().to_vec(), hi.map(|h| h.as_bytes().to_vec()))
    }

    /// Whether two merges meet costs what their inputs and ranges come to,
    /// not their product.
    #[test]
    fn two_merges_are_held_apart_by_searches() {
        let asked = |n: usize| {
            let names = |of: &str| (0..4 * n).map(|i| format!("{of}-{i}")).collect::<Vec<_>>();
            let bound = |i: usize| format!("k{i:08}");
            let ranges = |odd: usize| -> Vec<Fence> {
                let at = |i: usize| 2 * i + odd;
                let one = |i| f(&bound(at(i)), Some(&bound(at(i) + 1)));
                (0..n).map(one).collect()
            };
            let (a, b) = (ranges(0), ranges(1));
            let was = (NAMES_READ.get(), RANGES_READ.get());
            assert!(!merges_meet(&names("a"), Some(&a), &names("b"), Some(&b)));
            let now = (NAMES_READ.get(), RANGES_READ.get());
            (now.0 - was.0, now.1 - was.1)
        };
        let (few, many) = (asked(500), asked(1000));
        assert!(few.0 > 0 && few.1 > 0, "the premise: {few:?}");
        assert!(many.0 < 3 * few.0 && many.1 < 3 * few.1, "{few:?} {many:?}");
    }

    /// The searches of a tiling answer what a walk of it does, for every
    /// range over it: aligned to one tile, over several, inside one, at the
    /// ends, open on either side, and empty; and the ranges a merge's own
    /// resolve to are the walk's.
    #[test]
    fn a_search_of_the_fences_answers_what_a_walk_of_them_does() {
        // The walk `resolve_fences` stands for: the partitions the given
        // ranges meet, grown by every piece until none reaches another.
        fn walked(parts: &[Fence], pieces: &[Fence], given: &[Fence]) -> Vec<Fence> {
            let meet = |a: &Fence, b: &Fence| fences_overlap(&a.0, &a.1, &b.0, &b.1);
            let mut on: Vec<bool> = parts
                .iter()
                .map(|p| given.iter().any(|g| meet(g, p)))
                .collect();
            loop {
                let was = on.clone();
                for pc in pieces {
                    let over: Vec<bool> = parts.iter().map(|p| meet(pc, p)).collect();
                    if (0..on.len()).any(|i| on[i] && over[i]) {
                        (0..on.len()).for_each(|i| on[i] |= over[i]);
                    }
                }
                if was == on {
                    let kept = parts.iter().zip(on).filter(|(_, on)| *on);
                    return kept.map(|(p, _)| p.clone()).collect();
                }
            }
        }
        let bound = |i: usize| vec![b'k', 2 * i as u8];
        let (mut grew, mut held) = (0, 0);
        for n in 1..=7usize {
            // `n` ranges tiling the keys, and the same with one missing, as
            // a merge's fences may be.
            let tiles: Vec<Fence> = (0..n)
                .map(|i| {
                    let lo = if i == 0 { Vec::new() } else { bound(i) };
                    (lo, (i + 1 < n).then(|| bound(i + 1)))
                })
                .collect();
            for gone in 0..=n {
                let mut parts = tiles.clone();
                if gone < n {
                    parts.remove(gone);
                }
                let mut asked: Vec<Fence> = Vec::new();
                for a in 0..=2 * n as u8 + 1 {
                    let lo = if a == 0 { Vec::new() } else { vec![b'k', a] };
                    asked.push((lo.clone(), None));
                    asked.extend(
                        (a.max(1)..=2 * n as u8 + 1).map(|b| (lo.clone(), Some(vec![b'k', b]))),
                    );
                }
                for (lo, hi) in &asked {
                    let met = fences_met(&parts, lo, hi);
                    let walk = |p: &Fence| fences_overlap(lo, hi, &p.0, &p.1);
                    let by_walk: Vec<usize> =
                        (0..parts.len()).filter(|&i| walk(&parts[i])).collect();
                    assert_eq!(met.collect::<Vec<_>>(), by_walk, "{lo:?} {hi:?} {parts:?}");
                    let at = parts.iter().position(|p| p.0 == *lo && p.1 == *hi);
                    assert_eq!(part_at(&parts, lo, hi), at, "{lo:?} {hi:?} {parts:?}");
                    held += at.is_some() as usize;
                }
                // Two given ranges and three pieces at a time, along the
                // list and back.
                let at = |i: usize| asked[i % asked.len()].clone();
                for i in 0..asked.len() {
                    let given = [at(i), at(i * 7 + 3)];
                    let pieces = [at(i * 5 + 1), at(i * 11 + 2), at(i * 3)];
                    let want = walked(&parts, &pieces, &given);
                    grew += (want.len() > walked(&parts, &[], &given).len()) as usize;
                    assert_eq!(
                        resolve_fences(&parts, &pieces, &given),
                        want,
                        "{given:?} {pieces:?}"
                    );
                }
            }
        }
        assert!(grew > 20 && held > 20, "the premise: {grew} {held}");
    }

    /// A given range that stands resolves to itself; one a landing old,
    /// over a range two partitions tile since, resolves to the two; a
    /// piece over more ranges than the given grows the set to them; and
    /// the result is sorted and disjoint whatever order the ranges came in.
    #[test]
    fn a_fence_a_landing_old_resolves_to_the_partitions_that_tile_it() {
        let parts = vec![
            f("", Some("key-00750")),
            f("key-00750", Some("key-01500")),
            f("key-01500", None),
        ];
        let aligned = vec![f("", Some("key-00750")), f("key-00750", Some("key-01500"))];
        assert_eq!(
            resolve_fences(&parts, &aligned, &[parts[1].clone()]),
            vec![parts[1].clone()]
        );
        assert_eq!(
            resolve_fences(&parts, &aligned, &[f("", Some("key-01500"))]),
            parts[..2].to_vec(),
            "the partition the landing split, as the two that tile it"
        );
        let wide = vec![f("key-00750", None)];
        assert_eq!(
            resolve_fences(&parts, &wide, &[parts[2].clone()]),
            parts[1..].to_vec(),
            "grown to the range the piece reaches into"
        );
        assert_eq!(
            resolve_fences(&parts, &wide, &[parts[2].clone(), parts[0].clone()]),
            parts,
            "in key order whatever order they were given in"
        );
        assert!(resolve_fences(&parts, &aligned, &[]).is_empty());
    }
}

/// Whether the range `[a_lo, a_hi)` meets `[b_lo, b_hi)`; `None` is open.
pub(super) fn fences_overlap(
    a_lo: &[u8],
    a_hi: &Option<Vec<u8>>,
    b_lo: &[u8],
    b_hi: &Option<Vec<u8>>,
) -> bool {
    let below = b_hi.as_ref().is_some_and(|h| a_lo >= h.as_slice());
    let above = a_hi.as_ref().is_some_and(|h| h.as_slice() <= b_lo);
    !below && !above
}

/// What stands over a range of keys, `[lo, hi)`, an open one `None`.
pub(super) trait Ranged {
    fn lo(&self) -> &[u8];
    fn hi(&self) -> Option<&[u8]>;
}

impl Ranged for Fence {
    fn lo(&self) -> &[u8] {
        #[cfg(test)]
        RANGES_READ.with(|n| n.set(n.get() + 1));
        &self.0
    }
    fn hi(&self) -> Option<&[u8]> {
        #[cfg(test)]
        RANGES_READ.with(|n| n.set(n.get() + 1));
        self.1.as_deref()
    }
}

#[cfg(test)]
thread_local! {
    /// A test's: the segments' fences this thread's searches read.
    pub(super) static FENCES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// And of ranges that are no segment's.
    pub(super) static RANGES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A test's: the names this thread's searches of names read (`Among`),
    /// at the most.
    pub(super) static NAMES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl Ranged for std::sync::Arc<Seg> {
    fn lo(&self) -> &[u8] {
        #[cfg(test)]
        FENCES_READ.with(|n| n.set(n.get() + 1));
        &self.lo
    }
    fn hi(&self) -> Option<&[u8]> {
        #[cfg(test)]
        FENCES_READ.with(|n| n.set(n.get() + 1));
        self.hi.as_deref()
    }
}

/// The ranges of `sorted` that `[lo, hi)` meets (`fences_overlap`), as the
/// run of them it is: `sorted` holds disjoint ranges in key order, as the
/// partitions and a merge's fences are. Two searches, for the walks a plan
/// or a landing makes over every segment, which asked every range of each
/// segment and grew with the square of the partitions. An empty fence is
/// never handed to a compare (`Seg::below_lo`).
pub(super) fn fences_met<R: Ranged>(
    sorted: &[R],
    lo: &[u8],
    hi: &Option<Vec<u8>>,
) -> std::ops::Range<usize> {
    let from = match lo.is_empty() {
        true => 0,
        false => sorted.partition_point(|f| f.hi().is_some_and(|h| h <= lo)),
    };
    let met = sorted[from..].partition_point(|f| match hi {
        Some(h) => f.lo().is_empty() || h.as_slice() > f.lo(),
        None => true,
    });
    from..from + met
}

/// Each partition's pieces, by their places in `l0`, in its order: the
/// pieces that meet its range. One walk of the pieces, each finding its
/// partitions, for whoever asks it of every partition.
pub(super) fn pieces_met(parts: &[std::sync::Arc<Seg>], l0: &[std::sync::Arc<Seg>]) -> PiecesMet {
    let over: Vec<_> = l0.iter().map(|p| fences_met(parts, &p.lo, &p.hi)).collect();
    // Each partition's count, then where its places begin, then, as they
    // are laid down, where they end.
    let mut ends = vec![0u32; parts.len() + 1];
    for met in &over {
        for n in &mut ends[met.start + 1..met.end + 1] {
            *n += 1;
        }
    }
    let mut total = 0;
    for n in &mut ends {
        total += *n;
        *n = total;
    }
    let mut places = vec![0u32; total as usize];
    for (j, met) in over.into_iter().enumerate() {
        for at in &mut ends[met] {
            places[*at as usize] = j as u32;
            *at += 1;
        }
    }
    ends.pop();
    PiecesMet { ends, places }
}

/// What `pieces_met` finds, in one run of places and not a list a partition.
pub(super) struct PiecesMet {
    /// Where each partition's places end, the next one's beginning there.
    ends: Vec<u32>,
    places: Vec<u32>,
}

impl PiecesMet {
    /// Each partition's, in the partitions' order.
    pub(super) fn iter(&self) -> impl Iterator<Item = impl Iterator<Item = usize> + '_> + '_ {
        let mut from = 0;
        self.ends.iter().map(move |&to| {
            let of = &self.places[from..to as usize];
            from = to as usize;
            of.iter().map(|&j| j as usize)
        })
    }
}

/// The partition of `parts` at exactly these fences, if one is: `parts`
/// are a state's partitions, in key order and no two opening at one key.
pub(super) fn part_at<R: Ranged>(parts: &[R], lo: &[u8], hi: &Option<Vec<u8>>) -> Option<usize> {
    let i = match lo.is_empty() {
        true => 0,
        false => parts.partition_point(|p| p.lo().is_empty() || p.lo() < lo),
    };
    parts
        .get(i)
        .is_some_and(|p| p.lo().len() == lo.len() && p.lo() == lo && p.hi() == hi.as_deref())
        .then_some(i)
}

/// `names` to ask for a name among them by a search.
pub(super) struct Among<'a>(Vec<&'a str>);

impl<'a> Among<'a> {
    pub(super) fn of(names: impl IntoIterator<Item = &'a String>) -> Among<'a> {
        let mut v: Vec<&str> = names.into_iter().map(String::as_str).collect();
        v.sort_unstable();
        Among(v)
    }

    pub(super) fn has(&self, name: &str) -> bool {
        #[cfg(test)]
        NAMES_READ.with(|n| n.set(n.get() + 1 + self.0.len().checked_ilog2().map_or(0, u64::from)));
        self.0.binary_search(&name).is_ok()
    }
}

/// Partitions first, by fence; then the level-0 pieces by fence, and over
/// one fence by the sequence their names carry, and by name last. A piece
/// sealed before the first partitioning has the empty fence, as the pieces
/// aligned to the first partition do, and it is the sequence that puts it
/// before them. An age order only while every piece is aligned
/// (`sort_segs`).
pub(super) fn seg_order(a: &Seg, b: &Seg) -> Ordering {
    b.level
        .cmp(&a.level)
        .then_with(|| a.lo.cmp(&b.lo))
        .then_with(|| a.seq.cmp(&b.seq))
        .then_with(|| a.name.cmp(&b.name))
}

/// Level-0 pieces by the sequence their names carry alone, then by fence
/// and name: the order `sort_segs` gives them once one is unaligned.
pub(super) fn age_order(a: &Seg, b: &Seg) -> Ordering {
    a.seq
        .cmp(&b.seq)
        .then_with(|| a.lo.cmp(&b.lo))
        .then_with(|| a.name.cmp(&b.name))
}

/// The live segments in the order they hold, and whether every level-0
/// piece is aligned to a partition (`State::l0_aligned`). Partitions come
/// first, disjoint and by fence; then the pieces, oldest to newest wherever
/// two of them meet, which a read's tombstone rule, a scan's and a merge's
/// value order all rest on, since each takes the pieces in this order as
/// oldest to newest. While every piece is aligned the pieces sort by fence
/// and then by sequence (`seg_order`): the pieces over one range are one run
/// `pieces_over` can bracket, oldest first, and pieces over other ranges do
/// not meet. A piece cut at fences a merge replaced before it landed is
/// read beside the pieces cut at the new ones, and a fence order is an age
/// order there only while the new fences cut the old ranges finer: a merge
/// that cuts the store again from every key -- a first partitioning started
/// after its own join had landed one, with a seal in flight -- opens a range
/// below an old piece's fence, the newer piece over a key sorted ahead of
/// the older one, a read took the older piece's tombstone as the newest
/// source and answered the value before the last put, and the merge that
/// folded the two wrote it. So once a piece is unaligned the pieces sort by
/// sequence (`age_order`), and the publish lists each partition's in that
/// order (`State::placed`).
pub(super) fn sort_segs(segs: &mut [std::sync::Arc<Seg>]) -> bool {
    segs.sort_by(|a, b| seg_order(a, b));
    let aligned = Db::l0_aligned_of(segs);
    let np = segs.partition_point(|s| s.level > 0);
    if !aligned {
        segs[np..].sort_by(|a, b| age_order(a, b));
    }
    debug_assert!(
        {
            // Each piece with every one behind it, or past a few hundred,
            // which a debug build's landing asks of all of them each time,
            // with the next.
            let l0 = &segs[np..];
            let far = if l0.len() > 256 { 1 } else { l0.len() };
            l0.iter().enumerate().all(|(i, a)| {
                l0[i + 1..]
                    .iter()
                    .take(far)
                    .all(|b| a.seq <= b.seq || !fences_overlap(&a.lo, &a.hi, &b.lo, &b.hi))
            })
        },
        "level 0 holds a newer piece ahead of an older one it meets: {:?}",
        segs[np..]
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
    );
    aligned
}

// ------------------------------------------------------- the segment writer --

/// A test's injected failure of a direct run's file (`AlignedWriter::fault`,
/// `Db::fail_next_run_write`), in the byte's low bits (`RUN_FAULT_SEAM`):
/// the next `sync_data` fails; the next write fails having written
/// nothing; the next write fails having written half of its first part.
pub(super) const RUN_FAULT_SYNC: u8 = 1;
pub(super) const RUN_FAULT_WRITE: u8 = 2;
pub(super) const RUN_FAULT_PARTIAL: u8 = 3;
/// The next two writes fail having written nothing: a failure that is
/// still there when the write is tried again.
pub(super) const RUN_FAULT_TWICE: u8 = 4;
/// The next write's first `pwritev` writes half of its first part and
/// answers that count, as a short write does, and the loop goes on.
pub(super) const RUN_FAULT_SHORT: u8 = 5;
/// The next write past the file's head that ends off a block, a commit's
/// tail behind its whole pieces, fails having written nothing.
#[cfg(all(test, feature = "testing"))]
pub(super) const RUN_FAULT_TAIL: u8 = 6;
/// The copy of a run's note is refused, the note written
/// (`SegmentWriter::set_run_start`).
pub(super) const RUN_FAULT_NOTE: u8 = 7;
/// The bits of `AlignedWriter::fault` a test's seam sets.
pub(super) const RUN_FAULT_SEAM: u8 = 0x07;
/// A test's writeback error is set on the writer (`HelperFault`): every
/// sync asks whether it reaches the writer's description.
pub(super) const RUN_FAULT_WB: u8 = 0x10;
/// The writer's file is a file of a store's data file
/// (`vault::File::is_placed`), set where the writer is made and never
/// reset: every write of it is past the write's one compare
/// (`pwritev_all`) and every sync past the sync's (`SegmentWriter::sync`),
/// where the call is made on the file whichever kind it is; the paths
/// under those compares call a file of the directory's own with no look
/// at its kind (`vault::File::plain`).
pub(super) const RUN_FILE_PLACED: u8 = 0x08;
/// A write failed in the middle of a segment's batch or block, whose file
/// and records no longer agree (`cut_short`); never reset.
pub(super) const RUN_ATTN_SHORT: u8 = 0x20;
/// An fdatasync of the file failed (`AlignedWriter::lose`); never reset.
pub(super) const RUN_ATTN_LOST: u8 = 0x80;

/// What a segment writer answers from a write that failed part way on
/// (`RUN_ATTN_SHORT`).
#[cold]
#[inline(never)]
pub(super) fn cut_short() -> std::io::Error {
    misuse("segment writer: a call after one that failed in the middle of a write")
}

/// A write the device refused, on its way to the caller: a cold call,
/// so that the path that answers it lies off the write's own
/// (`SegmentWriter::write_out_with`).
#[cold]
#[inline(never)]
pub(super) fn refused(e: std::io::Error) -> std::io::Error {
    e
}
