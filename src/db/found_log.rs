//! The log of a store that was not closed, read where it lies.
//!
//! The writes no segment holds yet are in the log, and an open after a
//! crash answers no read before it has them. Laid into a table again each
//! costs a probe of an index and a copy of its key and its value. The walk
//! that checks the log stands at every record anyway, so it notes where
//! each one lies (`Notes`), and the notes are a table of their own
//! (`FoundLog`): a frozen table's place in the store, an ordered table's
//! shape in the code (`MemTable::found`), and for its bytes the log's,
//! mapped. The writer seals it when it would have sealed the live table
//! those records lay in (`Db::found`), and it goes as that seal lands.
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

/// The records a block of the notes covers: a number in a block fits the
/// bits a note has for it, and a block the second-level cache while the walk
/// fills it.
pub(super) const FOUND_BLOCK: usize = 1 << BLOCK_SHIFT;

/// The log's bytes from which on an open lays its records into the live
/// table, as it does a short log's: a place in a file, and a record's
/// number, leave the top bit of their word to say something else. A log is
/// a few tables' writes, and a table grows with the store
/// (`Options::seal_max_pct`), so one that long is of a store of several
/// gigabytes whose seals are behind.
pub(super) const FOUND_LOG_MAX: u64 = 1 << 31;

/// Set in the place of a record whose frame is in `Notes::spill`; below it
/// the piece, and the offset there.
const SPILLED: u32 = 1 << 31;

/// The bits of an offset in a piece of the spill. The tests' logs are small,
/// and spill many pieces.
const SPILL_SHIFT: u32 = if cfg!(feature = "testing") { 12 } else { 20 };

/// The bytes a piece of the spill holds before the next is begun.
const SPILL_PIECE: usize = 1 << SPILL_SHIFT;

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
/// order and the snapshot made of it cost, a look at a record's key counted
/// as one and at `WORDS_A_LOOK` records' words. The order a scan takes is the
/// table's from there on, for every scan after it and for the seal.
pub(super) const WINDOWS: usize = 8;

/// The records of a `Group`: few enough that their keys' first bytes wait in
/// the second-level cache until all of them have come.
const GROUP: usize = 4096;

/// The words looked at side by side (`within`), which costs no more than a
/// look at one record's key does.
const WORDS_A_LOOK: usize = 32;

/// The bytes of a frame that hold its header and the start of its key.
const KEY_AHEAD: usize = FRAME_HEADER + 9 + 1 + 16;

/// The least pages of a log file a thread is given to walk, a third of a
/// millisecond of it: over less, what the walk gains the thread's start
/// costs. The tests' logs are small, and are cut every few pages.
const WALK_ALONE_PAGES: usize = if cfg!(feature = "testing") { 3 } else { 256 };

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

/// The key of the record whose frame begins at `at` in `src`, without a
/// look at how long the frame is where the key's own length is one byte.
#[inline]
fn key_in(src: &[u8], at: usize) -> Option<&[u8]> {
    const KEY: usize = FRAME_HEADER + 9 + 1;
    let head: &[u8; KEY] = src.get(at..)?.first_chunk()?;
    let klen = head[KEY - 1];
    if klen < 0x80 {
        return src.get(at + KEY..)?.get(..usize::from(klen));
    }
    record(src, at).map(|r| r.key)
}

/// `key_prefix` as one number, in whose order keys stand wherever their
/// first sixteen bytes differ.
#[inline]
fn near(key: &[u8]) -> u128 {
    let (a, b) = key_prefix(key);
    u128::from(a) << 64 | u128::from(b)
}

/// The chain of a block a key's records are on: its hash's top bits.
#[inline]
fn bucket(hash: u64) -> usize {
    (hash >> (u64::BITS - BLOCK_SHIFT)) as usize
}

/// What the table keeps of a record, in one word: where its frame begins, in
/// the log or, `SPILLED`, in the notes' own copy of it; whether it is a
/// delete; sixteen bits of its key's hash, none of which the bucket is cut
/// from; and the record before it in its bucket, as `Block::heads` has it.
#[derive(Clone, Copy)]
struct Note(u64);

impl Note {
    const BEFORE: u64 = (1 << (BLOCK_SHIFT + 1)) - 1;
    const TAG_AT: u32 = BLOCK_SHIFT + 1;
    const TAG: u64 = 0xffff << Note::TAG_AT;
    const DEL: u64 = 1 << 31;

    #[inline(always)]
    fn of(at: u32, del: bool, hash: u64, before: u16) -> Note {
        Note(
            u64::from(at) << 32
                | if del { Note::DEL } else { 0 }
                | hash << Note::TAG_AT & Note::TAG
                | u64::from(before),
        )
    }

    #[inline(always)]
    fn at(self) -> u32 {
        (self.0 >> 32) as u32
    }

    #[inline(always)]
    fn del(self) -> bool {
        self.0 & Note::DEL != 0
    }

    #[inline(always)]
    fn before(self) -> usize {
        (self.0 & Note::BEFORE) as usize
    }

    /// Whether the record can be of a key of this hash.
    #[inline(always)]
    fn may_be(self, hash: u64) -> bool {
        (self.0 ^ hash << Note::TAG_AT) & Note::TAG == 0
    }
}

/// `GROUP` records next to one another, and what tells them apart by their
/// keys: a word each, four bytes of its key, those behind the bytes that
/// nearly all the keys of the group begin with. The words stand in the keys'
/// order, and by them a scan that wants a few keys passes over the records of
/// the others (`within`).
///
/// A key that begins otherwise has the least word or the greatest, as it
/// comes before the rest or behind. So a group whose keys begin with little
/// alike tells a scan little, and never anything false.
struct Group {
    /// The least key and the greatest that begin as nearly all do, as `near`
    /// has them.
    alike: (u128, u128),
    /// The bits `near` has behind the word.
    behind: u32,
    /// The least of the group's keys and the greatest, as `near` has them, or
    /// keys past them that a batch had which was taken back.
    ends: (u128, u128),
}

impl Group {
    /// The group whose keys `near` has so, of which there is one at least.
    fn of(keys: &[u128]) -> Group {
        // Sixteen of them from all over the group, a prime number of keys
        // apart in a whole one, so that keys of several kinds written by turns
        // are all among them; an eighth let go at either end.
        let apart = (keys.len() / 17) | 1;
        let mut some: [u128; 16] = std::array::from_fn(|j| keys[j * apart % keys.len()]);
        some.sort_unstable();
        // Whole bytes, and no more than leave a word behind them.
        let begin = ((some[2] ^ some[13]).leading_zeros() / u8::BITS).min(12) * u8::BITS;
        let rest = u128::MAX >> begin;
        Group {
            alike: (some[2] & !rest, some[2] | rest),
            behind: u128::BITS - begin - u32::BITS,
            ends: keys
                .iter()
                .fold((u128::MAX, 0), |(lo, hi), &k| (lo.min(k), hi.max(k))),
        }
    }

