//! The log a killed store left, read where it lies.
//!
//! The writes no segment holds yet are in the log, and an open after a
//! crash answers no read before it has them. Laid into a table again each
//! costs a probe of an index and a copy of its key and its value, which was
//! four fifths of such an open. The walk that checks the log stands at
//! every record anyway, so it notes where each one lies (`Notes`), and the
//! notes are a table of their own (`FoundLog`): a frozen table's place in the
//! store, an ordered table's shape in the code (`MemTable::found`), and for
//! its bytes the log's, mapped. The open hands it to the seal as the writer
//! hands over a table it filled, and it goes as that seal lands.
//!
//! Its entries are the log's records, in the order they were written, so a
//! key written twice is two entries, and a put of a key the store may hold
//! is two records, the delete and the value. An entry is therefore no key
//! by itself. A record's chain goes on to the record of the same key before
//! it (`FoundLog::before`), as a chunk's does in a hashed table, and what must
//! have each key once takes the order the seal takes (`FoundLog::order`),
//! which names each key's newest record. A scan that comes before anybody
//! has that order picks the few keys it is to walk out of the records
//! instead (`FoundLog::window`).
//!
//! Nothing here is written once the open has made it, but for the order the
//! first to want it leaves behind, so any thread reads it as it would a
//! table a freeze has closed.

use super::*;

const BLOCK_SHIFT: u32 = 14;

/// The records a block of the notes covers: a number in a block fits
/// sixteen bits, and a block's heads and tags the second-level cache while
/// the walk fills it.
pub(super) const FOUND_BLOCK: usize = 1 << BLOCK_SHIFT;

/// The log's bytes from which on an open lays its records into a table as
/// it always did: a place in a file, and a record's number, leave the top
/// bit of their word to say something else. A log is a few tables' writes
/// (`Options::seal_bytes`), so one that long is of a store that asked for
/// tables of a gigabyte.
pub(super) const FOUND_LOG_MAX: u64 = 1 << 31;

/// Set in the place of a record that is a copy in `Notes::spill`.
const SPILLED: u32 = 1 << 31;

/// `Links::before` of the oldest record of a key.
const NO_RECORD: u32 = u32::MAX;

/// A scan of the records' share this large, one in so many, takes their
/// order (`FoundLog::window_due`): most of what the order costs is a visit
/// to every record, which its own walk makes too.
pub(super) const WINDOW_SHARE: usize = 16;

/// The keys a scan's window holds past the ones it is to answer, for the
/// deletes among them (`Reader::scan_window`).
pub(super) const WINDOW_SPARE: usize = 28;

/// How many times over the windows taken may have gone through the records
/// before a scan takes their order (`FoundLog::window_due`): about what the
/// order and the snapshot made of it cost. The seal the open handed over
/// is taking that order from the open on, so a scan's window is a search of
/// it long before the count is reached, unless the seal's thread is kept
/// from running.
pub(super) const WINDOWS: usize = 8;

/// A record as its frame holds it.
#[derive(Clone, Copy)]
pub(super) struct Rec<'a> {
    pub(super) del: bool,
    pub(super) key: &'a [u8],
    pub(super) value: &'a [u8],
}

/// The record whose frame begins at `at` in `src` and lies whole there;
/// none where no frame does.
#[inline]
fn record(src: &[u8], at: usize) -> Option<Rec<'_>> {
    let frame = src.get(at..)?;
    let len = u32::from_le_bytes(*frame.first_chunk()?) as usize;
    let body = frame.get(FRAME_HEADER..)?.get(..len)?;
    let del = *body.get(8)? == WAL_DEL;
    let mut q = 9;
    let klen = usize::try_from(get_uvarint(body, &mut q)?).ok()?;
    let (key, value) = body.get(q..)?.split_at_checked(klen)?;
    Some(Rec { del, key, value })
}