    /// The word of a key that `near` has so.
    #[inline(always)]
    fn word(&self, near: u128) -> u32 {
        (near.max(self.alike.0).min(self.alike.1) >> self.behind) as u32
    }
}

/// The words from `lo` to `hi` among `words`, each by its place.
#[inline]
fn within(words: &[u32], lo: u32, hi: u32, mut each: impl FnMut(usize)) {
    let is = |word: u32| word.wrapping_sub(lo) <= hi - lo;
    let mut some = |words: &[u32], at: usize| {
        for (_, j) in words.iter().zip(at..).filter(|(&w, _)| is(w)) {
            each(j);
        }
    };
    let (looks, rest) = words.as_chunks::<WORDS_A_LOOK>();
    for (look, j) in looks.iter().zip(0..) {
        if look.iter().fold(false, |any, &w| any | is(w)) {
            some(look, j * WORDS_A_LOOK);
        }
    }
    some(rest, words.len() - rest.len());
}

/// `FOUND_BLOCK` records, or the last ones of a walk, in the log's order.
struct Block {
    /// The newest record of each bucket, its number in the block plus one;
    /// zero for none.
    heads: Vec<u16>,
    notes: Vec<Note>,
    /// Each record's word, by its group.
    words: Vec<u32>,
    groups: Vec<Group>,
}

impl Block {
    fn new() -> std::io::Result<Block> {
        let mut b = Block {
            heads: Vec::new(),
            notes: Vec::new(),
            words: Vec::new(),
            groups: Vec::new(),
        };
        b.heads.try_reserve_exact(FOUND_BLOCK)?;
        b.heads.resize(FOUND_BLOCK, 0);
        b.notes.try_reserve_exact(FOUND_BLOCK)?;
        b.words.try_reserve_exact(FOUND_BLOCK)?;
        b.groups.try_reserve_exact(FOUND_BLOCK / GROUP)?;
        Ok(b)
    }

    /// The bytes a block takes, its arrays made whole at once.
    const BYTES: usize = FOUND_BLOCK * (2 + 8 + 4) + FOUND_BLOCK / GROUP * size_of::<Group>();
}

/// What the walk of a log file, or of a stretch of one, notes of the records
/// it applies, made by the one thread that walks it.
#[derive(Default)]
struct Notes {
    blocks: Vec<Block>,
    sums: Sums,
    /// The records whose frames do not lie whole in the file, each as a log
    /// without pages holds it: in pieces, where a record begins inside a
    /// piece's first `SPILL_PIECE` bytes and ends where it ends. A log of long
    /// records is copied whole here, and no piece of the copy is, nor any
    /// allocation of the log's length made. A place has bits for all of them,
    /// since a piece with one behind it is no shorter than that, and all
    /// together no longer than the log (`FOUND_LOG_MAX`).
    spill: Vec<Vec<u8>>,
}

/// What the records noted come to.
#[derive(Clone, Copy)]
struct Sums {
    len: usize,
    /// What the seal's copy of the table has to hold (`Snapshot::copy_bytes`):
    /// every record's key, and a chunk's header with every value and every
    /// delete.
    key_bytes: usize,
    value_bytes: usize,
    tombs: usize,
    /// The shortest key and the longest, the shortest past the longest while
    /// there is none.
    klen: (usize, usize),
    /// The greatest key as `near` has it, and the place of a record of it;
    /// `NO_RECORD` while there is none.
    most: (u128, u32),
    /// The deletes passed over (`stale_delete`).
    stale: u64,
}

impl Default for Sums {
    fn default() -> Sums {
        Sums {
            len: 0,
            key_bytes: 0,
            value_bytes: 0,
            tombs: 0,
            klen: (usize::MAX, 0),
            most: (0, NO_RECORD),
            stale: 0,
        }
    }
}

impl Notes {
    /// The bytes the place `at` is in, the log's `log` or the notes' own, and
    /// the offset it is there.
    #[inline(always)]
    fn src<'a>(&'a self, log: &'a [u8], at: u32) -> (&'a [u8], usize) {
        if at & SPILLED == 0 {
            (log, at as usize)
        } else {
            in_spill(&self.spill, at)
        }
    }

    /// The piece of the spill the next record goes to.
    fn piece(&mut self) -> &mut Vec<u8> {
        if self.spill.last().is_none_or(|s| s.len() >= SPILL_PIECE) {
            if let Some(full) = self.spill.last_mut() {
                full.shrink_to_fit();
            }
            self.spill.push(Vec::new());
        }
        self.spill.last_mut().expect("begun above")
    }

    /// The place of the record at `at` in the spill's last piece.
    fn spilled(&self, at: usize) -> u32 {
        debug_assert!(at < SPILL_PIECE && self.spill.len() <= 1 << (31 - SPILL_SHIFT));
        ((self.spill.len() - 1) << SPILL_SHIFT | at) as u32 | SPILLED
    }
}

/// The piece of the spill the place `at` is in, and the offset it is there.
#[inline(always)]
fn in_spill(spill: &[Vec<u8>], at: u32) -> (&[u8], usize) {
    let at = (at & !SPILLED) as usize;
    (&spill[at >> SPILL_SHIFT], at & (SPILL_PIECE - 1))
}

/// The keeper of an open's walk (`Wal::replay_frames`): it notes each record
/// as the walk comes to it, and takes back the notes of a batch the log
/// turns out not to hold.
struct Noting<'a> {
    seed: flatindex::Seed,
    /// The runs the open took: where each begins, and its first key.
    runs: &'a [(u64, Vec<u8>)],
    notes: Notes,
    /// The keys of the records behind the last whole group, as `near` has
    /// them.
    keys: Vec<u128>,
    /// The sums as the last whole batch left them, the spill's pieces, and
    /// the length of the last.
    whole: (Sums, usize, usize),
    /// The batches the walk applied a record of, and those it applied none of,
    /// which the slot covers.
    commits: u32,
    covered: u32,
    /// The bytes of the longest batch.
    longest: usize,
    /// The memory the allocator would not give; nothing is noted past it.
    refused: Option<std::io::Error>,
}

impl<'a> Noting<'a> {
    fn new(seed: flatindex::Seed, runs: &'a [(u64, Vec<u8>)]) -> Noting<'a> {
        Noting {
            seed,
            runs,
            notes: Notes::default(),
            keys: Vec::new(),
            whole: (Sums::default(), 0, 0),
            commits: 0,
            covered: 0,
            longest: 0,
            refused: None,
        }
    }

    /// The first record of a group, and of a block where `slot` is zero:
    /// answers whether there is room for it.
    #[cold]
    #[inline(never)]
    fn begin(&mut self, slot: usize) -> bool {
        // What was noted since would leave a hole, were a block given now.
        if self.refused.is_some() {
            return false;
        }
        self.end_group();
        if slot != 0 {
            return true;
        }
        let made = self.keys.try_reserve_exact(GROUP);
        let made = made.and_then(|()| self.notes.blocks.try_reserve(1));
        match made
            .map_err(std::io::Error::from)
            .and_then(|()| Block::new())
        {
            Ok(b) => {
                self.notes.blocks.push(b);
                true
            }
            Err(e) => {
                self.refused = Some(e);
                false
            }
        }
    }

    /// The records noted behind the last whole group made one, by its keys:
    /// as the next one's first record comes, and at the end of the walk.
    fn end_group(&mut self) {
        if let (Some(b), false) = (self.notes.blocks.last_mut(), self.keys.is_empty()) {
            let g = Group::of(&self.keys);
            b.words.extend(self.keys.drain(..).map(|k| g.word(k)));
            b.groups.push(g);
        }
    }

    /// The walk done: its last group made one, and what the spill's last
    /// growth took and nothing came to need given back.
    fn done(mut self) -> Self {
        self.end_group();
        if let Some(last) = self.notes.spill.last_mut() {
            last.shrink_to_fit();
        }
        self
    }

    /// Whether the key of the record at `at` is greater than the greatest,
    /// whose first sixteen bytes are the same.
    #[cold]
    fn past_most(&self, log: &[u8], at: u32) -> bool {
        let key = |at: u32| {
            let (src, at) = self.notes.src(log, at);
            key_in(src, at).expect("a frame the walk has read")
        };
        let most = self.notes.sums.most.1;
        most == NO_RECORD || key(at) > key(most)
    }
}

/// Whether a log's delete of `key`, of sequence `seq`, is older than a run
/// the open took -- `runs` has where each begins and its first key -- and of
/// a key at or above the run's first: written by a writer from before deletes
/// raised the greatest key, which opened the run above every key a put had
/// written, so the delete masks nothing older than the run, and replayed
/// above the run's piece it would mask the run. Dropped; a store written
/// since holds none.
#[cold]
pub(super) fn stale_delete(runs: &[(u64, Vec<u8>)], seq: u64, key: &[u8]) -> bool {
    runs.iter()
        .any(|(start, first)| seq < *start && key >= first.as_slice())
}

impl Keeper for Noting<'_> {
    fn spill(&mut self) -> &mut Vec<u8> {
        self.notes.piece()
    }

    fn gathered(&mut self) -> &mut Vec<u8> {
        self.notes
            .spill
            .last_mut()
            .expect("the piece last asked for")
    }

    #[inline(always)]
    fn record(&mut self, kind: u8, seq: u64, r: RecordAt, buf: &[u8]) {
        let del = kind == WAL_DEL;
        let src: &[u8] = match r.frame {
            Lies::InSpill(_) => self.notes.spill.last().expect("the piece it is in"),
            _ => buf,
        };
        let key = &src[r.key..r.value];
        let (hash, near) = (self.seed.table_hash(key), near(key));
        if del && !self.runs.is_empty() && stale_delete(self.runs, seq, key) {
            self.notes.sums.stale += 1;
            return;
        }
        let at = match r.frame {
            Lies::InFile(at) => at as u32,
            Lies::InSpill(at) => self.notes.spilled(at),
            Lies::Parted(body) => {
                // The body behind its header: its length, and a checksum's
                // word of zero.
                let (spill, body) = (self.notes.piece(), &buf[body..r.end]);
                if let Err(e) = spill.try_reserve(FRAME_HEADER + body.len()) {
                    self.refused.get_or_insert(e.into());
                    return;
                }
                let at = spill.len();
                spill.extend_from_slice(&(body.len() as u64).to_le_bytes());
                spill.extend_from_slice(body);
                self.notes.spilled(at)
            }
        };
        let slot = self.notes.sums.len % FOUND_BLOCK;
        if slot.is_multiple_of(GROUP) && !self.begin(slot) {
            return;
        }
        let b = self.notes.blocks.last_mut().expect("the block made above");
        let head = &mut b.heads[bucket(hash)];
        b.notes.push(Note::of(at, del, hash, *head));
        *head = slot as u16 + 1;
        self.keys.push(near);
        let klen = r.value - r.key;
        let sums = &mut self.notes.sums;
        sums.len += 1;
        sums.key_bytes += klen;
        sums.value_bytes += CHUNK_HDR + (r.end - r.value);
        sums.tombs += usize::from(del);
        sums.klen = (sums.klen.0.min(klen), sums.klen.1.max(klen));
        if near >= sums.most.0 && (near > sums.most.0 || self.past_most(buf, at)) {
            self.notes.sums.most = (near, at);
        }
    }

    #[inline(always)]
    fn batch(&mut self, _: &[u8], bytes: usize) {
        self.longest = self.longest.max(bytes);
        let now = &self.notes.sums;
        let applied = (now.len, now.stale) != (self.whole.0.len, self.whole.0.stale);
        self.commits += u32::from(applied);
        self.covered += u32::from(!applied);
        let spill = &self.notes.spill;
        self.whole = (*now, spill.len(), spill.last().map_or(0, Vec::len));
    }

    #[cold]
    fn lost(&mut self, buf: &[u8]) {
        let n = &mut self.notes;
        // The newest first, each the head its bucket has, so that what the
        // bucket had before it is the head again.
        while n.sums.len > self.whole.0.len {
            n.sums.len -= 1;
            let b = n.blocks.last_mut().expect("a block of every record");
            let note = b.notes.pop().expect("a note of every record");
            if self.keys.pop().is_none() {
                b.words.pop();
            }
            let (src, at) = match note.at() & SPILLED {
                0 => (buf, note.at() as usize),
                _ => in_spill(&n.spill, note.at()),
            };
            let key = key_in(src, at).expect("a frame the walk has read");
            b.heads[bucket(self.seed.table_hash(key))] = note.before() as u16;
            if b.notes.is_empty() {
                n.blocks.pop();
            }
        }
        let (sums, pieces, len) = self.whole;
        n.sums = sums;
        n.spill.truncate(pieces);
        if let Some(last) = n.spill.last_mut() {
            last.truncate(len);
        }
    }
}

/// What an open's walk of a log file came to (`FoundLog::read`).
pub(super) struct Told {
    /// As `Wal::replay` answers.
    pub(super) next: u64,
    pub(super) end: u64,
    pub(super) ended: bool,
    /// The greatest sequence a page header of the file names.
    pub(super) named: u64,
    /// The commits applied, those the slot covers, and the deletes passed over
    /// (`stale_delete`).
    pub(super) commits: u32,
    pub(super) covered: u32,
    pub(super) stale: u64,
    /// The greatest key of a record applied; empty for none.
    pub(super) most: Vec<u8>,
}