/// Where the frame of a record the walk applied begins in `log`, where it
/// lies whole: read from there it is the record the walk gave, at the
/// addresses the walk gave it. A frame that crosses a page's end was
/// gathered elsewhere, and one whose header ends the page before its body
/// is not one run of bytes; neither reads so.
#[inline]
fn lies_at(log: &[u8], del: bool, key: &[u8], value: &[u8]) -> Option<u32> {
    let head = FRAME_HEADER + 9 + uvarint_len(key.len() as u64);
    let at = (key.as_ptr() as usize)
        .wrapping_sub(log.as_ptr() as usize)
        .wrapping_sub(head);
    if at >= log.len().min(SPILLED as usize) {
        return None;
    }
    let r = record(log, at)?;
    (r.del == del && std::ptr::eq(r.key, key) && std::ptr::eq(r.value, value)).then_some(at as u32)
}

/// The bytes `put_uvarint` writes of `v`.
#[inline]
fn uvarint_len(v: u64) -> usize {
    (u64::BITS - (v | 1).leading_zeros()).div_ceil(7) as usize
}

/// The chain of a block a key's records are on: its hash's top bits.
#[inline]
fn bucket(hash: u64) -> usize {
    (hash >> (u64::BITS - BLOCK_SHIFT)) as usize
}

/// What a record keeps of its key's hash, above the bit that says it is a
/// delete: bits the bucket is not cut from.
#[inline]
fn tag(hash: u64) -> u32 {
    (hash as u32) << 1
}

/// `FOUND_BLOCK` records, or the last ones, in the log's order.
struct Block {
    /// The newest record of each bucket, its number in the block plus one;
    /// zero for none.
    heads: Vec<u16>,
    /// For each record the one before it in its bucket, as `heads` has it.
    prev: Vec<u16>,
    /// `tag` of each record's hash, and whether it is a delete.
    tags: Vec<u32>,
    /// Where each record's frame begins: in the log, or, `SPILLED`, in
    /// the notes' own copy of it.
    at: Vec<u32>,
}

impl Block {
    fn new() -> std::io::Result<Block> {
        let mut b = Block {
            heads: Vec::new(),
            prev: Vec::new(),
            tags: Vec::new(),
            at: Vec::new(),
        };
        b.heads.try_reserve_exact(FOUND_BLOCK)?;
        b.heads.resize(FOUND_BLOCK, 0);
        b.prev.try_reserve_exact(FOUND_BLOCK)?;
        b.tags.try_reserve_exact(FOUND_BLOCK)?;
        b.at.try_reserve_exact(FOUND_BLOCK)?;
        Ok(b)
    }

    /// The bytes a block takes, its arrays made whole at once.
    const BYTES: usize = FOUND_BLOCK * (2 + 2 + 4 + 4);
}

/// What the walk of a log file notes of the records it applies, made by the
/// one thread that walks.
pub(super) struct Notes {
    blocks: Vec<Block>,
    len: usize,
    /// The records whose frames do not lie whole in the file, each as a log
    /// without pages holds it.
    spill: Vec<u8>,
    /// What the seal's copy of the table has to hold (`Snapshot::copy_bytes`):
    /// every record's key, and a chunk's header with every value and every
    /// delete.
    key_bytes: usize,
    value_bytes: usize,
    tombs: usize,
    /// The shortest key and the longest, the shortest past the longest while
    /// there is none.
    klen: (usize, usize),
}

impl Notes {
    pub(super) fn new() -> Notes {
        Notes {
            blocks: Vec::new(),
            len: 0,
            spill: Vec::new(),
            key_bytes: 0,
            value_bytes: 0,
            tombs: 0,
            klen: (usize::MAX, 0),
        }
    }

    /// The next record of `log`, as the walk gives it: the key's hash under
    /// the table's seed, whether it is a delete, and the key and the value
    /// where the walk has them. The error is memory the allocator will not
    /// give, with nothing noted.
    #[inline]
    pub(super) fn note(
        &mut self,
        log: &[u8],
        hash: u64,
        del: bool,
        key: &[u8],
        value: &[u8],
    ) -> std::io::Result<()> {
        let at = match lies_at(log, del, key, value) {
            Some(at) => at,
            None => self.copy(del, key, value)?,
        };
        let r = self.len % FOUND_BLOCK;
        if r == 0 {
            self.blocks.try_reserve(1)?;
            self.blocks.push(Block::new()?);
        }
        let b = self.blocks.last_mut().expect("the block made above");
        let head = &mut b.heads[bucket(hash)];
        b.prev.push(*head);
        *head = r as u16 + 1;
        b.tags.push(tag(hash) | u32::from(del));
        b.at.push(at);
        self.len += 1;
        self.key_bytes += key.len();
        self.value_bytes += CHUNK_HDR + value.len();
        self.tombs += usize::from(del);
        self.klen = (self.klen.0.min(key.len()), self.klen.1.max(key.len()));
        Ok(())
    }