/// The records of a log file, or of a stretch of one, among the table's.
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
        self.notes.src(self.log.bytes(), at)
    }

    #[inline]
    fn rec_of(&self, n: Note) -> Rec<'_> {
        let (src, at) = self.src(n.at());
        record(src, at).expect("a frame the walk noted reads as it did")
    }

    #[inline]
    fn key_of(&self, n: Note) -> &[u8] {
        let (src, at) = self.src(n.at());
        key_in(src, at).expect("a frame the walk noted reads as it did")
    }

    /// A hint to fetch the frame of a record, `bytes` of it.
    #[inline]
    fn prefetch(&self, n: Note, bytes: usize) {
        let (src, at) = self.src(n.at());
        prefetch_lines(src[at..].as_ptr(), bytes.min(src.len() - at));
    }

    /// The note of the part's record `j`.
    #[inline]
    fn note(&self, j: usize) -> Note {
        self.notes.blocks[j >> BLOCK_SHIFT].notes[j & (FOUND_BLOCK - 1)]
    }

    /// The newest record of `key` on block `b`'s chain from `i` on, a number
    /// as `Block::heads` has it.
    #[inline]
    fn along(&self, b: usize, mut i: usize, hash: u64, key: &[u8]) -> Option<usize> {
        let x = &self.notes.blocks[b];
        while i != 0 {
            let n = x.notes[i - 1];
            if n.may_be(hash) && flatindex::key_eq(self.key_of(n), key) {
                return Some((b << BLOCK_SHIFT) + i - 1);
            }
            i = n.before();
        }
        None
    }

    /// Offers `least` the records whose keys it may want, by their words, and
    /// answers how many those were. A group may hold many more of them than
    /// `least` wants, where it holds few keys yet or the log's come in
    /// falling order: they are offered some at a time, the least first, until
    /// the rest are past what it wants by then.
    fn offer_to<'k>(&'k self, least: &mut Least<'k>) -> usize {
        let mut offered = 0;
        // Each a word, and below it the number in the group of the record
        // whose it is.
        let mut hits: Vec<u64> = Vec::new();
        let word = |hit: u64| (hit >> u32::BITS) as u32;
        let number = |hit: u64| hit as u32 as usize;
        let groups = self.notes.blocks.iter().flat_map(|b| {
            let words = b.words.chunks(GROUP);
            b.groups.iter().zip(words).zip(b.notes.chunks(GROUP))
        });
        for (((g, words), notes), first) in groups.zip((self.first..).step_by(GROUP)) {
            let [from, most] = least.near;
            if g.ends.1 < from || g.ends.0 > most {
                continue;
            }
            within(words, g.word(from), g.word(most), |j| {
                hits.push(u64::from(words[j]) << u32::BITS | j as u64);
            });
            let mut some = 2 * least.want;
            while !hits.is_empty() {
                some = some.min(hits.len());
                if some < hits.len() {
                    hits.select_nth_unstable(some);
                }
                // Their frames lie anywhere in the log: all asked for before
                // the first is read.
                for &hit in &hits[..some] {
                    self.prefetch(notes[number(hit)], KEY_AHEAD);
                }
                for j in hits.drain(..some).map(number) {
                    least.offer(self.key_of(notes[j]), (first + j) as u32);
                }
                offered += some;
                if !hits.is_empty() {
                    least.cut();
                    let most = g.word(least.near[1]);
                    hits.retain(|&hit| word(hit) <= most);
                }
                some *= 2;
            }
        }
        offered
    }

    /// The newest record of `key` in the part's first `upto` blocks.
    #[inline]
    fn newest(&self, upto: usize, hash: u64, key: &[u8]) -> Option<usize> {
        (0..upto).rev().find_map(|b| {
            let head = self.notes.blocks[b].heads[bucket(hash)];
            self.along(b, usize::from(head), hash, key)
        })
    }
}

#[cfg(test)]
thread_local! {
    /// The stretches of log files `FoundLog::read` walked a second time on
    /// this thread, which a test holds to those it made so.
    pub(super) static AGAIN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The commits an open read of the log and no sync is known to have covered,
/// in a store whose open asked the device nothing (`Options::open_in_doubt`):
/// all the log holds from the greatest sequence on that a page of it names as
/// durable, or all of it where that is no more than the slot taken covers.
///
/// A page of theirs may be one the device refused, which the cache holds
/// clean: a sync of the file answers `Ok` over it, and it reads as the device
/// had it before once the cache gives it up. So the walk read them from pages
/// of the process's own, and what it read stays here until a segment holds it,
/// or until the first sync that has to answer for it has held the device to it
/// (`Db::sync_wal`; under `SyncPolicy::Always` the open's own,
/// `Wal::sync_replayed`): the file synced, its pages given back to the kernel and
/// read again, and the file made anew where they are something else. Until
/// then a file of them is what a rotation that left it loose is
/// (`Db::loose_wals`), and what this life commits goes to a file behind it
/// whose header says so: a page written again where the first write of it
/// failed may read as zeroes after a sync that answered `Ok`
/// (`vault::from_device`), so none of theirs is.
pub(super) struct Doubted {
    /// By file, oldest first.
    pub(super) files: Vec<DoubtedFile>,
}

/// What an open read of one log file and no sync is known to have covered
/// (`Doubted`).
pub(super) struct DoubtedFile {
    pub(super) path: PathBuf,
    /// How many commits it is, and the sequence they end below.
    commits: u32,
    pub(super) end: u64,
    /// Where it lies in the file, in pieces that adjoin, each on pages of the
    /// process's own under the mapping beside it: from the start of the page the
    /// first batch begins in to the end of the last.
    read: Vec<(std::sync::Arc<LogMap>, std::ops::Range<usize>)>,
    /// Every mapping of the file that stands, each of which lets the file's
    /// pages go for the kernel to give them back.
    maps: Vec<std::sync::Arc<LogMap>>,
}

impl Doubted {
    /// How many commits they are.
    pub(super) fn commits(&self) -> u32 {
        self.files
            .iter()
            .fold(0, |n, f| n.saturating_add(f.commits))
    }

    /// Those of the file at `path`.
    pub(super) fn of(&self, path: &Path) -> Option<&DoubtedFile> {
        self.files.iter().find(|f| f.path == path)
    }

    /// The files let go that hold nothing past the sequence `covered`, which
    /// segments on the device hold all below; whether any is left.
    pub(super) fn trim(&mut self, covered: u64) -> bool {
        self.files.retain(|f| f.end > covered);
        !self.files.is_empty()
    }
}

impl DoubtedFile {
    /// A test's: where what was read of the file begins and ends in it.
    #[cfg(test)]
    pub(super) fn reach(&self) -> (usize, usize) {
        let ends = self.read.first().zip(self.read.last());
        ends.map_or((0, 0), |((_, a), (_, b))| (a.start, b.end))
    }

    /// The file, `f`, open for reading and writing, synced, and the device held
    /// to what the walk read of it: whether the file had to be made anew for it
    /// (`vault::held_to`).
    pub(super) fn synced(&self, f: &vault::File) -> Result<bool> {
        let from = self.read.first().map_or(0, |(_, at)| at.start as u64);
        let want: Vec<&[u8]> = self
            .read
            .iter()
            .map(|(log, at)| &log.bytes()[at.clone()])
            .collect();
        vault::held_to(f, &self.path, from, &want, |at| {
            self.maps.iter().for_each(|m| m.let_go(at));
        })
    }
}

/// How much of a log a walk that reads pages of the process's own makes so
/// ahead of itself: little enough that what was copied is still in the
/// processor's cache when the walk comes to it.
const OWN_PIECE: usize = match cfg!(feature = "testing") {
    true => 2 * WAL_PAGE as usize,
    false => 256 << 10,
};

/// `Wal::replay_frames` of the log file `log`, the one at `path`, whose bytes `f`
/// has as far as it may be read, with every batch from the sequence `f.until` on read from pages
/// made the process's own before the walk comes to them (`LogMap::owning`), and
/// those before it from the file's. Answers beside what the walk came to
/// where it stood when it had come to the first of its own, if it did, and
/// how many batches were behind it then.
fn replay_own(
    path: &Path,
    log: &LogMap,
    f: &LogFrames<'_>,
    mut at: Stand,
    stop: usize,
    kept: &mut Noting<'_>,
    mut fill: impl FnMut(u64, u64) -> Result<u64>,
) -> Result<(Reached, Option<(Stand, u32)>)> {
    let buf = f.laid.buf;
    let to = Wal::replay_frames(f, at, stop, kept, &mut fill)?;
    // It lies inside a batch, which no word of a log's does: that one has been
    // read from the file's pages.
    if f.until.is_some_and(|u| to.next > u.max(at.next)) {
        return Err(err("the log names a sequence inside a batch as synced"));
    }
    if !to.until {
        return Ok((to, None));
    }
    at = Stand {
        end: to.end,
        next: to.next,
    };
    let first = (at, kept.commits);
    let f = f.before(None);
    let mut pages = log.owning(path, at.end)?;
    let mut own = at.end;
    loop {
        // A walk that ran out in the middle of a batch goes through it again
        // from its start: with twice as much of it, or a long one would be
        // gone through once for each piece.
        let more = OWN_PIECE.max(own - at.end);
        own = (own + more).next_multiple_of(OWN_PIECE).min(buf.len());
        pages.upto(own)?;
        // Stopped at a batch that ends short of what there is, so that it is
        // seldom in the middle of one.
        let here = match own < buf.len() {
            true => stop.min(own.saturating_sub(2 * kept.longest)),
            false => stop,
        };
        let to = Wal::replay_frames(&f.over(&buf[..own]), at, here, kept, &mut fill)?;
        let done = match to.stopped {
            Some(p) => p >= stop,
            None => !to.short || own == buf.len(),
        };
        if done {
            return Ok((to, Some(first)));
        }
        at = Stand {
            end: to.end,
            next: to.next,
        };
    }
}

/// The pages the file `f` is cut at, its first among them: one stretch for
/// each thread that is to walk it, all of one length.
fn cuts(f: &LogFrames<'_>) -> Vec<usize> {
    let pages = f.pages();
    let mut n = (pages / WALK_ALONE_PAGES).clamp(1, 8);
    if n > 1 && !cfg!(feature = "testing") {
        n = n.min(open_cpus());
    }
    (0..n).map(|j| pages * j / n).collect()
}

/// What the first to want a found log's order leaves behind it.
struct Links {
    /// For each record the one of the same key before it, `NO_RECORD` for
    /// none: what the chains walked after it follow.
    before: Vec<u32>,
    /// Each key's newest record, in key order.
    order: Vec<u32>,
}

/// What a walk read of a log file on the file's own pages, which the kernel
/// gives up and reads again: whole batches, from where to where, of the file
/// `id` as a walk from the sequence `from` on reads it.
struct Stretch {
    log: std::sync::Arc<LogMap>,
    id: u64,
    from: u64,
    first: bool,
    at: Stand,
    to: Stand,
}

impl Stretch {
    /// Whether the pages hold the same batches still, by their checksums.
    fn stands(&self) -> Result<bool> {
        let &Stretch {
            id,
            from,
            first,
            at,
            to,
            ..
        } = self;
        let buf = self.log.bytes();
        let Some(f) = LogFrames::of(buf, wal_in_pages(id, buf)?, id, from, from, first)? else {
            return Ok(false);
        };
        let f = f.over(&buf[..to.end]);
        // A gap that stood then stands now.
        let known = |_, upto| Ok(upto);
        let r = Wal::replay_frames(&f, at, usize::MAX, &mut Passing(Vec::new()), known)?;
        Ok((r.end, r.next) == (to.end, to.next))
    }
}

/// A keeper that keeps nothing: a walk for its checksums' sake.
struct Passing(Vec<u8>);

impl Keeper for Passing {
    fn spill(&mut self) -> &mut Vec<u8> {
        self.0.clear();
        &mut self.0
    }

    fn gathered(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }

    fn record(&mut self, _: u8, _: u64, _: RecordAt, _: &[u8]) {}

    fn batch(&mut self, _: &[u8], _: usize) {}

    fn lost(&mut self, _: &[u8]) {}
}

/// The records of the log files an open found, as a table.
///
/// They are read where the walk read them for as long as it stands: on pages
/// the device has, as the open took them from it (`Db::from_device`) or as the
/// log says that a sync covered them, and the rest from pages made the
/// process's own (`Doubted`). The first are the file's, and read as the device
/// has them whenever the kernel has given them up: the seal that takes the
/// records holds them to the log's checksums again (`FoundLog::on_device`).
pub(super) struct FoundLog {
    /// The stretches of the files that held one, oldest first.
    parts: Vec<Part>,
    /// What the walk read of them in doubt, on pages of the process's own.
    doubted: Vec<DoubtedFile>,
    /// And what it read of them on the files' own pages.
    stretches: Vec<Stretch>,
    /// The files whose pages the open could not take from the device and
    /// wrote again where they lay (`vault::Taken::Written`), which is every
    /// one off Linux.
    written: Vec<vault::File>,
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
            doubted: Vec::new(),
            stretches: Vec::new(),
            written: Vec::new(),
            len: 0,
            seed,
            links: std::sync::OnceLock::new(),
            gone_through: AtomicUsize::new(0),
        }
    }

    /// The files the open wrote again synced: what the records are read from
    /// is the device's then. And the files' own pages held to their checksums
    /// once more, which the device may have answered otherwise since the walk of
    /// them: the log is all that can tell, and goes with the slot that covers it.
    /// Asked by the seal that takes the records, once it has read them all and
    /// before anyone reads what it made of them.
    pub(super) fn on_device(&self) -> Result<()> {
        self.written.iter().try_for_each(|f| f.sync_data())?;
        for w in &self.stretches {
            if !w.stands().unwrap_or(false) {
                return Err(err(&format!(
                    "wal-{:08} reads otherwise than as the open found it: the file is damaged",
                    w.id
                )));
            }
        }
        Ok(())
    }

    /// What was read of the files in doubt, taken; none where nothing was.
    pub(super) fn doubted(&mut self) -> Option<Doubted> {
        let files = std::mem::take(&mut self.doubted);
        (!files.is_empty()).then_some(Doubted { files })
    }

    /// The log file `log` of id `id`, the one at `path`, which goes on where
    /// the last one read ends, walked from the sequence `from` on as
    /// `Wal::replay` walks one in the clear, and each record it applies noted
    /// in place of being laid anywhere: `first` and `fill` are that walk's,
    /// and `runs` are the runs the open took (`stale_delete`).
    ///
    /// A file long enough is cut in stretches, a thread to each, and each
    /// thread begins behind the first commit frame it finds in its own. That
    /// a walk from the file's start would have come by there, and with what
    /// number, no thread can know, so each says where it began, and a
    /// stretch's notes are taken only where the walk of what comes before
    /// arrives at that place with that number. From anywhere else the stretch
    /// is walked again here, as it is where a thread met anything but whole
    /// batches: what the file holds, and what is wrong with it, is what one
    /// walk of it from its start says.
    ///
    /// The batches from the sequence `doubt` on, where there is one, are read
    /// from pages of the process's own (`replay_own`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read(
        &mut self,
        path: &Path,
        log: LogMap,
        id: u64,
        from: u64,
        doubt: Option<u64>,
        first: bool,
        runs: &[(u64, Vec<u8>)],
        mut fill: impl FnMut(u64, u64) -> Result<u64>,
    ) -> Result<Told> {
        debug_assert!(
            self.links.get().is_none(),
            "a found table grown after an order was taken of it"
        );
        let log = std::sync::Arc::new(log);
        let buf = log.bytes();
        if !cfg!(target_os = "linux") {
            self.written.push(vault::open(path)?);
        }
        let mut told = Told {
            next: from,
            end: 0,
            ended: false,
            named: 0,
            commits: 0,
            covered: 0,
            stale: 0,
            most: Vec::new(),
        };
        let f = match wal_head_lost(buf) {
            true => None,
            false => LogFrames::of(buf, wal_in_pages(id, buf)?, id, from, from, first)?,
        };
        let Some(f) = f else {
            told.named = Wal::named_in(buf, id);
            return Ok(told);
        };
        let f = f.before(doubt);
        let seed = self.seed;
        let cuts = cuts(&f);
        let threads = cuts.len();
        let stop = |j: usize| match cuts.get(j + 1) {
            Some(page) => page * WAL_PAGE as usize,
            None => usize::MAX,
        };
        // How far a thread may read: the first to the file's end, for it
        // begins where the log does, and every other to the end of the
        // stretch behind its own. A value's bytes can be made to say that
        // what follows them is one record, and eight threads that each
        // copied the rest of the file would hold it as many times over. A
        // batch that does end further on is walked here.
        let reach = |j: usize| match cuts.get(j + 2) {
            Some(page) if j > 0 => page * WAL_PAGE as usize,
            _ => usize::MAX,
        };
        // What a thread makes of stretch `j`: where it began, what it came
        // to and what it noted, where it met nothing but whole batches; and
        // the greatest sequence a header of its pages names, read behind the
        // walk, which has been over every page the log's frames reach
        // (`Wal::replay`). By a mapping of its own, which its notes keep:
        // what the kernel reads ahead of a walk it keeps with the open file,
        // and one file's for all would follow no thread's.
        let walk = |j: usize| {
            // Refused one, a walk that makes pages the process's own has none it
            // may read by (`LogOwning::upto`).
            let own = match j {
                0 => None,
                _ => match LogMap::open(path) {
                    Err(e) if doubt.is_some() => return Err(e),
                    own => own.ok().flatten(),
                },
            };
            let own = own.map_or_else(|| log.clone(), std::sync::Arc::new);
            let buf = own.bytes();
            let far = reach(j).min(buf.len());
            let f = f.over(&buf[..far]);
            let began = match j {
                0 => Some(f.begin()),
                _ => f.behind(cuts[j] * WAL_PAGE as usize, stop(j)),
            };
            let walked = began.and_then(|at| {
                let mut kept = Noting::new(seed, runs);
                let to = replay_own(path, &own, &f, at, stop(j), &mut kept, |n, _| Ok(n)).ok()?;
                // A walk that stops at no commit frame came to the log's
                // end, if all of the file was there for it to read.
                let whole = to.0.stopped.is_some() || far == buf.len();
                (whole && !to.0.ended).then(|| (at, to, kept.done()))
            });
            let pages = match j {
                0 => 1..cuts[1],
                _ => cuts[j]..cuts.get(j + 1).copied().unwrap_or(usize::MAX),
            };
            let named = wal_pages_named(buf, id, pages.start as u64..pages.end as u64);
            Ok((walked, named, own))
        };
        let walks = if threads > 1 {
            let jobs: Vec<_> = (0..threads).map(std::sync::Mutex::new).collect();
            in_order(threads, &jobs, walk)
        } else {
            vec![Ok((None, 0, log.clone()))]
        };
        let mut stand = f.begin();
        let mut stopped = None;
        let had = self.parts.len();
        let mut doubted = DoubtedFile {
            path: path.to_path_buf(),
            commits: 0,
            end: from,
            read: Vec::new(),
            maps: Vec::new(),
        };
        for (j, walked) in walks.into_iter().enumerate() {
            let (walked, named, own) = walked?;
            told.named = told.named.max(named);
            // The log ended in a stretch before, or the batch that ended the
            // one before reaches over all of this one.
            if j > 0 && stopped.is_none_or(|at| at >= stop(j)) {
                continue;
            }
            let (to, kept, own) = match walked {
                Some((at, to, kept)) if at == stand => (to, kept, own),
                _ => {
                    #[cfg(test)]
                    AGAIN.with(|n| n.set(n.get() + usize::from(threads > 1)));
                    let mut kept = Noting::new(seed, runs);
                    let to = replay_own(path, &log, &f, stand, stop(j), &mut kept, &mut fill)?;
                    (to, kept.done(), log.clone())
                }
            };
            if let Some(e) = kept.refused {
                return Err(e);
            }
            let (to, doubt) = to;
            let to_there = Stand {
                end: to.end,
                next: to.next,
            };
            let files = doubt.map_or(to_there, |(at, _)| at);
            if files.end > stand.end {
                self.stretches.push(Stretch {
                    log: own.clone(),
                    id,
                    from,
                    first,
                    at: stand,
                    to: files,
                });
            }
            if let Some((at, before)) = doubt.filter(|(at, _)| at.end < to.end) {
                let from = match doubted.read.last() {
                    None => at.end - at.end % WAL_PAGE as usize,
                    Some((_, before)) => {
                        debug_assert_eq!(before.end, at.end, "the pieces adjoin");
                        at.end
                    }
                };
                doubted.read.push((own.clone(), from..to.end));
                doubted.commits += kept.commits - before;
            }
            stopped = to.stopped;
            stand = Stand {
                end: to.end,
                next: to.next,
            };
            told.ended = to.ended;
            told.commits = told.commits.saturating_add(kept.commits);
            told.covered = told.covered.saturating_add(kept.covered);
            self.take(own, kept.notes, &mut told);
        }
        // Nothing the slot does not cover, and it is in doubt of nothing.
        if stand.next > from && !doubted.read.is_empty() {
            doubted.end = stand.next;
            let read = doubted.read.iter().map(|(log, _)| log);
            for log in self.parts[had..].iter().map(|p| &p.log).chain(read) {
                if !doubted.maps.iter().any(|m| std::sync::Arc::ptr_eq(m, log)) {
                    doubted.maps.push(log.clone());
                }
            }
            self.doubted.push(doubted);
        }
        told.next = stand.next;
        told.end = stand.end as u64;
        told.named = told.named.max(match threads {
            1 => Wal::named_in(buf, id),
            _ => wal_page_durable(&buf[WAL_MAGIC.len()..], id, 0).unwrap_or(0),
        });
        Ok(told)
    }

    /// The notes of the records after the last ones taken, which `log` holds,
    /// and what they say of the file's in `told`.
    fn take(&mut self, log: std::sync::Arc<LogMap>, notes: Notes, told: &mut Told) {
        told.stale += notes.sums.stale;
        if notes.sums.len == 0 {
            return;
        }
        let (src, at) = notes.src(log.bytes(), notes.sums.most.1);
        let most = key_in(src, at).expect("a frame the walk noted reads as it did");
        if most > told.most.as_slice() {
            told.most = most.to_vec();
        }
        let first = self.len;
        self.len += notes.sums.len;
        log.read_by_key();
        self.parts.push(Part { first, log, notes });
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
        self.sum(|n| n.sums.key_bytes)
    }

    /// The bytes of every record's value with a chunk's header, a delete's
    /// the header alone.
    pub(super) fn value_bytes(&self) -> usize {
        self.sum(|n| n.sums.value_bytes)
    }

    pub(super) fn tombs(&self) -> usize {
        self.sum(|n| n.sums.tombs)
    }

    /// What the records come to as the live table counts what it is written
    /// (`Db::mem_bytes`): every key and value, and sixteen bytes a delete.
    pub(super) fn written(&self) -> usize {
        self.bytes() - CHUNK_HDR * self.len + 16 * self.tombs()
    }

    /// What the records come to, as `Options::found_log_bytes` asks.
    pub(super) fn bytes(&self) -> usize {
        self.key_bytes() + self.value_bytes()
    }

    /// The bytes the notes take beside the log, what the first order leaves
    /// (`Links`) counted from the start, and those of the log's pages that were
    /// made the process's own (`Doubted`), which are memory as the notes are for
    /// as long as the table is read from them.
    pub(super) fn note_bytes(&self) -> usize {
        let spilled = |n: &Notes| n.spill.iter().map(Vec::capacity).sum::<usize>();
        let notes = self.sum(|n| n.blocks.len() * Block::BYTES + spilled(n));
        notes + 8 * self.len + self.own_bytes()
    }

    /// Those of the pages made the process's own alone.
    pub(super) fn own_bytes(&self) -> usize {
        self.maps().iter().map(|m| m.own_bytes()).sum()
    }

    /// The mappings the table reads the files through, each once.
    fn maps(&self) -> Vec<&LogMap> {
        let of = |p: &Part| std::sync::Arc::as_ptr(&p.log);
        let mut parts: Vec<&Part> = self.parts.iter().collect();
        parts.sort_unstable_by_key(|p| of(p));
        parts.dedup_by_key(|p| of(p));
        parts.into_iter().map(|p| &*p.log).collect()
    }

    /// How many mappings the table reads the files through.
    #[cfg(test)]
    pub(super) fn mappings(&self) -> usize {
        self.maps().len()
    }

    /// The stretches of files the records were noted in, and the records
    /// whose frames the notes hold a copy of.
    #[cfg(test)]
    pub(super) fn made_of(&self) -> (usize, usize) {
        let blocks = self.parts.iter().flat_map(|p| &p.notes.blocks);
        let notes = blocks.flat_map(|b| &b.notes);
        let copied = notes.filter(|n| n.at() & SPILLED != 0).count();
        (self.parts.len(), copied)
    }

    /// The part that holds record `i`, by its place, and the record's number
    /// in it.
    #[inline]
    fn place(&self, i: usize) -> (usize, usize) {
        let p = self.parts.partition_point(|p| p.first <= i) - 1;
        (p, i - self.parts[p].first)
    }

    /// Record `i`, in the order the log holds them.
    #[inline]
    pub(super) fn rec(&self, i: usize) -> Rec<'_> {
        let (p, j) = self.place(i);
        let p = &self.parts[p];
        p.rec_of(p.note(j))
    }

    /// The key of record `i`.
    #[inline]
    pub(super) fn key(&self, i: usize) -> &[u8] {
        let (p, j) = self.place(i);
        let p = &self.parts[p];
        p.key_of(p.note(j))
    }

    /// Record `i`'s key, and its value, for `MemTable::key_at` and
    /// `MemTable::value_at`.
    #[inline(never)]
    pub(super) fn key_apart(&self, i: usize) -> &[u8] {
        self.key(i)
    }

    #[inline(never)]
    pub(super) fn value_apart(&self, i: usize) -> &[u8] {
        self.rec(i).value
    }

    /// Record `i` as an entry: its own number for its key's place and for
    /// its chain's head, and one chunk, itself.
    ///
    /// This and the others a table's own functions answer by are out of line,
    /// and answer what those do with nothing left to do after: a table that is
    /// no found log's then pays a test on a path every read takes, and no
    /// register kept for the call it does not make.
    #[inline(never)]
    pub(super) fn entry(&self, i: usize) -> Entry<'_> {
        Entry {
            head: i as u64,
            key_off: i as u32 | KEYS_BIAS,
            klen: self.key(i).len() as u16,
            count: 1,
            _table: std::marker::PhantomData,
        }
    }

    /// What `MemTable::chunk_len` answers for record `i`: its value's
    /// length, or a tombstone's for a delete, which reads the notes alone.
    #[inline(never)]
    pub(super) fn chunk_len(&self, i: usize) -> u32 {
        let (p, j) = self.place(i);
        let p = &self.parts[p];
        let n = p.note(j);
        if n.del() {
            return TOMB_LEN;
        }
        p.rec_of(n).value.len() as u32
    }

    /// What `MemTable::chunk_prev` answers for record `i`: the record of its
    /// key before it.
    #[inline(never)]
    pub(super) fn chunk_prev(&self, i: u64) -> u64 {
        self.before(i as usize).map_or(NO_CHUNK, |i| i as u64)
    }

    /// The newest record of `key` as an entry (`MemTable::get_with`), and its
    /// number (`MemTable::slot_of`).
    #[inline(never)]
    pub(super) fn get(&self, hash: u64, key: &[u8]) -> Option<Entry<'_>> {
        self.find(hash, key).map(|i| self.entry(i))
    }

    #[inline(never)]
    pub(super) fn slot_of(&self, key: &[u8]) -> Option<usize> {
        self.find(self.seed.table_hash(key), key)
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
        let n = p.note(j);
        let key = p.key_of(n);
        let hash = self.seed.table_hash(key);
        let b = j >> BLOCK_SHIFT;
        p.along(b, n.before(), hash, key)
            .or_else(|| p.newest(b, hash, key))
            .map(|j| p.first + j)
            .or_else(|| self.newest(at, hash, key))
    }

    /// A hint to fetch record `i`'s frame, `bytes` of it: its place is read,
    /// and nothing of the log.
    pub(super) fn prefetch(&self, i: usize, bytes: usize) {
        let (p, j) = self.place(i);
        let p = &self.parts[p];
        p.prefetch(p.note(j), bytes);
    }

    /// Whether two keys whose first sixteen bytes agree, a shorter one's
    /// filled with zeros, are one key: where every key has one length and
    /// no more bytes than those.
    fn prefix_is_key(&self) -> bool {
        let (lo, hi) = self.parts.iter().fold((usize::MAX, 0), |(lo, hi), p| {
            let klen = p.notes.sums.klen;
            (lo.min(klen.0), hi.max(klen.1))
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
            for (n, i) in p.notes.blocks.iter().flat_map(|b| &b.notes).zip(p.first..) {
                let (a, b) = key_prefix(p.key_of(*n));
                recs.push((a, b, i as u32));
            }
        }
        let mut scratch = blocks::BigVec::new(blocks::Site::SortScratch, mapped);
        // Stable, so records of one key stay in the log's order.
        radix_by_prefix(&mut recs, &mut scratch);
        drop(scratch);
        let whole = self.prefix_is_key();
        let key = |r: &(u64, u64, u32)| self.key(r.2 as usize);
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
    /// pass over the records' words and a look at the keys whose word says
    /// that they may be among them.
    pub(super) fn window<'k>(
        &'k self,
        from: &'k [u8],
        want: usize,
    ) -> (Vec<u32>, Option<&'k [u8]>) {
        if let Some(l) = self.links.get() {
            // A key out of the order is a frame anywhere in the log, where
            // the pass below meets each beside the last.
            self.went_through(WINDOWS * want);
            let key = |&i: &u32| self.key(i as usize);
            let at = l.order.partition_point(|i| key(i) < from);
            let end = l.order.len().min(at + want);
            let more = end < l.order.len();
            let got = &l.order[at..end];
            return (got.to_vec(), got.last().filter(|_| more).map(key));
        }
        let mut least = Least::new(from, want);
        let offered: usize = self.parts.iter().map(|p| p.offer_to(&mut least)).sum();
        self.went_through(self.len / WORDS_A_LOOK + offered);
        least.taken()
    }

    /// `n` entries more that a scan went through for its window.
    pub(super) fn went_through(&self, n: usize) {
        self.gone_through.fetch_add(n, AtomicOrdering::Relaxed);
    }

    /// What the windows have gone through so far.
    #[cfg(test)]
    pub(super) fn looked(&self) -> usize {
        self.gone_through.load(AtomicOrdering::Relaxed)
    }
}