    /// A record's frame laid in `spill`, and its place as a note has it.
    #[cold]
    #[inline(never)]
    fn copy(&mut self, del: bool, key: &[u8], value: &[u8]) -> std::io::Result<u32> {
        let at = self.spill.len();
        let len = 9 + uvarint_len(key.len() as u64) + key.len() + value.len();
        // As long as the frame it is of, so all of them are no longer than
        // the log (`FOUND_LOG_MAX`).
        debug_assert!(at + FRAME_HEADER + len < SPILLED as usize);
        self.spill.try_reserve(FRAME_HEADER + len)?;
        self.spill.extend_from_slice(&(len as u32).to_le_bytes());
        // No checksum and no sequence: what they were for is done.
        self.spill.extend_from_slice(&[0; FRAME_HEADER - 4 + 8]);
        self.spill.push(if del { WAL_DEL } else { WAL_PUT });
        put_uvarint(&mut self.spill, key.len() as u64);
        self.spill.extend_from_slice(key);
        self.spill.extend_from_slice(value);
        Ok(at as u32 | SPILLED)
    }
}

/// One log file's records among the table's.
struct Part {
    /// The number of its first.
    first: usize,
    log: std::sync::Arc<LogMap>,
    notes: Notes,
}

impl Part {
    /// The bytes the place `at` is in, and the offset it is there.
    #[inline]
    fn src(&self, at: u32) -> (&[u8], usize) {
        if at & SPILLED == 0 {
            (self.log.bytes(), at as usize)
        } else {
            (&self.notes.spill, (at & !SPILLED) as usize)
        }
    }

    #[inline]
    fn rec_at(&self, at: u32) -> Rec<'_> {
        let (src, at) = self.src(at);
        record(src, at).expect("a frame the walk noted reads as it did")
    }

    /// The part's block that holds its record `j`, and the place there.
    #[inline]
    fn block_of(&self, j: usize) -> (&Block, usize) {
        (&self.notes.blocks[j >> BLOCK_SHIFT], j & (FOUND_BLOCK - 1))
    }

    #[inline]
    fn rec(&self, j: usize) -> Rec<'_> {
        let (b, r) = self.block_of(j);
        self.rec_at(b.at[r])
    }

    /// The newest record of `key` on block `b`'s chain from `i` on, a number
    /// as `Block::heads` has it.
    #[inline]
    fn along(&self, b: usize, mut i: u16, hash: u64, key: &[u8]) -> Option<usize> {
        let x = &self.notes.blocks[b];
        while i != 0 {
            let r = usize::from(i) - 1;
            if x.tags[r] & !1 == tag(hash) && flatindex::key_eq(self.rec_at(x.at[r]).key, key) {
                return Some((b << BLOCK_SHIFT) + r);
            }
            i = x.prev[r];
        }
        None
    }

    /// The newest record of `key` in the part's first `upto` blocks.
    #[inline]
    fn newest(&self, upto: usize, hash: u64, key: &[u8]) -> Option<usize> {
        (0..upto)
            .rev()
            .find_map(|b| self.along(b, self.notes.blocks[b].heads[bucket(hash)], hash, key))
    }
}

/// What the first to want a found log's order leaves behind it.
struct Links {
    /// For each record the one of the same key before it, `NO_RECORD` for
    /// none: what the chains walked after it follow.
    before: Vec<u32>,
    /// Each key's newest record, in key order.
    order: Vec<u32>,
}

/// The records of the log files an open found, as a table.
pub(super) struct FoundLog {
    /// The files that held one, oldest first.
    parts: Vec<Part>,
    len: usize,
    /// The seed the notes' hashes are under, the table's.
    seed: flatindex::Seed,
    links: std::sync::OnceLock<Links>,
    /// The records and entries the scans' windows have gone through so far
    /// (`WINDOWS`).
    gone_through: AtomicUsize,
}