/// The least keys at or past a start among those of a table's entries that
/// it is offered, in any order, each by the last of its entries.
pub(super) struct Least<'k> {
    from: &'k [u8],
    want: usize,
    /// The greatest key still wanted, once `want` are held; past it the
    /// table may hold more.
    most: Option<&'k [u8]>,
    /// `from` and `most` as `near` has them, which answer for nearly every
    /// key.
    near: [u128; 2],
    /// The keys, each behind what `near` has of it, and their entries.
    held: Vec<(u128, &'k [u8], u32)>,
}

impl<'k> Least<'k> {
    pub(super) fn new(from: &'k [u8], want: usize) -> Least<'k> {
        Least {
            from,
            want,
            most: None,
            near: [near(from), u128::MAX],
            held: Vec::with_capacity(2 * want),
        }
    }

    #[inline]
    pub(super) fn offer(&mut self, key: &'k [u8], i: u32) {
        let at = near(key);
        if at >= self.near[0] && at <= self.near[1] {
            self.hold(at, key, i);
        }
    }

    #[inline(never)]
    fn hold(&mut self, at: u128, key: &'k [u8], i: u32) {
        let [from, most] = self.near;
        if (at == from && key < self.from) || (at == most && self.most.is_some_and(|m| key > m)) {
            return;
        }
        self.held.push((at, key, i));
        if self.held.len() == 2 * self.want {
            self.cut();
        }
    }

    /// The keys held put in order, one entry each, and those past the
    /// `want`-th let go.
    fn cut(&mut self) {
        self.held.sort_unstable_by(|a, b| {
            let keys = a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1));
            keys.then(b.2.cmp(&a.2))
        });
        self.held.dedup_by(|b, a| (a.0, a.1) == (b.0, b.1));
        if self.held.len() >= self.want {
            self.held.truncate(self.want);
            let last = self.held.last().expect("what is wanted is held");
            (self.near[1], self.most) = (last.0, Some(last.1));
        }
    }

    /// The entries of the keys wanted, in key order, and the last key where
    /// there may be more past it.
    pub(super) fn taken(mut self) -> (Vec<u32>, Option<&'k [u8]>) {
        self.cut();
        (self.held.iter().map(|h| h.2).collect(), self.most)
    }
}