impl FoundLog {
    pub(super) fn new(seed: flatindex::Seed) -> FoundLog {
        FoundLog {
            parts: Vec::new(),
            len: 0,
            seed,
            links: std::sync::OnceLock::new(),
            gone_through: AtomicUsize::new(0),
        }
    }

    /// The records noted of `log`, the file after the last one added, its
    /// keys hashed under the table's seed.
    pub(super) fn add(&mut self, log: LogMap, notes: Notes) {
        debug_assert!(
            self.links.get().is_none(),
            "a found table grown after an order was taken of it"
        );
        if notes.len > 0 {
            log.read_by_key();
            self.parts.push(Part {
                first: self.len,
                log: std::sync::Arc::new(log),
                notes,
            });
            self.len += self.parts.last().map_or(0, |p| p.notes.len);
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// The seed the table's keys are hashed under.
    pub(super) fn seed(&self) -> flatindex::Seed {
        self.seed
    }

    fn sum(&self, f: impl Fn(&Notes) -> usize) -> usize {
        self.parts.iter().map(|p| f(&p.notes)).sum()
    }

    /// The bytes of every record's key.
    pub(super) fn key_bytes(&self) -> usize {
        self.sum(|n| n.key_bytes)
    }

    /// The bytes of every record's value with a chunk's header, a delete's
    /// the header alone.
    pub(super) fn value_bytes(&self) -> usize {
        self.sum(|n| n.value_bytes)
    }

    pub(super) fn tombs(&self) -> usize {
        self.sum(|n| n.tombs)
    }

    /// What the records come to, as `Options::found_log_bytes` asks.
    pub(super) fn bytes(&self) -> usize {
        self.key_bytes() + self.value_bytes()
    }

    /// The bytes the notes take beside the log, what the first order leaves
    /// (`Links`) counted from the start.
    pub(super) fn note_bytes(&self) -> usize {
        self.sum(|n| n.blocks.len() * Block::BYTES + n.spill.capacity()) + 8 * self.len
    }

    /// The part that holds record `i`, by its place, and the record's number
    /// in it.
    #[inline]
    fn place(&self, i: usize) -> (usize, usize) {
        let p = self
            .parts
            .iter()
            .rposition(|p| p.first <= i)
            .expect("a record the table holds");
        (p, i - self.parts[p].first)
    }

    /// Record `i`, in the order the log holds them.
    #[inline]
    pub(super) fn rec(&self, i: usize) -> Rec<'_> {
        let (p, j) = self.place(i);
        self.parts[p].rec(j)
    }

    /// Record `i` as an entry: its own number for its key's place and for
    /// its chain's head, and one chunk, itself.
    #[inline]
    pub(super) fn entry(&self, i: usize) -> Entry<'_> {
        Entry {
            head: i as u64,
            key_off: i as u32 | KEYS_BIAS,
            klen: self.rec(i).key.len() as u16,
            count: 1,
            _table: std::marker::PhantomData,
        }
    }

    /// What `MemTable::chunk_len` answers for record `i`: its value's
    /// length, or a tombstone's for a delete, which reads the notes alone.
    #[inline]
    pub(super) fn chunk_len(&self, i: usize) -> u32 {
        let (p, j) = self.place(i);
        let (b, r) = self.parts[p].block_of(j);
        if b.tags[r] & 1 == 1 {
            return TOMB_LEN;
        }
        self.parts[p].rec_at(b.at[r]).value.len() as u32
    }

    /// The newest record of `key`, whose hash under the table's seed is
    /// `hash`.
    pub(super) fn find(&self, hash: u64, key: &[u8]) -> Option<usize> {
        debug_assert_eq!(
            hash,
            self.seed.table_hash(key),
            "a hash under the table's seed"
        );
        // Every block's bucket asked for ahead: a key the table does not
        // hold is looked for in all of them.
        for b in self.parts.iter().flat_map(|p| &p.notes.blocks) {
            prefetch_lines((&raw const b.heads[bucket(hash)]).cast(), 2);
        }
        self.newest(self.parts.len(), hash, key)
    }

    /// The newest record of `key` in the table's first `upto` parts.
    #[inline]
    fn newest(&self, upto: usize, hash: u64, key: &[u8]) -> Option<usize> {
        self.parts[..upto].iter().rev().find_map(|p| {
            p.newest(p.notes.blocks.len(), hash, key)
                .map(|j| p.first + j)
        })
    }

    /// The record of record `i`'s key before it.
    pub(super) fn before(&self, i: usize) -> Option<usize> {
        if let Some(l) = self.links.get() {
            let b = l.before[i];
            return (b != NO_RECORD).then_some(b as usize);
        }
        let (at, j) = self.place(i);
        let p = &self.parts[at];
        let (x, r) = p.block_of(j);
        let key = p.rec_at(x.at[r]).key;
        let hash = self.seed.table_hash(key);
        let b = j >> BLOCK_SHIFT;
        p.along(b, x.prev[r], hash, key)
            .or_else(|| p.newest(b, hash, key))
            .map(|j| p.first + j)
            .or_else(|| self.newest(at, hash, key))
    }

    /// A hint to fetch record `i`'s frame, `bytes` of it: its place is read,
    /// and nothing of the log.
    pub(super) fn prefetch(&self, i: usize, bytes: usize) {
        let (p, j) = self.place(i);
        let (b, r) = self.parts[p].block_of(j);
        let (src, at) = self.parts[p].src(b.at[r]);
        prefetch_lines(src[at..].as_ptr(), bytes.min(src.len() - at));
    }

    /// Whether two keys whose first sixteen bytes agree, a shorter one's
    /// filled with zeros, are one key: where every key has one length and
    /// no more bytes than those.
    fn prefix_is_key(&self) -> bool {
        let (lo, hi) = self.parts.iter().fold((usize::MAX, 0), |(lo, hi), p| {
            (lo.min(p.notes.klen.0), hi.max(p.notes.klen.1))
        });
        lo == hi && hi <= 16
    }

    /// Each key's newest record, in key order (`MemTable::slots_in_key_order`).
    pub(super) fn order(&self, mapped: blocks::Maps) -> &[u32] {
        &self.links(mapped).order
    }

    /// The records in order, by whoever wants them so first: a thread that
    /// comes while another sorts them waits for it, which is no longer than
    /// the sort of its own would take it.
    fn links(&self, mapped: blocks::Maps) -> &Links {
        self.links.get_or_init(|| self.sorted(mapped))
    }

    /// The records sorted by key and then by number, so that a key's stand
    /// side by side, each behind the one it follows.
    fn sorted(&self, mapped: blocks::Maps) -> Links {
        let mut recs: blocks::BigVec<(u64, u64, u32)> =
            blocks::BigVec::with_capacity(self.len, blocks::Site::SortRecs, mapped);
        for p in &self.parts {
            for j in 0..p.notes.len {
                let (a, b) = key_prefix(p.rec(j).key);
                recs.push((a, b, (p.first + j) as u32));
            }
        }
        let mut scratch = blocks::BigVec::new(blocks::Site::SortScratch, mapped);
        // Stable, so records of one key stay in the log's order.
        radix_by_prefix(&mut recs, &mut scratch);
        drop(scratch);
        let whole = self.prefix_is_key();
        let key = |r: &(u64, u64, u32)| self.rec(r.2 as usize).key;
        let mut before = vec![NO_RECORD; self.len];
        let mut order = Vec::with_capacity(self.len);
        let mut i = 0;
        while i < recs.len() {
            let mut j = i + 1;
            while j < recs.len() && (recs[j].0, recs[j].1) == (recs[i].0, recs[i].1) {
                j += 1;
            }
            if !whole && j - i > 1 {
                recs[i..j].sort_by(|x, y| key(x).cmp(key(y)).then(x.2.cmp(&y.2)));
            }
            for k in i..j {
                if k + 1 < j && (whole || key(&recs[k]) == key(&recs[k + 1])) {
                    before[recs[k + 1].2 as usize] = recs[k].2;
                } else {
                    order.push(recs[k].2);
                }
            }
            i = j;
        }
        Links { before, order }
    }

    /// How many keys the records are of.
    pub(super) fn keys(&self) -> usize {
        self.order(false.into()).len()
    }

    /// Whether a scan of `limit` keys is to take a window of its own
    /// (`Reader::scan_window`) rather than a snapshot of every key: it is
    /// short beside the table, and the windows taken so far have cost less
    /// than that would.
    pub(super) fn window_due(&self, limit: usize) -> bool {
        limit < self.len / WINDOW_SHARE
            && self.gone_through.load(AtomicOrdering::Relaxed) / WINDOWS < self.len
    }

    /// The `want` least keys at or past `from`, each by its newest record, in
    /// key order, and the last of them where the table may hold more past it:
    /// out of the order where somebody has taken it, and otherwise from one
    /// pass over the records.
    pub(super) fn window<'k>(
        &'k self,
        from: &'k [u8],
        want: usize,
    ) -> (Vec<u32>, Option<&'k [u8]>) {
        if let Some(l) = self.links.get() {
            // A key out of the order is a frame anywhere in the log, where
            // the pass below meets each beside the last.
            self.went_through(WINDOWS * want);
            let key = |&i: &u32| self.rec(i as usize).key;
            let at = l.order.partition_point(|i| key(i) < from);
            let end = l.order.len().min(at + want);
            let more = end < l.order.len();
            let got = &l.order[at..end];
            return (got.to_vec(), got.last().filter(|_| more).map(key));
        }
        self.went_through(self.len);
        let mut least = Least::new(from, want);
        for p in &self.parts {
            for (b, x) in p.notes.blocks.iter().enumerate() {
                let first = p.first + (b << BLOCK_SHIFT);
                for (r, &at) in x.at.iter().enumerate() {
                    least.offer(p.rec_at(at).key, (first + r) as u32);
                }
            }
        }
        least.taken()
    }

    /// `n` entries more that a scan went through for its window.
    pub(super) fn went_through(&self, n: usize) {
        self.gone_through.fetch_add(n, AtomicOrdering::Relaxed);
    }
}

/// The least keys at or past a start among those a pass over a table's
/// entries offers, in the entries' order, each by the last entry offered of
/// it.
pub(super) struct Least<'k> {
    from: &'k [u8],
    want: usize,
    /// The greatest key still wanted, once `want` are held; past it the
    /// table may hold more.
    most: Option<&'k [u8]>,
    /// `from` and `most` as `key_prefix` has them, which answer for nearly
    /// every key.
    near: [(u64, u64); 2],
    held: Vec<(&'k [u8], u32)>,
}

impl<'k> Least<'k> {
    pub(super) fn new(from: &'k [u8], want: usize) -> Least<'k> {
        Least {
            from,
            want,
            most: None,
            near: [key_prefix(from), (u64::MAX, u64::MAX)],
            held: Vec::with_capacity(4 * want),
        }
    }

    #[inline]
    pub(super) fn offer(&mut self, key: &'k [u8], i: u32) {
        let at = key_prefix(key);
        if at >= self.near[0] && at <= self.near[1] {
            self.hold(key, i);
        }
    }

    #[inline(never)]
    fn hold(&mut self, key: &'k [u8], i: u32) {
        if key < self.from || self.most.is_some_and(|m| key > m) {
            return;
        }
        self.held.push((key, i));
        if self.held.len() == 4 * self.want {
            self.cut();
        }
    }

    /// The keys held put in order, one entry each, and those past the
    /// `want`-th let go.
    fn cut(&mut self) {
        self.held
            .sort_unstable_by(|a, b| a.0.cmp(b.0).then(b.1.cmp(&a.1)));
        self.held.dedup_by_key(|h| h.0);
        if self.held.len() >= self.want {
            self.held.truncate(self.want);
            self.most = self.held.last().map(|h| h.0);
            self.near[1] = self.most.map_or((u64::MAX, u64::MAX), key_prefix);
        }
    }

    /// The entries of the keys wanted, in key order, and the last key where
    /// there may be more past it.
    pub(super) fn taken(mut self) -> (Vec<u32>, Option<&'k [u8]>) {
        self.cut();
        (self.held.iter().map(|h| h.1).collect(), self.most)
    }
}
