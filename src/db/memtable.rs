//! The memtable: its arenas, its index, and the stripes that let handles write
//! to one table together.

use super::*;

/// One commit's write-log length, entry count and watermark, which a
/// reader on another thread takes as one: see `MemTable::committed_at`.
pub(super) struct CommitMark {
    pub(super) log: crate::sync::AtomicUsize,
    pub(super) len: crate::sync::AtomicUsize,
    pub(super) wm: crate::sync::AtomicU64,
}

/// The last commit's mark and the one before it, written in turn, and the
/// count of the commits, which names the one written last. Of its own, for
/// the model that holds its order (`loom_models`).
pub(super) struct CommitMarks {
    marks: [CommitMark; 2],
    count: crate::sync::AtomicU64,
}

impl CommitMarks {
    pub(super) fn new() -> CommitMarks {
        let none = || CommitMark {
            log: crate::sync::AtomicUsize::new(0),
            len: crate::sync::AtomicUsize::new(0),
            wm: crate::sync::AtomicU64::new(0),
        };
        CommitMarks {
            marks: [none(), none()],
            count: crate::sync::AtomicU64::new(0),
        }
    }

    /// The commits marked so far.
    #[inline(always)]
    pub(super) fn count(&self) -> u64 {
        self.count.load(AtomicOrdering::Relaxed)
    }

    /// Writer: a commit's three quantities, into the mark the last commit
    /// did not write, and only then named: whoever takes them finds in the
    /// table all that was stored before this call.
    #[inline(always)]
    pub(super) fn put(&self, log: usize, len: usize, wm: u64) {
        let n = self.count() + 1;
        let m = &self.marks[(n & 1) as usize];
        m.log.store(log, AtomicOrdering::Release);
        m.len.store(len, AtomicOrdering::Release);
        m.wm.store(wm, AtomicOrdering::Release);
        self.count.store(n, AtomicOrdering::Release);
    }

    /// The last commit's three quantities, all of one commit
    /// (`MemTable::committed_at`).
    #[inline(always)]
    pub(super) fn take(&self) -> (usize, usize, u64) {
        loop {
            let n = self.count.load(AtomicOrdering::Acquire);
            let m = &self.marks[(n & 1) as usize];
            let log = m.log.load(AtomicOrdering::Acquire);
            let len = m.len.load(AtomicOrdering::Acquire);
            let wm = m.wm.load(AtomicOrdering::Acquire);
            if self.count.load(AtomicOrdering::Relaxed) == n {
                return (log, len, wm);
            }
        }
    }
}

/// The store's pool of given-back blocks, its count of its tables'
/// bytes, as a table is made from them (`Options::block_shape`), its
/// room (`Room`), none where the store keeps none (`Options::seal_room`),
/// and what the store holds of the memory by owner.
pub(super) type TablePool = (
    Option<std::sync::Arc<blocks::BlockPool>>,
    Option<std::sync::Arc<AtomicUsize>>,
    Option<std::sync::Arc<Room>>,
    std::sync::Arc<StoreBytes>,
);

/// What the store holds of the process's memory, by owner: what a memory
/// the caller stated (`Options::memory_budget`) is charged with, as the
/// process's anonymous bytes are charged against the platform's, so that
/// whoever takes room of it is asked for what every other owner has.
#[derive(Default)]
pub(super) struct StoreBytes {
    /// The memtables' blocks, live, frozen and the seals' copies: every
    /// table's charge (`blocks::Charge`).
    pub(super) tables: std::sync::Arc<AtomicUsize>,
    /// The writer's block cache (`Reader::set_cache_bytes`), which the
    /// controller's tick gives back to the model's budget to ask whose the
    /// misfit is (`Maint::z_misfit_is_the_caches`).
    pub(super) writers: OwnLine,
    /// The bytes every caller's handle holds in built blocks
    /// (`Reader::set_cache_bytes`), which each one's budget is less the
    /// others' part of (`Reader::cache_budget`).
    pub(super) handles: OwnLine,
    /// The bytes of every block table standing, the engine's and the
    /// callers' handles' (`TableCharge`), which a caller's handle claimed
    /// past the cache's budget does not add to (`Reader::tables_refused`).
    pub(super) block_tables: std::sync::Arc<AtomicU64>,
    /// Under a cipher, the files' plaintext its cache holds, as the cache
    /// said when it last asked for its room (`StoreBytes::plaintext_room`),
    /// and never less than the least it is given, which no other owner is
    /// to take.
    pub(super) plaintext: AtomicU64,
    /// The budget a block cache has whatever else is held
    /// (`Shared::auto_cache_bytes`, or the one given), the writer's and the
    /// handles' together each: what the owners that grow leave them
    /// (`StoreBytes::lack`).
    pub(super) cache_floor: AtomicUsize,
    /// Of a memory stated, what each of the two caches may hold of its floor
    /// as the room was last read (`StoreBytes::grant`), the writer's and the
    /// handles'; no bound where none is.
    pub(super) cache_grants: [AtomicUsize; 2],
    /// What the callers' handles were granted past the caches' own budget
    /// and have not filled, together (`Reader::grant_to`), and the writer's
    /// budget as it has grown and was cut, zero where it has not: the forms
    /// that stand beside its cache are of it (`StoreBytes::unfilled`).
    pub(super) handles_unfilled: OwnLine,
    pub(super) writer_grown: OwnLine,
    /// The bytes of the canonical forms the writer replaced that wait for a
    /// pin (`Shared::retired_forms`).
    pub(super) forms_kept: std::sync::Arc<AtomicUsize>,
    /// Of `forms_kept`, what the last sweep found held by another pin than
    /// that of the operation that replaced it, which goes as the operation
    /// ends (`RetireList::held`).
    pub(super) forms_held: std::sync::Arc<AtomicUsize>,
    /// The bytes of the published forms the writer's table has replaced
    /// with copies of its own and no publish has retired yet: what a pass
    /// has made beside what stands, counted with the retired ones against
    /// the bound on both (`Reader::held_forms_past`).
    pub(super) forms_over: AtomicUsize,
    /// The bytes of the forms the builder ahead has made and the writer has
    /// not taken (`FormsMade`).
    pub(super) forms_made: AtomicUsize,
    /// The bytes of the ordered indexes in memory with no file behind them
    /// yet (`OrdHeld`), and of the ones there was no room to write.
    pub(super) ords: AtomicUsize,
    /// The handles' memos of decoded groups (`zfile::ZMemo`), the writer's
    /// and the store's own threads' among them, each at the most it may
    /// come to from its first group to its handle's drop (`grant_memo`);
    /// and what they have between them, zero where no memory is stated and
    /// a memo is what it is.
    pub(super) memos: AtomicU64,
    pub(super) memos_most: AtomicU64,
    /// The pools of given-back blocks: the tables' and the pieces'.
    pub(super) pools: [std::sync::OnceLock<std::sync::Arc<blocks::BlockPool>>; 2],
}

/// Forms made that no cache counts yet, in the store's count of them
/// (`StoreBytes::forms_made`) until a cache takes them or they are dropped,
/// whichever thread does either.
pub(super) struct FormsMade {
    pub(super) own: std::sync::Arc<StoreBytes>,
    pub(super) bytes: usize,
}

impl FormsMade {
    pub(super) fn add(&mut self, bytes: usize) {
        self.bytes += bytes;
        let all = &self.own.forms_made;
        all.fetch_add(bytes, AtomicOrdering::Relaxed);
    }

    /// `bytes` of them a cache's, which counts them from here.
    pub(super) fn taken(&mut self, bytes: usize) {
        self.bytes -= bytes;
        let all = &self.own.forms_made;
        all.fetch_sub(bytes, AtomicOrdering::Relaxed);
    }
}

impl Drop for FormsMade {
    fn drop(&mut self) {
        self.taken(self.bytes);
    }
}

/// An ordered index in memory, in the store's count of them
/// (`StoreBytes::ords`) until its file is put in its place or the last of
/// its readers has gone.
pub(super) struct OrdHeld {
    own: std::sync::Arc<StoreBytes>,
    bytes: AtomicUsize,
}

impl OrdHeld {
    pub(super) fn new(own: &std::sync::Arc<StoreBytes>, bytes: usize) -> OrdHeld {
        own.ords.fetch_add(bytes, AtomicOrdering::Relaxed);
        OrdHeld {
            own: own.clone(),
            bytes: AtomicUsize::new(bytes),
        }
    }
}

impl crate::bytes::MapHeld for OrdHeld {
    fn filed(&self) {
        let held = self.bytes.swap(0, AtomicOrdering::Relaxed);
        self.own.ords.fetch_sub(held, AtomicOrdering::Relaxed);
    }
}

impl Drop for OrdHeld {
    fn drop(&mut self) {
        crate::bytes::MapHeld::filed(self);
    }
}

/// A count on a line of its own: the writer's thread and the handles' each
/// add to theirs at every block they build or shed.
#[derive(Default)]
#[repr(align(128))]
pub(super) struct OwnLine(AtomicUsize);

impl std::ops::Deref for OwnLine {
    type Target = AtomicUsize;
    fn deref(&self) -> &AtomicUsize {
        &self.0
    }
}

/// What a memo has of a stated memory (`StoreBytes::grant_memo`), given
/// back when it drops.
pub(super) struct MemoGrant {
    own: std::sync::Arc<StoreBytes>,
    bytes: u64,
}

impl Drop for MemoGrant {
    fn drop(&mut self) {
        self.own
            .memos
            .fetch_sub(self.bytes, AtomicOrdering::Relaxed);
    }
}

impl StoreBytes {
    /// Of what the memos may still take, a half for one more, so that each
    /// handle opened finds some: `sized` says of so many bytes the memo it
    /// makes of them and what that comes to, or none where they are too few
    /// for any.
    pub(super) fn grant_memo<T>(
        self: &std::sync::Arc<Self>,
        sized: impl Fn(u64) -> Option<(T, u64)>,
    ) -> Option<(T, MemoGrant)> {
        let mut held = self.memos.load(AtomicOrdering::Relaxed);
        loop {
            let left = self.memo_lack(held);
            let (memo, bytes) = sized(left / 2)?;
            debug_assert!(bytes <= left / 2, "a memo past its grant");
            match self.memos.compare_exchange_weak(
                held,
                held + bytes,
                AtomicOrdering::Relaxed,
                AtomicOrdering::Relaxed,
            ) {
                Ok(_) => {
                    let own = self.clone();
                    return Some((memo, MemoGrant { own, bytes }));
                }
                Err(now) => held = now,
            }
        }
    }

    /// What the memos, which hold `held`, may still take.
    fn memo_lack(&self, held: u64) -> u64 {
        self.memos_most
            .load(AtomicOrdering::Relaxed)
            .saturating_sub(held)
    }

    /// `pool` counted among the store's, in its place, as the open makes it.
    pub(super) fn keeps(
        &self,
        place: usize,
        pool: Option<std::sync::Arc<blocks::BlockPool>>,
    ) -> Option<std::sync::Arc<blocks::BlockPool>> {
        if let Some(p) = &pool {
            let _ = self.pools[place].set(p.clone());
        }
        pool
    }

    /// The block cache's own budget `auto` (`Shared::auto_cache_bytes`),
    /// said as the caches' floor where none is given; and with it the
    /// memos' part of a memory stated.
    pub(super) fn floored(&self, opts: &Options, auto: usize) -> AtomicUsize {
        let floor = auto.max(opts.scan_cache_bytes);
        self.cache_floor.store(floor, AtomicOrdering::Relaxed);
        let memos = opts.memory_budget.map_or(0, zselect::stated_memos);
        self.memos_most.store(memos, AtomicOrdering::Relaxed);
        // A store that keeps no room grants nothing by its readings, and one
        // with no memory stated, or a budget given, nothing at all.
        let granted = opts.memory_budget.is_some() && opts.scan_cache_bytes == 0;
        let first = match granted {
            true if opts.seal_room => floor / 16,
            true => floor,
            false => usize::MAX,
        };
        for grant in &self.cache_grants {
            grant.store(first, AtomicOrdering::Relaxed);
        }
        AtomicUsize::new(auto)
    }

    /// What each owner holds, bytes. A form published to the handles that
    /// one of them took is in the forms' count and its cache's both, and of
    /// a memory stated a file its writer announced and reads back is in the
    /// plaintext and in what was announced: counted twice, to the safe side.
    pub(super) fn by_owner(&self) -> [(&'static str, u64); 11] {
        let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed) as u64;
        let kept = |i: usize| self.pools[i].get().map_or(0, |p| p.counts().0) as u64;
        [
            ("tables", ld(&self.tables)),
            ("writer's blocks", ld(&self.writers)),
            ("handles' blocks", ld(&self.handles)),
            (
                "block tables",
                self.block_tables.load(AtomicOrdering::Relaxed),
            ),
            ("plaintext", self.plaintext.load(AtomicOrdering::Relaxed)),
            ("tables' pool", kept(0)),
            ("pieces' pool", kept(1)),
            ("handles' memos", self.memos.load(AtomicOrdering::Relaxed)),
            (
                "forms pins keep",
                ld(&self.forms_kept) + ld(&self.forms_over),
            ),
            ("forms being made", ld(&self.forms_made)),
            ("indexes owed", ld(&self.ords)),
        ]
    }

    /// Every owner's bytes together.
    pub(super) fn total(&self) -> u64 {
        self.by_owner().iter().map(|(_, n)| n).sum()
    }

    /// What the canonical forms beside the writer's cache take of its
    /// budget: the ones pins hold, up to the quarter of `own` that
    /// `Reader::held_forms_past` holds those to, or of what a stated memory
    /// has granted of it, and the ones being made. Not the ones that wait
    /// for a sweep: a form the cache has shed is one of them until it comes,
    /// and counted, each shed would ask for another.
    #[inline]
    pub(super) fn forms_beside(&self, own: usize) -> usize {
        self.held_beside(own) + self.forms_made.load(AtomicOrdering::Relaxed)
    }

    /// Of `forms_beside`, the ones pins hold.
    #[inline]
    pub(super) fn held_beside(&self, own: usize) -> usize {
        match self.forms_held.load(AtomicOrdering::Relaxed) {
            0 => 0,
            held => self.held_of(held, own),
        }
    }

    #[cold]
    #[inline(never)]
    fn held_of(&self, held: usize, own: usize) -> usize {
        let grant = self.cache_grants[0].load(AtomicOrdering::Relaxed);
        held.min(own.min(grant) / 4)
    }

    /// What the block caches were granted and have not filled: memory no
    /// reading of the process sees and that a cache takes without asking.
    /// Of the writer's budget it is what its cache and the forms beside it
    /// leave, so that forms dropped before the cache took them are its to
    /// fill again. The cache is read first: a form taken meanwhile is in
    /// neither reading, and never in both.
    pub(super) fn unfilled(&self) -> usize {
        let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Acquire);
        let handles = ld(&self.handles_unfilled);
        let grown = ld(&self.writer_grown);
        if grown == 0 {
            return handles;
        }
        let held = ld(&self.writers) + self.forms_beside(ld(&self.cache_floor));
        handles + grown.saturating_sub(held)
    }

    /// The memory as the store reads it: the caller's statement
    /// (`Options::memory_budget`) where there is one, charged with what the
    /// store holds and read from nothing, and the platform's reading
    /// otherwise, which counts what the process holds.
    pub(super) fn budget(&self, opts: &Options, usage: zfile::Usage) -> Option<zselect::Budget> {
        match opts.memory_budget {
            Some(bytes) => {
                let plaintext = self.plaintext.load(AtomicOrdering::Relaxed);
                Some(zselect::Budget::stated(bytes, self.total()).giving(plaintext))
            }
            None => zfile::read_budget(usage),
        }
    }

    /// Under a cipher, the room of `memory` stated that its cache of
    /// plaintext, which holds `held`, may fill (`zselect::stated_room`).
    #[cfg(feature = "cipher")]
    pub(super) fn plaintext_room(&self, memory: u64, held: u64) -> u64 {
        let held = held.max(zselect::stated_least(memory));
        self.plaintext.store(held, AtomicOrdering::Relaxed);
        let others = (self.total().saturating_sub(held)).saturating_add(self.lack());
        zselect::stated_room(memory, others)
    }

    /// What the two block caches and the memos may still take without
    /// asking.
    pub(super) fn lack(&self) -> u64 {
        // A budget given may be the whole of the type, twice.
        self.lacks()
            .iter()
            .fold(0, |n, (_, lack)| n.saturating_add(*lack))
    }

    /// A reading of a stated `memory` for the two block caches, in the
    /// room's order: each is granted as much again as it holds of what it
    /// lacks, or a sixteenth of its part where it holds less than that, and
    /// no more of it than half of what nobody has yet, the tables growing
    /// into the rest. What they and the memos are to have
    /// is returned, which the tables' room is short by ahead of it
    /// (`Options::room_top`): an owner no read has filled takes next to none
    /// of it, and one that fills has its whole part within a few readings. A
    /// load that reads nothing sealed tables of half the size for the parts
    /// whole, and waited for the merges of them. The memos' part
    /// is promised whole from the first memo, and a budget `given` is the
    /// caller's word and promised whole.
    pub(super) fn grant(&self, memory: u64, given: bool) -> u64 {
        let [writers, handles, (held, lack)] = self.lacks();
        let memos = if held > 0 { lack } else { 0 };
        if given {
            return writers.1.saturating_add(handles.1).saturating_add(memos);
        }
        let seed = self.cache_seed();
        let mut free = zselect::Budget::stated(memory, self.total()).budget;
        let mut coming = memos;
        for ((held, lack), grant) in [writers, handles].into_iter().zip(&self.cache_grants) {
            let more = lack.min(held.max(seed));
            coming += more;
            let now = more.min(free / 2);
            free -= now;
            grant.store((held + now) as usize, AtomicOrdering::Relaxed);
        }
        coming
    }

    /// The step a block cache is first granted of its part; it asks for
    /// more where half of one is left of its grant.
    pub(super) fn cache_seed(&self) -> u64 {
        self.cache_floor.load(AtomicOrdering::Relaxed) as u64 / 16
    }

    /// Whether the writer's cache, its own budget `own`, and the forms
    /// `beside` it are short of what a stated memory has granted it by half
    /// a step and more, where no more is asked for (`Reader::granted`).
    #[inline]
    pub(super) fn within_grant(&self, own: usize, beside: usize) -> bool {
        let grant = self.cache_grants[0].load(AtomicOrdering::Relaxed);
        let held = self.writers.load(AtomicOrdering::Relaxed) + beside;
        held + self.cache_seed() as usize / 2 <= grant.min(own)
    }

    /// The two block caches and the memos: what each holds, the writer's
    /// with the forms beside it, which are of its budget, and what it may
    /// still take.
    fn lacks(&self) -> [(u64, u64); 3] {
        let floor = self.cache_floor.load(AtomicOrdering::Relaxed);
        let cache = |n: &AtomicUsize, beside: usize| {
            let held = n.load(AtomicOrdering::Relaxed) + beside;
            (held as u64, floor.saturating_sub(held) as u64)
        };
        let memos = self.memos.load(AtomicOrdering::Relaxed);
        [
            cache(&self.writers, self.forms_beside(floor)),
            cache(&self.handles, 0),
            (memos, self.memo_lack(memos)),
        ]
    }

    /// What a block cache that would grow into a stated memory leaves of
    /// it to the others: the caches' floors, the memos' part, and the tables that may stand
    /// at the seal's `threshold`. The threshold and not the live table's
    /// top, which falls as the caches take: held to the top they would take
    /// a step more at every table, down to the floor of the tables.
    #[cold]
    #[inline(never)]
    pub(super) fn promised(&self, threshold: usize) -> u64 {
        let tables = (threshold as u64).saturating_mul(TABLES_AT_THE_FLOORS);
        let held = self.tables.load(AtomicOrdering::Relaxed) as u64;
        tables.saturating_sub(held).saturating_add(self.lack())
    }
}

/// The platform's budget as a caller hands it down: the one reading an
/// open or a create takes and gives every part of itself that asks
/// (`Platform::read`), or none, where the asker reads its own. The reading
/// is the files under `/proc` and the group's, parsed, a tenth of an
/// empty store's open when it was taken once for each part; nothing of it
/// outlives the open that took it. Handed down by reference, so that it
/// is a word: a freeze's and a landing's table, which pass `Unread`, pay
/// no copy of a reading they do not hold (`Db::fresh_table`).
#[derive(Clone, Copy)]
pub(super) enum Platform<'a> {
    /// A reading taken by the caller, `None` where the platform gave none.
    Read(&'a Option<zselect::Budget>),
    /// No reading in hand: whoever asks reads, for a store that holds this.
    Unread(&'a StoreBytes),
}

impl Platform<'_> {
    /// The one reading for an open of `opts`, handed down as
    /// `Platform::Read`: with the group's usage where the store keeps a
    /// room, whose top is the one asker of it.
    pub(super) fn read(opts: &Options) -> Option<zselect::Budget> {
        let usage = if opts.seal_room {
            zfile::Usage::Read
        } else {
            zfile::Usage::Left
        };
        // Nothing of the store's stands yet.
        StoreBytes::default().budget(opts, usage)
    }

    /// The budget: the reading in hand, or one read now.
    pub(super) fn budget(self, opts: &Options) -> Option<zselect::Budget> {
        match self {
            Platform::Read(b) => *b,
            Platform::Unread(own) => own.budget(opts, zfile::Usage::Left),
        }
    }

    /// The budget with the group's usage, as the room's top reads it:
    /// the reading in hand, or one read now.
    pub(super) fn room(self, opts: &Options) -> Option<zselect::Budget> {
        match self {
            Platform::Read(b) => *b,
            Platform::Unread(own) => own.budget(opts, zfile::Usage::Read),
        }
    }
}

/// What a store keeps of the room its tables were last given
/// (`Options::room_top`): the top that reading left a table, the reserve it
/// left out, and the reach, the tables' bytes at which a freeze or a
/// landing reads the room again; and the seals' copies of frozen tables
/// standing (`CopyCharge`), which a reading takes out of the room.
///
/// A reading is the platform's files read and parsed, and a store far from
/// its limit would read them at every seal for a top no table of it comes
/// near. So a freeze and a landing ask first whether the tables that
/// stand, as charged, have come within reach of the top last read
/// (`Options::room_near`: a load of each and a compare), and read only
/// then. A table made out of reach takes the top last read.
///
/// What no reading sees is what the other owners take after it: the jobs'
/// arrays a merge maps, the allocator's arenas, the kernel's charge. So
/// the store keeps the most they have grown between two of its readings,
/// the step, and a reading leaves that much out of the room, or the
/// reserve where that is more; and the reach is the top less the step's
/// third, the others' share of three tables' room. At thirty million keys
/// under 332 MiB the step read 36 MB by the shuffled load's end and 59 to
/// 65 at the first burst, and a room that held nothing back for it gave
/// the tables what a merge's writer arrays and the kernel then took.
pub(super) struct Room {
    /// The tables' bytes, as the store counts them, at or past which the
    /// room is read again; nothing read yet reads at once.
    pub(super) reach: AtomicUsize,
    /// The top the last reading left a table, `usize::MAX` for none.
    pub(super) top: AtomicUsize,
    /// The reserve the last reading left out (`merge_reserve`).
    pub(super) reserve: AtomicU64,
    /// The seals' copies standing, in bytes and by count, and the most of
    /// each that stood at once; the bytes with those of the copies an early
    /// flush's segments are lent from (`LandingCopy`).
    pub(super) copies: AtomicUsize,
    pub(super) copies_n: AtomicUsize,
    pub(super) copies_peak: AtomicUsize,
    pub(super) copies_n_peak: AtomicUsize,
    /// The largest share of its table's bytes a seal's copy has taken, in
    /// `COPY_WHOLE`ths: what the copy of the live table at its top is taken
    /// to be, and left out of the room ahead of it (`Options::room_top`). A
    /// share and not the largest copy's bytes, which one early table of a
    /// large top held against every top after it. A table's bytes are
    /// whole blocks, so the share of one sealed small reads low, and the
    /// first large one sealed raises it.
    pub(super) copy_share: AtomicU64,
    /// The readings made; what the other owners and the kernel held at
    /// the last; and the step, the most that grew from one reading to the
    /// next.
    pub(super) reads: AtomicU64,
    pub(super) held: AtomicU64,
    pub(super) step: AtomicU64,
    /// The store's landings at the last reading (`Room::stepped`).
    pub(super) landings: AtomicU64,
    /// A reading found the top lower than the one before it, and no trim
    /// has been asked for it yet (`room_reread`).
    pub(super) fell: std::sync::atomic::AtomicBool,
    /// The level-0 pieces that may stand unmerged before the writer waits
    /// on the merges (`Db::pieces_over`): one table's share of the room,
    /// the top last read or `SEAL_CAP_FLOOR` where that is more, at
    /// `vault::piece_standing_bytes` a piece; `usize::MAX` with no top.
    pub(super) piece_allow: AtomicUsize,
    /// The pieces the last seal to land added: what the next is taken to
    /// add, by the writer that pays the merges for as many (`PiecesOwed`)
    /// and by the merge that gives them back (`Maint::cap_due`).
    pub(super) seal_pieces: AtomicUsize,
    /// The pieces the merges that landed gave back and the time they took
    /// from their start to their landing, each merge's beside half of what
    /// stood before it: twice what a merge gives back, about, and what a
    /// piece takes (`Room::merged`).
    pub(super) merged_pieces: AtomicU64,
    pub(super) merged_ns: AtomicU64,
    /// The readings with the fewest pieces standing and the most, each
    /// with what the others and the kernel held at it: the store's own
    /// estimate of a piece's standing cost, for the census, beside the
    /// constant the allowance uses.
    pub(super) lo_pieces: AtomicUsize,
    pub(super) lo_held: AtomicU64,
    pub(super) hi_pieces: AtomicUsize,
    pub(super) hi_held: AtomicU64,
    /// A seal has landed and the segment work has not yet made the plan
    /// that follows it (`Maint::landed_decisions`): a merge the landing
    /// made due is about to be started, or found not to be
    /// (`Db::pieces_past`).
    pub(super) plan_owed: std::sync::atomic::AtomicBool,
    /// The writer has asked for a plan and has no answer yet
    /// (`Db::plan_asked`), apart from the mark above, which any plan clears,
    /// one begun before the writer asked among them. And how often it has.
    pub(super) plan_asked: std::sync::atomic::AtomicBool,
    pub(super) plan_asks: AtomicU64,
    /// The readings that left a top under `SEAL_CAP_FLOOR`: a bound that
    /// does not fit a table beside the store's standing owners, which is
    /// counted and not squeezed for; a table is sealed no smaller than the
    /// floor, and the writer's waits are the pieces' (`Db::pieces_over`).
    pub(super) under_floor: AtomicU64,
    /// The writer's waits on the merges for the pieces, their time in all
    /// and the longest.
    pub(super) piece_waits: AtomicU64,
    pub(super) piece_wait_ns: AtomicU64,
    pub(super) piece_wait_ns_max: AtomicU64,
    /// The readings' time, in all and the longest, for the census.
    pub(super) read_ns: AtomicU64,
    pub(super) read_ns_max: AtomicU64,
    /// Held across a reading and the top it sets, and never waited for
    /// (`Room::ordered`): the writer and the segment work's thread both
    /// read, and the later reading is the later top.
    pub(super) order: std::sync::Mutex<()>,
    /// What a piece standing costs in this store's mode
    /// (`vault::piece_standing_bytes`).
    pub(super) piece_bytes: u64,
    /// A reading asked for since the holder of `order` last began one.
    pub(super) asked: std::sync::atomic::AtomicBool,
    /// A test's: the readings `ordered` has run, and the times a holder
    /// that had let the order go found an ask and went back for it.
    #[cfg(test)]
    pub(super) ordered_reads: AtomicUsize,
    #[cfg(test)]
    pub(super) ordered_again: AtomicUsize,
}

/// What the writer waits for once more pieces stand than the room allows
/// (`Db::pieces_over`), taken once, at the wait's start. The allowance moves
/// with the live table's top: read again at each look, one that fell in the
/// wait held the writer to several merges' landings where it had begun by
/// waiting for one.
pub(super) struct PiecesOwed {
    /// The pieces allowed as the wait began: none is owed with these standing.
    pub(super) allow: usize,
    /// The pieces past which the time paid is not enough: the allowance and
    /// what two merges give back.
    pub(super) stop: usize,
    /// When the merges will have taken the time a seal's pieces take them,
    /// from the seal before.
    pub(super) until: std::time::Instant,
    /// The pieces one seal adds.
    pub(super) seal: usize,
    /// The pieces standing as the wait began, with those the tables then
    /// frozen will add.
    pub(super) from: usize,
    /// The merges landed when this wait last asked for a plan: asked for once
    /// a landing, so that a merge due and refused is not waited for.
    pub(super) asked: Option<u64>,
    /// The merges the device had no room for as the wait began
    /// (`Shared::merges_put_off`): one more, and none is waited for.
    pub(super) put_off: u64,
}

impl PiecesOwed {
    /// Whether the seal the writer is about to hand is paid for, `pieces`
    /// standing now and `frozen` tables still to land: by the time, short of
    /// the stop, and otherwise by the pieces the merges have taken, as many
    /// as it adds. A table that lands in the wait is counted on both sides of
    /// it, and neither ends the wait nor lengthens it.
    pub(super) fn paid(&self, pieces: usize, frozen: usize) -> bool {
        let standing = pieces + frozen * self.seal;
        standing + self.seal <= self.from
            || (standing <= self.stop && std::time::Instant::now() >= self.until)
    }

    /// How long a wait parks: `floor`, or until its time is up. Past it the
    /// wait is for the pieces, which a landing takes.
    pub(super) fn park(
        owed: Option<&PiecesOwed>,
        floor: std::time::Duration,
    ) -> std::time::Duration {
        owed.map(|o| o.until.saturating_duration_since(std::time::Instant::now()))
            .filter(|left| !left.is_zero())
            .map_or(floor, |left| floor.min(left))
    }
}

/// The level-0 pieces among `segs`, the partitions first.
pub(super) fn pieces_standing(segs: &[std::sync::Arc<Seg>]) -> usize {
    segs.len() - segs.partition_point(|s| s.level > 0)
}

impl Default for Room {
    /// Nothing read: no top, and the first table made reads.
    fn default() -> Room {
        Room {
            reach: AtomicUsize::new(0),
            top: AtomicUsize::new(usize::MAX),
            reserve: AtomicU64::new(0),
            copies: AtomicUsize::new(0),
            copies_n: AtomicUsize::new(0),
            copies_peak: AtomicUsize::new(0),
            copies_n_peak: AtomicUsize::new(0),
            copy_share: AtomicU64::new(0),
            reads: AtomicU64::new(0),
            held: AtomicU64::new(0),
            step: AtomicU64::new(0),
            landings: AtomicU64::new(0),
            fell: std::sync::atomic::AtomicBool::new(false),
            piece_allow: AtomicUsize::new(usize::MAX),
            seal_pieces: AtomicUsize::new(0),
            merged_pieces: AtomicU64::new(0),
            merged_ns: AtomicU64::new(0),
            lo_pieces: AtomicUsize::new(usize::MAX),
            lo_held: AtomicU64::new(0),
            hi_pieces: AtomicUsize::new(0),
            hi_held: AtomicU64::new(0),
            plan_owed: std::sync::atomic::AtomicBool::new(false),
            plan_asked: std::sync::atomic::AtomicBool::new(false),
            plan_asks: AtomicU64::new(0),
            // Set where the store is made, which knows its mode
            // (`Options::room`).
            piece_bytes: 0,
            under_floor: AtomicU64::new(0),
            piece_waits: AtomicU64::new(0),
            piece_wait_ns: AtomicU64::new(0),
            piece_wait_ns_max: AtomicU64::new(0),
            read_ns: AtomicU64::new(0),
            read_ns_max: AtomicU64::new(0),
            order: std::sync::Mutex::new(()),
            asked: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            ordered_reads: AtomicUsize::new(0),
            #[cfg(test)]
            ordered_again: AtomicUsize::new(0),
        }
    }
}

impl Room {
    /// A reading's `held`, what the other owners and the kernel hold,
    /// taken into the step: the most it has grown since the reading
    /// before, over every pair of readings with at most one landing
    /// between them. `landings`: the store's landings so far. Readings in
    /// reach come at every landing, so two with more landings between
    /// them were apart for a stretch out of reach, and what grew over that
    /// stretch is no measure of what grows between two readings.
    pub(super) fn stepped(&self, held: u64, landings: u64) -> u64 {
        let was_at = self.landings.swap(landings, AtomicOrdering::Relaxed);
        if self.reads.fetch_add(1, AtomicOrdering::Relaxed) > 0 && landings <= was_at + 1 {
            let was = self.held.load(AtomicOrdering::Relaxed);
            self.step
                .fetch_max(held.saturating_sub(was), AtomicOrdering::Relaxed);
        }
        self.held.store(held, AtomicOrdering::Relaxed);
        self.step.load(AtomicOrdering::Relaxed)
    }

    /// A reading's pieces: the allowance its top gives them, the two
    /// readings the store's own estimate of a piece is taken between, and
    /// the count of a top under the floor.
    ///
    /// The pieces standing may cost what one table may hold: a share of
    /// the room beside the three tables'. Their real cost is in the
    /// reading already, among what the others and the kernel hold, so
    /// nothing is taken out twice and the constant enters the writer's
    /// wait alone; and the loop closes the right way: pieces standing
    /// raise the others, the top falls, the allowance falls, and the
    /// writer waits sooner. Of a stated memory, whose owners are counted
    /// without the pieces, `part` is theirs whatever is left the tables:
    /// a cache that filled took the allowance with the tops, and a commit
    /// waited for every piece standing to be merged beside its scans. And
    /// never less than the least a table is sealed at (`SEAL_CAP_FLOOR`),
    /// which the store takes whatever the top: a reading that left no top
    /// had the writer wait on the merges for a few dozen pieces, whose
    /// bytes are less than a merge itself takes. `each`: what a piece costs
    /// where a test's seam says so, at least the store's own figure.
    pub(super) fn pieces(&self, pieces: usize, held: u64, top: usize, part: u64, each: u64) {
        let share = (top as u64).max(part).max(SEAL_CAP_FLOOR as u64);
        let allow = share / self.piece_bytes.max(each).max(1);
        let allow = usize::try_from(allow).unwrap_or(usize::MAX);
        self.piece_allow.store(allow, AtomicOrdering::Relaxed);
        if pieces < self.lo_pieces.load(AtomicOrdering::Relaxed) {
            self.lo_pieces.store(pieces, AtomicOrdering::Relaxed);
            self.lo_held.store(held, AtomicOrdering::Relaxed);
        }
        if pieces >= self.hi_pieces.load(AtomicOrdering::Relaxed) {
            self.hi_pieces.store(pieces, AtomicOrdering::Relaxed);
            self.hi_held.store(held, AtomicOrdering::Relaxed);
        }
        if top < SEAL_CAP_FLOOR {
            self.under_floor.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    /// A merge that landed `pieces` lighter after `ns`, taken into what a
    /// piece takes. Half of what stood before is kept: one that gave back a
    /// piece or two for the bytes of a whole partition says little of the
    /// next, and priced by it alone a seal would wait for landings.
    pub(super) fn merged(&self, pieces: u64, ns: u64) {
        let at = AtomicOrdering::Relaxed;
        self.merged_pieces
            .store(self.merged_pieces.load(at) / 2 + pieces, at);
        self.merged_ns.store(self.merged_ns.load(at) / 2 + ns, at);
    }

    /// What a piece takes the merges, nanoseconds: nothing before one has
    /// landed, when they give back nothing either and the stop is the
    /// allowance itself (`Room::owed`).
    pub(super) fn piece_ns(&self) -> u64 {
        let at = AtomicOrdering::Relaxed;
        self.merged_ns.load(at) / self.merged_pieces.load(at).max(1)
    }

    /// The wait begun by a writer that finds `pieces` standing, `frozen`
    /// tables still to land and `allow` allowed, which handed the seal before
    /// at `handed`, a piece taking the merges `piece_ns`: more by as much as
    /// the pieces are past what is allowed, so that they fall back to it.
    pub(super) fn owed(
        &self,
        allow: usize,
        pieces: usize,
        frozen: usize,
        piece_ns: u64,
        handed: Option<std::time::Instant>,
    ) -> PiecesOwed {
        let at = AtomicOrdering::Relaxed;
        let seal = self.seal_pieces.load(at).max(1);
        let gives = usize::try_from(self.merged_pieces.load(at)).unwrap_or(usize::MAX);
        let past = pieces as f64 / allow.max(1) as f64;
        let handed = handed.unwrap_or_else(std::time::Instant::now);
        let price = std::time::Duration::from_nanos((piece_ns as f64 * seal as f64 * past) as u64);
        PiecesOwed {
            allow,
            stop: allow.saturating_add(gives),
            until: handed.checked_add(price).unwrap_or(handed),
            seal,
            from: pieces + frozen * seal,
            asked: None,
            put_off: 0,
        }
    }

    /// The store's own estimate of a piece's standing cost: what the
    /// others and the kernel held more at the reading with the most pieces
    /// than at the one with the fewest, a piece. Zero with no two such
    /// readings.
    pub(super) fn piece_estimate(&self) -> u64 {
        let (lo, hi) = (
            self.lo_pieces.load(AtomicOrdering::Relaxed),
            self.hi_pieces.load(AtomicOrdering::Relaxed),
        );
        if lo >= hi {
            return 0;
        }
        self.hi_held
            .load(AtomicOrdering::Relaxed)
            .saturating_sub(self.lo_held.load(AtomicOrdering::Relaxed))
            / (hi - lo) as u64
    }

    /// A reading's result kept: its top, its reserve, and the reach they
    /// give under what the reading held back.
    pub(super) fn read(&self, top: usize, reserve: u64, back: u64) {
        let was = self.top.swap(top, AtomicOrdering::Relaxed);
        if top < was && was != usize::MAX {
            self.fell.store(true, AtomicOrdering::Relaxed);
        }
        self.reserve.store(reserve, AtomicOrdering::Relaxed);
        let third = usize::try_from(back / TABLES_AT_THE_FLOORS).unwrap_or(usize::MAX);
        self.reach
            .store(top.saturating_sub(third), AtomicOrdering::Relaxed);
    }

    /// `read`, a reading of the room and the top it sets, made in the
    /// room's order and waited for by nobody: where another thread holds
    /// the order this one leaves its ask and goes on, and the holder reads
    /// again before it lets go, so a reading begins after every ask.
    /// Whether this thread read.
    ///
    /// Two threads read, the writer where it makes a table or hands off a
    /// seal that copies one, and the segment work's at a landing; a
    /// reading is the platform's files read, and the writer waiting out
    /// the landing's would be a commit waiting on the segment work. The
    /// ask is written before the order is tried and read after it is let
    /// go, both sequentially consistent: the store-buffering shape, in
    /// which an asker that found the order held and a holder that found no
    /// ask as it let go would leave the ask unread
    /// (`a_reading_begins_after_every_ask`).
    ///
    /// The order is a lock, and a lock's own words are no fence of that
    /// kind: its release is a store that a load after it may pass. On x86
    /// every lock operation is a full barrier and the shape held by
    /// accident; on arm64 the holder's load of the ask passed its release
    /// of the order, 2 rounds in 2,797 of the litmus on Apple's. So each
    /// side fences between its store and its load itself: the asker after
    /// its ask and before it tries the order, the holder after it lets the
    /// order go and before it looks for an ask.
    pub(super) fn ordered(&self, read: &mut dyn FnMut()) -> bool {
        self.ordered_in::<true>(read)
    }

    /// `ordered`, with its two fences where `FENCED`, and without them in
    /// the bare copy its litmus runs to show what they are for.
    #[inline(always)]
    pub(super) fn ordered_in<const FENCED: bool>(&self, read: &mut dyn FnMut()) -> bool {
        self.asked.store(true, AtomicOrdering::SeqCst);
        if FENCED {
            std::sync::atomic::fence(AtomicOrdering::SeqCst);
        }
        let mut mine = false;
        loop {
            let held = match self.order.try_lock() {
                Ok(held) => held,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return mine,
            };
            while self.asked.swap(false, AtomicOrdering::SeqCst) {
                let t = std::time::Instant::now();
                read();
                let ns = t.elapsed().as_nanos() as u64;
                self.read_ns.fetch_add(ns, AtomicOrdering::Relaxed);
                self.read_ns_max.fetch_max(ns, AtomicOrdering::Relaxed);
                #[cfg(test)]
                self.ordered_reads.fetch_add(1, AtomicOrdering::Relaxed);
                mine = true;
            }
            drop(held);
            if FENCED {
                std::sync::atomic::fence(AtomicOrdering::SeqCst);
            }
            if !self.asked.load(AtomicOrdering::SeqCst) {
                return mine;
            }
            #[cfg(test)]
            self.ordered_again.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    /// A test's: the readings `ordered` has run.
    #[cfg(test)]
    pub(super) fn reads_made(&self) -> usize {
        self.ordered_reads.load(AtomicOrdering::Relaxed)
    }

    /// A test's: the times a holder found an ask after it let the order
    /// go, and went back for the order.
    #[cfg(test)]
    pub(super) fn taken_again(&self) -> usize {
        self.ordered_again.load(AtomicOrdering::Relaxed)
    }

    /// No limit read: no top, and no reading asked for again.
    pub(super) fn unread(&self) {
        self.top.store(usize::MAX, AtomicOrdering::Relaxed);
        self.reach.store(usize::MAX, AtomicOrdering::Relaxed);
        self.piece_allow.store(usize::MAX, AtomicOrdering::Relaxed);
    }
}

/// What a state names of the store, for a reading of the tables' room
/// (`Options::room_top`): the segments a merge would walk, and of the
/// tables, what those it names hold and of that their seals' copies. The
/// store's other tables were replaced and stand for the pins that hold
/// them. None of the tables where no caller's pin stands, or no state yet,
/// as at an open.
#[derive(Clone, Copy)]
pub(super) struct Standing<'a> {
    pub(super) segs: &'a [std::sync::Arc<Seg>],
    pub(super) tables: Option<(usize, usize)>,
}

impl<'a> Standing<'a> {
    /// The segments of a store with no state yet.
    pub(super) fn segs(segs: &'a [std::sync::Arc<Seg>]) -> Standing<'a> {
        Standing { segs, tables: None }
    }

    /// What the replaced tables hold of the `tables` bytes the store counts
    /// in all, their copies with them, and which of the `copies` standing
    /// are of the tables named.
    pub(super) fn replaced(&self, tables: usize, copies: usize) -> (usize, usize) {
        match self.tables {
            Some((named, own)) => (tables.saturating_sub(named), copies.min(own)),
            None => (0, copies),
        }
    }
}

/// A table whole, in the parts `Room::copy_share` counts a copy by.
pub(super) const COPY_WHOLE: u64 = 1 << 10;

/// The seal's copy of a frozen table (`Snapshot::from_frozen`), charged to
/// the table's `Charge` and to the store's count of copies standing from
/// the writer's hand-off of the seal until the copy is freed with the
/// table, or until the seal ends where it made none.
pub(super) struct CopyCharge {
    pub(super) table: std::sync::Arc<blocks::Charge>,
    pub(super) room: std::sync::Arc<Room>,
    pub(super) bytes: usize,
}

impl CopyCharge {
    pub(super) fn new(
        table: &std::sync::Arc<blocks::Charge>,
        room: &std::sync::Arc<Room>,
        bytes: usize,
    ) -> CopyCharge {
        let share = (bytes as u64).saturating_mul(COPY_WHOLE) / (table.bytes() as u64).max(1);
        room.copy_share.fetch_max(share, AtomicOrdering::Relaxed);
        table.add_copy(bytes);
        let now = room.copies.fetch_add(bytes, AtomicOrdering::Relaxed) + bytes;
        room.copies_peak.fetch_max(now, AtomicOrdering::Relaxed);
        let n = room.copies_n.fetch_add(1, AtomicOrdering::Relaxed) + 1;
        room.copies_n_peak.fetch_max(n, AtomicOrdering::Relaxed);
        CopyCharge {
            table: table.clone(),
            room: room.clone(),
            bytes,
        }
    }
}

impl Drop for CopyCharge {
    fn drop(&mut self) {
        self.table.sub_copy(self.bytes);
        self.room
            .copies
            .fetch_sub(self.bytes, AtomicOrdering::Relaxed);
        self.room.copies_n.fetch_sub(1, AtomicOrdering::Relaxed);
    }
}

/// The copies in memory a drain's segments are lent from until their syncs
/// have answered (`Maint::landing_copy`), charged to the drain's table and
/// to the seals' copies standing until the last of them is given back. Not
/// one of the count a reading takes the next seal's copy from, nor the
/// largest it takes it to be: a seal makes none of these.
pub(super) struct LandingCopy {
    table: std::sync::Arc<blocks::Charge>,
    room: Option<std::sync::Arc<Room>>,
    bytes: usize,
}

impl LandingCopy {
    pub(super) fn new(
        table: &std::sync::Arc<blocks::Charge>,
        room: Option<&std::sync::Arc<Room>>,
        bytes: usize,
    ) -> LandingCopy {
        table.add_copy(bytes);
        if let Some(room) = room {
            let now = room.copies.fetch_add(bytes, AtomicOrdering::Relaxed) + bytes;
            room.copies_peak.fetch_max(now, AtomicOrdering::Relaxed);
        }
        LandingCopy {
            table: table.clone(),
            room: room.cloned(),
            bytes,
        }
    }
}

impl crate::bytes::MapHeld for LandingCopy {}

impl Drop for LandingCopy {
    fn drop(&mut self) {
        self.table.sub_copy(self.bytes);
        if let Some(room) = &self.room {
            room.copies.fetch_sub(self.bytes, AtomicOrdering::Relaxed);
        }
    }
}

/// The room read again and `live`'s top set to it, in the room's order
/// (`Room::ordered`: where another thread is reading, that thread reads
/// again for this ask and sets the top of the live table it holds, which
/// is this one, a landing leaving the live table where it was unless it
/// swapped it):
/// at a landing that finds the tables in reach, and where the writer hands
/// off a seal that will copy its table. What the process's other owners
/// hold grows after a table is made -- the jobs' threads leave their
/// arenas' high water free and resident -- and a top read once gave the
/// tables the room those bytes then took. Where the top fell, what of the
/// others' growth is the allocator's free pages is the library's to give
/// back before the tables are squeezed for it: the trim thread is asked,
/// once a reading, to trim what the allocator holds free without waiting
/// for the stride a handle's ask waits for (`Options::forms_trim_bytes`),
/// but for what earlier trims gave back and saw taken again
/// (`TrimFor::Room`). No limit read, no top, and none kept from a limit
/// that was.
#[cold]
#[inline(never)]
pub(super) fn room_reread(
    opts: &Options,
    shared: &std::sync::Arc<Shared>,
    live: &MemTable,
    standing: Standing<'_>,
) {
    let Some(room) = shared.table_pool.2.as_ref() else {
        return;
    };
    let reserve = merge_reserve(standing.segs, opts.partition_limit(), opts.merges_most());
    room.ordered(&mut || {
        let top = opts.room_top(
            &shared.table_pool,
            reserve,
            shared.seal_counts.publishes.load(AtomicOrdering::Relaxed),
            standing,
            // A freeze's or a landing's reading is its own, taken now.
            Platform::Unread(&shared.table_pool.3),
        );
        // With no limit read, no top: the mark goes with it, or a table past
        // it would read the platform's files at every commit to its seal.
        live.charge.set_room(top, reserve);
        live.charge.moved();
    });
    // A reading since the last ask found the top lower, this one or the
    // one a fresh table made: one ask for it.
    if room.fell.swap(false, AtomicOrdering::Relaxed) && opts.forms_trim_bytes > 0 {
        start_trimmer(shared, opts);
        shared.room_trim_asks.fetch_add(1, AtomicOrdering::Relaxed);
        shared.trim_for_room.store(true, AtomicOrdering::Release);
        shared.trim_wanted.store(true, AtomicOrdering::Release);
        if let Some(t) = shared.trim_thread.get() {
            t.unpark();
        }
    }
}

/// The room read again for a block cache that has come to its grant of a
/// stated memory (`StoreBytes::grant`), and the live table's top set to what
/// is left the tables, as `room_reread` does at a landing; the reading is the
/// store's own counts, and what fell is a cache's and no page of the
/// allocator's. `live` answers the state published as it is asked, at each
/// reading: one made for another thread's ask is of what that one published.
#[cold]
#[inline(never)]
pub(super) fn room_regrant<'a>(opts: &Options, shared: &Shared, live: &dyn Fn() -> &'a State) {
    let landings = &shared.seal_counts.publishes;
    let platform = Platform::Unread(&shared.table_pool.3);
    let Some(room) = shared.table_pool.2.as_ref() else {
        return;
    };
    // What a merge's cuts take is the landings' to say, which walk every
    // piece for it, and moves with nothing a cache takes.
    let reserve = room.reserve.load(AtomicOrdering::Relaxed);
    room.ordered(&mut || {
        let landings = landings.load(AtomicOrdering::Relaxed);
        let st = live();
        let standing = shared.standing(st);
        let top = opts.room_top(&shared.table_pool, reserve, landings, standing, platform);
        st.mem.charge.set_room(top, reserve);
        st.mem.charge.moved();
    });
}

/// How a table's blocks are made, mapped from the kernel and unmapped at
/// their drop (`blocks::Source`).
#[derive(Clone)]
pub(super) struct BlockShape {
    /// The hash index populated for writing as it is mapped
    /// (`Options::index_populated`).
    pub(super) index_populated: bool,
    /// The seed the index hashes keys by (`flatindex::Seed`), drawn for
    /// the table its shape makes (`Options::draw_seed`).
    pub(super) seed: flatindex::Seed,
    /// The store's pool of blocks its tables gave back (`BLOCK_POOL_BYTES`);
    /// none where it keeps none.
    pub(super) pool: Option<std::sync::Arc<blocks::BlockPool>>,
    /// The store's count of the bytes its tables' blocks hold
    /// (`Shared::table_bytes`); none for a table no store counts.
    pub(super) tables: Option<std::sync::Arc<AtomicUsize>>,
}

/// What a point read of a table takes from it first: the seed the probe's
/// hash is keyed by and the index it probes, side by side at the table's
/// start (`MemTable` is laid out in order). Apart, each was a field
/// wherever the compiler put it, and the seed's 48 bytes lay on a line or
/// two that nothing else of the read touched: a read's first look at a
/// table the open had just made missed both (`KeyWord::of`). Not aligned
/// to a line: a value aligned past sixteen bytes has every frame that
/// holds one realign its stack, a table's constructors and the commit
/// among them.
#[repr(C)]
pub(super) struct TableHead {
    /// The seed the index hashes keys by (`MemTable::hash`), the store's,
    /// fixed for the table's life: every hash handed to it is under it.
    /// First, so that its address is the table's: a read hands it to
    /// `KeyWord::of` with no address of its own to make.
    pub(super) seed: flatindex::Seed,
    /// The hash index; null for an ordered table, which keeps none.
    pub(super) index: AtomicPtr<Index>,
}

const _: () =
    assert!(std::mem::size_of::<TableHead>() == 56 && std::mem::offset_of!(MemTable, head) == 0);

/// The memtable, built so that an append allocates nothing per key or per
/// value: a decomposition priced the HashMap<Box<[u8]>, Vec> version at
/// 456k ops/s of the gap to the floor, more than the seal itself. Keys
/// live in one arena; values live in another as per-key backward chains
/// (each chunk records the previous chunk's offset, and a read or seal
/// walks the chain and reverses it).
///
/// Built for one writer and any number of readers with no lock between
/// them. Nothing in it moves once published: the arenas are blocks that
/// are never reallocated, the entries a slab of the same kind, numbered
/// in the order they were made, and the hash index -- a table of entry
/// numbers -- is rebuilt whole when it fills and published by one
/// pointer store, the table it replaces kept until every reader that
/// could hold it has moved on. A reader reaches an entry through the
/// index or through a number it was handed, and everything the entry
/// names was written before the store that published it: the key's
/// bytes before the index slot, a chunk's bytes before the head that
/// names it. A chunk is `[prev: u64][len: u32][value]`, the length fixed
/// so the header is one read of twelve bytes that were all written
/// before the head moved.
///
/// The value arena's offset is also the version: chunks are appended in
/// time order, so the watermark, the arena's tail at the last commit,
/// divides every chain into an uncommitted prefix and a committed rest,
/// and a reader that honours it walks past the prefix. The store's own
/// reads pass no watermark and see their own uncommitted writes, the
/// contract `read_all` set; a reader handle chooses.
///
/// The writer is the store, made single by `&mut Db`, and the writer-only
/// fields are cells it alone touches (`WriterOnly`).
///
/// A shared table (`SharedTable`) has as many writers as handles that write,
/// and none of them touches those cells: each reserves its bytes from strides
/// it claims of the arenas' ends, claims an entry's number and a key's slot by
/// compare-and-swap, and moves a key's chain under the lock of its stripe or
/// its record. Two things are written over there: a value put in place
/// (`rewrite_in_place`), which its readers copy by atomic loads between two
/// equal readings of that lock, and the range of a chain a write replaced
/// (`chunks_shared`), taken back once no reader's pin is from before the
/// replacing.
#[repr(C)]
pub(super) struct MemTable {
    /// The seed and the index, at the table's start, where a read takes
    /// them first.
    pub(super) head: TableHead,
    /// What the table's blocks hold while they are out, and the top a seal
    /// of it is due at (`Options::room_top`). Beside the head, on the
    /// table's first line with it: a commit asks its flag.
    pub(super) charge: std::sync::Arc<blocks::Charge>,
    /// Every entry in the order it was made -- key order, when
    /// `ordered`, since ordered ingest pushes each key above the last and
    /// a lookup there is a binary search, never a probe.
    pub(super) entries: Slab<MemEntry>,
    pub(super) ordered: bool,
    /// Whether a put of the writer's asks where it goes before it goes into
    /// this table (`Db::put_pinned`): a shared one, a run's, and any one
    /// writer's table of a store that takes each write by itself
    /// (`Options::table_of`). One test of the put into any other.
    pub(super) put_asks: bool,
    /// The epoch the table was made at, before any state named it, where
    /// its maker says (`Db::fresh_table`), and zero where not: a snapshot
    /// whose end is short of it (`Slot::upto`) reaches nothing of the
    /// table's, so what the table replaces in itself waits for no such pin.
    pub(super) born: u64,
    /// What a commit of the run does after its batch is in the run's file
    /// (`Db::commit_direct`): `RUN_LOGGED` for a store under a cipher,
    /// whose run is a memory file and whose commits are made durable by
    /// the log. One byte, so that a commit of a run that does nothing
    /// after makes the one test it made.
    pub(super) after: u8,
    /// The table's values are the segment's records themselves: `vals` is the run's record stream, laid
    /// out as the file takes it from its first record on, and an entry's
    /// head names its value's bytes inside its record, tagged
    /// `REF_STREAM`, with the length beside the offset as a committed
    /// reference carries it; `vals2` holds the copy of a value whose
    /// record runs across two blocks, tagged `REF_ARENA2` as well, since a
    /// slice lends from one block. Nothing in a stream table is a chunk.
    pub(super) stream: bool,
    /// `SegmentOptions::compact_records` of the run the stream is for.
    pub(super) stream_compact: bool,
    /// The stream's end at the last commit, past its marker: where a
    /// truncation of the uncommitted tail rewinds the stream to.
    pub(super) stream_committed: AtomicUsize,
    /// Writer-only: the key and value bytes of every record laid in the
    /// stream, and their sum at the last commit, where a truncation
    /// rewinds it to: what a commit's batch holds is the difference.
    pub(super) stream_payload: AtomicU64,
    pub(super) stream_payload_committed: AtomicU64,
    /// The mapping of the run's segment the committed references read
    /// through, published by the writer once the run has a file and
    /// replaced by a larger one when the file outgrows it; the one
    /// replaced is retired under the readers' epoch as an index is.
    pub(super) run: AtomicPtr<RunMap>,
    /// The length of the run's file its mapping is read below: what the
    /// device has taken of it, of batches that are committed. Behind it alone are
    /// blocks given up.
    pub(super) run_flushed: AtomicU64,
    pub(super) retired_runs: WriterOnly<Vec<(u64, Box<RunMap>)>>,
    /// Under `stream`: the stream's blocks are
    /// recycled once the file holds them, and a record in a recycled
    /// block is read through the run's mapping at `stream_base` plus its
    /// stream offset -- the file offset the stream's first byte landed
    /// at, published by the writer before any block goes.
    pub(super) recycle: bool,
    pub(super) stream_base: AtomicU64,
    /// Under `stream`: an entry's key span
    /// names the key inside its record in the stream, or, with `KEYS_BIAS`
    /// set in the offset, a copy in `keys`.
    pub(super) keys_in_stream: bool,
    /// Under `ordered`: the write log is the
    /// entries' range, nothing is pushed to `log`, and `log_len` is the
    /// entry count.
    pub(super) log_range: bool,
    /// The writer is taking this table from the live place, and what it
    /// has staged is cut from here before the table that has it instead is
    /// published (`Db::close_direct_under`): set before the cut, for a read
    /// under `Isolation::Dirty` that begins in between (`Reader::dirty_at`).
    pub(super) leaving: crate::sync::AtomicBool,
    /// The writer is taking what it has staged out of this table where it
    /// lies (`MemTable::unlink_staged`): set before it asks whether a read
    /// holds the batch (`drop_unread`), for a read under `Isolation::Dirty`
    /// that begins meanwhile, which is of the last commit
    /// (`Reader::dirty_at`), and left set where the batch stays in the table.
    pub(super) dropping: crate::sync::AtomicBool,
    /// The log's length past the keys the last such batch put back, for a
    /// check of a checked build that met one (`Reader::batch_dropped_in`).
    #[cfg(debug_assertions)]
    pub(super) put_back_to: AtomicUsize,
    /// Under `ordered` and `stream`: an
    /// entry is a word of `slim`, and `entries` holds only the fat ones a
    /// word points at with `SLIM_FAT`.
    pub(super) slim_entries: bool,
    pub(super) slim: Slab<u64>,
    /// With `refs`, the second staging arena: a value stays a copy until the
    /// writer's buffer has carried its record to the file, which is a piece
    /// of a megabyte at a time, so the chunks of several commits wait in an
    /// arena together. The writer fills one arena to about a piece and turns
    /// to the other; an arena is reset -- its pages reused -- once no head
    /// names a chunk in it and every reader pinned before its last chunk was
    /// converted has gone, as an index is retired. A head says which arena
    /// with `REF_ARENA2`.
    pub(super) vals2: ByteArena,
    pub(super) keys: ByteArena,
    pub(super) vals: ByteArena,
    /// Tombstone chunks pushed so far. Non-zero is what tells a read that
    /// this memtable can end a key's older values; zero lets it skip the
    /// check entirely. A shared table of records counts one more until it
    /// is settled (`mark_settled`): a handle's put may lay one while the
    /// scan that asks runs. A dropped batch's are taken off once its chains
    /// are put back and marked (`unlink_staged`), so a read that finds them
    /// gone reads a chain without them.
    pub(super) tombs: AtomicUsize,
    /// The last commit's three quantities: the write log's length, the
    /// entry count, and the value arena's tail, a chunk at or past which
    /// is a write no commit has covered: see `commit` and `committed_at`.
    pub(super) marks: CommitMarks,
    /// The entries dropped batches brought, whose heads a rollback put back
    /// at no chunk (`unlink_staged`). A later write of such a key takes
    /// nothing off, so it is no less than the entries that hold none; zero
    /// says that every entry holds one.
    pub(super) unwritten: AtomicUsize,
    /// The bytes rollbacks left in the table for nothing it holds: the
    /// batches' chunks, the keys they brought with their entries, and
    /// every word they logged (`unlink_staged`).
    pub(super) hole_bytes: AtomicUsize,
    /// The length of the write log up to which the table holds nothing:
    /// zero, or where the last rollback left it, each batch before it
    /// dropped too (`holds_nothing`).
    pub(super) bare_to: AtomicUsize,
    /// Indexes a rebuild replaced, each with the epoch it was retired at,
    /// freed once no pin older than that epoch reaches the table
    /// (`Readers::oldest_reaching`). Writer-only.
    pub(super) retired: WriterOnly<Vec<(u64, Box<Index>)>>,
    /// Every write, in order: the entry's number, with the high bit set
    /// when the write made the entry. What a handle reads to learn the
    /// keys written since it last looked -- for the scan snapshot and
    /// for settling into cached blocks -- without the writer keeping a
    /// list for it.
    pub(super) log: Slab<u32>,
    /// The table's own sorted snapshots, once it is frozen; see
    /// `FrozenSnaps`.
    pub(super) snaps: FrozenSnaps,
    /// A table writers on several threads write at once
    /// (`Options::shared_writers`); `None` for the one writer's.
    pub(super) shared: Option<Box<SharedTable>>,
    /// A shared table whose keys are records in the value arena:
    /// an index slot names the key's record,
    /// which holds the chain's head beside the key and the key's first
    /// write after it, and an entry names the record for the walks.
    pub(super) records: bool,
    /// A table of records whose puts of a value of the length they replace
    /// overwrite it where it lies, under the record's lock;
    /// `closed` once its freeze has stopped
    /// that, and `settled` once the writers that may have been overwriting
    /// are out: every read of a table that rewrites and is not settled
    /// copies a value that may be overwritten between two equal readings of
    /// its record's lock (`copy_chain`).
    pub(super) rewrites: bool,
    /// Whether the table is closed to writes (`close_to_writes`,
    /// `write_reads_closed`): loom's under `cfg(loom)` (`crate::sync`), for
    /// the model of a close beside a write.
    pub(super) closed: crate::sync::AtomicBool,
    pub(super) settled: std::sync::atomic::AtomicBool,
    /// A test's: an overwrite in place waits inside the record's lock while
    /// bit 0 stands (`Reader::hold_rewrites`); bit 1 says one is waiting there.
    pub(super) rewrite_hold: std::sync::atomic::AtomicU8,
    /// The table is full, and its owner freezes it at the next commit:
    /// set once, by whoever filled it -- a shared table's writer that met
    /// its cap (read by every put after it), and the one writer's append
    /// that took its records to `recs_bound` (`MemTable::note_records`).
    pub(super) full: std::sync::atomic::AtomicBool,
    /// The most this table's records may come to before it is full: a
    /// quarter of the key section's limit (`SegmentOptions::max_recs`),
    /// read at each new block of the table's log, so the seal lands
    /// within a block's writes of it and below the limit. Unbounded until
    /// the writer sets it, before the table is published.
    pub(super) recs_bound: AtomicUsize,
    /// Under `ordered`: the greatest key of the store as the run opened,
    /// which every key of the run is above, as the fences' search compares
    /// keys (`fence_word`), said before the table is published
    /// (`Db::open_direct_table`). Nothing is below it as it stands made.
    pub(super) above: (u128, u8),
}

/// `Shared::read_asks`: a scan the cache did not serve asks for the
/// store's partitioning (`Options::adaptive_shape`).
pub(super) const MERGE_ASKS_SHAPE: u8 = 1;
/// `Shared::read_asks`: such a scan asks the shared form's way out
/// (`Options::shares`, `Reader::leave_idle`).
pub(super) const MERGE_ASKS_SHARE: u8 = 2;

/// `Shared::read_asks`, in `COPY_BITS`: no segments to ask for, segments a read may
/// ask for, and asked.
pub(super) const COPY_BITS: u8 = 12;
pub(super) const COPY_SHUT: u8 = 0;
pub(super) const COPY_OPEN: u8 = 4;
pub(super) const COPY_ASKED: u8 = 8;

/// `COPY_BITS` of `Shared::read_asks` made `to`: by the segment work alone, beside
/// the read that turns `COPY_OPEN` into `COPY_ASKED`, whose turn is over one
/// way or the other: shut in the moment between, which asks for nothing. The
/// options' bits stay.
pub(super) fn set_copy_ask(asks: &std::sync::atomic::AtomicU8, to: u8) {
    asks.fetch_and(!COPY_BITS, AtomicOrdering::AcqRel);
    if to != COPY_SHUT {
        asks.fetch_or(to, AtomicOrdering::Release);
    }
}

/// The reads a handle makes over the table before it asks. A read of the table
/// costs a microsecond more than one of the segment and a copy 0.3 ms a
/// megabyte, so a copy of a load of ten thousand keys is paid for by some
/// three hundred reads, and the syncs it stands in for take the time of
/// thousands: few enough to lose none of that, and enough that a look or
/// two behind a load asks for nothing.
pub(super) const COPY_ASKS: u32 = 32;

/// `Shared::read_asks` as the options resolve it at the open.
pub(super) fn merge_asks_of(opts: &Options) -> u8 {
    (if opts.adaptive_shape {
        MERGE_ASKS_SHAPE
    } else {
        0
    }) | (if opts.shares() { MERGE_ASKS_SHARE } else { 0 })
}

/// The most a writer claims of a shared table's arena at a time
/// (`ByteArena::reserve_shared`): the writers lay their bytes in strides of
/// their own, so the one word of an arena they share is its end, touched a
/// stride at a time. A writer's strides grow to this (`Stride`), and one is
/// longer where a write is.
pub(super) const SHARED_STRIDE: usize = 64 << 10;
/// A writer's stride of one arena of a shared table, and the bytes it has
/// claimed there, which its next stride is as long as: the first is what its
/// write needs, and one that writes much is at whole strides
/// (`SHARED_STRIDE`) after ten or so. A table is full by what is claimed
/// of it, not by what is laid; with each writer's open stride no longer than
/// the ones it has filled, about half of a full table is laid down at the least,
/// however many the writers are and however little each of them writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stride {
    /// Where the writer lays its next bytes, and where the stride ends.
    pub(super) at: usize,
    pub(super) end: usize,
    /// The bytes of every stride the writer has claimed of the arena.
    pub(super) claimed: usize,
}
/// A shared table's write locks, a stripe an entry number.
pub(super) const SHARED_STRIPES: usize = 4096;
/// A shared table's key record, eight-aligned in
/// the value arena: the chain's head, offset plus one as an entry keeps it;
/// the chain's count; the key's lock, odd while somebody holds it (`HeldBy`);
/// the entry's number; the key's length; then the key, at `REC_HDR`, and the
/// key's first write just after it.
pub(super) const REC_HEAD: usize = 0;
pub(super) const REC_COUNT: usize = 8;
pub(super) const REC_LOCK: usize = 12;
pub(super) const REC_ID: usize = 16;
pub(super) const REC_KLEN: usize = 20;
pub(super) const REC_HDR: usize = 24;
// A record's offset in its arena is a multiple of eight
// (`reserve_shared_aligned`, `Index::word`'s slot), and so is a block's
// length, and a block's start is aligned to `blocks::ALIGN`: so a word at a
// record's offset plus one of these is aligned for its width wherever the
// offset is a multiple of eight, which `rec_word*` and `lean_words` assert
// on the offset, where the compiler often sees it, and not on the address.
const _: () = assert!(
    blocks::ALIGN >= 8
        && REC_HEAD.is_multiple_of(8)
        && REC_COUNT.is_multiple_of(4)
        && REC_LOCK.is_multiple_of(4)
);

/// The least bytes a shared table's index is sized for an entry at
/// (`shared_entry_bytes`), and its entries made ahead at
/// (`MemTable::populate_shared`): an entry with a key of sixteen bytes and no
/// value lays down about this much.
pub(super) const SHARED_ENTRY_BYTES: usize = 64;

/// The bytes a shared table's index is sized for an entry at, over a store of
/// these segments: what a record of their mean key and value lays down. At
/// `SHARED_ENTRY_BYTES` for every store, a table of hundred-byte values is
/// full by its bytes at a fifth of the slots, all of them zeroed before the
/// first write is taken. No more than four times that least, since the writes
/// to come may be smaller than what is stored, and a table is full at half its
/// slots.
pub(super) fn shared_entry_bytes(segs: &[std::sync::Arc<Seg>]) -> usize {
    let (keys, data) = segs.iter().fold((0u64, 0u64), |(k, d), s| {
        (
            k.saturating_add(s.blob.keys() as u64),
            d.saturating_add(s.data),
        )
    });
    let mean = data.checked_div(keys).unwrap_or(0);
    usize::try_from(mean)
        .unwrap_or(usize::MAX)
        .saturating_add(REC_HDR + 2 * CHUNK_HDR)
        .clamp(SHARED_ENTRY_BYTES, 4 * SHARED_ENTRY_BYTES)
}
/// The low half of an index word a writer has claimed for a key it is still
/// laying down: no entry is numbered this high, the slab addressing 2^28, and
/// no record is given a slot that would read so (`insert_record`).
pub(super) const SLOT_TENTATIVE: u64 = 0xffff_ffff;

/// What a shared table keeps for its writers (`Options::shared_writers`).
///
/// A put of a key the table holds lays a tombstone and the value down where
/// its writer's stride has room and swaps them in at the head of the key's
/// chain, under the key's lock (`MemTable::key_cells`): a word of its record in
/// a table of records, as every one a store makes is, or else the entry's stripe
/// of `vers`. In such a table a put of its value's length goes over the value
/// where it lies (`MemTable::rewrite_in_place`), so that a read copies what it
/// reads between two looks at the lock, and past so many tries takes the lock as
/// a reader (`read_again`). A put of a key the table does not hold first claims the
/// vacant slot its probe ended at with a tentative word, so that no other
/// writer makes a second entry for the key -- one that meets the word waits
/// for it to resolve or for the table to be full, where an insert refused
/// for room leaves its word for good, and a reader reads past it -- then lays the key and
/// both chunks down, claims an entry number, writes the entry, and
/// publishes the slot. Entry numbers are claimed in order and written in
/// any, and the slab's length moves only over entries written, whichever
/// writer moves it, so a walk of the entries by number meets none half
/// made. The index is sized when the table is made and never grows.
pub(super) struct SharedTable {
    /// The value arena's bytes past which a put finds the table full.
    pub(super) cap_bytes: usize,
    /// This table's number, unique in the process (`TableLocal::uid`).
    pub(super) uid: u64,
    /// Entry numbers claimed, at or past the slab's length.
    pub(super) claimed: AtomicUsize,
    /// Odd while a writer changes the chain of a key in the stripe.
    pub(super) vers: Box<[AtomicU32]>,
    /// A put or a delete drops the chain it replaces, whose bytes its
    /// writer reuses once no reader can be reading them
    /// (`TableLocal::retire`).
    pub(super) recycles: bool,
    /// A probe asks for the chain's head as it reads the entry, before the
    /// key compare (`MemTable::ask_head`).
    pub(super) head_ahead: bool,
    /// An insert leaves the slab's length to whoever reads it
    /// (`MemTable::len`).
    pub(super) lazy_len: bool,
    /// The close a scan begins where no handle writes the table and the
    /// writer may be anywhere (`Reader::leave_idle`): nothing until one
    /// begins, `u64::MAX` while the scan that won it closes the table, and
    /// then the epoch it bumped after, which every pin a write of the
    /// table may hold -- a handle's that wrote and the writer's -- passes
    /// before the table is settled (`Reader::settle_idle`).
    pub(super) idle_tag: AtomicU64,
    /// The handles' writes (`Shared::handle_writes`) the scan that closed
    /// the table found, written before its close is visible: a seal of
    /// the closed table keeps the next one shared only for a handle that
    /// has written since (`Db::seal_live`).
    pub(super) idle_seen: AtomicU64,
    /// The threads that wait for a key's lock another has held for longer
    /// than `LOCK_LOOKS` looks at it (`MemTable::wait_key`), counted by the
    /// lock. While there is one, a write that held that lock for a long value
    /// gives its turn up past it (`MemTable::give_way`).
    pub(super) asked: LockWaits,
    /// A block the kernel or the allocator would not give one of the
    /// table's writes, by its kind and its words: the table marked full
    /// with it, and every write that finds the table full answers it
    /// (`MemTable::shared_refusal`) where a full table's answer is
    /// otherwise to commit and write again.
    pub(super) refused: std::sync::Mutex<Option<(std::io::ErrorKind, String)>>,
}

/// The counts of `LockWaits`.
const LOCK_WAITS: usize = 64;
const _: () = assert!(LOCK_WAITS.is_power_of_two());

/// The threads that wait for a shared table's locks, counted by the lock each
/// waits for, in either shape of the table. A count is of the locks whose
/// addresses pick it (`of`): two that share one cost a write under either a
/// turn given up for the other's waiter, and nothing else. On lines of their
/// own, since a probe of the table loads the words beside them
/// (`SharedTable::head_ahead`).
#[repr(align(128))]
pub(super) struct LockWaits([AtomicU32; LOCK_WAITS]);

impl LockWaits {
    fn new() -> LockWaits {
        LockWaits([const { AtomicU32::new(0) }; LOCK_WAITS])
    }

    /// The count `lock`'s waiters are in, by the high bits of a product:
    /// records of one length leave few values to an address's low ones.
    pub(super) fn of(&self, lock: &AtomicU32) -> &AtomicU32 {
        let at = (std::ptr::from_ref(lock) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        &self.0[(at >> (u64::BITS - LOCK_WAITS.trailing_zeros())) as usize]
    }
}

/// A writer's strides of one shared table's arenas, and the ranges of its
/// value arena the writer's puts and deletes have replaced; reset when the
/// table it names is not the one written.
#[derive(Default)]
pub(crate) struct TableLocal {
    /// The table this state is of, by its number (`SharedTable::uid`) and
    /// not its address: a freeze's seal frees a table, the next table can
    /// be made where it stood, and a writer whose state named the old one
    /// by its address took its reservation and its ranges for the new
    /// one's, laying a chunk's `prev` over a record's head -- one run in
    /// thirty of the threaded writers' test, from the shared table's first
    /// commit on.
    pub(super) uid: u64,
    pub(super) keys: Stride,
    pub(super) vals: Stride,
    /// Ranges replaced since the writer last bumped the epoch, as offset
    /// and length (`retire`).
    pub(super) retired: Vec<(usize, usize)>,
    /// Ranges replaced before a bump, by length, each with the epoch that
    /// bump made: free for a write of the same length once every reader is
    /// pinned at or past it, since a reader pinned there pinned after the
    /// chain that named the range was replaced. A queue a length, since a
    /// range of one length at the front of a shared queue held back every
    /// reuse of another: a delete's tombstone, every ninety-seventh write
    /// of the writers' test, stood in front of the puts' pairs until the
    /// next delete took it, and the table grew 24 MB over 64 keys. The
    /// first lengths, `RECYCLE_LENGTHS` at most, walked by a put with its
    /// key's lock held; one whose queue is empty gives its place to the
    /// next length to come.
    pub(super) ready: Vec<(usize, ReadyRanges)>,
    /// The queues of the lengths past those, none of them empty.
    pub(super) more: std::collections::BTreeMap<usize, ReadyRanges>,
    /// The ready ranges kept, over every length.
    pub(super) kept: usize,
    /// The epochs this writer's last bumps made, oldest first, at most half
    /// of what `RECYCLE_KEEP` holds in batches: where the queues are cut at
    /// it (`forget_old`).
    pub(super) tags: std::collections::VecDeque<u64>,
    /// The oldest pin when the writer last read the pins, `u64::MAX` where
    /// none was pinned.
    pub(super) oldest: u64,
    /// The puts this writer has overwritten in place, over every table it
    /// has written (`MemTable::rewrite_in_place`), for a test that has to
    /// know its writes took that path.
    pub(super) rewrites: u64,
}

/// Replaced ranges a writer gathers before it bumps the epoch over them and
/// reads the pins: each bump is a locked add on a word every writer
/// shares, and each reading a load of every reader's slot, a line each.
pub(super) const RECYCLE_BATCH: usize = 128;
/// The next shared table's number (`SharedTable::uid`); zero is no table's.
pub(super) static SHARED_UID: AtomicU64 = AtomicU64::new(1);
/// The ready ranges a writer keeps; past this the older half is left where
/// it lies, garbage until the table is sealed (`TableLocal::forget_old`), so
/// a writer whose replaced lengths never come back holds no unbounded list,
/// and reuses the lengths it goes on to write.
pub(super) const RECYCLE_KEEP: usize = 1 << 14;

/// The lengths whose ranges a put finds by a walk (`TableLocal::ready`).
pub(super) const RECYCLE_LENGTHS: usize = 16;

/// Ranges of one length ready for reuse, oldest first, each with the epoch
/// it was retired at (`TableLocal::ready`).
pub(super) type ReadyRanges = std::collections::VecDeque<(usize, u64)>;

/// The queue of the length `len`, which is none of `ready`'s: its own past
/// them, the place of a length that has none left, or a new one.
#[cold]
#[inline(never)]
pub(super) fn ready_queue<'a>(
    ready: &'a mut Vec<(usize, ReadyRanges)>,
    more: &'a mut std::collections::BTreeMap<usize, ReadyRanges>,
    len: usize,
) -> &'a mut ReadyRanges {
    if more.contains_key(&len) || ready.len() == RECYCLE_LENGTHS {
        let free = ready.iter().position(|(_, q)| q.is_empty());
        let Some(i) = free.filter(|_| !more.contains_key(&len)) else {
            return more.entry(len).or_default();
        };
        ready[i].0 = len;
        return &mut ready[i].1;
    }
    ready.push((len, ReadyRanges::new()));
    &mut ready.last_mut().expect("just pushed").1
}

impl TableLocal {
    /// `off..off + len` of the value arena, which the chain this writer
    /// just replaced held and nothing names any more, kept for reuse.
    ///
    /// A batch's ranges are tagged by the bump after it, and the pins are
    /// read there: readers pin for each operation, so by the next batch's
    /// reading every reader has moved past this batch's tag, and its ranges
    /// serve the puts of the batch after, two batches behind the writer.
    /// Read where a reuse was refused instead, a batch's ranges were always
    /// tagged after the reading that would have freed them, and the table
    /// grew by a fresh range for every other put with nothing pinned.
    /// `born` is the table's (`MemTable::born`).
    pub(super) fn retire(&mut self, off: usize, len: usize, rd: &Readers, born: u64) {
        self.retired.push((off, len));
        if self.retired.len() >= RECYCLE_BATCH {
            let tag = rd.bump();
            // Read after the bump that makes this batch ready, and so after
            // every swap that retired a range the queues hold: a reader the
            // walk misses pins after the bump, its epoch's load synchronizes
            // with it, and its next load of a head sees the swap, so none
            // of those ranges is one it can reach. A reading taken at a
            // refused reuse instead, before the bump of ranges made ready
            // after it, reused a pinned reader's bytes on the strength of a
            // reading from before its pin.
            self.oldest = rd.oldest_reaching(born);
            self.tags.push_back(tag);
            if self.tags.len() > RECYCLE_KEEP / RECYCLE_BATCH / 2 {
                self.tags.pop_front();
            }
            if self.kept + self.retired.len() > RECYCLE_KEEP {
                self.forget_old();
            }
            self.kept += self.retired.len();
            for (o, l) in self.retired.drain(..) {
                let q = match self.ready.iter().position(|(n, _)| *n == l) {
                    Some(i) => &mut self.ready[i].1,
                    None => ready_queue(&mut self.ready, &mut self.more, l),
                };
                q.push_back((o, tag));
            }
        }
    }

    /// The ready ranges older than the last batches' (`tags`), which are at
    /// least half of those kept, left where they lie: a pass over them once
    /// in as many batches as it leaves room for.
    #[cold]
    #[inline(never)]
    pub(super) fn forget_old(&mut self) {
        let from = self.tags.front().copied().unwrap_or(0);
        let forget = |q: &mut ReadyRanges| {
            q.drain(..q.partition_point(|&(_, tag)| tag < from));
            q.len()
        };
        self.kept = self.ready.iter_mut().map(|(_, q)| forget(q)).sum();
        self.more.retain(|_, q| {
            let n = forget(q);
            self.kept += n;
            n > 0
        });
    }

    /// A range of `len` bytes a reader can no longer be reading, where the
    /// oldest one kept is of that length and every reader has moved past
    /// its epoch.
    /// The last reading of the pins, taken where the ranges were made ready
    /// (`retire`), answers for every range the queues hold.
    pub(super) fn reuse(&mut self, len: usize) -> Option<usize> {
        let Some((_, q)) = self.ready.iter_mut().find(|(n, _)| *n == len) else {
            return self.reuse_more(len);
        };
        let &(off, tag) = q.front()?;
        if tag > self.oldest {
            return None;
        }
        q.pop_front();
        self.kept -= 1;
        Some(off)
    }

    /// `reuse` of a length past the first.
    #[cold]
    #[inline(never)]
    pub(super) fn reuse_more(&mut self, len: usize) -> Option<usize> {
        let q = self.more.get_mut(&len)?;
        let &(off, tag) = q.front()?;
        if tag > self.oldest {
            return None;
        }
        q.pop_front();
        if q.is_empty() {
            self.more.remove(&len);
        }
        self.kept -= 1;
        Some(off)
    }
}

/// A write to a shared table (`MemTable::write_shared`): a put, a tombstone
/// and the value over it; an append, the value at the chain's head; a
/// delete, a tombstone.
#[derive(Clone, Copy)]
pub(super) enum SharedWrite<'a> {
    Put(&'a [u8]),
    Append(&'a [u8]),
    Delete,
}

/// The bytes a shared write lays down: a put's tombstone and value, an
/// append's value, a delete's tombstone, each behind a chunk header.
pub(super) fn shared_chunk_len(w: SharedWrite<'_>) -> usize {
    match w {
        SharedWrite::Put(v) => 2 * CHUNK_HDR + v.len(),
        SharedWrite::Append(v) => CHUNK_HDR + v.len(),
        SharedWrite::Delete => CHUNK_HDR,
    }
}

/// A key's live values copied out of a table that rewrites in place
/// (`MemTable::copy_chain`): the bytes, each value's end, oldest first once
/// the copy is whole.
#[derive(Default)]
pub(super) struct ChainCopy {
    pub(super) bytes: Vec<u8>,
    pub(super) ends: Vec<usize>,
}

impl ChainCopy {
    /// The values as `copy_chain` walked them, newest first, put oldest
    /// first.
    pub(super) fn oldest_first(&mut self) {
        if self.ends.len() < 2 {
            return;
        }
        let mut bytes = Vec::with_capacity(self.bytes.len());
        let mut ends = Vec::with_capacity(self.ends.len());
        for i in (0..self.ends.len()).rev() {
            let start = if i == 0 { 0 } else { self.ends[i - 1] };
            bytes.extend_from_slice(&self.bytes[start..self.ends[i]]);
            ends.push(bytes.len());
        }
        self.bytes = bytes;
        self.ends = ends;
    }

    /// Whether a write may go over what was copied where it lies, of a copy a
    /// tombstone cut or one none did: one put's value
    /// (`MemTable::overwrites`). Any other chain's bytes are written before the
    /// head that names them and never after, so its copy is whole however the
    /// record's lock reads.
    #[inline(always)]
    fn one_put(&self, tomb: bool) -> bool {
        tomb && self.ends.len() == 1
    }

    /// The values, oldest first.
    pub(super) fn values(&self) -> impl DoubleEndedIterator<Item = &[u8]> {
        self.ends.iter().enumerate().map(|(i, &end)| {
            let start = if i == 0 { 0 } else { self.ends[i - 1] };
            &self.bytes[start..end]
        })
    }

    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }
}

/// What a write asks of the key its shared table holds
/// (`MemTable::write_shared_if`).
#[derive(Clone, Copy)]
pub(super) enum Expect<'a> {
    /// That its newest value is this one, or that it has none.
    Newest(Option<&'a [u8]>),
    /// Nothing: the write is laid over whatever the key holds, and the head
    /// of that chain is left here, for its values to be read once the
    /// key's lock is given back (`MemTable::laid_over`).
    Any(&'a std::cell::Cell<u64>),
}

/// One look at a key's chain in the live table (`MemTable::look`): what a
/// read takes the tombstone that masks the older sources from, and the
/// values it hands over after them. The entry names the chain's head as it
/// stood, and nothing behind a head changes, but in a table that rewrites
/// in place, whose chain is copied, and whether a tombstone cut it noted.
/// Looked at once for the mask and again for the values, a read that a put
/// lands inside of answers the replaced values and the new one together,
/// which the key never held. The copy lies behind a pointer, since every
/// read of a chain carries the look and few tables rewrite.
pub(super) struct Look<'a> {
    pub(super) e: Entry<'a>,
    pub(super) copy: Option<Box<(ChainCopy, bool)>>,
}

/// The word a key's chain begins at: its newest chunk's offset plus one, or
/// zero for no chain. In a record's word (`REC_HEAD`), where the chain is one
/// put's over nothing and its value one a lean read copies (`LEAN_COPY`), the
/// value's length stands above the offset beside a mark, so that a read or an
/// overwrite goes to the value's bytes without a look at the chunk's header and
/// another at the tombstone's under it. An entry's word (`Entry`), which other
/// code reads as a number, never carries the mark.
#[derive(Clone, Copy)]
pub(super) struct HeadWord(u64);

impl HeadWord {
    /// The mark, and where the length stands.
    const ONE: u64 = 1 << 63;
    const LEN: u32 = 48;
    const AT: u64 = (1 << HeadWord::LEN) - 1;

    /// The chain at `chunk`, whatever it is.
    #[inline(always)]
    pub(super) fn of(chunk: u64) -> HeadWord {
        debug_assert!(chunk < HeadWord::AT, "an offset of the arena's");
        HeadWord(chunk + 1)
    }

    /// The chain a record is given: `w`, laid at `chunk` over `below`.
    #[inline(always)]
    pub(super) fn laid(chunk: u64, below: u64, w: SharedWrite<'_>) -> HeadWord {
        let at = HeadWord::of(chunk);
        match w {
            SharedWrite::Put(v) if below == NO_CHUNK && v.len() <= LEAN_COPY => {
                HeadWord(at.0 | HeadWord::ONE | (v.len() as u64) << HeadWord::LEN)
            }
            _ => at,
        }
    }

    /// The offset of the chain's newest chunk, or `NO_CHUNK`.
    #[inline(always)]
    pub(super) fn at(self) -> u64 {
        match self.0 & HeadWord::AT {
            0 => NO_CHUNK,
            h => h - 1,
        }
    }

    /// The length of the chain's one value, where the word says it.
    #[inline(always)]
    pub(super) fn one(self) -> Option<usize> {
        let said = self.0 & HeadWord::ONE != 0;
        said.then_some((self.0 & !HeadWord::ONE) as usize >> HeadWord::LEN)
    }
}

// The length stands below the mark.
const _: () = assert!((LEAN_COPY as u64) < 1 << (63 - HeadWord::LEN));

/// Where a `HeadWord` lies.
#[derive(Clone, Copy)]
pub(super) struct HeadCell<'t>(&'t AtomicU64);

impl HeadCell<'_> {
    #[inline(always)]
    pub(super) fn load(self) -> HeadWord {
        HeadWord(self.0.load(AtomicOrdering::Acquire))
    }

    /// The chain moved to `to`, whose chunks are written.
    #[inline(always)]
    pub(super) fn publish(self, to: HeadWord) {
        self.0.store(to.0, AtomicOrdering::Release);
    }
}

/// The words a writer changes one key's chain through (`MemTable::key_cells`).
pub(super) struct KeyCells<'t> {
    pub(super) lock: &'t AtomicU32,
    pub(super) head: HeadCell<'t>,
    pub(super) count: &'t AtomicU32,
}

/// The value a write replaced where it lay, copied out under the key's
/// lock ahead of it, on the caller's frame: up to `LEAN_COPY` bytes, and a
/// read-modify-write writes over none longer.
pub(super) struct Replaced {
    pub(super) frame: [std::mem::MaybeUninit<u8>; LEAN_COPY],
    pub(super) len: usize,
}

impl Replaced {
    #[inline(always)]
    pub(super) fn new() -> Replaced {
        Replaced {
            frame: [std::mem::MaybeUninit::uninit(); LEAN_COPY],
            len: 0,
        }
    }

    /// The `len` bytes at `src` kept.
    ///
    /// # Safety
    /// They are `LEAN_COPY` at most, lie in one live allocation, and
    /// nothing writes them meanwhile: the caller holds the lock their
    /// writers take.
    #[inline(always)]
    pub(super) unsafe fn keep(&mut self, src: *const u8, len: usize) {
        debug_assert!(len <= LEAN_COPY, "a longer value is put beside the old one");
        self.len = len;
        // A plain copy: a reader beside it only reads.
        // SAFETY: the caller's, and the frame holds `LEAN_COPY`.
        unsafe { src.copy_to_nonoverlapping(self.frame.as_mut_ptr() as *mut u8, len) };
    }

    /// The bytes kept.
    #[inline(always)]
    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: `keep` wrote the first `len`.
        unsafe { std::slice::from_raw_parts(self.frame.as_ptr() as *const u8, self.len) }
    }
}

/// What a key held where a read-modify-write put over it
/// (`MemTable::rmw_shared`), for its closure once the key's lock is given
/// back: the values where they lie, newest first, which the put's head no
/// longer names and no write changes, whole under the caller's pin; or the
/// one value the put was written over, copied.
pub(super) struct OldValues<'t> {
    pub(super) live: [std::mem::MaybeUninit<&'t [u8]>; LIVE_SMALL],
    pub(super) n: usize,
    pub(super) over: Option<Replaced>,
}

impl<'t> OldValues<'t> {
    pub(super) fn new() -> OldValues<'t> {
        OldValues {
            live: [std::mem::MaybeUninit::uninit(); LIVE_SMALL],
            n: 0,
            over: None,
        }
    }

    /// The values to `f`, oldest first.
    #[inline(always)]
    pub(super) fn give(&self, f: &mut dyn FnMut(&[u8])) {
        if let Some(v) = &self.over {
            return f(v.bytes());
        }
        for v in self.live[..self.n].iter().rev() {
            // SAFETY: the first `n` are written (`live_small_locked`).
            f(unsafe { v.assume_init() });
        }
    }
}

/// A shared record's chain as the lean path reads it (`MemTable::lean_chain`).
pub(super) enum LeanChain {
    /// A value over a tombstone: its address and length, and whether the
    /// tombstone lies over nothing, as one put's does.
    One(*const u8, usize, bool),
    /// A value over nothing, one append's: its address and length. What the
    /// older sources hold of the key stands before it.
    Alone(*const u8, usize),
    /// A tombstone at the head: no value.
    Deleted,
    /// Anything else, which the layered path reads.
    Other,
}

/// A lean read of the live table (`Reader::read_live_lean`).
pub(super) enum LeanRead {
    /// The key's read, its values given: their count.
    Done(u64),
    /// The live table's one value of the key, of this many bytes, left in the
    /// caller's frame and not given: the older sources' come before it.
    Above(usize),
    /// No record of the key in the live table.
    Absent,
    /// A record the layered path reads.
    General,
}

/// The frame a lean read copies a value into.
pub(super) type LeanFrame = [std::mem::MaybeUninit<u8>; LEAN_COPY];

/// What a lean overwrite made of a key (`MemTable::lean_overwrite`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LeanWrite {
    /// The value written over the key's, the old one given.
    Done,
    /// No record of the key in the live table, nothing read or written.
    Absent,
    /// A record, a shape or a table the layered path writes, nothing read
    /// or written.
    Other,
}

/// The bytes of a value a lean read copies out of a table that rewrites in
/// place, on its frame; a longer value takes the layered path.
pub(super) const LEAN_COPY: usize = 256;

/// The bytes of a record's first value whose lines the lean probe asks for
/// ahead of its key compare (`MemTable::ask_record`).
pub(super) const LEAN_AHEAD: usize = 128;

#[cfg(feature = "testing")]
/// A test's: which of a store's blocks a refusal names
/// (`Db::refuse_blocks`), as the kernel refuses a mapping with memory free.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockSite {
    /// A table's arena block: the value arena's tail, the key arena's, a
    /// run's stream, a copy across a seam's.
    ArenaTail,
    /// A table's slab block: its entries', its write log's, its slim
    /// words'.
    SlabCell,
    /// A table's index: its first at the table's making, and each
    /// doubling.
    IndexDoubling,
    /// Any block mapped on huge pages.
    Huge,
    /// Any block from the allocator.
    Heap,
    /// A scan snapshot's arena block.
    Snapshot,
    /// A segment's ordered-index heads, copied out of their mapping.
    Heads,
    /// Every block of the store.
    Any,
}

#[cfg(feature = "testing")]
impl BlockSite {
    /// The roles and the ways the site names (`blocks::Refusal::arm`).
    pub(super) fn masks(self) -> (u8, u8) {
        let all_ways = blocks::BY_MAP | blocks::BY_HUGE | blocks::BY_HEAP;
        match self {
            BlockSite::ArenaTail => (blocks::FOR_ARENA, all_ways),
            BlockSite::SlabCell => (blocks::FOR_SLAB, all_ways),
            BlockSite::IndexDoubling => (blocks::FOR_INDEX, all_ways),
            BlockSite::Huge => (u8::MAX, blocks::BY_HUGE),
            BlockSite::Heap => (u8::MAX, blocks::BY_HEAP),
            BlockSite::Snapshot => (blocks::FOR_SNAP, all_ways),
            BlockSite::Heads => (blocks::FOR_HEADS, all_ways),
            BlockSite::Any => (u8::MAX, u8::MAX),
        }
    }
}

/// What a conditional write came to (`Reader::put_if`, `Db::put_if`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CondWrite {
    /// The key's newest value was the one expected, and the write was made.
    Applied,
    /// The key's newest value was another, and nothing was written.
    Refused,
    /// A handle's write found a live table that takes none until the `Db`'s
    /// next commit, and nothing was read or written, where a handle's `put`
    /// answers `false` (`Reader::put`): the write is asked again after it.
    Full,
}

/// What `MemTable::write_shared_if` came to.
pub(super) enum SharedIf {
    /// The key was in the table, and the write was checked there.
    Done(CondWrite),
    /// The key was not, and would take this vacant slot.
    Vacant(usize),
}

/// The bits of `Shared::cond_hold`: the two hold points a test may set
/// (`Reader::hold_cond_inserts`, `Reader::hold_rmw_reads`), and the one a
/// write held at either sets while it waits; and the writer's own hold past
/// a seal (`Reader::hold_own_seals`), with the bit it sets while it waits,
/// which the test clears to let it go.
pub(super) const HOLD_COND_INSERT: u8 = 1;
pub(super) const COND_HELD: u8 = 2;
pub(super) const HOLD_RMW_READ: u8 = 4;
pub(super) const HOLD_OWN_SEAL: u8 = 8;
pub(super) const OWN_SEAL_HELD: u8 = 16;
/// The writer's flush held between handing its seal and asking for the
/// drain (`Reader::hold_drain_ask`), with the bit it sets while it waits.
#[cfg(feature = "testing")]
pub(super) const HOLD_DRAIN_ASK: u8 = 32;
#[cfg(feature = "testing")]
pub(super) const DRAIN_ASK_HELD: u8 = 64;

/// A test's: the wait of the holds `Shared::cond_hold` keeps
/// (`Reader::hold_cond`, `Db::hold_own_seal`), while any of `bits` is set.
#[cold]
pub(super) fn cond_hold_wait(h: &std::sync::atomic::AtomicU8, bits: u8) {
    hold_wait(|| h.load(AtomicOrdering::Acquire) & bits != 0);
}

/// A test's: the wait at a hold, a millisecond between its looks at
/// whether it still `holds`.
#[cold]
pub(super) fn hold_wait(holds: impl Fn() -> bool) {
    while holds() {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// What a shared read-modify-write came to (`MemTable::rmw_shared`).
pub(super) enum SharedRmw {
    /// Read and written in the one probe, or not, the table full.
    Whole(bool),
    /// The key's read takes sources past the live table: read and put
    /// apart.
    Spread,
}

impl SharedTable {
    /// A shared table's making of room: the room, or none where there is
    /// none to make; a block refused is kept (`refused`) and answered as
    /// none, the caller marking the table full.
    #[inline]
    pub(super) fn made<T>(&self, r: std::io::Result<Option<T>>) -> Option<T> {
        match r {
            Ok(v) => v,
            Err(e) => {
                self.refuse(e);
                None
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn refuse(&self, e: std::io::Error) {
        let mut r = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        r.get_or_insert_with(|| (e.kind(), e.to_string()));
    }
}

/// What a shared insert at a vacant slot came to.
pub(super) enum SharedInsert {
    Done,
    /// Another writer took the slot first: the probe reads it again.
    Lost,
    Full,
}

/// A value set at most once and never replaced, read without a lock: the
/// cell holds an `Arc`'s raw pointer, set by a compare-and-swap from null,
/// and a thread that loses the race drops its own copy. Not a `OnceLock`,
/// whose initialiser runs under a `Once` a second caller waits on: the
/// first caller may be the niced keeper or a seal on the idle IO class,
/// and a scan must never wait on either.
pub(super) struct SetOnce<T> {
    pub(super) p: AtomicPtr<T>,
    pub(super) _owns: std::marker::PhantomData<std::sync::Arc<T>>,
}

impl<T> SetOnce<T> {
    pub(super) fn new() -> SetOnce<T> {
        SetOnce {
            p: AtomicPtr::new(std::ptr::null_mut()),
            _owns: std::marker::PhantomData,
        }
    }

    pub(super) fn get(&self) -> Option<std::sync::Arc<T>> {
        let p = self.p.load(AtomicOrdering::Acquire);
        if p.is_null() {
            return None;
        }
        // SAFETY: set from `Arc::into_raw` and never replaced, the cell's
        // own count held until the cell drops, and the caller reaches the
        // cell through an owner it holds.
        unsafe {
            std::sync::Arc::increment_strong_count(p);
            Some(std::sync::Arc::from_raw(p))
        }
    }

    /// `v` set unless a value is there already; whether it was.
    pub(super) fn set(&self, v: std::sync::Arc<T>) -> bool {
        let p = std::sync::Arc::into_raw(v) as *mut T;
        match self.p.compare_exchange(
            std::ptr::null_mut(),
            p,
            AtomicOrdering::AcqRel,
            AtomicOrdering::Acquire,
        ) {
            Ok(_) => true,
            Err(_) => {
                // SAFETY: ours, and the cell refused it.
                drop(unsafe { std::sync::Arc::from_raw(p) });
                false
            }
        }
    }
}

impl<T> Drop for SetOnce<T> {
    fn drop(&mut self) {
        let p = *self.p.get_mut();
        if !p.is_null() {
            // SAFETY: the cell's own count, released once.
            drop(unsafe { std::sync::Arc::from_raw(p) });
        }
    }
}

/// A frozen table's snapshots, kept on the table: every entry of it once,
/// in key order, live length and log position zero -- what the seal sorts
/// for its records, what a freeze's carry turns the writer's snapshot
/// into, what a scan over the table would sort. Whoever makes one first
/// sets it here, and every later reader of the table takes it instead of
/// sorting the table again: the table is final, so the order is too.
/// `copied` carries every entry's chain (`Snapshot::from_frozen`), which
/// the seal streams its records from; `sorted` may carry none. Set only on
/// a table nothing writes into any more, and freed with the table.
pub(super) struct FrozenSnaps {
    pub(super) sorted: SetOnce<Snapshot>,
    pub(super) copied: SetOnce<Snapshot>,
}

impl FrozenSnaps {
    pub(super) fn new() -> FrozenSnaps {
        FrozenSnaps {
            sorted: SetOnce::new(),
            copied: SetOnce::new(),
        }
    }

    /// The one with the chains where there is one.
    pub(super) fn best(&self) -> Option<std::sync::Arc<Snapshot>> {
        self.copied.get().or_else(|| self.sorted.get())
    }
}

// SAFETY: the writer-only cells (`retired`, `retired_runs`, and the
// arenas' tails and free lists) are `WriterOnly`, reached only with the
// store's `Writing` proof; the raw pointers they hold are blocks the table
// owns. Everything a reader follows is published with a release store
// after the bytes it names were written, and a shared table's writers meet
// only at atomics and under its locks; see the type's doc.
unsafe impl Sync for MemTable {}
// SAFETY: as `Sync`'s; the blocks are freed by whichever thread drops the
// table, which is by then its one holder.
unsafe impl Send for MemTable {}

pub(crate) use writer_seal::{WriterKey, WriterOnly, Writing};

/// The writer's key, its proof and the cells it opens, in a module of
/// their own: the fields are private to it, so nothing else in `db` can
/// make a proof but through a key (`WriterKey::writing`), nor make a key
/// but by the unsafe constructor, which `tests/source.rs` holds to the
/// two places a store is made (`Db::create`, `Db::open`), nor reach a
/// cell's state but through a proof.
mod writer_seal {
    use std::cell::UnsafeCell;

    /// The store's one writer, as a value: made once a store, with the
    /// `Db` that writes it, and lent as a `Writing` to each operation that
    /// touches a table's writer-only state (`WriterOnly`). Neither copies,
    /// clones nor defaults, so a thread without the `Db` (a `Reader` on
    /// another thread, a shared table's writer) has no way to reach that
    /// state, and the compiler says so.
    ///
    /// Not branded to its store: `r.mem().append(other.wkey.writing(), ..)`
    /// type-checks. What a brand would hold -- one store's key on another
    /// store's table -- needs a key of the other store in the same code,
    /// which only a `Db`'s own methods hold, of their own `Db`; a brand by
    /// type would put a lifetime on `Db` and every table it hands out, and
    /// a brand by a store's number would be a compare on every write.
    pub(crate) struct WriterKey(());

    impl WriterKey {
        /// # Safety
        /// One key a store, held by whatever holds the store's writer, and
        /// the store's tables are written with it and no other: a table's
        /// writer-only state is then touched by one thread at a time, the
        /// one that holds the key.
        pub(crate) unsafe fn new() -> WriterKey {
            WriterKey(())
        }

        /// The proof lent to one operation, for as long as the key is.
        #[inline(always)]
        pub(crate) fn writing(&mut self) -> Writing<'_> {
            Writing(std::marker::PhantomData)
        }
    }

    /// A `WriterKey` lent: zero-sized and costing a call nothing. Each use
    /// of a writer-only cell takes one by value, so a cell's borrow cannot
    /// be taken again inside its own (`Writing::by_ref` holds the one it is
    /// made from for as long as it lives).
    pub(crate) struct Writing<'a>(std::marker::PhantomData<&'a mut WriterKey>);

    impl Writing<'_> {
        /// This proof lent again, for one call, after which it is this
        /// one's.
        #[inline(always)]
        pub(crate) fn by_ref(&mut self) -> Writing<'_> {
            Writing(std::marker::PhantomData)
        }
    }

    #[cfg(test)]
    impl Writing<'static> {
        /// A test's: the proof for a table the test made, where no store
        /// holds a key.
        ///
        /// # Safety
        /// The table is the test's own and written on one thread, and no
        /// two proofs from here are used on one cell at once.
        pub(crate) unsafe fn for_test() -> Writing<'static> {
            Writing(std::marker::PhantomData)
        }
    }

    /// State only the store's writer touches, in a structure readers
    /// share: reached only with the writer's proof (`Writing`), which no
    /// other thread can hold.
    pub(crate) struct WriterOnly<T>(UnsafeCell<T>);

    impl<T> WriterOnly<T> {
        pub(crate) fn new(v: T) -> WriterOnly<T> {
            WriterOnly(UnsafeCell::new(v))
        }

        /// `f` given the state, under the writer's proof, which `f` cannot
        /// use again while it holds the state.
        #[inline(always)]
        pub(crate) fn with<R>(&self, _: Writing<'_>, f: impl FnOnce(&mut T) -> R) -> R {
            // SAFETY: the proof is the one writer's (`WriterKey::new`),
            // moved into this call, so no other borrow of the cell stands
            // while `f` runs: not on another thread, which has no proof,
            // nor in `f`, which cannot make one.
            f(unsafe { &mut *self.0.get() })
        }

        pub(crate) fn get_mut(&mut self) -> &mut T {
            self.0.get_mut()
        }
    }
}

/// A chain chunk whose length word is this is a tombstone: it holds no
/// value, and nothing older than it -- in this chain or in any older
/// source -- is live.
pub(super) const TOMB_LEN: u32 = u32::MAX;
/// A chunk: the previous chunk's offset, the value's length, the value.
pub(super) const CHUNK_HDR: usize = 12;

/// What an entry takes of its table beside its key and its chunks: itself,
/// and its slot in an index no more than half full.
const ENTRY_LAID: usize = std::mem::size_of::<MemEntry>() + 16;
/// A write's word in the log.
const LOGGED: usize = 4;
/// The entries without a chunk a table may hold past as many as hold one:
/// a store that drops small batches makes its table again no oftener than
/// once for so many keys.
pub(super) const HOLLOW_FREE: usize = 64;

/// The holes of dropped batches that stand over a store's partitions
/// (`Db::hole_stands`): entries that hold nothing for one in so many of the
/// partitions' keys, and bytes for one in so many of the seal's threshold.
pub(super) const HOLLOW_SHARE: usize = 100;
pub(super) const HOLE_SHARE: usize = 16;

/// The values of a chain a count walks sooner than ask the entry a second
/// time (`MemTable::chain_counted`).
pub(super) const COUNT_WALKED: u32 = 16;

pub(super) struct MemEntry {
    /// The high half of the key's hash: what the index derives a slot
    /// and its tag from, and what a rebuild reinserts by. The low half
    /// is not kept; the entry is twenty-four bytes, and a load
    /// first-touches each one.
    pub(super) hash: u32,
    pub(super) key_off: u32,
    pub(super) klen: u16,
    /// Offset+1 of this key's newest chunk in `vals`, stored after the
    /// chunk's bytes; 0 = no chunk, which of the published entries only a
    /// key a dropped batch brought has (`MemTable::unlink_staged`).
    pub(super) head: AtomicU64,
    /// The chain's live values, and in `TOMB_BELOW` whether a tombstone
    /// sits in it: the one writer's hashed table keeps the mark
    /// (`MemTable::count_kept`), a shared table does not. One word, so that
    /// the mark costs a write no store of its own.
    pub(super) kept: AtomicU32,
}

/// The mark in `MemEntry::kept` of a chain a tombstone sits in.
pub(super) const TOMB_BELOW: u32 = 1 << 31;

impl MemEntry {
    /// The chain's newest chunk, `NO_CHUNK` for none.
    pub(super) fn chain_head(&self) -> u64 {
        match self.head.load(AtomicOrdering::Acquire) {
            0 => NO_CHUNK,
            h => h - 1,
        }
    }
}

/// An entry as a reader has it, whichever shape the table keeps it in: the
/// chain's head (`NO_CHUNK` for none), the key's span and its chunk count,
/// taken once; the writer's stores go to the fat entry itself
/// (`MemTable::fat`). The lifetime is the table's, as a borrowed entry's
/// was.
#[derive(Clone, Copy)]
pub(super) struct Entry<'a> {
    pub(super) head: u64,
    pub(super) key_off: u32,
    pub(super) klen: u16,
    /// `MemEntry::kept`, read by `Entry::values`.
    pub(super) kept: u32,
    pub(super) _table: std::marker::PhantomData<&'a MemTable>,
}

/// What a point read's tombstone pass found of each source it probed, for
/// the reads after it, which take its answers where they probed every
/// source again: `None` where the pass
/// did not reach a source, and the probe's answer where it did. A piece is
/// known by its place in the read's run of pieces, the first sixty-four.
#[derive(Default)]
pub(super) struct Probed<'a> {
    /// The live table's, its chain looked at once, for the tombstone and
    /// for the values alike (`Look`).
    pub(super) mem: Option<Option<Look<'a>>>,
    pub(super) frozen: [Option<Option<Entry<'a>>>; FROZEN_CAP],
    /// The pieces the pass found without the key: its filter or its index
    /// said no.
    pub(super) absent: u64,
    /// The pieces whose filter and index the pass found the key in.
    pub(super) held: u64,
}

impl Probed<'_> {
    /// For piece `i`: `Some(true)` where the pass found the key there,
    /// `Some(false)` where it found it absent, `None` where it did not ask.
    pub(super) fn piece(&self, i: usize) -> Option<bool> {
        if i >= 64 {
            return None;
        }
        if self.held >> i & 1 == 1 {
            Some(true)
        } else if self.absent >> i & 1 == 1 {
            Some(false)
        } else {
            None
        }
    }
}

impl<'a> Entry<'a> {
    pub(super) fn fat(e: &'a MemEntry) -> Entry<'a> {
        Entry {
            head: e.chain_head(),
            key_off: e.key_off,
            klen: e.klen,
            kept: e.kept.load(AtomicOrdering::Relaxed),
            _table: std::marker::PhantomData,
        }
    }

    pub(super) fn key_len(&self) -> u32 {
        u32::from(self.klen)
    }

    /// The live values of the chain, as the entry counts them.
    pub(super) fn values(&self) -> u32 {
        self.kept & !TOMB_BELOW
    }
}

/// A slim word: the record's stream
/// offset above `SLIM_REC_SHIFT`, the key's length above `SLIM_KLEN_SHIFT`,
/// the value's in the low sixteen bits, or `SLIM_FAT` over the number of
/// the fat entry that holds it.
pub(super) const SLIM_FAT: u64 = 1 << 63;
pub(super) const SLIM_REC_SHIFT: u32 = 32;
pub(super) const SLIM_KLEN_SHIFT: u32 = 16;

/// The slots a table's first index has (`MemTable::new_with`).
pub(super) const INDEX_FIRST_SLOTS: usize = 1024;

/// Whether an index of `slots` slots holding `len` entries is full: past
/// half, where the next put grows it to twice the slots.
#[inline(always)]
pub(super) fn index_full(len: usize, slots: usize) -> bool {
    len * 2 > slots
}

/// The index's slot for a hash, from the half the entry keeps.
pub(super) fn slot_of(hash: u64, mask: usize) -> usize {
    ((hash >> 32) as usize) & mask
}

pub(super) const NO_CHUNK: u64 = u64::MAX;

/// The live chunks of a key a point read holds on its own frame
/// (`MemTable::live_offs_small`).
pub(super) const LIVE_SMALL: usize = 8;

/// The pieces over a range a point read keeps the records of on its own
/// frame (`Reader::read_layers`); a range under more takes the general
/// read. The placed read keeps the records of the pieces that hold the key
/// down to the newest tombstone, and it is that count it bounds
/// (`Reader::read_placed`).
pub(super) const LAYERS_PIECES: usize = 8;

/// The most pieces' filters a placed read asks for ahead of its probes, the
/// newest (`Reader::place`).
pub(super) const PLACED_ASKS: usize = 4 * LAYERS_PIECES;

/// No watermark: every chunk in a chain is visible, committed or not.
pub(super) const SEE_ALL: u64 = u64::MAX;

/// A key's hash under the store's seed (`flatindex::Seed::hash`), taken
/// once by a read for every source it reads: the live and frozen tables,
/// and every segment written under the same seed, which in a store is every
/// segment its open wrote (`Seg::word`).
#[derive(Clone, Copy)]
pub(super) struct KeyWord {
    pub(super) h: u64,
    pub(super) seed: [u64; 2],
}

impl KeyWord {
    /// A call of its own, as FNV-1a's word was (`flatindex::key_hash`):
    /// inlined, it moved its instructions into every caller of the point
    /// read, where a bound for them would hide anything else the read
    /// gained (`scripts/cost-red.sh`, B).
    #[inline(never)]
    pub(super) fn of(seed: &flatindex::Seed, key: &[u8]) -> KeyWord {
        KeyWord {
            h: seed.table_hash(key),
            seed: seed.words(),
        }
    }
}

/// A key's index word under one segment's seed (`Seg::word`): that
/// segment's alone, for its filter, its first slot and its lookup. A read
/// takes it once a segment, where it asks for the segment's first lines,
/// and hands it to each: taken again at the filter and again at the
/// lookup, as it was when keyed hashes came, a read over the pieces the
/// scrambled mixes leave hashed its key 7.75 times at three hundred
/// thousand keys, 147 instructions of its 1,174 where one FNV word had
/// been 55 of 1,025. Under debug assertions, which every test's build
/// has, it remembers its segment, by the blob's id, which no other open
/// blob has, and the segment refuses another's (`Seg::bits`).
#[derive(Clone, Copy)]
pub(super) struct SegWord {
    pub(super) w: crate::flatindex::IndexHash,
    #[cfg(debug_assertions)]
    pub(super) of: u64,
}

/// What a read of a key a shared table does not hold, or does not hold
/// alone, takes to the read below (`Reader::fell`): the key's word under the
/// live table's seed, which the table's probe took, its partition, and its
/// word in that partition, where the store has one.
#[derive(Clone, Copy)]
pub(super) struct Fell {
    pub(super) kw: KeyWord,
    pub(super) at: usize,
    pub(super) part: Option<SegWord>,
}

/// The words of the pieces over a read's range, each taken once under its
/// own segment's seed where the read asks for the segment's first lines
/// (`PieceWords::ask`): those of the newest `PLACED_ASKS` pieces. A piece
/// older than those takes its word where it is probed.
///
/// One store a piece and one load: kept by the pieces whose fences hold
/// the key, a bit a piece, the bookkeeping came to eighteen instructions
/// a piece where the word it saved is nineteen.
pub(super) struct PieceWords {
    /// Newest first: `w[j]` is the word of the `j`-th newest piece,
    /// written for every `j` below `n`.
    pub(super) w: [std::mem::MaybeUninit<SegWord>; PLACED_ASKS],
    pub(super) n: usize,
}

#[cfg(test)]
thread_local! {
    /// The pieces this thread's reads were handed to ask.
    pub(super) static PIECES_ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl PieceWords {
    /// No piece's word yet: what `ask` fills, in place. Made where the
    /// read keeps it and never moved: handed back by value from the
    /// placing, it was copied at every read, a hundred instructions of a
    /// get.
    #[inline(always)]
    pub(super) fn unasked() -> PieceWords {
        PieceWords {
            w: [std::mem::MaybeUninit::uninit(); PLACED_ASKS],
            n: 0,
        }
    }

    /// Takes the words of the newest `PLACED_ASKS` of the pieces `l0`,
    /// which the state holds oldest first, each with the ask for the lines
    /// its probe loads first, the newest piece's first.
    #[inline(always)]
    pub(super) fn ask(&mut self, l0: &[std::sync::Arc<Seg>], key: &[u8]) {
        debug_assert!(self.n == 0, "one read asks its pieces once");
        #[cfg(test)]
        PIECES_ASKED.with(|n| n.set(n.get() + l0.len()));
        let mut n = 0;
        for (seg, w) in l0.iter().rev().zip(self.w.iter_mut()) {
            let word = seg.word(key);
            seg.prefetch_probe(word);
            w.write(word);
            n += 1;
        }
        self.n = n;
    }

    /// `ask`, and the ask of every piece older than it reaches, whose
    /// word is taken again where the piece is probed: the general read's,
    /// which asks every piece over its range.
    #[inline(always)]
    pub(super) fn ask_all(&mut self, l0: &[std::sync::Arc<Seg>], key: &[u8]) {
        self.ask(l0, key);
        for seg in l0.iter().rev().skip(PLACED_ASKS) {
            seg.prefetch_probe(seg.word(key));
        }
    }

    /// The word of `seg`, the `j`-th newest of the pieces `ask` took.
    #[inline(always)]
    pub(super) fn of(&self, j: usize, seg: &Seg, key: &[u8]) -> SegWord {
        if j < self.n {
            // SAFETY: `ask` wrote the first `n`.
            unsafe { self.w[j].assume_init() }
        } else {
            seg.word(key)
        }
    }

    /// `of` where `seg` may hold `key`, by its filter and its fences: the
    /// word its lookup takes.
    ///
    /// The filter first where the word is here: it turns away almost
    /// every key the piece does not hold in a dozen instructions over a
    /// line the ask has sent for, where a fence that is not open is a
    /// compare of the key's bytes, thirty instructions a piece of every
    /// read over a store whose pieces are aligned to its partitions,
    /// every one of which holds the key within its fences. A piece older
    /// than the asks reach is asked its fences first, as it was, since
    /// its word is a hash not yet taken.
    #[inline(always)]
    pub(super) fn held(&self, j: usize, seg: &Seg, key: &[u8]) -> Option<SegWord> {
        if j < self.n {
            // SAFETY: `ask` wrote the first `n`.
            let w = unsafe { self.w[j].assume_init() };
            if seg.filter_may(w) && seg.covers(key) {
                Some(w)
            } else {
                None
            }
        } else if seg.covers(key) {
            let w = seg.word(key);
            if seg.filter_may(w) {
                Some(w)
            } else {
                None
            }
        } else {
            None
        }
    }
}

/// A fixed seed, for the tests' tables and the hashes they hand them.
#[cfg(test)]
pub(super) fn test_seed() -> flatindex::Seed {
    flatindex::Seed::from_words([0x5eed_0001, 0x5eed_0002])
}

/// The live table's hash of `key` in a table under `test_seed`.
#[cfg(test)]
pub(super) fn mem_hash(key: &[u8]) -> u64 {
    test_seed().table_hash(key)
}

/// The hash index: per slot the hash's high half over the entry number
/// plus one, zero vacant, open addressing with linear probing at load
/// <= 0.5, the slot indexed by that same half (`slot_of`), since the
/// half is all an entry keeps and a rebuild reinserts by it. A slot is
/// stored once, with a release, and never moved: growth is a new table. The tag is what keeps a probe from reading an
/// entry it will not match -- the entry is a line of its own, and at
/// thirty million keys the slot and the entry are both misses.
pub(super) struct Index {
    pub(super) slots: Slots,
    pub(super) mask: usize,
}

/// The slots of an index one word of its marks is for (`Index::may_hold`):
/// two bits a slot, four an entry of an index at its half load, where a
/// quarter of the marks are set.
pub(super) const MARKED_SLOTS: usize = 32;
/// The most words of marks an index keeps, half a mebibyte: past a core's own
/// cache a mark is a miss like the slot it stands for, and the reads and
/// inserts of a store of three million keys, four mebibytes of marks, were
/// slower with them than without. In a table past it more of the marks are
/// set, and more reads probe the slots for nothing.
pub(super) const MARK_WORDS: usize = 64 << 10;

/// The marks of an index that keeps none: every key may be held.
static ALL_MARKED: AtomicU64 = AtomicU64::new(u64::MAX);

/// The index's slots: `n` words, zero to begin with, in one block from
/// `blocks::alloc` that goes with the index, and behind them in the same
/// block the words of its marks, where it keeps any.
pub(super) struct Slots {
    pub(super) ptr: *mut AtomicU64,
    pub(super) n: usize,
    /// The marks' words in the block.
    pub(super) own_marks: usize,
    /// The marks a read asks, `mark_bits` and one of them, a power of two:
    /// the block's own, or `ALL_MARKED`.
    pub(super) marks: *const AtomicU64,
    pub(super) mark_bits: usize,
    pub(super) src: blocks::Source,
}

// SAFETY: the words are atomics, read and written through shared
// references, and the block is owned here and freed once, by the drop.
unsafe impl Send for Slots {}
// SAFETY: as `Send`'s.
unsafe impl Sync for Slots {}

impl Slots {
    /// `n` slots and `own_marks` words of marks, none or a power of two. A
    /// block the kernel or the allocator will not give is the error.
    pub(super) fn new(n: usize, own_marks: usize, src: blocks::Source) -> std::io::Result<Slots> {
        let bytes = (n + own_marks) * std::mem::size_of::<AtomicU64>();
        let ptr = src.alloc(bytes, true)? as *mut AtomicU64;
        let mut s = Slots {
            ptr,
            n,
            own_marks,
            marks: &ALL_MARKED,
            mark_bits: 63,
            src,
        };
        if own_marks > 0 {
            assert!(own_marks.is_power_of_two(), "a mark is found by a mask");
            // SAFETY: the words after the slots, in the block made for both.
            s.marks = unsafe { ptr.add(n) };
            s.mark_bits = own_marks * 64 - 1;
        }
        Ok(s)
    }

    /// The block's length.
    pub(super) fn bytes(&self) -> usize {
        (self.n + self.own_marks) * std::mem::size_of::<AtomicU64>()
    }
}

impl std::ops::Deref for Slots {
    type Target = [AtomicU64];
    fn deref(&self) -> &[AtomicU64] {
        // SAFETY: `n` words, zeroed at the allocation (a zero is a valid
        // atomic), owned for the life of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.n) }
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        // SAFETY: allocated by `new` with this length.
        unsafe { self.src.free(self.ptr as *mut u8, self.bytes()) };
    }
}

impl Index {
    pub(super) fn with_slots(n: usize, src: blocks::Source) -> std::io::Result<Index> {
        debug_assert!(n.is_power_of_two());
        Ok(Index {
            slots: Slots::new(n, 0, src)?,
            mask: n - 1,
        })
    }

    /// The index of a shared table of records: `n` slots, and its marks.
    pub(super) fn with_marks(n: usize, src: blocks::Source) -> std::io::Result<Index> {
        debug_assert!(n.is_power_of_two() && n >= MARKED_SLOTS);
        Ok(Index {
            slots: Slots::new(n, (n / MARKED_SLOTS).min(MARK_WORDS), src)?,
            mask: n - 1,
        })
    }

    /// The word of the marks `hash` is in, and its bit there, by the hash's
    /// low half, which no slot is found by.
    #[inline(always)]
    fn mark_of(&self, hash: u64) -> (&AtomicU64, u64) {
        let at = hash as usize & self.slots.mark_bits;
        // SAFETY: a word of the marks, by the mask (`Slots::new`), which live
        // as long as the index's block, or for the process's life.
        let word = unsafe { &*self.slots.marks.add(at / 64) };
        (word, 1 << (at % 64))
    }

    /// Whether the index may name a record of a key of this hash. Where it
    /// may not, it names none: a record is marked before its slot is stored
    /// (`name_record`), and no mark is taken back. The slots are a miss of
    /// their own at every probe once they outgrow a core's cache, and the
    /// marks are a thirty-second of them.
    #[inline(always)]
    pub(super) fn may_hold(&self, hash: u64) -> bool {
        let (word, bit) = self.mark_of(hash);
        word.load(AtomicOrdering::Acquire) & bit != 0
    }

    /// Slot `i`, claimed for a key of this hash, stored naming the key's
    /// record by `low`, its mark first: a thread that finds the record by
    /// its slot, as a second writer of the key does, may then ask the marks
    /// for it.
    #[inline]
    pub(super) fn name_record(&self, i: usize, hash: u64, low: u64) {
        let (word, bit) = self.mark_of(hash);
        if word.load(AtomicOrdering::Relaxed) & bit == 0 {
            word.fetch_or(bit, AtomicOrdering::Release);
        }
        self.slots[i].store((hash & !0xffff_ffff) | low, AtomicOrdering::Release);
        #[cfg(test)]
        shared_table::record_named();
    }

    pub(super) fn word(hash: u64, id: usize) -> u64 {
        (hash & !0xffff_ffff) | (id as u64 + 1)
    }

    /// Every slot of `old` in use, put in this index of more slots with
    /// nothing in it; how many those were. A slot holds the half of the hash
    /// that finds one, so no entry is read, and slots taken in `old`'s order
    /// go into this index in as many runs forward as it is times the size,
    /// where entries taken in theirs go anywhere in it. The slots in use are
    /// gathered first, a few cache lines at a time and by no branch: near half
    /// of them are, in no order a processor can guess.
    pub(super) fn fill_from(&self, old: &Index) -> usize {
        let mut words = [0u64; 256];
        let mut moved = 0;
        for slots in old.slots.chunks(words.len()) {
            let mut n = 0;
            for slot in slots {
                let word = slot.load(AtomicOrdering::Relaxed);
                words[n] = word;
                n += usize::from(word != 0);
            }
            for &word in &words[..n] {
                let mut i = slot_of(word, self.mask);
                while self.slots[i].load(AtomicOrdering::Relaxed) != 0 {
                    i = (i + 1) & self.mask;
                    crate::flatindex::count_step(crate::flatindex::Steps::Live);
                }
                self.slots[i].store(word, AtomicOrdering::Relaxed);
            }
            moved += n;
        }
        moved
    }
}

/// A block of the arena (`ByteArena`), as the shift of an offset that finds
/// it: four megabytes.
pub(super) const ARENA_SHIFT: u32 = 22;
/// A recycled record stream's block: two megabytes, what the kernel can back
/// with one page (`blocks::BlockPool::stock`). A block
/// is used again once the device has taken what it held, so the stream runs
/// in a few of them where the device keeps up with the writer, and in as
/// many as it takes where it does not, to the run's seal. The arena addresses
/// four gigabytes of one run in them.
pub(super) const STREAM_SHIFT: u32 = 21;
/// A stream's end, in blocks (`flatindex::MAX_RECS`): a marker past it, in a
/// block of its own (`ByteArena::mark_past_end`), is within what an offset and
/// a segment's records reach.
const STREAM_END: usize = flatindex::MAX_RECS >> STREAM_SHIFT;
const _: () = assert!(
    STREAM_END < ARENA_BLOCKS
        && (STREAM_END << STREAM_SHIFT) + DIRECT_MARK_LEN <= flatindex::MAX_RECS
);
/// What of a fresh block of a record stream is given its pages in one call
/// (`ByteArena::pages_to`).
pub(super) const STREAM_STEP: usize = 64 << 10;
/// How far before its block's end a record stream's writer makes the next
/// block, where that is one page and so one wait (`ByteArena::next_ahead`). A
/// commit that ends a block ends a write piece too, and pays for its write: a
/// quarter of a piece before, the wait falls to a commit of its own. With both
/// in one, the longest commits of a load were 17 to 38% longer than
/// eee5b8bca's on AMD's processors (`PERF_BASE=eee5b8bca sh
/// bench/scripts/duet.sh all supdb-ingest:load:100000` at 8a6784210).
pub(super) const STREAM_AHEAD: usize = 256 << 10;
/// A streamed table reading its keys in place marks an entry whose key is a copy in `keys` after all -- one that
/// straddles two of the stream's blocks, or sits past two gigabytes of the
/// run -- by this bit in its key offset, which no stream offset below it
/// carries.
pub(super) const KEYS_BIAS: u32 = 1 << 31;
/// Blocks an arena can address: sixteen gigabytes of the plain size.
pub(super) const ARENA_BLOCKS: usize = 1 << 12;

/// `ByteArena::top` of a new arena: every block one addresses.
#[cfg(not(test))]
pub(super) fn arena_top() -> usize {
    ARENA_BLOCKS
}

#[cfg(test)]
pub(super) use table_ends::arena_top;

/// The refusal of a write that finds a table at the end of what it
/// addresses: a batch's own doing, since a table is replaced at a commit
/// long before.
#[cold]
#[inline(never)]
pub(super) fn past_a_table() -> std::io::Error {
    misuse("a batch of more keys, bytes or writes than one memtable addresses: commit it in parts")
}

/// The most bytes of a store's mapped blocks its tables gave back that it
/// keeps for its next tables instead of unmapping (`blocks::BlockPool`,
/// `Options::block_pool`). A table's blocks are mapped fresh and every
/// page of them faults at its first touch, so the next table after a seal
/// faulted once every twenty updates or so of a write mix and the update
/// paid it; the table after a seal asks for the lengths the one before
/// gave back, so a pool of two tables' blocks gives it pages already
/// touched. The pool keeps nothing while the store is out of core and
/// gives back what it holds as the gate leaves the raw form.
pub(super) const BLOCK_POOL_BYTES: usize = 64 << 20;

/// Bytes in blocks that never move. A block is `block_len()` bytes, or
/// a value's own size when the value is larger; a reservation never
/// straddles two, so the tail steps to a fresh block when one will not
/// hold it. Offsets are logical, block number times the block size plus
/// the place inside, so an offset finds its block with a shift.
///
/// The fields' order is fixed: the block pointers sixteen bytes in, where
/// the compiler laid them before the source carried a table's charge. Left
/// to it, the larger source moved the pointers to the arena's first word,
/// and every hot path that reserves and then writes (`push_record`,
/// `copy_key`, `push_tomb_chunk`) kept the arena's address in a register
/// of its own across the reservation, one to five instructions a record.
#[repr(C)]
pub(super) struct ByteArena {
    pub(super) used: AtomicUsize,
    /// A shared table's (`Options::shared_writers`): the arena's end, which
    /// every writer claims its strides from (`claim_stride`), where a
    /// single writer's tail is `tail`.
    pub(super) shared_tail: AtomicUsize,
    pub(super) blocks: Box<[AtomicPtr<u8>]>,
    /// Each block's length, which it is freed by: no less than the bytes of the
    /// arena in it, and more for one made longer (`Source::alloc_led`).
    pub(super) caps: Box<[AtomicUsize]>,
    /// Writer-only: the tail, and the blocks recycled (`ArenaTail`).
    pub(super) tail: WriterOnly<ArenaTail>,
    /// Shared: the leading blocks made before any writer reserved
    /// (`MemTable::populate_shared`, `MemTable::paged`), each for a block's
    /// bytes. A range of over half a block starts past them: it takes one
    /// allocation over block-aligned blocks of its own, which a block made
    /// ahead is not.
    pub(super) made_ahead: AtomicUsize,
    /// Where the blocks come from: mapped from the kernel, and the store's
    /// pool (`BLOCK_POOL_BYTES`).
    pub(super) src: blocks::Source,
    /// The block's size, as a shift: `ARENA_SHIFT` for a table's arenas,
    /// `STREAM_SHIFT` for a record stream whose blocks are recycled once
    /// the file holds them (`recycle_below`), where a smaller block is a
    /// smaller ring. Every offset finds its block by it.
    pub(super) shift: u32,
    /// The blocks the arena may make: `ARENA_BLOCKS`, or fewer where an
    /// offset into it is kept in a narrower word (`ending_at`).
    pub(super) top: usize,
}

#[derive(Default)]
pub(super) struct ArenaTail {
    pub(super) at: usize,
    pub(super) block_end: usize,
    pub(super) next_block: usize,
    /// The tail's block: its logical start.
    pub(super) block_start: usize,
    /// `reserve_contig` alone: where the pages of the tail's block end that
    /// need no making, or before them where the next block is to be made
    /// (`ByteArena::next_ahead`).
    pub(super) ready: usize,
    /// `reserve_contig` alone: all of the tail's block has its pages, being
    /// one page or used before.
    pub(super) whole: bool,
    /// `reserve_contig` alone: the blocks mapped fresh that the tail has not
    /// entered yet.
    pub(super) fresh: Vec<usize>,
    /// Blocks below this were offered to `recycle_below` already.
    pub(super) recycled: usize,
    /// Blocks taken out of the arena under an epoch, their memory handed
    /// out again by `block_at` once every reader pinned at or before that
    /// epoch has left (`recycle_below`), and the memory so reclaimed and
    /// waiting.
    pub(super) retired: Vec<(u64, *mut u8)>,
    pub(super) free: Vec<*mut u8>,
}

impl ByteArena {
    pub(super) fn new(src: blocks::Source) -> ByteArena {
        ByteArena::with_shift(ARENA_SHIFT, src)
    }

    /// An arena of blocks of `1 << shift` bytes.
    pub(super) fn with_shift(shift: u32, src: blocks::Source) -> ByteArena {
        ByteArena {
            blocks: (0..ARENA_BLOCKS)
                .map(|_| AtomicPtr::new(std::ptr::null_mut()))
                .collect(),
            caps: (0..ARENA_BLOCKS).map(|_| AtomicUsize::new(0)).collect(),
            tail: WriterOnly::new(ArenaTail::default()),
            used: AtomicUsize::new(0),
            shift,
            src,
            shared_tail: AtomicUsize::new(0),
            made_ahead: AtomicUsize::new(0),
            top: arena_top(),
        }
    }

    /// The arena with no offset at or past `end`, a key arena's: an entry
    /// names its key by a `u32`, less the bit that marks a copy where the
    /// table's keys are read in its stream (`KEYS_BIAS`).
    pub(super) fn ending_at(mut self, end: usize) -> ByteArena {
        self.top = self.top.min(end >> self.shift);
        self
    }

    /// Shared: `n` contiguous bytes in one block, from the stride the
    /// writer `stride` holds, or from a fresh one where it has no room
    /// (`claim_stride`). `None`, with nothing laid, where the table is full, and
    /// where the kernel or the allocator will not give a block, the error handed
    /// to `refused`: the refusal is in the claim, which makes the blocks, and the
    /// fast path asks nothing of it.
    pub(super) fn reserve_shared(
        &self,
        stride: &mut Stride,
        n: usize,
        cap: usize,
        refused: impl FnOnce(std::io::Error),
    ) -> Option<usize> {
        // The second test is of a reservation of nothing, as in `fits`.
        if stride.at + n <= stride.end && stride.at < stride.end {
            let off = stride.at;
            stride.at += n;
            return Some(off);
        }
        self.claim_stride(stride, n, cap).unwrap_or_else(|e| {
            refused(e);
            None
        })
    }

    /// `reserve_shared` where the writer's stride has no room: a stride claimed
    /// from the arena's end, with the `n` bytes first in it. It is as long as
    /// what the writer has claimed there so far (`Stride`), `n` at the least and
    /// `SHARED_STRIDE` at the most, in whole lines, so that no line is two
    /// writers'. `None`, with nothing claimed, where it would begin at `cap` or
    /// past it, or at the end of what the arena addresses, which fills a table
    /// as its cap does; or where the table's blocks are at the top its room gave
    /// it (`Charge::spent`) with `SEAL_CAP_FLOOR` in it: the commit that seals it
    /// there may be waiting for the table before it to land, and the other
    /// writers are not. A stride never runs across a block: it ends where its
    /// block does, or begins with the next, the bytes before that left unused,
    /// where `n` does not fit in the block. A range of over half a block takes
    /// block-aligned blocks of its own. Where a block is refused, the stride's
    /// bytes are claimed and left unused, as a stride's tail is.
    ///
    /// Out of line, so that a write with room in its stride keeps its registers.
    #[cold]
    #[inline(never)]
    fn claim_stride(
        &self,
        stride: &mut Stride,
        n: usize,
        cap: usize,
    ) -> std::io::Result<Option<usize>> {
        let mut cur = self.shared_tail.load(AtomicOrdering::Relaxed);
        if cur >= cap || (cur >= SEAL_CAP_FLOOR && self.src.spent()) {
            return Ok(None);
        }
        let block = self.block_len();
        if n > block / 2 {
            return self.reserve_shared_large(n);
        }
        let need = n.next_multiple_of(64);
        let want = stride.claimed.clamp(need, SHARED_STRIDE.max(need));
        loop {
            let left = block - (cur & (block - 1));
            let (at, len) = if need <= left {
                (cur, want.min(left))
            } else {
                (cur + left, want)
            };
            let b = at >> self.shift;
            if at >= cap || b >= self.top {
                return Ok(None);
            }
            match self.shared_tail.compare_exchange_weak(
                cur,
                at + len,
                AtomicOrdering::Relaxed,
                AtomicOrdering::Relaxed,
            ) {
                Ok(_) => {
                    self.install_shared(b, block)?;
                    *stride = Stride {
                        at: at + n,
                        end: at + len,
                        claimed: stride.claimed + len,
                    };
                    return Ok(Some(at));
                }
                Err(now) => cur = now,
            }
        }
    }

    /// Shared: `reserve_shared` at an offset that is a multiple of eight, for
    /// a record whose words are atomics. A stride starts on a line, so the
    /// round up within one is all it takes.
    pub(super) fn reserve_shared_aligned(
        &self,
        stride: &mut Stride,
        n: usize,
        cap: usize,
        refused: impl FnOnce(std::io::Error),
    ) -> Option<usize> {
        stride.at = stride.at.next_multiple_of(8).min(stride.end);
        self.reserve_shared(stride, n, cap, refused)
    }

    /// Shared: `n` bytes over block-aligned blocks of their own, the first
    /// block's allocation holding them all as `reserve` makes a block for a
    /// value larger than one; none, with nothing claimed, where they would
    /// pass the end of what the arena addresses.
    pub(super) fn reserve_shared_large(&self, n: usize) -> std::io::Result<Option<usize>> {
        let block = self.block_len();
        let len = n.div_ceil(block) * block;
        let ahead = self.made_ahead.load(AtomicOrdering::Acquire);
        let mut cur = self.shared_tail.load(AtomicOrdering::Relaxed);
        loop {
            // Past the blocks made ahead, which are a block each.
            let start = cur.div_ceil(block).max(ahead) * block;
            let b = start >> self.shift;
            if b + len / block > self.top {
                return Ok(None);
            }
            match self.shared_tail.compare_exchange_weak(
                cur,
                start + len,
                AtomicOrdering::Relaxed,
                AtomicOrdering::Relaxed,
            ) {
                Ok(_) => {
                    self.install_shared(b, len)?;
                    return Ok(Some(start));
                }
                Err(now) => cur = now,
            }
        }
    }

    /// Shared: block `b` made with `cap` bytes where no writer has made it,
    /// the first writer's installed by compare-and-swap and a loser's given
    /// back. Every writer of a block asks for the same `cap`: a stride's
    /// block is a block, and a large range's blocks are its claimant's.
    pub(super) fn install_shared(&self, b: usize, cap: usize) -> std::io::Result<()> {
        if !self.blocks[b].load(AtomicOrdering::Acquire).is_null() {
            return Ok(());
        }
        let p = self.src.alloc(cap, false)?;
        self.caps[b].store(cap, AtomicOrdering::Release);
        if self.blocks[b]
            .compare_exchange(
                std::ptr::null_mut(),
                p,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            )
            .is_err()
        {
            // SAFETY: ours, just allocated with this length and published
            // nowhere.
            unsafe { self.src.free(p, cap) };
        }
        Ok(())
    }

    /// Shared: the bytes the arena's end has reached.
    pub(super) fn shared_used(&self) -> usize {
        self.shared_tail.load(AtomicOrdering::Relaxed)
    }

    /// A block's bytes.
    #[inline]
    pub(super) fn block_len(&self) -> usize {
        1 << self.shift
    }

    /// The bytes reserved and the bytes of the blocks allocated for them,
    /// for `Reader::memory_census`.
    pub(super) fn census(&self) -> (u64, u64) {
        let cap: usize = self
            .blocks
            .iter()
            .zip(self.caps.iter())
            .filter(|(p, _)| !p.load(AtomicOrdering::Relaxed).is_null())
            .map(|(_, c)| c.load(AtomicOrdering::Relaxed))
            .sum();
        (self.used() as u64, cap as u64)
    }

    /// Writer: every block whose bytes lie wholly below `off` taken out
    /// of the arena -- its pointer nulled, so a reader finds the block
    /// gone and reads the bytes where the writer has put them meanwhile,
    /// the run's file -- under a fresh epoch, and the blocks taken out
    /// under an epoch no reader is pinned at or before handed to the free
    /// list for `block_at`. The tail's block is never taken. A reader
    /// that loaded a block's pointer before it was nulled is pinned at an
    /// epoch below the one the block was retired under, and the block's
    /// memory is reused only past every such pin, so nothing a reader can
    /// hold moves under it. `born` is the table's (`MemTable::born`).
    pub(super) fn recycle_below(
        &self,
        w: Writing<'_>,
        off: usize,
        rd: &Readers,
        born: u64,
    ) -> usize {
        self.tail.with(w, |t| self.recycle_tail(t, off, rd, born))
    }

    pub(super) fn recycle_tail(
        &self,
        t: &mut ArenaTail,
        off: usize,
        rd: &Readers,
        born: u64,
    ) -> usize {
        let last = (off >> self.shift).min(t.block_start >> self.shift);
        let mut taken = 0usize;
        let retired = &mut t.retired;
        if t.recycled < last {
            let mut ptrs = Vec::new();
            for b in t.recycled..last {
                let p = self.blocks[b].swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
                if !p.is_null() {
                    debug_assert_eq!(
                        self.caps[b].load(AtomicOrdering::Relaxed),
                        self.block_len(),
                        "a recycled arena's blocks are plain"
                    );
                    ptrs.push(p);
                }
            }
            t.recycled = last;
            if !ptrs.is_empty() {
                // The epoch after the pointers went: a reader pinned from
                // here on finds every one of them null.
                let tag = rd.bump();
                taken = ptrs.len();
                retired.extend(ptrs.into_iter().map(|p| (tag, p)));
            }
        }
        if !retired.is_empty() {
            let oldest = rd.oldest_reaching(born);
            let free = &mut t.free;
            retired.retain(|&(tag, p)| {
                if tag <= oldest {
                    free.push(p);
                    false
                } else {
                    true
                }
            });
        }
        taken
    }

    /// The bytes at `off`, or `None` for a block recycled
    /// (`recycle_below`): the caller then reads them from the file.
    pub(super) fn try_slice(&self, off: usize, len: usize) -> Option<&[u8]> {
        let b = off >> self.shift;
        let w = off & (self.block_len() - 1);
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        if p.is_null() {
            return None;
        }
        assert!(
            w + len <= self.caps[b].load(AtomicOrdering::Acquire),
            "memtable arena: a read past its block"
        );
        // SAFETY: inside a block the writer published and has not freed:
        // a recycled block's memory is reused only past every reader
        // pinned when its pointer went, and this reader is pinned.
        Some(unsafe { std::slice::from_raw_parts(p.add(w), len) })
    }

    /// Writer: `n` contiguous bytes, at the offset returned, where `room`
    /// has made room for them: the tail's block is made there, before the
    /// write's log append, so a block the kernel refuses refuses the write
    /// with nothing of it taken, and nothing after the append can fail.
    // Out of line as the base left it (bd8ef95), for the cost gate's
    // count by function: a shape held for the count, not a measured
    // choice.
    #[inline(never)]
    pub(super) fn reserve(&self, w: Writing<'_>, n: usize) -> usize {
        self.tail.with(w, |t| self.reserve_tail(t, n))
    }

    /// Whether `n` bytes fit at the tail with no block made. A reservation
    /// of nothing, the empty key's, does not fit where the tail is at its
    /// block's end, an arena with no block yet among them: the offset
    /// returned names a block, and the one past the end is not made
    /// (`reserve_contig` is guarded the same way).
    #[inline(always)]
    pub(super) fn fits(t: &ArenaTail, n: usize) -> bool {
        t.at + n <= t.block_end && t.at < t.block_end
    }

    /// Writer: room for a reservation of `n` bytes (`reserve`): the next
    /// block made where the tail's will not hold them, or the error of the
    /// block the kernel or the allocator will not give, or of one past what
    /// the arena addresses (`past_a_table`), with nothing taken.
    #[inline(always)]
    pub(super) fn room(&self, w: Writing<'_>, n: usize) -> std::io::Result<()> {
        self.tail.with(w, |t| {
            if Self::fits(t, n) {
                return Ok(());
            }
            self.grow_tail(t, n)
        })
    }

    /// Writer: whether reservations of `n` bytes together are sure to fit
    /// below the arena's end. Of two blocks in a row the second's first
    /// range did not fit in the first, and a range of over a block takes its
    /// length rounded up behind a block it may leave near empty: three
    /// blocks for each block of bytes at the most.
    pub(super) fn takes(&self, w: Writing<'_>, n: usize) -> bool {
        self.tail.with(w, |t| {
            Self::fits(t, n) || t.next_block + 3 * (n >> self.shift) + 3 <= self.top
        })
    }

    /// The tail stepped to a fresh block that holds `n` bytes.
    #[cold]
    #[inline(never)]
    pub(super) fn grow_tail(&self, t: &mut ArenaTail, n: usize) -> std::io::Result<()> {
        let b = t.next_block;
        let cap = self.block_len().max((n + 63) & !63);
        if b + cap.div_ceil(self.block_len()) > self.top {
            return Err(past_a_table());
        }
        // A block past the plain size is one value's alone: its
        // offsets past the first plain block's end name slots that
        // are not published (`block` looks an offset's block up by
        // its shift), so the next reservation, however small, steps
        // to a fresh block and never takes the room its rounding left.
        let room = if cap > self.block_len() { n } else { cap };
        // Not zeroed: a byte is read only past a write that covered
        // it, and zeroing a fresh table's first blocks -- eleven
        // megabytes with the slabs -- cost its first write 3.7 ms,
        // which was 3x of ycsb-B at ten thousand keys. Freed by `Drop`.
        let p = self.src.alloc(cap, false)?;
        self.caps[b].store(cap, AtomicOrdering::Release);
        self.blocks[b].store(p, AtomicOrdering::Release);
        t.at = b << self.shift;
        t.block_end = t.at + room;
        t.next_block = b + cap.div_ceil(self.block_len());
        t.block_start = t.at;
        Ok(())
    }

    pub(super) fn reserve_tail(&self, t: &mut ArenaTail, n: usize) -> usize {
        debug_assert!(
            Self::fits(t, n),
            "memtable arena: a reservation with no room made for it (`room`)"
        );
        let off = t.at;
        t.at += n;
        // One writer, so a load and a store: the locked add was twenty
        // cycles a reservation, three or four a put.
        self.used.store(
            self.used.load(AtomicOrdering::Relaxed) + n,
            AtomicOrdering::Relaxed,
        );
        off
    }

    /// Writer: `n` bytes at the tail as `reserve`, except that the range
    /// may run across blocks, so the arena's offsets are one unbroken
    /// stream -- a stream of the segment's records, laid out as the file
    /// takes them, has no gap at a block's end. Every block this makes is
    /// `self.block_len()` bytes exactly, so an offset finds its block with the
    /// shift as before, and a block a rewind left behind is taken up
    /// again; a range that straddles is written with `write_contig` and
    /// read a block at a time, since `slice` lends from one block. An
    /// arena is reserved from by this or by `reserve`, never both.
    /// A block the kernel or the allocator will not give is the error,
    /// with the tail where it was: the blocks made before it stay
    /// published past the tail, where a rewind leaves its blocks, and the
    /// next reservation takes them up (`block_at`).
    // Out of line as the base left it (bd8ef95), for the cost gate's
    // count by function: a shape held for the count, not a measured
    // choice.
    #[inline(never)]
    pub(super) fn reserve_contig(&self, w: Writing<'_>, n: usize) -> std::io::Result<usize> {
        self.tail.with(w, |t| self.reserve_contig_tail(t, n))
    }

    /// Writer: the place of a run's marker, `n` bytes behind the records its
    /// commit is of, which `reserve_contig` refused with `e`. A stream they
    /// fill to its end, or to less than a marker from it, has the place past
    /// the end, in a block that holds nothing else: the records are taken,
    /// and no later call could make room for what commits them.
    #[cold]
    #[inline(never)]
    pub(super) fn mark_past_end(
        &self,
        w: Writing<'_>,
        n: usize,
        e: std::io::Error,
    ) -> std::io::Result<usize> {
        self.tail.with(w, |t| {
            let b = self.top;
            // A block the kernel refused is one before the end, and behind
            // the marker's own nothing is taken that wants another.
            if t.next_block != b {
                return Err(e);
            }
            self.block_at(t, b)?;
            t.fresh.retain(|&f| f != b);
            let (off, start) = (t.at, b << self.shift);
            let end = off + n;
            if t.block_end > 0 {
                t.at = t.block_end;
                self.pages_to(t);
            }
            (t.block_start, t.block_end, t.next_block) = (start, end, b + 1);
            (t.at, t.ready, t.whole) = (end, end, true);
            self.used.fetch_add(n, AtomicOrdering::Relaxed);
            Ok(off)
        })
    }

    pub(super) fn reserve_contig_tail(
        &self,
        t: &mut ArenaTail,
        n: usize,
    ) -> std::io::Result<usize> {
        let off = t.at;
        if t.at + n <= t.ready && t.ready > 0 {
            t.at += n;
        } else {
            self.contig_past(t, n)?;
        }
        // One writer, so a load and a store: the locked add was twenty
        // cycles a reservation, three or four a put.
        self.used.store(
            self.used.load(AtomicOrdering::Relaxed) + n,
            AtomicOrdering::Relaxed,
        );
        Ok(off)
    }

    /// Writer: the tail moved over `n` bytes that end past `ready`, through
    /// the blocks they run into, each given its pages as far as the tail goes
    /// in it (`pages_to`).
    #[cold]
    #[inline(never)]
    fn contig_past(&self, t: &mut ArenaTail, n: usize) -> std::io::Result<()> {
        let room = t.block_end - t.at;
        if n <= room && t.block_end > 0 {
            t.at += n;
            self.pages_to(t);
            return Ok(());
        }
        let mut left = n - room;
        self.contig_blocks(t, left)?;
        if t.block_end > 0 {
            t.at = t.block_end;
            self.pages_to(t);
        }
        loop {
            let b = t.next_block;
            t.block_start = b << self.shift;
            t.block_end = t.block_start + self.block_len();
            t.next_block = b + 1;
            let fresh = t.fresh.iter().position(|&f| f == b);
            t.whole = fresh.is_none();
            if let Some(i) = fresh {
                t.fresh.swap_remove(i);
            }
            t.ready = t.block_start;
            t.at = t.block_start + left.min(self.block_len());
            self.pages_to(t);
            if left <= self.block_len() {
                return Ok(());
            }
            left -= self.block_len();
        }
    }

    /// Writer: a fresh block's pages made as far as the tail has come, a
    /// `STREAM_STEP` in one call where each was a fault of its own at its
    /// first byte; all of them where the kernel gave one page for the block. A
    /// run keeps its blocks until the device has their bytes
    /// (`recycle_below`), so a load writes most of its records to fresh ones.
    fn pages_to(&self, t: &mut ArenaTail) {
        if t.at <= t.ready {
            return;
        }
        let ahead = self.ahead_at(t);
        if t.at > ahead && t.ready <= ahead {
            self.next_ahead(t);
        }
        if !t.whole {
            let step = Self::step(t);
            t.ready = step.end;
            if !self.src.mapped || self.block_len() < blocks::MAP_FROM || step.is_empty() {
                return;
            }
            let p = self.blocks[t.block_start >> self.shift].load(AtomicOrdering::Relaxed);
            // SAFETY: inside the tail's block, and past every range reserved
            // in it before this one (`step`), so nobody's bytes yet.
            t.whole = unsafe { self.make(p, step.start - t.block_start..step.end - t.block_start) };
        }
        if t.whole {
            t.ready = if t.at > ahead { t.block_end } else { ahead };
        }
    }

    /// Where in the tail's block the next one is made: `STREAM_AHEAD` before
    /// its end where that is one page, and at its end, by the reservation that
    /// runs into it, where it comes a step at a time.
    fn ahead_at(&self, t: &ArenaTail) -> usize {
        if self.src.large(self.block_len()) {
            t.block_end - STREAM_AHEAD
        } else {
            t.block_end
        }
    }

    /// Writer: the block after the tail's made, and its one page with it. One
    /// refused is asked for again at the tail's block's end, whose
    /// reservation answers for it.
    fn next_ahead(&self, t: &mut ArenaTail) {
        let b = t.next_block;
        if b >= self.top || !self.blocks[b].load(AtomicOrdering::Acquire).is_null() {
            return;
        }
        let Ok(p) = self.block_at(t, b) else {
            return;
        };
        // SAFETY: a block just made, which the tail has not come to.
        if t.fresh.last() == Some(&b) && unsafe { self.make(p, 0..STREAM_STEP) } {
            t.fresh.pop();
        }
    }

    /// Writer: the pages of `at` in the block at `p` made, and whether all of
    /// the block's came with its first, which is asked where the block is
    /// mapped for one page alone.
    ///
    /// # Safety
    ///
    /// `at` is inside the block, and holds nobody's bytes.
    unsafe fn make(&self, p: *mut u8, at: std::ops::Range<usize>) -> bool {
        let first =
            (at.start == 0 && self.src.large(self.block_len())).then(std::time::Instant::now);
        // SAFETY: the caller's.
        unsafe { blocks::populate_write(p.add(at.start), at.len()) };
        first.is_some_and(|since| self.src.came_whole(p, self.block_len(), since.elapsed()))
    }

    /// The pages `pages_to` makes for a tail past `ready`: from there to the
    /// end of the step the tail is in, less the arena's first step, since a
    /// run of a few records touches a page or two.
    pub(super) fn step(t: &ArenaTail) -> std::ops::Range<usize> {
        let end = t.at.next_multiple_of(STREAM_STEP).min(t.block_end);
        t.ready.max(STREAM_STEP.min(end))..end
    }

    /// Writer: the blocks past the tail's that `left` bytes run into made,
    /// before the tail moves into any of them, so a block refused leaves
    /// the tail where it was.
    #[cold]
    #[inline(never)]
    pub(super) fn contig_blocks(&self, t: &mut ArenaTail, mut left: usize) -> std::io::Result<()> {
        let mut b = t.next_block;
        loop {
            if b >= self.top {
                return Err(past_a_table());
            }
            self.block_at(t, b)?;
            if left <= self.block_len() {
                return Ok(());
            }
            left -= self.block_len();
            b += 1;
        }
    }

    /// Writer: block `b`, a plain `self.block_len()` one: the one there if a
    /// rewind left it, else allocated and published. A block the kernel or
    /// the allocator will not give is the error.
    pub(super) fn block_at(&self, t: &mut ArenaTail, b: usize) -> std::io::Result<*mut u8> {
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        if !p.is_null() {
            debug_assert_eq!(
                self.caps[b].load(AtomicOrdering::Relaxed),
                self.block_len(),
                "a contiguous arena's blocks are plain"
            );
            return Ok(p);
        }
        // A block given back by `recycle_below` first: its pages were
        // touched already, and a fresh page costs this host up to tens of
        // microseconds at its first touch.
        let p = match t.free.pop() {
            Some(p) => p,
            // Freed by `Drop`. One of the pool's is taken to be in memory
            // (`Source::alloc_told`): a run's helper puts the next ones there
            // (`HelperShared::stock`).
            // A run that filled its first block is taken to fill the next; the
            // first may hold a few records and no more.
            None => {
                let (p, fresh) = self.src.alloc_told(self.block_len(), b > 0)?;
                if fresh {
                    t.fresh.push(b);
                }
                p
            }
        };
        self.caps[b].store(self.block_len(), AtomicOrdering::Release);
        self.blocks[b].store(p, AtomicOrdering::Release);
        Ok(p)
    }

    /// Writer: `bytes` at `off`, across blocks where the range straddles.
    pub(super) fn write_contig(&self, off: usize, bytes: &[u8]) {
        let mut at = off;
        let mut rest = bytes;
        while !rest.is_empty() {
            let part = rest
                .len()
                .min(self.block_len() - (at & (self.block_len() - 1)));
            self.write(at, &rest[..part]);
            at += part;
            rest = &rest[part..];
        }
    }

    /// Whether `len` bytes at `off` run past their block's end.
    pub(super) fn straddles(&self, off: usize, len: usize) -> bool {
        len > 0 && (off >> self.shift) != ((off + len - 1) >> self.shift)
    }

    /// Writer: the reserved range at `off`, within one block, lent to `f`
    /// to fill in place.
    pub(super) fn write_with<R>(
        &self,
        off: usize,
        len: usize,
        f: impl FnOnce(&mut [u8]) -> R,
    ) -> R {
        let (p, w) = self.block(off, len);
        // SAFETY: inside the block, a range this writer reserved and no
        // reader can reach until it is published; writer-only, so no other
        // reference to it is alive, and the slice does not outlive the
        // call.
        f(unsafe { std::slice::from_raw_parts_mut(p.add(w), len) })
    }

    /// Writer: the tail back to `to`, a position the stream was at, for an
    /// uncommitted tail no reader can have reached; the blocks past it stay
    /// allocated for `reserve_contig` to take up again.
    pub(super) fn rewind(&self, w: Writing<'_>, to: usize) {
        self.tail.with(w, |t| self.rewind_tail(t, to))
    }

    pub(super) fn rewind_tail(&self, t: &mut ArenaTail, to: usize) {
        debug_assert!(to <= t.at, "a rewind goes back");
        if to == t.at {
            return;
        }
        self.used.fetch_sub(t.at - to, AtomicOrdering::Relaxed);
        // The block the tail sits in: the one before `to` where `to` is a
        // block's first byte, so a tail at a block's end stays there and
        // the next reservation steps over as it would have.
        let b = if to > 0 && to & (self.block_len() - 1) == 0 {
            (to >> self.shift) - 1
        } else {
            to >> self.shift
        };
        if t.block_start != b << self.shift {
            t.block_start = b << self.shift;
            t.block_end = t.block_start + self.block_len();
            t.next_block = b + 1;
            // The tail has been through it.
            (t.ready, t.whole) = (t.block_end, true);
        }
        t.at = to;
    }

    /// Writer: the tail, where the next reservation starts.
    pub(super) fn tail(&self, w: Writing<'_>) -> usize {
        self.tail.with(w, |t| t.at)
    }

    // Inlined: a dozen instructions that every read of a key, a chunk's
    // header or a value makes, and a call each, six or seven a point read
    // of an unsealed key and twelve a put, 94 and 162 instructions by
    // callgrind (`bench/examples/point_ops.rs`).
    #[inline]
    pub(super) fn block(&self, off: usize, len: usize) -> (*mut u8, usize) {
        let b = off >> self.shift;
        let w = off & (self.block_len() - 1);
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        assert!(
            !p.is_null(),
            "memtable arena: an offset past what was published"
        );
        assert!(
            w + len <= self.caps[b].load(AtomicOrdering::Acquire),
            "memtable arena: a read past its block"
        );
        (p, w)
    }

    /// Writer: a reserved range at `off`, `len` long, handed to `f` to
    /// fill: one block lookup for a chunk's header and its value, where a
    /// `write` each was three.
    #[inline]
    pub(super) fn fill(&self, off: usize, len: usize, f: impl FnOnce(&mut [u8])) {
        let (p, w) = self.block(off, len);
        // SAFETY: inside the block, a range this writer reserved and no
        // reader can reach until it is published, borrowed for the call.
        f(unsafe { std::slice::from_raw_parts_mut(p.add(w), len) })
    }

    /// Shared, under a record's lock: `value` over the value of the chunk
    /// at `off`, which is of its length and which readers copy as it is
    /// written (`racy_copy_out`). The block is found by the chunk's header:
    /// an empty value that ends its block has no byte in it, and its own
    /// offset is the next block's.
    pub(super) fn overwrite_racy(&self, off: usize, value: &[u8]) {
        let (p, w) = self.block(off, CHUNK_HDR + value.len());
        // SAFETY: inside the block, as `block` checked; the caller holds
        // the lock that makes this thread the range's one writer, and
        // every reader of it copies it by atomic loads.
        unsafe { racy_copy_in(value.as_ptr(), p.add(w + CHUNK_HDR), value.len()) }
    }

    /// Writer: `bytes` into a reserved range at `off`.
    pub(super) fn write(&self, off: usize, bytes: &[u8]) {
        let (p, w) = self.block(off, bytes.len());
        // SAFETY: inside the block, a range this writer reserved and no
        // reader can reach until it is published.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.add(w), bytes.len()) };
    }

    /// Anyone: a memtable chunk's header at `off` (`CHUNK_HDR` bytes: the
    /// previous chunk and the value's length) and the room after it in
    /// its block, from one block lookup, where a slice for the header and
    /// another for the value were two. A chunk is one reservation, and a
    /// reservation never straddles a block (`reserve`), so a value the
    /// header names is in the header's block; `ArenaChunk::value` holds it
    /// to the room.
    #[inline]
    pub(super) fn chunk(&self, off: usize) -> ArenaChunk<'_> {
        let b = off >> self.shift;
        let w = off & (self.block_len() - 1);
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        assert!(
            !p.is_null(),
            "memtable arena: an offset past what was published"
        );
        let room = self.caps[b]
            .load(AtomicOrdering::Acquire)
            .checked_sub(w + CHUNK_HDR)
            .expect("memtable arena: a read past its block");
        // SAFETY: inside the block, as checked: header bytes the writer
        // wrote before publishing the offset that names them.
        let hdr = unsafe { std::slice::from_raw_parts(p.add(w), CHUNK_HDR) };
        ArenaChunk {
            prev: u64::from_le_bytes(hdr[..8].try_into().expect("eight bytes")),
            len: u32::from_le_bytes(hdr[8..].try_into().expect("four bytes")),
            // SAFETY: the header's end, inside the block.
            value: unsafe { p.add(w + CHUNK_HDR) },
            room,
            _arena: std::marker::PhantomData,
        }
    }

    /// Anyone: published bytes at `off`.
    #[inline]
    pub(super) fn slice(&self, off: usize, len: usize) -> &[u8] {
        let (p, w) = self.block(off, len);
        // SAFETY: inside a block that lives as long as the arena, bytes
        // the writer wrote before publishing the offset that names them.
        unsafe { std::slice::from_raw_parts(p.add(w), len) }
    }

    /// A hint to fetch the lines at `off`, clipped to the block; nothing
    /// is read.
    pub(super) fn prefetch(&self, off: usize, len: usize) {
        let b = off >> self.shift;
        let w = off & (self.block_len() - 1);
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        if p.is_null() {
            return;
        }
        let cap = self.caps[b].load(AtomicOrdering::Acquire);
        if w < cap {
            // SAFETY: a hint over addresses inside the block.
            prefetch_lines(unsafe { p.add(w) }, len.min(cap - w));
        }
    }

    /// The bytes reserved: the one writer's count, or a shared table's end
    /// (`reserve_shared`), whose writers move no count of the one writer's
    /// -- every stride up to it, the unused tails of the strides included,
    /// so a buffer sized by it (`Snapshot::from_frozen`) holds what was
    /// laid down. Counted by the one writer's count alone, the seal's copy
    /// of a shared table sized its buffer at nothing and wrote past it.
    pub(super) fn used(&self) -> usize {
        self.used
            .load(AtomicOrdering::Relaxed)
            .max(self.shared_used())
    }
}

/// A chunk's header as `ByteArena::chunk` read it, with where its value
/// starts and the bytes its block has from there.
pub(super) struct ArenaChunk<'a> {
    pub(super) prev: u64,
    pub(super) len: u32,
    pub(super) value: *const u8,
    pub(super) room: usize,
    pub(super) _arena: std::marker::PhantomData<&'a ByteArena>,
}

impl<'a> ArenaChunk<'a> {
    /// The value the header's length names; not for a tombstone, whose
    /// length is no value's.
    #[inline]
    pub(super) fn value(&self) -> &'a [u8] {
        let len = self.len as usize;
        assert!(len <= self.room, "memtable arena: a read past its block");
        // SAFETY: inside the chunk's block, as checked; bytes the writer
        // wrote with the header, before publishing the offset that names
        // them.
        unsafe { std::slice::from_raw_parts(self.value, len) }
    }

    /// The value appended to `out` where a writer may be overwriting it
    /// in place, under its record's lock (`racy_copy_out`); not for a
    /// tombstone.
    pub(super) fn copy_racy_into(&self, out: &mut Vec<u8>) {
        let len = self.len as usize;
        assert!(len <= self.room, "memtable arena: a read past its block");
        out.reserve(len);
        let at = out.len();
        // SAFETY: inside the chunk's block, as checked; the vector's spare
        // room, reserved above, which only this thread reaches. The bytes
        // are its own once copied.
        unsafe {
            racy_copy_out(self.value, out.as_mut_ptr().add(at), len);
            out.set_len(at + len);
        }
    }
}

/// The cut of `len` bytes at address `a` into the accesses a racy copy
/// makes (`racy_copy_out`, `racy_copy_in`), each handed to `step` as its
/// offset and its size, a size's alignment at `a` plus the offset: under
/// eight bytes, a byte at a time; otherwise a byte, a half and a word up to
/// eight-byte alignment, eight-byte words four a turn, and the tail of
/// under eight down by a word, a half and a byte. Decided by `a` and `len`
/// alone, so a copy out and a copy in of one range make the same accesses
/// and each byte is read at the size it is written.
///
/// The cut of every target but x86-64, and of x86-64 under the
/// sanitizer's group (`supdb_tsan`), where `copy_bytewise` copies instead.
/// Its branches on the address's and the length's low bits are taken at
/// random where values' lengths vary, about four mispredicted a copy
/// (callgrind's model); a cut that took every step and chose a scratch
/// word by a select where its bit was clear read slower still, every shape
/// and the suite's most of all (`bench/examples/shared_copy.rs`).
#[cfg(any(test, not(all(target_arch = "x86_64", not(supdb_tsan)))))]
#[inline(always)]
pub(super) fn racy_cut(a: usize, len: usize, mut step: impl FnMut(usize, usize)) {
    if len < 8 {
        for i in 0..len {
            step(i, 1);
        }
        return;
    }
    let mut i = 0;
    if a & 1 != 0 {
        step(i, 1);
        i += 1;
    }
    if (a + i) & 2 != 0 {
        step(i, 2);
        i += 2;
    }
    if (a + i) & 4 != 0 {
        step(i, 4);
        i += 4;
    }
    // Eight-aligned, with at least a byte left: `len` is eight or more
    // and the steps above at most seven.
    let words = (len - i) / 8;
    let fours = i + (words & !3) * 8;
    while i < fours {
        step(i, 8);
        step(i + 8, 8);
        step(i + 16, 8);
        step(i + 24, 8);
        i += 32;
    }
    for _ in 0..words & 3 {
        step(i, 8);
        i += 8;
    }
    let rest = len - i;
    if rest & 4 != 0 {
        step(i, 4);
        i += 4;
    }
    if rest & 2 != 0 {
        step(i, 2);
        i += 2;
    }
    if rest & 1 != 0 {
        step(i, 1);
    }
}

/// `len` bytes copied from `src` to `dst` as the C library's copy of a
/// small range copies them, in assembly: by its size, the first, last and
/// middle byte of up to three, two overlapping moves of 4, 8 or 16 bytes
/// from both ends, four of sixteen past thirty-two, and past sixty-four a
/// loop of sixty-four-byte blocks and one more ending at the range's end.
/// Every access is inside the range.
///
/// An access made in assembly is a sequence of byte-wise atomic accesses:
/// each byte is read or written whole, which a byte cannot fail to be, and
/// no access reaches a byte outside `src..src + len` or `dst..dst + len`.
/// So both sides of the sequence lock copying this way are the byte-wise
/// atomic copy (RFC 3301's per-byte atomic memcpy), a byte the overlap
/// writes twice written with the same value both times, and what a plain
/// copy's race would be is not one. The plain copy before the sequence
/// lock's fix compiled to the C library's copy, and this is that copy's
/// shape: one branch on the length's class, none on the address.
///
/// The sanitizer sees nothing of an assembly access, so its group builds
/// with `supdb_tsan` and copies by `racy_cut` instead, whose atomics it
/// sees (`scripts/tsan.sh`).
///
/// # Safety
/// `src..src + len` is readable and `dst..dst + len` writable, and every
/// access to either that may race this one is one of this copy's or of a
/// byte-wise atomic one.
#[cfg(all(target_arch = "x86_64", not(supdb_tsan)))]
#[inline(always)]
pub(super) unsafe fn copy_bytewise(src: *const u8, dst: *mut u8, len: usize) {
    use core::arch::asm;
    // SAFETY: every load is inside `src..src + len` and every store inside
    // `dst..dst + len`, by the bounds each arm's test of `len` sets; SSE2
    // is x86-64's baseline; the caller's.
    unsafe {
        if len > 64 {
            asm!(
                "2:",
                "movdqu xmm0, [{s} + {i}]",
                "movdqu xmm1, [{s} + {i} + 16]",
                "movdqu xmm2, [{s} + {i} + 32]",
                "movdqu xmm3, [{s} + {i} + 48]",
                "movdqu [{d} + {i}], xmm0",
                "movdqu [{d} + {i} + 16], xmm1",
                "movdqu [{d} + {i} + 32], xmm2",
                "movdqu [{d} + {i} + 48], xmm3",
                "add {i}, 64",
                "cmp {i}, {last}",
                "jb 2b",
                "movdqu xmm0, [{s} + {last}]",
                "movdqu xmm1, [{s} + {last} + 16]",
                "movdqu xmm2, [{s} + {last} + 32]",
                "movdqu xmm3, [{s} + {last} + 48]",
                "movdqu [{d} + {last}], xmm0",
                "movdqu [{d} + {last} + 16], xmm1",
                "movdqu [{d} + {last} + 32], xmm2",
                "movdqu [{d} + {last} + 48], xmm3",
                s = in(reg) src,
                d = in(reg) dst,
                i = inout(reg) 0usize => _,
                last = in(reg) len - 64,
                out("xmm0") _,
                out("xmm1") _,
                out("xmm2") _,
                out("xmm3") _,
                options(nostack),
            );
        } else if len > 32 {
            asm!(
                "movdqu xmm0, [{s}]",
                "movdqu xmm1, [{s} + 16]",
                "movdqu xmm2, [{s} + {l} - 32]",
                "movdqu xmm3, [{s} + {l} - 16]",
                "movdqu [{d}], xmm0",
                "movdqu [{d} + 16], xmm1",
                "movdqu [{d} + {l} - 32], xmm2",
                "movdqu [{d} + {l} - 16], xmm3",
                s = in(reg) src,
                d = in(reg) dst,
                l = in(reg) len,
                out("xmm0") _,
                out("xmm1") _,
                out("xmm2") _,
                out("xmm3") _,
                options(nostack, preserves_flags),
            );
        } else if len >= 16 {
            asm!(
                "movdqu xmm0, [{s}]",
                "movdqu xmm1, [{s} + {l} - 16]",
                "movdqu [{d}], xmm0",
                "movdqu [{d} + {l} - 16], xmm1",
                s = in(reg) src,
                d = in(reg) dst,
                l = in(reg) len,
                out("xmm0") _,
                out("xmm1") _,
                options(nostack, preserves_flags),
            );
        } else if len >= 8 {
            asm!(
                "mov {a}, [{s}]",
                "mov {b}, [{s} + {l} - 8]",
                "mov [{d}], {a}",
                "mov [{d} + {l} - 8], {b}",
                s = in(reg) src,
                d = in(reg) dst,
                l = in(reg) len,
                a = out(reg) _,
                b = out(reg) _,
                options(nostack, preserves_flags),
            );
        } else if len >= 4 {
            asm!(
                "mov {a:e}, [{s}]",
                "mov {b:e}, [{s} + {l} - 4]",
                "mov [{d}], {a:e}",
                "mov [{d} + {l} - 4], {b:e}",
                s = in(reg) src,
                d = in(reg) dst,
                l = in(reg) len,
                a = out(reg) _,
                b = out(reg) _,
                options(nostack, preserves_flags),
            );
        } else if len > 0 {
            // One to three bytes: the first, the last and the middle one,
            // which between them are every byte of the range.
            asm!(
                "movzx {a:e}, byte ptr [{s}]",
                "movzx {b:e}, byte ptr [{s} + {l} - 1]",
                "movzx {c:e}, byte ptr [{s} + {h}]",
                "mov byte ptr [{d}], {a:l}",
                "mov byte ptr [{d} + {l} - 1], {b:l}",
                "mov byte ptr [{d} + {h}], {c:l}",
                s = in(reg) src,
                d = in(reg) dst,
                l = in(reg) len,
                h = in(reg) len / 2,
                a = out(reg) _,
                b = out(reg) _,
                c = out(reg) _,
                options(nostack, preserves_flags),
            );
        }
    }
}

/// `len` bytes at `src`, which other threads may be writing (a value a
/// shared table overwrites in place under its record's sequence lock),
/// copied to `dst` by accesses that race nothing: the byte-wise atomic copy
/// on x86-64 (`copy_bytewise`), and elsewhere relaxed atomic loads cut as
/// `racy_cut` cuts them (`racy_copy_out_seen`). As plain loads they would
/// race the writer's stores, which the memory model makes undefined
/// however the lock's fences order them and whatever copy is kept. Whether
/// the copy is whole is the lock's to say.
///
/// # Safety
/// `src..src + len` lies in one live allocation, and every access to it
/// that may race this copy is a `racy_copy_in` of the same start and length,
/// so that each byte is read the way it is written; `dst..dst + len` is
/// writable and no other thread reaches it.
#[inline(always)]
pub(super) unsafe fn racy_copy_out(src: *const u8, dst: *mut u8, len: usize) {
    // SAFETY: the caller's, which is what the copy asks.
    #[cfg(all(target_arch = "x86_64", not(supdb_tsan)))]
    unsafe {
        copy_bytewise(src, dst, len)
    }
    // SAFETY: the caller's.
    #[cfg(not(all(target_arch = "x86_64", not(supdb_tsan))))]
    unsafe {
        racy_copy_out_seen(src, dst, len, |_, _| {})
    }
}

/// `len` bytes from `src`, which no other thread writes, stored over
/// `dst`, which other threads may be reading (`racy_copy_out`), by the copy
/// `racy_copy_out` makes on this target. The lock's fences order its stores
/// around the lock word.
///
/// # Safety
/// `dst..dst + len` lies in one live allocation, this thread is the one
/// writer of it (the record's lock is held), and every access to it that
/// may race this copy is a `racy_copy_out` of the same start and length;
/// `src..src + len` is readable.
#[inline(always)]
pub(super) unsafe fn racy_copy_in(src: *const u8, dst: *mut u8, len: usize) {
    // SAFETY: the caller's, which is what the copy asks.
    #[cfg(all(target_arch = "x86_64", not(supdb_tsan)))]
    unsafe {
        copy_bytewise(src, dst, len)
    }
    // SAFETY: the caller's.
    #[cfg(not(all(target_arch = "x86_64", not(supdb_tsan))))]
    unsafe {
        racy_copy_in_seen(src, dst, len, |_, _| {})
    }
}

/// The copy out by relaxed atomic loads cut as `racy_cut` cuts them, with
/// each access it makes on `src` handed to `seen` as its offset and size:
/// nothing in the engine, the accesses' record in the test that holds both
/// sides to the same ones.
///
/// # Safety
/// `racy_copy_out`'s, its racing accesses this copy's twin's
/// (`racy_copy_in_seen`).
#[cfg(any(test, not(all(target_arch = "x86_64", not(supdb_tsan)))))]
#[inline(always)]
pub(super) unsafe fn racy_copy_out_seen(
    src: *const u8,
    dst: *mut u8,
    len: usize,
    mut seen: impl FnMut(usize, usize),
) {
    racy_cut(src as usize, len, |i, n| {
        seen(i, n);
        // SAFETY: inside both ranges, at `n`'s alignment in `src`
        // (`racy_cut`); the caller's.
        unsafe {
            let (s, d) = (src.add(i), dst.add(i));
            debug_assert!(
                (s as usize).is_multiple_of(n),
                "a racy load of {n} at an address it does not divide"
            );
            match n {
                1 => {
                    *d = std::sync::atomic::AtomicU8::from_ptr(s as *mut u8)
                        .load(AtomicOrdering::Relaxed)
                }
                2 => (d as *mut u16).write_unaligned(
                    std::sync::atomic::AtomicU16::from_ptr(s as *mut u16)
                        .load(AtomicOrdering::Relaxed),
                ),
                4 => (d as *mut u32).write_unaligned(
                    AtomicU32::from_ptr(s as *mut u32).load(AtomicOrdering::Relaxed),
                ),
                _ => (d as *mut u64).write_unaligned(
                    AtomicU64::from_ptr(s as *mut u64).load(AtomicOrdering::Relaxed),
                ),
            }
        }
    })
}

/// The copy in by relaxed atomic stores cut as `racy_cut` cuts them, with
/// each access it makes on `dst` handed to `seen`, as
/// `racy_copy_out_seen`'s.
///
/// # Safety
/// `racy_copy_in`'s, its racing accesses this copy's twin's.
#[cfg(any(test, not(all(target_arch = "x86_64", not(supdb_tsan)))))]
#[inline(always)]
pub(super) unsafe fn racy_copy_in_seen(
    src: *const u8,
    dst: *mut u8,
    len: usize,
    mut seen: impl FnMut(usize, usize),
) {
    racy_cut(dst as usize, len, |i, n| {
        seen(i, n);
        // SAFETY: inside both ranges, at `n`'s alignment in `dst`
        // (`racy_cut`); the caller's.
        unsafe {
            let (s, d) = (src.add(i), dst.add(i));
            debug_assert!(
                (d as usize).is_multiple_of(n),
                "a racy store of {n} at an address it does not divide"
            );
            match n {
                1 => std::sync::atomic::AtomicU8::from_ptr(d).store(*s, AtomicOrdering::Relaxed),
                2 => std::sync::atomic::AtomicU16::from_ptr(d as *mut u16)
                    .store((s as *const u16).read_unaligned(), AtomicOrdering::Relaxed),
                4 => AtomicU32::from_ptr(d as *mut u32)
                    .store((s as *const u32).read_unaligned(), AtomicOrdering::Relaxed),
                _ => AtomicU64::from_ptr(d as *mut u64)
                    .store((s as *const u64).read_unaligned(), AtomicOrdering::Relaxed),
            }
        }
    })
}

impl Drop for ByteArena {
    fn drop(&mut self) {
        for (b, cap) in self.blocks.iter().zip(self.caps.iter()) {
            let p = b.load(AtomicOrdering::Relaxed);
            if !p.is_null() {
                let cap = cap.load(AtomicOrdering::Relaxed);
                // SAFETY: allocated with the length `caps` was given beside it,
                // by whichever call made the block, and owned here.
                unsafe { self.src.free(p, cap) };
            }
        }
        // The recycled blocks, retired or waiting: plain blocks every one.
        let len = self.block_len();
        for &(_, p) in self.tail.get_mut().retired.iter() {
            // SAFETY: allocated by `block_at` with this length, owned here.
            unsafe { self.src.free(p, len) };
        }
        for &p in self.tail.get_mut().free.iter() {
            // SAFETY: as above.
            unsafe { self.src.free(p, len) };
        }
    }
}

/// Entries in blocks that never move, numbered in push order. A block
/// holds `SLAB_BLOCK` entries; a push writes the entry and then publishes
/// the length, so a reader that loaded the length may read every entry
/// below it, and one handed a number by an index slot may read that one.
pub(super) const SLAB_SHIFT: u32 = 16;
pub(super) const SLAB_BLOCK: usize = 1 << SLAB_SHIFT;
pub(super) const SLAB_BLOCKS: usize = 1 << 12;

pub(super) struct Slab<T> {
    pub(super) blocks: Box<[AtomicPtr<T>]>,
    /// Where the blocks come from (`ByteArena::src`).
    pub(super) src: blocks::Source,
    pub(super) len: AtomicUsize,
    /// A shared table's (`Options::shared_writers`): its blocks zeroed and
    /// installed by whichever writer reaches one first, its entries
    /// written in any order by their claimants, and a number read through
    /// the index before the length covers it.
    pub(super) shared: bool,
    /// The blocks the one writer has made, each for an entry to follow: a
    /// word in place, as the length is, for a read that asks whether there
    /// was ever an entry (`MemTable::holds_none`).
    pub(super) made: AtomicUsize,
    /// The most entries ever published, which a truncation leaves where
    /// it was: a reader that loaded the length before a truncation may
    /// still read any entry below it (`truncate`), so that is what `get`
    /// holds a number to.
    #[cfg(debug_assertions)]
    pub(super) pushed: AtomicUsize,
}

impl<T> Slab<T> {
    pub(super) fn new(src: blocks::Source) -> Slab<T> {
        Slab::new_with(src, false)
    }

    /// A shared table's slab (`Slab::shared`).
    pub(super) fn new_shared(src: blocks::Source) -> Slab<T> {
        Slab::new_with(src, true)
    }

    pub(super) fn new_with(src: blocks::Source, shared: bool) -> Slab<T> {
        Slab {
            blocks: (0..SLAB_BLOCKS)
                .map(|_| AtomicPtr::new(std::ptr::null_mut()))
                .collect(),
            src,
            len: AtomicUsize::new(0),
            shared,
            made: AtomicUsize::new(0),
            #[cfg(debug_assertions)]
            pushed: AtomicUsize::new(0),
        }
    }

    /// Shared: the address of entry `id`, in the block `room_shared` made
    /// for it. The entry's claimant alone writes it.
    pub(super) fn slot_shared(&self, id: usize) -> *mut T {
        debug_assert!(self.shared, "a shared slab's");
        let (b, w) = (id >> SLAB_SHIFT, id & (SLAB_BLOCK - 1));
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        debug_assert!(
            !p.is_null(),
            "memtable: a shared entry with no block made for it (`room_shared`)"
        );
        // SAFETY: inside the block.
        unsafe { p.add(w) }
    }

    /// Shared: the block entry `id` falls in, made zeroed by the first
    /// writer to reach it and installed by compare-and-swap, a loser giving
    /// its own back; false for an entry past what the slab addresses. A
    /// block the kernel or the allocator will not give is the error.
    pub(super) fn room_shared(&self, id: usize) -> std::io::Result<bool> {
        debug_assert!(self.shared, "a shared slab's");
        let b = id >> SLAB_SHIFT;
        if b >= SLAB_BLOCKS {
            return Ok(false);
        }
        if self.blocks[b].load(AtomicOrdering::Acquire).is_null() {
            self.grow_shared(b)?;
        }
        Ok(true)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn grow_shared(&self, b: usize) -> std::io::Result<()> {
        let fresh = self.src.alloc(Self::block_bytes(), true)? as *mut T;
        if self.blocks[b]
            .compare_exchange(
                std::ptr::null_mut(),
                fresh,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            )
            .is_err()
        {
            // SAFETY: ours, just allocated with this length and published
            // nowhere.
            unsafe { self.src.free(fresh as *mut u8, Self::block_bytes()) };
        }
        Ok(())
    }

    pub(super) fn len(&self) -> usize {
        self.len.load(AtomicOrdering::Acquire)
    }

    /// A block's bytes: `SLAB_BLOCK` entries, each at most a cache line
    /// aligned, which is what a block from `blocks::alloc` is.
    pub(super) fn block_bytes() -> usize {
        const {
            assert!(std::mem::align_of::<T>() <= 64);
            assert!(std::mem::size_of::<T>() > 0);
        }
        SLAB_BLOCK * std::mem::size_of::<T>()
    }

    /// The bytes of the entries written and the bytes of the blocks
    /// allocated for them, for `Reader::memory_census`.
    pub(super) fn census(&self) -> (u64, u64) {
        let sz = std::mem::size_of::<T>() as u64;
        let blocks = self
            .blocks
            .iter()
            .filter(|b| !b.load(AtomicOrdering::Relaxed).is_null())
            .count() as u64;
        (self.len() as u64 * sz, blocks * SLAB_BLOCK as u64 * sz)
    }

    /// Writer: room for the next push (`push`): the block the next number
    /// falls in made where it is not, before the write's log append, or
    /// the error of the block the kernel or the allocator will not give, or
    /// of a number past what the slab addresses, with nothing taken.
    #[inline(always)]
    pub(super) fn room(&self, _: Writing<'_>) -> std::io::Result<()> {
        let b = self.len.load(AtomicOrdering::Relaxed) >> SLAB_SHIFT;
        if b >= SLAB_BLOCKS {
            return Err(past_a_table());
        }
        if self.blocks[b].load(AtomicOrdering::Relaxed).is_null() {
            return self.grow(b);
        }
        Ok(())
    }

    /// Writer: room for the next `n` pushes, as `room` makes it for one.
    pub(super) fn room_for(&self, _: Writing<'_>, n: usize) -> std::io::Result<()> {
        let at = self.len.load(AtomicOrdering::Relaxed);
        let last = (at + n.max(1) - 1) >> SLAB_SHIFT;
        if last >= SLAB_BLOCKS {
            return Err(past_a_table());
        }
        for b in at >> SLAB_SHIFT..=last {
            if self.blocks[b].load(AtomicOrdering::Relaxed).is_null() {
                self.grow(b)?;
            }
        }
        Ok(())
    }

    /// Writer: whether the next push begins a block the slab has not made,
    /// or cannot, the tests `room` makes: for a caller with something to do past the
    /// block's making, which it does out of its line (`MemTable::log_block`).
    #[inline(always)]
    pub(super) fn begins_block(&self) -> bool {
        let b = self.len.load(AtomicOrdering::Relaxed) >> SLAB_SHIFT;
        b >= SLAB_BLOCKS || self.blocks[b].load(AtomicOrdering::Relaxed).is_null()
    }

    /// Block `b` made and published: not zeroed, since an entry is read
    /// only below `len`, and each is written whole before `len` covers it.
    /// See the arena. Freed by `Drop`.
    #[cold]
    #[inline(never)]
    pub(super) fn grow(&self, b: usize) -> std::io::Result<()> {
        let p = self.src.alloc(Self::block_bytes(), false)? as *mut T;
        self.blocks[b].store(p, AtomicOrdering::Release);
        self.made.store(b + 1, AtomicOrdering::Release);
        Ok(())
    }

    /// Writer: `v` at the next number, published, where `room` has made
    /// its block. The proof says no other thread pushes: the number is a
    /// plain load and store of the length.
    pub(super) fn push(&self, _: Writing<'_>, v: T) -> usize {
        let id = self.len.load(AtomicOrdering::Relaxed);
        let (b, w) = (id >> SLAB_SHIFT, id & (SLAB_BLOCK - 1));
        let p = self.blocks[b].load(AtomicOrdering::Relaxed);
        debug_assert!(
            !p.is_null(),
            "memtable: a push with no room made for it (`Slab::room`)"
        );
        // SAFETY: inside the block, at a number no reader has been given.
        unsafe { std::ptr::write(p.add(w), v) };
        #[cfg(debug_assertions)]
        {
            assert_eq!(
                self.pushed.load(AtomicOrdering::Relaxed),
                id,
                "memtable: a push into a truncated slab, over an entry a reader may hold"
            );
            self.pushed.store(id + 1, AtomicOrdering::Release);
        }
        self.len.store(id + 1, AtomicOrdering::Release);
        id
    }

    /// A published entry: below the length, or below the length a
    /// truncation lowered, which a reader may have loaded before it.
    pub(super) fn get(&self, id: usize) -> &T {
        #[cfg(debug_assertions)]
        assert!(
            self.shared || id < self.pushed.load(AtomicOrdering::Acquire),
            "memtable: an entry number past anything published"
        );
        let p = self.blocks[id >> SLAB_SHIFT].load(AtomicOrdering::Acquire);
        assert!(
            !p.is_null(),
            "memtable: an entry number past what was published"
        );
        // SAFETY: a published entry in a block that lives as long as the
        // slab.
        unsafe { &*p.add(id & (SLAB_BLOCK - 1)) }
    }

    /// Writer: forget the entries from `n` on. Only for a table that will
    /// never be pushed to again -- the ordered table leaving a direct run,
    /// frozen right after -- since a reader handed a number past `n`
    /// still reads the entry there, and a push would overwrite it.
    pub(super) fn truncate(&self, _: Writing<'_>, n: usize) {
        debug_assert!(n <= self.len());
        self.len.store(n, AtomicOrdering::Release);
    }
}

impl Slab<MemEntry> {
    /// Shared: the head of entry `id` where its block is made, for a look
    /// at whether its claimant has written the entry yet (non-zero, stored
    /// after its other fields with a release); `None` where no writer has
    /// reached the block. Only the atomic is lent: the claimant writes the
    /// entry's other fields through a raw pointer while this is read, so
    /// no reference is made over them.
    pub(super) fn peek_shared_head(&self, id: usize) -> Option<&AtomicU64> {
        let b = id >> SLAB_SHIFT;
        if b >= SLAB_BLOCKS {
            return None;
        }
        let p = self.blocks[b].load(AtomicOrdering::Acquire);
        // SAFETY: a zeroed block that lives as long as the slab, so the
        // entry's head is an initialised atomic, reached by a raw place
        // projection that makes no reference to the entry.
        (!p.is_null())
            .then(|| unsafe { &*std::ptr::addr_of!((*p.add(id & (SLAB_BLOCK - 1))).head) })
    }
}

impl<T> Drop for Slab<T> {
    fn drop(&mut self) {
        // The elements are plain data with nothing to drop: `MemEntry`, or a
        // word (`MemTable::slim`, `MemTable::log`).
        for b in self.blocks.iter() {
            let p = b.load(AtomicOrdering::Relaxed);
            if !p.is_null() {
                // SAFETY: allocated with this length, the one length of a
                // slab's blocks, by whichever call made it, and owned here.
                unsafe { self.src.free(p as *mut u8, Self::block_bytes()) };
            }
        }
    }
}

/// A store's reader table as its cache of plaintext asks of it
/// (`pager::Grace`): the cache marks what it means to give back, moves the
/// epoch on, and gives back once no reader is pinned before the move,
/// whatever end its pin has. A share of the store for as long as the evictor
/// runs, so that the evictor is never the last to let go of it: the store
/// would end on the evictor's thread, which no crash waits for and which
/// the store's closer may be joining. The cache is itself held by the
/// store, and the round is broken by the last user of the cache once the
/// evictor is joined (`Pager::leave`).
#[cfg(feature = "cipher")]
pub(super) struct PagerGrace(pub(super) std::sync::Arc<Shared>);

/// A test's hold on the evictor inside a question of the reader table, and
/// the thread the store ended on.
#[cfg(all(test, feature = "cipher"))]
#[derive(Default)]
pub(super) struct GraceHold {
    pub(super) held: std::sync::atomic::AtomicU8,
    pub(super) ended_on: std::sync::Mutex<Option<String>>,
}

/// `GraceHold::held`: asked, and the evictor held.
#[cfg(all(test, feature = "cipher"))]
pub(super) const GRACE_HOLD: u8 = 1;
#[cfg(all(test, feature = "cipher"))]
pub(super) const GRACE_HELD: u8 = 2;

#[cfg(all(test, feature = "cipher"))]
impl GraceHold {
    fn wait(&self) {
        let (from, to) = (GRACE_HOLD, GRACE_HELD);
        let (won, lost) = (AtomicOrdering::AcqRel, AtomicOrdering::Relaxed);
        let _ = self.held.compare_exchange(from, to, won, lost);
        while self.held.load(AtomicOrdering::Acquire) == GRACE_HELD {
            std::thread::yield_now();
        }
    }
}

#[cfg(feature = "cipher")]
impl pager::Grace for PagerGrace {
    fn bump(&self) -> u64 {
        self.0.readers.bump()
    }
    fn oldest(&self) -> u64 {
        #[cfg(test)]
        self.0.grace_hold.wait();
        self.0.readers.oldest_lent()
    }
}

/// The reader table: LMDB's shape. A reader handle owns a slot for its
/// life and pins by storing the epoch it observed there; the writer
/// bumps the epoch when it publishes a structure that replaces another,
/// tags the replaced one with the new epoch, and frees it once no slot
/// holds an older epoch with an end that reaches it, so a reader that
/// pinned before the publish keeps what it may still be walking. Readers
/// store and the writer scans; neither locks, and neither ever waits for
/// the other -- a reader that holds a pin only holds memory.
///
/// The pin's store and the sweep's reads of the slots order against each
/// other as a Dekker pair: a pinner stores its epoch and reads the epoch
/// again, a sweeper bumps the epoch and reads the slots, and one side
/// must fence between its store and its load or both can miss the other.
/// The pin fences -- a sequentially consistent store, an `xchg` -- on
/// every operation. Under `Options::asym_pins` the sweep fences instead
/// (`asym`): before it reads the slots it has every thread of the
/// process run a barrier, through `membarrier`, which drains a pinner's
/// store and makes a pinner's later load see the bump, so the pin is a
/// plain store and a load; the sweep runs once a publish and the pin
/// once a read. Priced as an arm pair, the fence's removal was not
/// resolvable on a point read (`docs/measurements.md`, "Threads and
/// publishing"), so the fence is the default and the barrier the arm.
/// Without `membarrier` the pin keeps its fence whatever the option
/// says.
pub(crate) struct Readers {
    pub(super) epoch: crate::sync::AtomicU64,
    pub(super) slots: Grown<Slot>,
    /// Whether the sweep fences for the pins, see above: asked for and
    /// `membarrier` registered for this process at the table's making.
    pub(super) asym: bool,
    /// Barriers issued, for the suite: each is a system call and an
    /// interrupt of every core a thread of the process is on.
    pub(super) barriers: AtomicU64,
    /// The slot the last walk found pinned below every tag the sweep had
    /// waiting, and the epoch it was pinned at; a slot index past the
    /// table when the last walk found none.
    pub(super) block_slot: crate::sync::AtomicUsize,
    pub(super) block_epoch: crate::sync::AtomicU64,
    /// Sweeps answered from the remembered pin without a walk, and the
    /// walks of the table the sweeps made.
    pub(super) block_hits: AtomicU64,
    pub(super) block_walks: AtomicU64,
    /// The latest epoch at which a handle took a position in the writer's
    /// staged batch (`Reader::dirty_at`), read once it had the table the
    /// batch is in, or zero: an operation that has one is pinned no later,
    /// and the table was published no later (`reads_staged`). Raised by the
    /// first such read of an epoch and only read by the others.
    pub(super) staged: StagedAt,
    /// Who frees what a sweep's own thread is not to (`RetireList::see_off`).
    pub(super) freer: Freer,
}

/// `Readers::staged`: on a line of its own, since every read under
/// `Isolation::Dirty` loads it and the words beside it are written at every
/// publish and sweep.
#[repr(align(128))]
pub(super) struct StagedAt(crate::sync::AtomicU64);

impl std::ops::Deref for StagedAt {
    type Target = crate::sync::AtomicU64;
    fn deref(&self) -> &crate::sync::AtomicU64 {
        &self.0
    }
}

/// The pins a sweep judges what was retired by, as one walk of the slots
/// read them (`Readers::walk_pins_at`).
pub(super) struct Pins {
    /// The lowest epoch pinned with no end (`Slot::upto`), and its slot:
    /// `u64::MAX` and `usize::MAX` where there is none.
    pub(super) oldest: u64,
    pub(super) at: usize,
    /// The pins found that have an end, a snapshot's and the others', each
    /// with the epoch it is pinned at, its end, and its slot.
    pub(super) closed: Vec<(u64, u64, usize)>,
}

impl Pins {
    pub(super) fn open(oldest: u64, at: usize) -> Pins {
        Pins {
            oldest,
            at,
            closed: Vec::new(),
        }
    }

    /// Slot `i`'s pin taken in, its epoch and its end. Two words, which a
    /// snapshot's release and the slot's next pin may change between the
    /// two reads: what is judged was replaced before either is read
    /// (`RetireList::sweep`), so a pin made since holds none of it, and one
    /// that stood before both reads is read as it stands, or as its walk
    /// or its release has left it, with no end.
    #[inline(always)]
    pub(super) fn take(&mut self, i: usize, s: &Slot) {
        let v = s.epoch.load(AtomicOrdering::SeqCst);
        if v != 0 && v < self.oldest {
            match s.upto.load(AtomicOrdering::SeqCst) {
                u64::MAX => (self.oldest, self.at) = (v, i),
                upto => self.take_closed(v, upto, i),
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn take_closed(&mut self, epoch: u64, upto: u64, i: usize) {
        self.closed.push((epoch, upto, i));
    }

    /// The pin that can reach what was published at `born` and retired at
    /// `retired`, by its slot and epoch, or none: one pinned before the
    /// retirement, whose end is not short of the publish.
    #[inline]
    pub(super) fn holds(&self, born: u64, retired: u64) -> Option<(usize, u64)> {
        if self.oldest < retired {
            return Some((self.at, self.oldest));
        }
        self.closed
            .iter()
            .find(|&&(epoch, upto, _)| epoch < retired && end_reaches(upto, born))
            .map(|&(epoch, _, at)| (at, epoch))
    }

    /// Whether no pin without an end holds what was retired at `retired`.
    #[inline]
    pub(super) fn ended(&self, retired: u64) -> bool {
        self.oldest >= retired
    }

    /// The lowest epoch pinned that reaches what was published at `born`.
    pub(super) fn oldest_reaching(&self, born: u64) -> u64 {
        self.closed
            .iter()
            .filter(|c| end_reaches(c.1, born))
            .map(|c| c.0)
            .fold(self.oldest, u64::min)
    }
}

/// Register this process for `membarrier`'s expedited private command,
/// which the sweep then issues; false where the kernel has none, and
/// off Linux. The commands are `linux/membarrier.h`'s:
/// `MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED` is bit four,
/// `MEMBARRIER_CMD_PRIVATE_EXPEDITED` bit three.
// The door (tests/data/door.txt): not a file: membarrier.
#[allow(clippy::disallowed_methods)]
pub(super) fn register_membarrier() -> bool {
    // loom has no barrier on every thread to model: the pins fence there.
    #[cfg(all(target_os = "linux", not(loom)))]
    {
        // SAFETY: a syscall with two integer arguments and no pointer.
        return unsafe { libc::syscall(libc::SYS_membarrier, 1i32 << 4, 0i32) } == 0;
    }
    #[allow(unreachable_code)]
    false
}

/// A memory barrier on every thread of the process, through the kernel:
/// what the sweep issues between the epoch's bump and its reads of the
/// slots when `Readers::asym`. Registered first, or it fails, which the
/// caller never relies on: `asym` is set only by a registration that
/// succeeded.
// The door (tests/data/door.txt): not a file: membarrier.
#[allow(clippy::disallowed_methods)]
pub(super) fn membarrier_all_threads() {
    #[cfg(target_os = "linux")]
    // SAFETY: a syscall with two integer arguments and no pointer.
    unsafe {
        libc::syscall(libc::SYS_membarrier, 1i32 << 3, 0i32);
    }
}

/// A reader's slot on cache lines of its own. The slots were adjacent
/// words, eight to a line, and every read pins and unpins its handle's
/// slot with a store, so four handles claimed in order stored to one
/// line from four cores on every read. Measured on a partitioned store
/// of ten thousand keys, uniform point reads through a handle per
/// thread, two binaries alternated over three rounds: one thread 8.8M
/// a second and four threads 8.9M with the slots adjacent, 9.0M and
/// 33.7M with each on a line; at thirty thousand, 7.2M and 6.9M against
/// 7.7M and 29.1M. 128 bytes covers a machine whose lines are that wide.
#[repr(align(128))]
pub(super) struct Slot {
    pub(super) epoch: crate::sync::AtomicU64,
    /// Under a cipher, the epoch this slot's reader last held nothing it
    /// was lent of the store's files (`pager`), where that is later than
    /// the epoch it is pinned at; zero where the pin says it all. The
    /// pin holds a state, and may hold it long: a snapshot holds one for
    /// its life, and a scan of no limit for its length. What the cache of
    /// plaintext waits out is narrower, the reads that could still hold a
    /// borrow into a file, so a snapshot's handle sets this at each read
    /// and a long scan at each rest, and the cache reads it in place of
    /// the pin (`Readers::oldest_lent`). `u64::MAX` is a slot that holds
    /// nothing of any file though it is pinned: a snapshot between its
    /// reads, or an operation of the writer or the segment work while it
    /// waits for another thread (`Reader::unlent`).
    pub(super) page: crate::sync::AtomicU64,
    /// The end of what this slot's pin holds: nothing published at an
    /// epoch past it is the pin's, though it be retired after it
    /// (`Pins::holds`). `u64::MAX` is a pin with no end, an ordinary read's,
    /// which pins first and loads what it walks after, so that what it
    /// holds may be published past the epoch it is pinned at. A snapshot
    /// loads its state once, and sets this to the epoch after the load
    /// (`Readers::close_at`); a word that is replaced in place in what it
    /// holds it looks at under another slot's pin (`Reader::reach`), and
    /// where it is moved inside an operation it takes the end away first
    /// (`Readers::reopen_at`). So do the others that may stand long over one
    /// state, a cursor (`Reader::cursor_ends`), the builder ahead
    /// (`Reader::pin_at`) and a long scan (`Reader::scan_ends`), whose end
    /// holds the published forms beside (`IN_PLACE`).
    pub(super) upto: crate::sync::AtomicU64,
    /// The handle's statistics, on this line rather than on the store's
    /// shared words: every scan through a handle bumped seven to
    /// thirteen shared counters and every form it took two more, and
    /// four handles on four cores bumping the same lines read the
    /// threaded scan mix at ten thousand keys at 0.46x of LMDB, 0.91x
    /// with the counters off. Written by the slot's handle alone, read
    /// by the accessors, which sum the slots.
    pub(super) scans: AtomicU64,
    pub(super) blockpath: AtomicU64,
    pub(super) takes: AtomicU64,
    pub(super) tried: AtomicU64,
    pub(super) hit: AtomicU64,
    pub(super) built: AtomicU64,
    /// What this handle's reads did of the second form (`Options::zpages`),
    /// written by the slot's handle alone with a plain load and store, the
    /// way a line only its owner writes is counted: point reads and counts
    /// the form file answered, pages it decoded to answer them, reads of a
    /// partition that went to the raw form because it had no form file in
    /// service, reads that went to it because a check failed, and scans
    /// that began in a partition with a form file and were walked raw.
    pub(super) zreads: AtomicU64,
    pub(super) zcounts: AtomicU64,
    pub(super) zdecodes: AtomicU64,
    /// Of `zreads`, the point reads a stride file answered
    /// (`Options::zpages_stride`); the value pages this handle's reads
    /// checked against a stride file's row at their first touch; and the
    /// values a cursor's stride position handed over
    /// (`zfile::StrideCounts`): counted here by the stride arms through the
    /// handle's memo (`zfile::ZMemo::tally_into`), and by no dispatch.
    pub(super) zstride: zfile::StrideTally,
    /// Groups a scan read in place without a decode (`Group::Coded`).
    pub(super) zinplace: AtomicU64,
    pub(super) zraw: AtomicU64,
    pub(super) zfallbacks: AtomicU64,
    pub(super) zscans: AtomicU64,
    /// Cuts a block's build asked of the raw form's heads (`cache_cut`),
    /// and those whose compare had to read the record because the heads
    /// could not say (`OrdIndex::seek_in_exact`): none in a store whose
    /// keys are one length.
    pub(super) zcuts: AtomicU64,
    pub(super) zcutrecs: AtomicU64,
    /// Pieces' runs a block's build asked the kernel for ahead of reading
    /// them (`Reader::pieces_willneed`).
    pub(super) zwillneeds: AtomicU64,
    /// Raw partition spans a scan asked the kernel for ahead of walking
    /// them (`Reader::blocks_willneed`).
    pub(super) zblkwillneeds: AtomicU64,
    /// Of the spans above, pieces' and partitions', those the kernel was
    /// asked for: the rest had their first page resident and were not.
    pub(super) zwillneedasks: AtomicU64,
    /// Runs and strides of a partition's heads a settle asked for ahead
    /// of the resolves that seek them, and those submitted
    /// (`OrdIndex::willneed_heads`).
    pub(super) zheadasks: AtomicU64,
    pub(super) zheadsubmitted: AtomicU64,
    /// Partition walks of a scan served by a form file, the groups decoded
    /// for them, and the runs of records no page holds the raw form walked
    /// inside them.
    pub(super) zscanz: AtomicU64,
    pub(super) zscangroups: AtomicU64,
    pub(super) znopagescans: AtomicU64,
    /// Reads and counts of a record the form holds no page for, read from
    /// the raw form as the fence says.
    pub(super) znopage: AtomicU64,
    /// The memo's hits and misses on this handle's thread, taken at each
    /// dispatch.
    pub(super) zmemohits: AtomicU64,
    pub(super) zmemomisses: AtomicU64,
    /// The point reads' counts from the memo (`zfile::PointCounts`):
    /// groups decoded in part, the bytes decoded of them and the bytes
    /// they hold, groups the memo took at a second touch, and reads the
    /// key table sent to their record.
    pub(super) zparts: AtomicU64,
    pub(super) zpartbytes: AtomicU64,
    pub(super) zpartof: AtomicU64,
    pub(super) zadmits: AtomicU64,
    pub(super) zkeyhits: AtomicU64,
    pub(super) zowned: AtomicU64,
    pub(super) zwparts: AtomicU64,
    pub(super) zwpartbytes: AtomicU64,
    pub(super) zwpartof: AtomicU64,
    /// Walks that asked for the pages after their first
    /// (`Options::zpages_scan_prefetch`).
    pub(super) zprefetches: AtomicU64,
    /// The cursor walks' page views built and groups asked for ahead.
    pub(super) zviews: AtomicU64,
    pub(super) zaheads: AtomicU64,
    /// The cursor walks' steps to the next fence entry
    /// (`Options::zpages_cursor_steps`).
    pub(super) zsteps: AtomicU64,
    /// The census (`ZPages::Auto`, `zselect` S2): what this handle's
    /// windows summed, written by the handle alone at a window's close
    /// and read by the controller's tick, which differences them. By
    /// class, the operations of the windows that counted and the major
    /// faults they took; over the windows with no commit inside, the
    /// operations' busy wall and their thread's CPU inside them,
    /// nanoseconds, and their faults, for the price of a fault; the least
    /// CPU an operation took
    /// in a window the raw form served and in one the compact form
    /// served, by class, as the bits of an `f64` of seconds (0: none);
    /// then the windows that counted, the ones with a commit inside, the
    /// ones of both classes that counted for one (mixed: the stride
    /// stamped no operation of the other), and the ones dropped as moved
    /// (the gate changed inside it, or a stamped operation's faults went
    /// unread); and over the windows that counted, the operations that
    /// were stamped.
    pub(super) zcreads: AtomicU64,
    pub(super) zcrflt: AtomicU64,
    pub(super) zcscans: AtomicU64,
    pub(super) zcsflt: AtomicU64,
    pub(super) zcfwall: AtomicU64,
    pub(super) zcfcpu: AtomicU64,
    pub(super) zcfflt: AtomicU64,
    pub(super) zchit: AtomicU64,
    pub(super) zchitscan: AtomicU64,
    pub(super) zcz: AtomicU64,
    pub(super) zczscan: AtomicU64,
    pub(super) zcwindows: AtomicU64,
    pub(super) zccommit: AtomicU64,
    pub(super) zcmixed: AtomicU64,
    pub(super) zcmoved: AtomicU64,
    pub(super) zcstamped: AtomicU64,
    /// The keys the scan windows' scans walked, for the mean scan length
    /// the sampler prices a scan through the form by.
    pub(super) zcskeys: AtomicU64,
    /// The distinct compact pages this handle has touched while the form
    /// served under the controller (E2's footprint), posted at each
    /// window's close with the stretch of the form serving it is of
    /// (`FOOTPRINT_STRETCH`), and cleared when the handle next reads with
    /// the form not serving or is dropped: a count and not a sum, so the
    /// tick sums the slots of the stretch in progress for an upper bound on
    /// the union (`Readers::footprint`).
    pub(super) zcpages: AtomicU64,
}

/// Where a slot's `zcpages` has its stretch: the bits from here up, over
/// the count of pages.
const FOOTPRINT_STRETCH: u32 = 48;

/// `pages` touched in `stretch`, as a slot's one word holds them, so the
/// tick never takes one without the other.
pub(super) fn footprint_word(stretch: u64, pages: u64) -> u64 {
    stretch << FOOTPRINT_STRETCH | pages.min((1 << FOOTPRINT_STRETCH) - 1)
}

impl Slot {
    pub(super) fn new() -> Slot {
        Slot {
            epoch: crate::sync::AtomicU64::new(0),
            page: crate::sync::AtomicU64::new(0),
            upto: crate::sync::AtomicU64::new(u64::MAX),
            scans: AtomicU64::new(0),
            blockpath: AtomicU64::new(0),
            takes: AtomicU64::new(0),
            tried: AtomicU64::new(0),
            hit: AtomicU64::new(0),
            built: AtomicU64::new(0),
            zreads: AtomicU64::new(0),
            zcounts: AtomicU64::new(0),
            zdecodes: AtomicU64::new(0),
            zstride: zfile::StrideTally::new(),
            zinplace: AtomicU64::new(0),
            zraw: AtomicU64::new(0),
            zfallbacks: AtomicU64::new(0),
            zscans: AtomicU64::new(0),
            zcuts: AtomicU64::new(0),
            zcutrecs: AtomicU64::new(0),
            zwillneeds: AtomicU64::new(0),
            zblkwillneeds: AtomicU64::new(0),
            zwillneedasks: AtomicU64::new(0),
            zheadasks: AtomicU64::new(0),
            zheadsubmitted: AtomicU64::new(0),
            zscanz: AtomicU64::new(0),
            zscangroups: AtomicU64::new(0),
            znopagescans: AtomicU64::new(0),
            znopage: AtomicU64::new(0),
            zmemohits: AtomicU64::new(0),
            zmemomisses: AtomicU64::new(0),
            zparts: AtomicU64::new(0),
            zpartbytes: AtomicU64::new(0),
            zpartof: AtomicU64::new(0),
            zadmits: AtomicU64::new(0),
            zkeyhits: AtomicU64::new(0),
            zowned: AtomicU64::new(0),
            zwparts: AtomicU64::new(0),
            zwpartbytes: AtomicU64::new(0),
            zwpartof: AtomicU64::new(0),
            zprefetches: AtomicU64::new(0),
            zviews: AtomicU64::new(0),
            zaheads: AtomicU64::new(0),
            zsteps: AtomicU64::new(0),
            zcreads: AtomicU64::new(0),
            zcrflt: AtomicU64::new(0),
            zcscans: AtomicU64::new(0),
            zcsflt: AtomicU64::new(0),
            zcfwall: AtomicU64::new(0),
            zcfcpu: AtomicU64::new(0),
            zcfflt: AtomicU64::new(0),
            zchit: AtomicU64::new(0),
            zchitscan: AtomicU64::new(0),
            zcz: AtomicU64::new(0),
            zczscan: AtomicU64::new(0),
            zcwindows: AtomicU64::new(0),
            zccommit: AtomicU64::new(0),
            zcmixed: AtomicU64::new(0),
            zcmoved: AtomicU64::new(0),
            zcstamped: AtomicU64::new(0),
            zcskeys: AtomicU64::new(0),
            zcpages: AtomicU64::new(0),
        }
    }
}

// Four lines: the nine words that were here, the second form's thirteen
// counters and the census's seventeen sums, thirty-nine words, were a
// 384-byte slot since the census, the cursor's two counts (`zviews`,
// `zaheads`) took it past forty-eight words into a fourth line, and the
// count of a sparse stride walk's keys stepped by the field
// (`zstride.direct`), the word after the cursor's steps (`zsteps`) filled
// the fourth, took it into a fifth, and the look at a partition's heads'
// residency gone (`zheadlooks`) took it back to four. The count of the
// writes a handle asks of a shared table is beside the slots, not in them
// (`Shared::write_counts`): in a fifth line it made every slot's address a
// multiply where it is a shift, an instruction at every pin and unpin of
// every read. What the layout is for is that no
// other thread writes a slot's lines, which the lines a handle owns keep
// as one did; and the count of the reads of a store with no partition is
// there too, a word of a path out of line, for the end of a snapshot's pin
// (`upto`), which every sweep reads beside the pin; the first line's
// sixteen words were full at the seventh
// second-form counter, the second's at the census's third sum, the
// third's at the cursor's first count, the fourth's at its steps. The
// size is pinned so that a counter added moves it here and not in a
// threaded cell.
// Under `cfg(loom)` the pin's words are the model's, of another size.
#[cfg(not(all(loom, test)))]
const _: () = assert!(std::mem::align_of::<Slot>() >= 128 && std::mem::size_of::<Slot>() == 512);

pub(super) const READER_SLOTS: usize = 256;

/// The slots a table of readers holds in its first array: the engine's and
/// the callers' first 256.
pub(super) const TABLE_FIXED: usize = ENGINE_SLOTS + READER_SLOTS;

/// The chunks past the first array a table may claim, chunk `k` of
/// `READER_SLOTS << k` slots: room for a quarter of a billion handles past
/// the first, more than the memory their slots would take.
pub(super) const GROWN_CHUNKS: usize = 20;

/// A table indexed by reader slot -- the slots themselves (`Readers`) or
/// each slot's count of shared writes (`Shared::write_counts`): the first
/// `TABLE_FIXED` in one array, whose index is a compare with a constant as
/// the boxed slice's was a compare with its length, and past them chunks
/// made as handles come to need them (`Readers::claim`, `Grown::reach`),
/// each published once and kept to the table's drop, so that a reader past
/// the callers' 256th is served and no slot's address ever moves under a
/// thread that holds it. A chunk is never given back while the store is
/// open: it is as large as the most handles the caller held at once, and a
/// slot in it is claimed again as the first array's are.
pub(super) struct Grown<T> {
    /// A boxed slice of `TABLE_FIXED`, its length kept in it as the table's
    /// was before it grew: held to a constant length, the walk over it
    /// was compiled another way, 130 instructions more a walk
    /// (`scripts/cost.sh`, the load's `MemTable::recycle_stream`).
    pub(super) fixed: Box<[T]>,
    /// The crate's atomics (`crate::sync`): `std`'s, and loom's under the
    /// model checker, which sees a chunk's publish and a walk's `grew`.
    pub(super) more: [crate::sync::AtomicPtr<T>; GROWN_CHUNKS],
    /// Held by whoever makes a chunk, so that two do not make one each.
    pub(super) grow: std::sync::Mutex<()>,
    pub(super) make: fn() -> T,
}

/// Chunk `k`'s length.
pub(super) const fn grown_len(k: usize) -> usize {
    READER_SLOTS << k
}

#[cfg(test)]
mod grown_tests {
    use super::*;

    /// A table reached at a slot two chunks past the first array walks to
    /// that slot: its walk ends at the first chunk not made, so the reach
    /// makes the chunks before the slot's as well as its own.
    #[test]
    fn a_reach_past_the_first_chunk_is_inside_the_walk() {
        let g: Grown<u8> = Grown::new(|| 0);
        let i = TABLE_FIXED + READER_SLOTS * 3;
        assert_eq!(grown_at(i), (2, 0), "premise: the first slot of chunk 2");
        g.reach(i);
        assert_eq!(
            g.iter().count(),
            TABLE_FIXED + grown_len(0) + grown_len(1) + grown_len(2),
            "the walk reaches the slot's chunk"
        );
        assert!(g.get(i).is_some(), "the slot is the table's");
    }
}

/// The chunk an index past the first array lies in, and its place there:
/// chunk `k` starts `READER_SLOTS * (2^k - 1)` past the array. The
/// reader table's; its paths take the first array's length from the array
/// (`grown_at_past`).
#[cfg(test)]
pub(super) fn grown_at(i: usize) -> (usize, usize) {
    grown_at_past(TABLE_FIXED, i)
}

/// `grown_at` for a table whose first array holds `first`: the reader
/// table's `TABLE_FIXED`, or a model's few (`Readers::with_slots`).
#[inline(always)]
pub(super) fn grown_at_past(first: usize, i: usize) -> (usize, usize) {
    let j = i - first;
    let q = j / READER_SLOTS + 1;
    let k = (usize::BITS - 1 - q.leading_zeros()) as usize;
    (k, j - READER_SLOTS * ((1 << k) - 1))
}

impl<T> Grown<T> {
    pub(super) fn new(make: fn() -> T) -> Grown<T> {
        Grown::with_first(make, TABLE_FIXED)
    }

    /// `new` with a first array of `first` elements: the reader table's
    /// `TABLE_FIXED`, or a model's few (`Readers::with_slots`), which
    /// never grows past it.
    pub(super) fn with_first(make: fn() -> T, first: usize) -> Grown<T> {
        let fixed: Box<[T]> = (0..first).map(|_| make()).collect();
        Grown {
            fixed,
            more: std::array::from_fn(|_| crate::sync::AtomicPtr::new(std::ptr::null_mut())),
            grow: std::sync::Mutex::new(()),
            make,
        }
    }

    /// Chunk `k`, or none where nobody has made it.
    pub(super) fn chunk(&self, k: usize) -> Option<&[T]> {
        let p = self.more[k].load(AtomicOrdering::SeqCst);
        // SAFETY: a chunk published is `grown_len(k)` made elements, freed
        // only by the table's drop.
        (!p.is_null()).then(|| unsafe { std::slice::from_raw_parts(p, grown_len(k)) })
    }

    /// Chunk `k`, made where nobody has: published sequentially consistent
    /// before any of its slots is claimed, so that a sweep that reads the
    /// pointer after its bump sees every slot pinned past the bump.
    pub(super) fn chunk_made(&self, k: usize) -> &[T] {
        if let Some(c) = self.chunk(k) {
            return c;
        }
        let _g = self.grow.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = self.chunk(k) {
            return c;
        }
        let made: Box<[T]> = (0..grown_len(k)).map(|_| (self.make)()).collect();
        let p = Box::into_raw(made) as *mut T;
        self.more[k].store(p, AtomicOrdering::SeqCst);
        // SAFETY: just made, and kept to the drop.
        unsafe { std::slice::from_raw_parts(p, grown_len(k)) }
    }

    /// The chunk that holds index `i` made, where `i` is past the array,
    /// and every chunk before it: what a table indexed beside the slots
    /// does for a slot the reader table has just handed out. Every chunk
    /// to `i`'s, since a walk of the table (`iter`) ends at the first
    /// chunk not made, and a slot handed out past a chunk this table was
    /// never asked to reach would be past the walk's end.
    pub(super) fn reach(&self, i: usize) {
        if i >= self.fixed.len() {
            for k in 0..=grown_at_past(self.fixed.len(), i).0 {
                self.chunk_made(k);
            }
        }
    }

    /// Element `i`, or none past every chunk made.
    #[inline(always)]
    pub(super) fn get(&self, i: usize) -> Option<&T> {
        if let Some(s) = self.fixed.get(i) {
            return Some(s);
        }
        if !self.grew() {
            return None;
        }
        self.get_past(i)
    }

    /// `get` past the first array, out of line: inline, the sweeps that ask
    /// for the slot they last found pinned carried it (`Readers::pins_for`,
    /// a commit's recycling of the record stream).
    #[cold]
    #[inline(never)]
    pub(super) fn get_past(&self, i: usize) -> Option<&T> {
        let (k, at) = grown_at_past(self.fixed.len(), i);
        if k >= GROWN_CHUNKS {
            return None;
        }
        self.chunk(k).map(|c| &c[at])
    }

    /// An index past the array, whose chunk was made before the index was
    /// handed out.
    #[cold]
    #[inline(never)]
    pub(super) fn past(&self, i: usize) -> &T {
        self.get(i)
            .expect("a slot past the reader table's first array, of a chunk made")
    }

    /// The first array.
    #[inline(always)]
    pub(super) fn first(&self) -> &[T] {
        &self.fixed[..]
    }

    /// Whether any chunk past the first array was made: one load,
    /// sequentially consistent, as the chunk's publish is (`chunk_made`):
    /// a sweep reads it after its bump, and a pin in a chunk made before
    /// the bump is one that walk has to see. An acquire after the bump's
    /// read-modify-write is not ordered by it in the language model;
    /// on x86-64 and ARMv8 the two compile alike. What holds a pin in a
    /// chunk made beside a sweep is the pin's own sequentially consistent
    /// store and its read of the epoch again (`Readers::pin_at`), against
    /// the sweep's bump: this read and the chunk's publish weakened alone
    /// pass the grown table's model, and the pin's store weakened fails it
    /// (`scripts/loom.sh`'s red input `pin-grown`).
    #[inline(always)]
    pub(super) fn grew(&self) -> bool {
        !self.more[0].load(AtomicOrdering::SeqCst).is_null()
    }

    /// Every element, in index order: the array, then each chunk made.
    pub(super) fn iter(&self) -> impl Iterator<Item = &T> {
        self.fixed
            .iter()
            .chain((0..GROWN_CHUNKS).map_while(|k| self.chunk(k)).flatten())
    }
}

impl<T> std::ops::Index<usize> for Grown<T> {
    type Output = T;

    /// The array's element by a compare and an address, and past it the
    /// chunk's, out of line. A handle's own operations reach its slot
    /// through the line it keeps (`SlotLine`), with no index at all.
    #[inline(always)]
    fn index(&self, i: usize) -> &T {
        match self.fixed.get(i) {
            Some(s) => s,
            None => self.past(i),
        }
    }
}

impl<T> Drop for Grown<T> {
    fn drop(&mut self) {
        for (k, p) in self.more.iter().enumerate() {
            let p = p.load(AtomicOrdering::Relaxed);
            if !p.is_null() {
                // SAFETY: made by `chunk_made` as a boxed slice of this
                // length, and nothing borrows the table at its drop.
                drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(p, grown_len(k))) });
            }
        }
    }
}

// SAFETY: the chunks are owned as the array is, and shared only by `&`;
// the elements' own `Sync` is what a shared table relies on.
unsafe impl<T: Send> Send for Grown<T> {}
// SAFETY: as `Send`'s.
unsafe impl<T: Sync> Sync for Grown<T> {}

pub(super) use slot_line::SlotLine;

/// A handle's own slot, by its address, in a module of its own so that
/// the one way to make one is `SlotLine::of`: a handle's literal names a
/// line resolved from the slot it is given, and a handle that holds a slot
/// with no line to it does not compile.
mod slot_line {
    use super::{Readers, Slot};

    /// A handle's own slot, by its address: resolved once, when the handle
    /// is made, so that each operation's pin, unpin and counts reach the
    /// slot with no index into the table and no compare for the chunks
    /// past its first array. Null for a handle with no slot, whose
    /// operations ask nothing of it (`Reader::own`).
    #[derive(Clone, Copy)]
    pub(in crate::db) struct SlotLine(*const Slot);

    impl SlotLine {
        /// The line of `slot`, or else of `pin_slot`, in `readers`: the
        /// table of the `Shared` the handle holds.
        pub(in crate::db) fn of(
            readers: &Readers,
            slot: Option<usize>,
            pin_slot: Option<usize>,
        ) -> SlotLine {
            SlotLine(
                slot.or(pin_slot)
                    .map_or(std::ptr::null(), |i| &readers.slots[i] as *const Slot),
            )
        }

        /// The address: null for a handle with no slot.
        #[inline(always)]
        pub(in crate::db) fn get(self) -> *const Slot {
            self.0
        }
    }
}

// SAFETY: the address of a slot of the reader table, whose slots are
// shared by `&` and never move; the handle that keeps it holds the table's
// `Shared` by an `Arc`, so the slot outlives it.
unsafe impl Send for SlotLine {}

/// Slots the engine keeps for itself ahead of the callers' 256: the
/// writer's, which its operations pin, the upkeep thread's, which its
/// passes pin, the segment work's (`Maint`), the seal threads', which
/// each pins to publish its table's snapshot
/// -- one for each frozen table the list holds and one more, since a
/// table a `sync` hands without a freeze (`Db::hand_tail`) starts its
/// seal beside theirs and all may be at their start together; a seal
/// past those starts only once the list has room, which is past the
/// oldest seal's publish -- and one spare, so a claimant added next does
/// not take a seal's. Apart, so a caller holding every handle it may
/// have cannot leave the engine without one.
pub(super) const ENGINE_SLOTS: usize = 3 + FROZEN_CAP + 1 + 1;

impl Readers {
    /// `asym`: the sweep fences for the pins where the kernel lets it
    /// (`Options::asym_pins`); otherwise every pin fences and no sweep
    /// does.
    pub(super) fn new(asym: bool) -> Readers {
        Readers::with_slots(asym, ENGINE_SLOTS + READER_SLOTS)
    }

    /// `new` with `slots` slots: the engine's and the callers', or a
    /// model's few (`loom_models`), whose sweeps walk every slot.
    pub(super) fn with_slots(asym: bool, slots: usize) -> Readers {
        Readers {
            epoch: crate::sync::AtomicU64::new(1),
            slots: Grown::with_first(Slot::new, slots),
            asym: asym && register_membarrier(),
            barriers: AtomicU64::new(0),
            block_slot: crate::sync::AtomicUsize::new(usize::MAX),
            block_epoch: crate::sync::AtomicU64::new(0),
            block_hits: AtomicU64::new(0),
            block_walks: AtomicU64::new(0),
            staged: StagedAt(crate::sync::AtomicU64::new(0)),
            freer: Freer::default(),
        }
    }

    /// The slot `_s`, in a store under a cipher, holding something of the
    /// store's cache from here, or nothing: counted for this thread
    /// (`pager::debug_pinned`), and beside that where the slot is one of the
    /// store's own (`pager::debug_lent`). A caller's handle holds what its
    /// caller has been lent, whatever the store does meanwhile on that
    /// thread. A pin's own count is `Reader::pin_own`'s.
    #[inline(always)]
    pub(super) fn held(&self, _s: &Slot, _taken: bool) {
        #[cfg(debug_assertions)]
        {
            pager::debug_pinned(_taken);
            let own = self.slots.first();
            if own[..ENGINE_SLOTS.min(own.len())]
                .as_ptr_range()
                .contains(&std::ptr::from_ref(_s))
            {
                pager::debug_lent(_taken);
            }
        }
    }

    /// The writer: a new epoch, after publishing what it replaces.
    pub(super) fn bump(&self) -> u64 {
        self.epoch.fetch_add(1, AtomicOrdering::SeqCst) + 1
    }

    /// The epoch a thing about to be published is published at: one no
    /// snapshot taken before this call ends at or past, so that it holds
    /// nothing of the thing's (`Readers::close_at`), and one every reader
    /// that finds the thing published reads, or a later one.
    pub(super) fn birth(&self) -> u64 {
        self.bump()
    }

    /// The oldest epoch a reader that can reach something published at
    /// `born` or later is pinned at, or `u64::MAX` when none is: of what
    /// was published from `born` on, nothing retired at an epoch at or
    /// below it can still be walked. One walk of the table, and one
    /// barrier, for a whole sweep; asking per item walked it once an item.
    pub(super) fn oldest_reaching(&self, born: u64) -> u64 {
        self.sync_pins();
        self.walk_pins(born)
    }

    /// Whether an operation of a handle's that may hold a position in the
    /// batch staged in the live table, published at `born`, stands: a pin
    /// with no end, no later than the last at which a position was taken,
    /// where one has been since the table was live. A pin with an end is a
    /// snapshot's, a cursor's (`Reader::cursor_ends`) or a long scan's
    /// (`Reader::scan_ends`) over a commit. A
    /// handle in the middle of a read of a commit is taken for one of the
    /// batch's where another has read the batch since: a table made again
    /// and no wrong answer.
    pub(super) fn reads_staged(&self, born: u64) -> bool {
        let last = self.staged.load(AtomicOrdering::SeqCst);
        if last == 0 || last < born {
            return false;
        }
        self.sync_pins();
        self.slots.iter().skip(ENGINE_SLOTS).any(|s| {
            let at = s.epoch.load(AtomicOrdering::SeqCst);
            at != 0 && at <= last && s.upto.load(AtomicOrdering::SeqCst) == u64::MAX
        })
    }

    /// The end of what `s`'s pin holds set at the epoch as it stands
    /// (`Slot::upto`), which is answered: called by a snapshot once it has
    /// loaded its state, and holding nothing else. What it reaches by that
    /// state was published before it, however long before this call it was
    /// loaded: each thing's epoch of publishing was
    /// taken before the publish (`Readers::birth`), the publish came before
    /// the load that found it, and this read of the epoch comes after, so
    /// it reads that epoch or a later one.
    pub(super) fn close_at(&self, s: &Slot) -> u64 {
        self.close_holding(s, 0)
    }

    /// `close_at`, for an end that holds the published forms as well where
    /// `forms` says so (`IN_PLACE`).
    pub(super) fn close_holding(&self, s: &Slot, forms: u64) -> u64 {
        let e = self.epoch.load(AtomicOrdering::SeqCst) | forms;
        s.upto.store(e, AtomicOrdering::SeqCst);
        e
    }

    /// The end of what `s`'s pin holds taken away, before its reader, inside
    /// an operation, loads a state that may have been published past it
    /// (`Reader::move_to`). By the pin's own protocol: the store, and the
    /// epoch read after it. Where that reads the epoch from before a
    /// retirement's bump, the store came before the sweep's read of it, and
    /// the sweep finds a pin with no end; where it reads the bump, what the
    /// bump retired was replaced already, and the load after finds what
    /// replaced it. The pin itself stands throughout, at an epoch no later
    /// than any of this.
    pub(super) fn reopen_at(&self, s: &Slot) {
        s.upto.store(u64::MAX, AtomicOrdering::SeqCst);
        let _ = self.epoch.load(AtomicOrdering::SeqCst);
    }

    /// Whether a caller's handle is pinned with no end, inside an operation
    /// or with a cursor at rest, or with a long scan's (`IN_PLACE`): a form
    /// replaced now in what the state holds would wait for it. Relaxed: what
    /// it is asked for frees nothing.
    #[cold]
    pub(super) fn a_caller_stands(&self) -> bool {
        self.slots.iter().skip(ENGINE_SLOTS).any(|s| {
            !matches!(s.epoch.load(AtomicOrdering::Relaxed), 0 | u64::MAX)
                && s.upto.load(AtomicOrdering::Relaxed) >= IN_PLACE
        })
    }

    /// Whether a caller's handle holds a state, inside an operation, with a
    /// cursor at rest or as a snapshot: what is replaced may wait for it.
    #[cold]
    pub(super) fn a_caller_holds(&self) -> bool {
        let callers = self.slots.iter().skip(ENGINE_SLOTS);
        let pins = |s: &Slot| s.epoch.load(AtomicOrdering::Relaxed);
        callers.map(pins).any(|p| !matches!(p, 0 | u64::MAX))
    }

    /// What `take` loads, and the pin of a snapshot of it (`move_up_at`):
    /// the epoch read before the first load, so that whatever retires the
    /// state is tagged past it, and the end of what the snapshot holds read
    /// after the last, as `close_at` reads it. Every look of `take` at the
    /// store's state stands between the two, since it may look again and
    /// answer the later one (`Reader::dirty_at`).
    pub(super) fn pin_over<T>(&self, take: impl FnOnce() -> T) -> (T, (u64, u64)) {
        let pin = self.epoch.load(AtomicOrdering::SeqCst);
        let taken = take();
        (taken, (pin, self.epoch.load(AtomicOrdering::SeqCst)))
    }

    /// `s`, pinned from no later than `pin` and with no end, made the pin of
    /// a snapshot alone. Two stores, and whichever of the words a sweep
    /// finds moved, what it reads holds all the snapshot reaches: the old
    /// epoch is before the new one, and no end is past every end.
    pub(super) fn move_up_at(&self, s: &Slot, (pin, upto): (u64, u64)) {
        s.upto.store(upto, AtomicOrdering::SeqCst);
        s.epoch.store(pin, AtomicOrdering::SeqCst);
    }

    /// Whether the pin a sweep found holding an item published at `born`
    /// stands as it stood: `by`'s slot pinned at `at`, and its end not
    /// short of the item. Relaxed, as the remembered pin's look is
    /// (`pins_for`): a stale reading keeps what could go, until the next
    /// sweep, and frees nothing. A long scan's end, past every epoch as a
    /// number, is taken to be no shorter: it was read past the birth of what
    /// the pin was found holding, or as that came and went.
    #[inline]
    pub(super) fn stands(&self, by: usize, at: u64, born: u64) -> bool {
        self.slots.get(by).is_some_and(|s| {
            s.epoch.load(AtomicOrdering::Relaxed) == at
                && s.upto.load(AtomicOrdering::Relaxed) >= born
        })
    }

    /// The oldest epoch a reader could still hold a borrow into one of the
    /// store's files from: each slot's `page` where it has set one, and
    /// its pin otherwise. What a store's cache of plaintext waits out
    /// (`PagerGrace`); `pins_for` is what a retired state waits out,
    /// which a snapshot holds and a file's reader need not.
    ///
    /// A slot not pinned holds nothing. One pinned holds from its pin, or
    /// from its `page` where that is later, and nothing where `page` is
    /// `u64::MAX`. A `page` at or before the pin is one an earlier
    /// operation of the slot left, since the epoch only rises and a rest
    /// comes after the pin it rests: it is read as the pin, so nothing
    /// has to clear it when an operation ends.
    #[cfg(any(feature = "cipher", test))]
    pub(super) fn oldest_lent(&self) -> u64 {
        self.sync_pins();
        self.slots
            .iter()
            .filter_map(|s| {
                let e = s.epoch.load(AtomicOrdering::SeqCst);
                if e == 0 || e == u64::MAX {
                    return None;
                }
                match s.page.load(AtomicOrdering::SeqCst) {
                    u64::MAX => None,
                    p => Some(p.max(e)),
                }
            })
            .min()
            .unwrap_or(u64::MAX)
    }

    /// `slot`'s reader holds nothing it was lent of the store's files
    /// before now: `page` at the epoch as it stands, by the pin's own
    /// protocol, and always fenced, since the cache's evictor issues no
    /// barrier of its own before it reads this.
    pub(super) fn page_pin_at(&self, s: &Slot) {
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.page.store(e, AtomicOrdering::SeqCst);
            if self.epoch.load(AtomicOrdering::SeqCst) == e {
                #[cfg(all(test, target_os = "linux", feature = "cipher"))]
                super::cipher_looks::held_anew();
                return;
            }
        }
    }

    /// `slot`'s `page` set to `to`: zero for a slot whose pin says it all
    /// again, `u64::MAX` for one that holds nothing of any file though it
    /// is pinned -- a snapshot between its reads, an operation waiting.
    pub(super) fn page_set_at(&self, s: &Slot, to: u64) {
        s.page.store(to, AtomicOrdering::SeqCst);
    }

    /// Whether `slot` says it holds nothing of any file (`page_idle_at`).
    pub(super) fn page_is_idle_at(&self, s: &Slot) -> bool {
        s.page.load(AtomicOrdering::Relaxed) == u64::MAX
    }

    /// `slot`'s reader holds nothing it was lent, for a wait or a step
    /// that reads no file, until `page_back`. Under debug assertions the
    /// thread counts as unpinned meanwhile, so a read of a file inside
    /// what was called a wait panics (`pager::debug_pinned`) where in a
    /// release build it would read pages the cache may be giving back.
    pub(super) fn page_idle_at(&self, s: &Slot) {
        // One wait inside another would end the outer one's word with its
        // own (`Reader::lends`).
        debug_assert!(
            !self.page_is_idle_at(s),
            "a reader that holds nothing says so again"
        );
        self.held(s, false);
        self.page_set_at(s, u64::MAX);
    }

    /// The end of `page_idle_at`: what the reader is lent from here it holds.
    pub(super) fn page_back(&self, slot: usize) {
        self.page_back_at(&self.slots[slot]);
    }

    /// `page_back` of a slot by its address.
    pub(super) fn page_back_at(&self, s: &Slot) {
        // One that never said it held nothing holds what it held.
        #[cfg(debug_assertions)]
        if self.page_is_idle_at(s) {
            self.held(s, true);
        }
        self.page_pin_at(s);
    }

    /// The pins a sweep whose lowest tag is `lowest` judges by: where the
    /// sweep fences for the pins (`asym`), the slots are read once without
    /// the barrier first, and a pin with no end (`Slot::upto`) seen at an
    /// epoch below every tag means the sweep frees nothing whatever the barrier would show, so none is
    /// issued -- a reader that pins and reads for a while, the upkeep
    /// thread's pass over the state a landing replaced, is the common
    /// case, and the writer's every operation asks at its end while a
    /// replaced state waits. The first version asked with the barrier
    /// each time: three thousand barriers, forty milliseconds, in a burst
    /// of a hundred thousand puts. The answer without the barrier is
    /// trusted only to say no: a pin it sees may be gone, which frees
    /// nothing early; a pin it misses is the barrier's to find.
    pub(super) fn pins_for(&self, lowest: u64) -> Pins {
        // The pin the last walk found below every tag, still there: no
        // pin since is below it, no tag since is at or below it, so the
        // answer is the one that walk gave and nothing it did not free is
        // freed now. A slot read as still pinned that has left frees
        // nothing early; one read as gone takes the walk below, which is
        // the protocol's.
        let at = self.block_slot.load(AtomicOrdering::Relaxed);
        // A pin remembered past the first array is walked for, as one
        // remembered nowhere is: the answer is the walk's either way, and
        // the array alone keeps this look the compare it was.
        if let Some(slot) = self.slots.first().get(at) {
            let epoch = self.block_epoch.load(AtomicOrdering::Relaxed);
            if epoch < lowest
                && slot.epoch.load(AtomicOrdering::Relaxed) == epoch
                && slot.upto.load(AtomicOrdering::Relaxed) == u64::MAX
            {
                self.block_hits.fetch_add(1, AtomicOrdering::Relaxed);
                return Pins::open(epoch, at);
            }
        }
        self.pins_walk(lowest)
    }

    /// Whether the pin the last sweep of `list` kept all it left by still
    /// stands, so that a sweep would free nothing (`RetireList::kept_by`),
    /// asked before the list is taken. The writer asks at its
    /// every operation's end while anything waits: a read held across four
    /// hundred landings made a put a hundred times itself. Whoever publishes
    /// sweeps for itself (`retire_in`), and so does a snapshot's release.
    ///
    /// A sweep left out is not counted (`RetireList::asks`), and the pin is
    /// read with no order: a pin that leaves as this is asked may be read as
    /// standing here while its own sweep reads the asker's pin. What
    /// could have gone then waits for the next operation's end past the pin,
    /// the next publish or the segment work's quiet sweep, whichever is first.
    /// Nothing is freed early by it.
    #[inline]
    pub(super) fn blocks<T>(&self, list: &RetireList<T>) -> bool {
        let stands = list.kept_stands(self);
        if stands {
            self.block_hits.fetch_add(1, AtomicOrdering::Relaxed);
        }
        stands
    }

    /// `pins_for` where the remembered pin does not answer: the walk of
    /// every slot, behind the barrier where the plain walk frees nothing,
    /// and the lowest pin with no end it finds remembered: a snapshot's is
    /// remembered by what it holds (`RetireNode::by`), since it holds some
    /// of a list and not the rest. Out of line, so that the remembered
    /// pin's answer saves no register for it.
    #[inline(never)]
    pub(super) fn pins_walk(&self, lowest: u64) -> Pins {
        let pins = if self.asym {
            let seen = self.walk_pins_at();
            if seen.oldest < lowest {
                seen
            } else {
                self.sync_pins();
                self.walk_pins_at()
            }
        } else {
            self.walk_pins_at()
        };
        self.block_walks.fetch_add(1, AtomicOrdering::Relaxed);
        // The lowest pin seen is remembered whether or not it is below this
        // list's tags: a sweep of another list, whose tags are all above
        // it, is answered by it next. Cleared only where no slot was pinned
        // at all.
        if pins.oldest == u64::MAX {
            self.block_slot.store(usize::MAX, AtomicOrdering::Relaxed);
        } else {
            self.block_epoch.store(pins.oldest, AtomicOrdering::Relaxed);
            self.block_slot.store(pins.at, AtomicOrdering::Relaxed);
        }
        pins
    }

    /// The lowest pinned epoch over every slot whose pin reaches `born`, as
    /// the slots read now: a slot's pin first and its end after, as
    /// `Pins::take` reads them.
    pub(super) fn walk_pins(&self, born: u64) -> u64 {
        // Its own loop, of the epochs alone: through `walk_pins_at` the
        // slot each was found in lived past the loop for the chunks' walk,
        // a select a slot more than the loop that drops it
        // (`scripts/cost.sh`, the load's `MemTable::recycle_stream`). The
        // lowest less one, so that one compare passes both a slot with no
        // pin, zero, and one claimed with none yet, the largest.
        let mut under = u64::MAX - 1;
        for s in self.slots.first() {
            let v = s.epoch.load(AtomicOrdering::SeqCst).wrapping_sub(1);
            if v < under && end_reaches(s.upto.load(AtomicOrdering::SeqCst), born) {
                under = v;
            }
        }
        let mut low = under + 1;
        if self.slots.grew() {
            low = low.min(self.walk_past_epochs(born));
        }
        low
    }

    /// `walk_pins` over the chunks past the first array.
    #[cold]
    #[inline(never)]
    pub(super) fn walk_past_epochs(&self, born: u64) -> u64 {
        let mut pins = Pins::open(u64::MAX, usize::MAX);
        self.walk_past(&mut pins);
        pins.oldest_reaching(born)
    }

    /// Every pin a sweep is to judge by, as the slots read now.
    pub(super) fn walk_pins_at(&self) -> Pins {
        let mut pins = Pins::open(u64::MAX, usize::MAX);
        // The first array as a slice, as the table was before it grew:
        // through the chained iterator every slot of the walk paid for the
        // chain's state, a third of an instruction a commit of the load
        // (`scripts/cost.sh`, `Readers::pins_walk`).
        for (i, s) in self.slots.first().iter().enumerate() {
            pins.take(i, s);
        }
        if self.slots.grew() {
            self.walk_past(&mut pins);
        }
        pins
    }

    /// `walk_pins_at` over the chunks past the first array.
    #[cold]
    #[inline(never)]
    pub(super) fn walk_past(&self, pins: &mut Pins) {
        for (i, s) in self.slots.iter().enumerate().skip(self.slots.first().len()) {
            pins.take(i, s);
        }
    }

    /// A slot for a reader handle's life: one of the first array's
    /// callers' slots, or past them one of a chunk's, the chunk made where
    /// every slot of those before it is taken (`Grown`). None only past
    /// every chunk the table may make.
    pub(super) fn claim(&self) -> Option<usize> {
        self.claim_in(ENGINE_SLOTS..ENGINE_SLOTS + READER_SLOTS)
            .or_else(|| self.claim_past())
    }

    /// `claim` past the first array. The slot is claimed after its chunk
    /// is published, so a sweep that misses the chunk misses no pin.
    #[cold]
    pub(super) fn claim_past(&self) -> Option<usize> {
        let mut base = self.slots.first().len();
        for k in 0..GROWN_CHUNKS {
            let c = self.slots.chunk_made(k);
            if let Some(at) = c.iter().position(|s| {
                s.epoch
                    .compare_exchange(0, u64::MAX, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
                    .is_ok()
            }) {
                return Some(base + at);
            }
            base += c.len();
        }
        None
    }

    /// One of the engine's own slots, for the writer or the upkeep thread.
    pub(super) fn claim_engine(&self) -> Option<usize> {
        self.claim_in(0..ENGINE_SLOTS)
    }

    pub(super) fn claim_in(&self, range: std::ops::Range<usize>) -> Option<usize> {
        let first = self.slots.first();
        range.into_iter().find(|&i| {
            first[i]
                .epoch
                .compare_exchange(0, u64::MAX, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
                .is_ok()
        })
    }

    pub(super) fn release(&self, slot: usize) {
        self.slots[slot].page.store(0, AtomicOrdering::SeqCst);
        self.slots[slot]
            .upto
            .store(u64::MAX, AtomicOrdering::SeqCst);
        self.slots[slot].epoch.store(0, AtomicOrdering::SeqCst);
    }

    /// The distinct compact pages the handles have touched in the
    /// `stretch` of the form serving, summed: a handle idle since an
    /// earlier one left its count of that one's.
    pub(super) fn footprint(&self, stretch: u64) -> u64 {
        self.slots
            .iter()
            .map(|s| s.zcpages.load(AtomicOrdering::Relaxed))
            .filter(|w| w >> FOOTPRINT_STRETCH == footprint_word(stretch, 0) >> FOOTPRINT_STRETCH)
            .map(|w| w & ((1 << FOOTPRINT_STRETCH) - 1))
            .sum()
    }

    /// One handle statistic, summed over the slots.
    pub(super) fn stat(&self, pick: impl Fn(&Slot) -> &AtomicU64) -> u64 {
        self.slots
            .iter()
            .map(|s| pick(s).load(AtomicOrdering::Relaxed))
            .sum()
    }

    /// Pin the current epoch in `slot`: a load, a store, and the load
    /// again, so an epoch the writer bumped between the two is not the one
    /// left pinned. Between operations a claimed slot holds `u64::MAX`,
    /// which no retirement is ever older than. With the sweep fencing
    /// (`asym`) the store is a plain one and the loads acquire; the
    /// compiler fence keeps the second load after the store, and the
    /// processor's own reordering of the two is what the sweep's barrier
    /// on this thread resolves: a load it moved ahead of the store either
    /// precedes the barrier, in which case the sweep's bump is what it
    /// re-reads after, or follows it, in which case so does the store.
    #[cfg(test)]
    pub(super) fn pin(&self, slot: usize) {
        self.pin_at(&self.slots[slot]);
    }

    /// `pin` of a slot by its address.
    #[inline]
    pub(super) fn pin_at(&self, s: &Slot) {
        pager::debug_pinned(true);
        if self.asym {
            loop {
                let e = self.epoch.load(AtomicOrdering::Acquire);
                s.epoch.store(e, AtomicOrdering::Release);
                std::sync::atomic::compiler_fence(AtomicOrdering::SeqCst);
                if self.epoch.load(AtomicOrdering::Acquire) == e {
                    return;
                }
            }
        }
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.epoch.store(e, AtomicOrdering::SeqCst);
            if self.epoch.load(AtomicOrdering::SeqCst) == e {
                return;
            }
        }
    }

    /// The sweep's side of the pins' ordering: every thread's barrier,
    /// where the pin itself does not fence. Called once a sweep, before
    /// the slots are read and after the epoch was bumped.
    pub(super) fn sync_pins(&self) {
        if self.asym {
            self.barriers.fetch_add(1, AtomicOrdering::Relaxed);
            membarrier_all_threads();
        }
    }

    /// Release suffices: a sweep's read of the pins wants the unpin to
    /// come after the reads it ends, and nothing here waits on it. A
    /// handle's leave sweeps nothing after it, and so trusts nothing to
    /// its read of a retire list (`quiet_litmus`): what a handle's read
    /// held as it ended is the quiet sweep's (`sweep_quiet_lists`).
    #[cfg(test)]
    pub(super) fn unpin(&self, slot: usize) {
        self.unpin_at(&self.slots[slot]);
    }

    /// `unpin` of a slot by its address.
    #[inline]
    pub(super) fn unpin_at(&self, s: &Slot) {
        pager::debug_pinned(false);
        s.epoch.store(u64::MAX, AtomicOrdering::Release);
    }

    /// A snapshot's unpin at its release (`release_and_sweep`), sequentially
    /// consistent: its half of a store-buffering pair whose other half is a
    /// retirement's push (`RetireList::push`) and the quiet sweep's read of
    /// the pins after it (`Readers::read_in_flight`). The release then reads
    /// the lists' lengths (`RetireList::len_quiet`), so that either it sees
    /// what was retired and sweeps it, or the quiet sweep sees its pin gone.
    /// The pair is held by `quiet_litmus`'s release case, its two halves
    /// and nothing between; the sequentially consistent clear of the
    /// snapshot's flag before this unpin is not relied on.
    ///
    /// The end goes first, so that the slot's next pin has none until its
    /// own snapshot sets it: under the last one's, a sweep would free what
    /// the next had loaded and was published past it.
    pub(super) fn unpin_snapshot(&self, s: &Slot) {
        pager::debug_pinned(false);
        s.upto.store(u64::MAX, AtomicOrdering::SeqCst);
        s.epoch.store(u64::MAX, AtomicOrdering::SeqCst);
    }

    /// Between an unpin that is no snapshot's (`unpin_at`) and a look at the
    /// lists' lengths by whoever gave the pin up (`fence_and_sweep`): the
    /// fence that makes of the two the half of a pair that `unpin_snapshot` and
    /// that look are. Held by `quiet_litmus`, which runs the two as the engine
    /// does.
    pub(super) fn fence_unpin(&self) {
        crate::sync::fence(AtomicOrdering::SeqCst);
    }

    /// Whether a pin older than `below` stands that is no snapshot's,
    /// `snapshot` saying of a slot whether its pin is (`WriteCount`'s
    /// flag, set after a snapshot's pin and cleared before its unpin): a
    /// read in flight that may hold something retired before `below`. A
    /// snapshot's is none though it has no end (`Readers::reopen_at`): the
    /// operation that took it away sweeps at its own (`move_and_sweep`,
    /// `release_and_sweep`). Its
    /// reads of the pins are sequentially consistent, after the push of
    /// everything it looks past (`RetireList::push`): the other half of the
    /// pair a snapshot's release makes (`Readers::unpin_snapshot`). What
    /// holds these reads' ordering: the language model's total order of
    /// sequentially consistent accesses, which the pair needs; not loom,
    /// which reads a sequentially consistent access as an acquire or a
    /// release and fences after the push (`crate::sync`), so that a model
    /// with these reads relaxed passes; not the processors either, where
    /// the push's read-modify-write is a fence on x86-64 and the reads
    /// relaxed showed nothing on any leg of hosted runs 47764899329 and
    /// 47764954691 (2,000,000 rounds a group, three groups a leg, on
    /// x86-64, ARM Linux and Apple Silicon). `tests/source.rs` holds the
    /// four accesses of the pair to `SeqCst` by their text.
    pub(super) fn read_in_flight(&self, below: u64, snapshot: impl Fn(usize) -> bool) -> bool {
        self.slots.iter().enumerate().any(|(i, s)| {
            let e = s.epoch.load(AtomicOrdering::SeqCst);
            e != 0 && e != u64::MAX && e < below && !snapshot(i)
        })
    }

    /// Whether an operation of the engine's own is pinned at an epoch before
    /// `below`, but for the one of slot `own`: past the caller's barrier
    /// (`sync_pins`).
    #[cold]
    pub(super) fn engine_in_flight(&self, below: u64, own: Option<usize>) -> bool {
        self.slots
            .iter()
            .take(ENGINE_SLOTS)
            .enumerate()
            .any(|(i, s)| {
                let e = s.epoch.load(AtomicOrdering::SeqCst);
                e != 0 && e != u64::MAX && e < below && Some(i) != own
            })
    }
}

/// What a delete adds to `MemTable::tombs`, whose lower bits count the puts
/// over a value: one word says that there is a tombstone, which every read
/// asks, and how many keys may be left without a value, which a scan under
/// a cipher asks (`Reader::rest_keys`).
pub(super) const DELETED: usize = 1 << 30;

impl MemTable {
    /// The store's pool its blocks come from, for a test's refusal.
    pub(super) fn block_pool(&self) -> Option<std::sync::Arc<blocks::BlockPool>> {
        self.vals.src.pool().cloned()
    }

    /// The bytes the table's keys and values take in its arenas, for a
    /// seal that says what its pieces will hold (`vault::expect`).
    pub(super) fn arena_used(&self) -> usize {
        [&self.keys, &self.vals, &self.vals2]
            .iter()
            .map(|a| a.census().0 as usize)
            .sum()
    }

    /// What the table holds, for `Reader::memory_census`: the bytes its
    /// arenas have reserved and the bytes of their blocks, the same of its
    /// slabs, and its index's slots -- apart from the snapshots it keeps.
    pub(super) fn census(&self) -> [u64; 5] {
        let (mut au, mut ac) = (0, 0);
        for a in [&self.keys, &self.vals, &self.vals2] {
            let (u, c) = a.census();
            au += u;
            ac += c;
        }
        let (eu, ec) = self.entries.census();
        let (su, sc) = self.slim.census();
        let (lu, lc) = self.log.census();
        let ix = self.head.index.load(AtomicOrdering::Acquire);
        // SAFETY: the index is retired under the readers' epoch, and the
        // census runs pinned.
        let ix = if ix.is_null() {
            0
        } else {
            // SAFETY: as above, and not null.
            let index: &Index = unsafe { &*ix };
            index.slots.bytes() as u64
        };
        [au, ac, eu + su + lu, ec + sc + lc, ix]
    }

    /// What keeping the table for a look costs, by
    /// `Options::upkeep_keep_bytes`: its capacity twice, the table and the
    /// snapshot copy a seal near reads makes of it.
    pub(super) fn kept_bytes(&self) -> u64 {
        let c = self.census();
        2 * (c[1] + c[3] + c[4])
    }

    pub(super) fn new(shape: BlockShape) -> std::io::Result<MemTable> {
        MemTable::new_with(shape, None)
    }

    /// A table's charge, counted into the store's count where it has one.
    pub(super) fn charge_of(
        tables: Option<std::sync::Arc<AtomicUsize>>,
    ) -> std::sync::Arc<blocks::Charge> {
        let store = tables.unwrap_or_default();
        std::sync::Arc::new(blocks::Charge::new(&store))
    }

    /// A hashed table, shared by several writers where `shared` gives the
    /// cap of its value arena (`MemTable::new_shared`).
    /// `shared`: the cap of a shared table's values, the slots its
    /// index is asked for, zero to size it from the cap, whether it asks for
    /// huge pages, and whether its keys are records, whose index keeps marks
    /// (`Index::may_hold`).
    ///
    /// Its index's first block is made here: a block the kernel or the
    /// allocator will not give is the error.
    pub(super) fn new_with(
        shape: BlockShape,
        shared: Option<(usize, usize, bool, bool)>,
    ) -> std::io::Result<MemTable> {
        let BlockShape {
            index_populated,
            seed,
            pool,
            tables,
        } = shape;
        let charge = MemTable::charge_of(tables);
        let src = |role| {
            blocks::Source::new(true, pool.clone())
                .role(role)
                .charged(&charge)
        };
        // A shared table's value arena and index on huge pages, where it
        // asks: the two a probe loads from.
        let huge = shared.is_some_and(|(_, _, h, _)| h);
        let slots = shared.map_or(INDEX_FIRST_SLOTS, |(cap, want, _, _)| {
            let slots = if want > 0 {
                want
            } else {
                2 * cap / SHARED_ENTRY_BYTES
            };
            slots.max(INDEX_FIRST_SLOTS).next_power_of_two()
        });
        let src_index = src(blocks::FOR_INDEX).populated(index_populated).huge(huge);
        let index = if shared.is_some_and(|(_, _, _, records)| records) {
            Index::with_marks(slots, src_index)?
        } else {
            Index::with_slots(slots, src_index)?
        };
        Ok(MemTable {
            head: TableHead {
                index: AtomicPtr::new(Box::into_raw(Box::new(index))),
                seed,
            },
            charge: charge.clone(),
            entries: if shared.is_some() {
                Slab::new_shared(src(blocks::FOR_SLAB))
            } else {
                Slab::new(src(blocks::FOR_SLAB))
            },
            ordered: false,
            put_asks: shared.is_some(),
            born: 0,
            after: 0,
            stream: false,
            stream_compact: false,
            stream_committed: AtomicUsize::new(0),
            stream_payload: AtomicU64::new(0),
            stream_payload_committed: AtomicU64::new(0),
            run: AtomicPtr::new(std::ptr::null_mut()),
            run_flushed: AtomicU64::new(0),
            retired_runs: WriterOnly::new(Vec::new()),
            recycle: false,
            stream_base: AtomicU64::new(0),
            keys_in_stream: false,
            log_range: false,
            leaving: crate::sync::AtomicBool::new(false),
            dropping: crate::sync::AtomicBool::new(false),
            #[cfg(debug_assertions)]
            put_back_to: AtomicUsize::new(0),
            slim_entries: false,
            records: false,
            rewrites: false,
            closed: crate::sync::AtomicBool::new(false),
            settled: std::sync::atomic::AtomicBool::new(false),
            rewrite_hold: std::sync::atomic::AtomicU8::new(0),
            above: (0, 0),
            slim: Slab::new(src(blocks::FOR_SLAB)),
            vals2: ByteArena::new(src(blocks::FOR_ARENA)),
            keys: ByteArena::new(src(blocks::FOR_ARENA)).ending_at(1 << 32),
            vals: ByteArena::new(src(blocks::FOR_ARENA).huge(huge)),
            tombs: AtomicUsize::new(0),
            marks: CommitMarks::new(),
            unwritten: AtomicUsize::new(0),
            hole_bytes: AtomicUsize::new(0),
            bare_to: AtomicUsize::new(0),
            full: std::sync::atomic::AtomicBool::new(false),
            recs_bound: AtomicUsize::new(usize::MAX),
            retired: WriterOnly::new(Vec::new()),
            log: Slab::new(src(blocks::FOR_SLAB)),
            snaps: FrozenSnaps::new(),
            shared: shared.map(|(cap_bytes, _, _, _)| {
                Box::new(SharedTable {
                    cap_bytes,
                    uid: SHARED_UID.fetch_add(1, AtomicOrdering::Relaxed),
                    claimed: AtomicUsize::new(0),
                    vers: (0..SHARED_STRIPES).map(|_| AtomicU32::new(0)).collect(),
                    recycles: false,
                    head_ahead: false,
                    lazy_len: false,
                    idle_tag: AtomicU64::new(0),
                    idle_seen: AtomicU64::new(0),
                    asked: LockWaits::new(),
                    refused: std::sync::Mutex::new(None),
                })
            }),
        })
    }

    /// A hashed table writers on several threads write at once
    /// (`SharedTable`): its index of `slots`, or where that is zero sized
    /// for `cap_bytes` of values at `SHARED_ENTRY_BYTES` an entry, at half
    /// load, and never grown.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_shared(
        shape: BlockShape,
        cap_bytes: usize,
        slots: usize,
        recycles: bool,
        head_ahead: bool,
        records: bool,
        in_place: bool,
        huge: bool,
        lazy_len: bool,
    ) -> std::io::Result<MemTable> {
        assert!(
            !records || cap_bytes < u32::MAX as usize,
            "a shared table's records name their keys by thirty-two-bit offsets"
        );
        let mut m = MemTable::new_with(shape, Some((cap_bytes, slots, huge, records)))?;
        if let Some(st) = m.shared.as_deref_mut() {
            st.recycles = recycles;
            st.head_ahead = head_ahead;
            st.lazy_len = lazy_len;
        }
        m.records = records;
        m.tombs = AtomicUsize::new(usize::from(records));
        m.rewrites = records && in_place;
        Ok(m)
    }

    /// Shared records, before the table is published: its index's marks left
    /// unasked and unwritten (`Options::shared_marks` off), every read of
    /// the table a probe of its slots.
    pub(super) fn unmarked(mut self) -> MemTable {
        // SAFETY: the table's own index, and no other thread has the table.
        let slots = unsafe { &mut (**self.head.index.get_mut()).slots };
        slots.marks = &ALL_MARKED;
        slots.mark_bits = 63;
        self
    }

    /// Shared, before the table is published and with nothing in it: what its
    /// first writes touch of its records and entries comes a page at a time
    /// (`Source::alloc_led`, `Source::unpooled`). A store scanned between its
    /// puts makes a table for every few of them, and most of a millisecond of
    /// each was zeroing what the table never wrote. Its first block is made
    /// here, where the table is, since a table like it is made for the write
    /// that comes next: what makes every other block of every table asks
    /// nothing of it.
    pub(super) fn paged(mut self) -> std::io::Result<MemTable> {
        self.entries.src = self.entries.src.clone().unpooled();
        let vals = &self.vals;
        if let Some((p, len)) = vals.src.alloc_led(vals.block_len())? {
            vals.caps[0].store(len, AtomicOrdering::Release);
            vals.blocks[0].store(p, AtomicOrdering::Release);
            vals.made_ahead.store(1, AtomicOrdering::Release);
        }
        Ok(self)
    }

    /// Shared, before the table is published: every block of the value
    /// arena up to the table's cap, and the entry slab's blocks for the
    /// entries its index takes at half load, but for no more of them than its
    /// bytes hold at the least a record is taken to lay down
    /// (`SHARED_ENTRY_BYTES`), made and populated for
    /// writing, so that the handles' first
    /// writes into the table find their pages and take no fault for them.
    /// Where the table's top has no room for all of it, blocks of the arena
    /// alone, in half of what it has, and the rest made as it is claimed:
    /// what is made here is resident whether or not it is written, and a
    /// table made to its top would be over it at its first entry. The bytes
    /// made. A range of over half a block is laid past the
    /// blocks made here (`ByteArena::made_ahead`), each of which is a
    /// block's bytes and no more. A block the kernel or the allocator will
    /// not give is the error, and the table is for its maker to drop.
    pub(super) fn populate_shared(&self) -> std::io::Result<usize> {
        let Some(st) = self.shared.as_deref() else {
            return Ok(0);
        };
        let block = self.vals.block_len();
        // SAFETY: the index is this table's own, and nobody else's yet.
        let slots = unsafe { &*self.head.index.load(AtomicOrdering::Acquire) }
            .slots
            .len();
        let slab = Slab::<MemEntry>::block_bytes();
        let mut entries = (slots / 2).min(st.cap_bytes / SHARED_ENTRY_BYTES);
        let mut n = st.cap_bytes.div_ceil(block).min(ARENA_BLOCKS);
        let room = self.charge.left();
        if n * block + entries.div_ceil(SLAB_BLOCK) * slab > room {
            (n, entries) = (n.min(room / 2 / block), 0);
        }
        self.vals.made_ahead.fetch_max(n, AtomicOrdering::Release);
        let mut bytes = 0;
        for b in 0..n {
            self.vals.install_shared(b, block)?;
            let p = self.vals.blocks[b].load(AtomicOrdering::Acquire);
            // SAFETY: block `b`, just made with `block` bytes, in a table
            // nobody else has yet.
            unsafe { blocks::populate_write(p, block) };
            bytes += block;
        }
        for id in (0..entries).step_by(SLAB_BLOCK) {
            self.entries.room_shared(id)?;
            let p = self.entries.slot_shared(id);
            // SAFETY: the slab block entry `id` starts, zeroed and nobody
            // else's yet.
            unsafe { blocks::populate_write(p as *mut u8, slab) };
            bytes += slab;
        }
        Ok(bytes)
    }

    /// Whether a read of this table's values may meet a value being
    /// overwritten in place: a table that rewrites, its freeze not yet past
    /// the writers that may be overwriting (`settled`).
    #[inline]
    pub(super) fn rewrites_now(&self) -> bool {
        self.rewrites && !self.settled.load(AtomicOrdering::Acquire)
    }

    /// Shared records: the atomic word of eight bytes at `at` in the value
    /// arena, a record's chain head.
    #[inline]
    pub(super) fn rec_word64(&self, at: usize) -> &AtomicU64 {
        // Aligned as the block is, which is at least eight (above).
        assert!(at.is_multiple_of(8), "a record's word is eight-aligned");
        let (p, w) = self.vals.block(at, 8);
        // SAFETY: inside the block, as `block` checked.
        let p = unsafe { p.add(w) };
        // SAFETY: eight aligned bytes of a block that lives as long as the
        // table, written as this atomic by every writer once the record is
        // published and by its maker alone before; reached from the
        // block's pointer, so no reference is made over the bytes around
        // the word, which other threads change.
        unsafe { AtomicU64::from_ptr(p as *mut u64) }
    }

    /// Shared records: the atomic word of four bytes at `at`, a record's
    /// count or lock.
    #[inline]
    pub(super) fn rec_word32(&self, at: usize) -> &AtomicU32 {
        // Aligned as the block is, which is at least eight (above).
        assert!(at.is_multiple_of(4), "a record's word is four-aligned");
        let (p, w) = self.vals.block(at, 4);
        // SAFETY: inside the block, as `block` checked.
        let p = unsafe { p.add(w) };
        // SAFETY: as `rec_word64`.
        unsafe { AtomicU32::from_ptr(p as *mut u32) }
    }

    /// Shared records: where the record at `r` keeps its chain's head.
    #[inline]
    pub(super) fn rec_head(&self, r: usize) -> HeadCell<'_> {
        HeadCell(self.rec_word64(r + REC_HEAD))
    }

    /// Shared records: the record at `r` as an entry: its chain's head and
    /// count, and its key's span, which is in the value arena.
    pub(super) fn rec_entry(&self, r: usize) -> Entry<'_> {
        let klen = u16::from_le_bytes(
            self.vals
                .slice(r + REC_KLEN, 2)
                .try_into()
                .expect("two bytes"),
        );
        Entry {
            head: self.rec_head(r).load().at(),
            key_off: (r + REC_HDR) as u32,
            klen,
            kept: self.rec_word32(r + REC_COUNT).load(AtomicOrdering::Relaxed),
            _table: std::marker::PhantomData,
        }
    }

    /// Shared records: the entry number the record at `r` was made with.
    pub(super) fn rec_id(&self, r: usize) -> usize {
        u32::from_le_bytes(
            self.vals
                .slice(r + REC_ID, 4)
                .try_into()
                .expect("four bytes"),
        ) as usize
    }

    /// The entry number and the entry an index slot's low word names: the
    /// entry's number, or in a table of records the record's offset over
    /// eight (`MemTable::records`), plus one.
    #[inline]
    pub(super) fn slot_entry(&self, low: u64) -> (usize, Entry<'_>) {
        if self.records {
            let r = ((low - 1) * 8) as usize;
            return (self.rec_id(r), self.rec_entry(r));
        }
        let id = (low - 1) as usize;
        (id, self.entry(id))
    }

    /// Shared: the line of entry `e`'s chain head asked for, and the
    /// twelve bytes below it where a put's tombstone sits, where the table
    /// asks: the entry names both the key
    /// and the head, so the head's line comes while the key compare waits
    /// on the key's, where it was the fourth miss in a row of a get or a
    /// read-modify-write -- the slot, the entry, the key, the head.
    #[inline]
    pub(super) fn ask_head(&self, e: Entry<'_>) {
        if self.shared.as_deref().is_some_and(|st| st.head_ahead) {
            let h = MemTable::head(e);
            if h != NO_CHUNK {
                let at = (h as usize).saturating_sub(CHUNK_HDR);
                self.vals.prefetch(at, 2 * CHUNK_HDR + 64);
            }
        }
    }

    /// An ordered table whose run's commits go to the log as well
    /// (`RUN_LOGGED`).
    pub(super) fn logged(mut self) -> MemTable {
        self.after |= RUN_LOGGED;
        self
    }

    // Out of line: made once a run, and inline in the append that opens
    // the run (`Db::append_pinned`) its frame was every append's, which
    // spilled a register a record once the table took a charge.
    #[inline(never)]
    pub(super) fn new_ordered(shape: BlockShape, compact: bool) -> MemTable {
        // An ordered table keeps no hash index, the one block a shape's
        // population and its hash are for.
        let BlockShape {
            index_populated: _,
            seed,
            pool,
            tables,
        } = shape;
        let charge = MemTable::charge_of(tables);
        let src = |role| {
            blocks::Source::new(true, pool.clone())
                .role(role)
                .charged(&charge)
        };
        MemTable {
            head: TableHead {
                index: AtomicPtr::new(std::ptr::null_mut()),
                seed,
            },
            charge: charge.clone(),
            entries: Slab::new(src(blocks::FOR_SLAB)),
            ordered: true,
            put_asks: true,
            born: 0,
            after: 0,
            stream: true,
            stream_compact: compact,
            stream_committed: AtomicUsize::new(0),
            stream_payload: AtomicU64::new(0),
            stream_payload_committed: AtomicU64::new(0),
            run: AtomicPtr::new(std::ptr::null_mut()),
            run_flushed: AtomicU64::new(0),
            retired_runs: WriterOnly::new(Vec::new()),
            recycle: true,
            stream_base: AtomicU64::new(0),
            keys_in_stream: true,
            log_range: true,
            leaving: crate::sync::AtomicBool::new(false),
            dropping: crate::sync::AtomicBool::new(false),
            #[cfg(debug_assertions)]
            put_back_to: AtomicUsize::new(0),
            slim_entries: true,
            slim: Slab::new(src(blocks::FOR_SLAB)),
            vals2: ByteArena::new(src(blocks::FOR_ARENA)),
            keys: ByteArena::new(src(blocks::FOR_ARENA)).ending_at(KEYS_BIAS as usize),
            // The stream is the run's records, which its index addresses in
            // thirty-two bits.
            vals: ByteArena::with_shift(STREAM_SHIFT, src(blocks::FOR_ARENA))
                .ending_at(flatindex::MAX_RECS),
            tombs: AtomicUsize::new(0),
            marks: CommitMarks::new(),
            unwritten: AtomicUsize::new(0),
            hole_bytes: AtomicUsize::new(0),
            bare_to: AtomicUsize::new(0),
            full: std::sync::atomic::AtomicBool::new(false),
            recs_bound: AtomicUsize::new(usize::MAX),
            retired: WriterOnly::new(Vec::new()),
            log: Slab::new(src(blocks::FOR_SLAB)),
            snaps: FrozenSnaps::new(),
            shared: None,
            records: false,
            rewrites: false,
            closed: crate::sync::AtomicBool::new(false),
            settled: std::sync::atomic::AtomicBool::new(false),
            rewrite_hold: std::sync::atomic::AtomicU8::new(0),
            above: (0, 0),
        }
    }

    /// The writes so far, for a handle's `log_at`: the entry count where
    /// the log is the entries' range (`log_range`).
    pub(super) fn log_len(&self) -> usize {
        if self.log_range || self.shared.is_some() {
            self.len()
        } else {
            self.log.len()
        }
    }

    /// The log's length as a handle whose operation began at `bound` reads
    /// it. A shared table's is every entry claimed before the call
    /// (`len_written`), whatever the bound: that is the table's length as the
    /// operation began, which stops below the first entry not yet written,
    /// the table's first as any other, and the handle's own writes may stand
    /// above it. `left_out` is asked over a shared table alone: whether the
    /// operation leaves the table out (`Reader::live_left_out`).
    #[inline(always)]
    pub(super) fn log_end(&self, bound: usize, left_out: impl FnOnce() -> bool) -> usize {
        // The one writer's hashed table in one test, as `log_len` asks it.
        if !(self.log_range || self.shared.is_some()) {
            return self.log.len().min(bound);
        }
        // An ordered table is answered first, as `len` answers it: it is
        // never shared, and it is the table a load of keys in order reads.
        if self.slim_entries {
            return self.held_to(bound);
        }
        match self.shared.as_deref() {
            Some(st) => self.len_claimed_to(st, left_out),
            None => self.entries.len().min(bound),
        }
    }

    /// `log_end` of a table every handle writes: none of its entries to a
    /// snapshot that leaves the table out, which is the one bound such a
    /// table's reads have and is told by that snapshot's own mark. Out of line,
    /// for the readers of every other table.
    #[cold]
    #[inline(never)]
    fn len_claimed_to(&self, st: &SharedTable, left_out: impl FnOnce() -> bool) -> usize {
        match left_out() {
            true => 0,
            false => self.len_claimed(st),
        }
    }

    /// Ordered: the entries a read held to `bound` reads, which are those of
    /// its bound where it has one, and never the length, since a cut may
    /// have brought that below the bound (`truncate_entries`).
    #[inline(always)]
    fn held_to(&self, bound: usize) -> usize {
        debug_assert!(self.slim_entries, "an ordered table's entries");
        match bound {
            MemTable::ALL => self.slim.len(),
            n => {
                #[cfg(debug_assertions)]
                assert!(
                    n <= self.slim.pushed.load(AtomicOrdering::Acquire),
                    "a read held to more entries than its table ever had"
                );
                n
            }
        }
    }

    /// Whether the table never held an entry, for a read: `is_empty` but for
    /// a run cut to no entry, which a read from before the cut reads on.
    #[inline(always)]
    pub(super) fn holds_none(&self) -> bool {
        match self.shared.as_deref() {
            Some(st) => st.claimed.load(AtomicOrdering::Acquire) == 0,
            None if self.slim_entries => self.slim.made.load(AtomicOrdering::Acquire) == 0,
            None => self.entries.len() == 0,
        }
    }

    /// The `i`th write: the entry it wrote and whether it made it.
    pub(super) fn log_at(&self, i: usize) -> (usize, bool) {
        // A shared table logs nothing: its writes are its entries' range,
        // the new keys, as an ordered table's are, and a write to a key it
        // holds leaves nothing a log would carry -- a shared store keeps no
        // copied runs (`check_options`), and its readers read chains as
        // they stand.
        if self.log_range || self.shared.is_some() {
            // Write `i` made entry `i`: an ordered table takes each key
            // above its last and nothing else.
            return (i, true);
        }
        let w = *self.log.get(i);
        ((w & 0x7fff_ffff) as usize, w >> 31 != 0)
    }

    /// Writer: the write logged, after the entry it names is published.
    // Out of line as the base left it (bd8ef95), for the cost gate's
    // count by function: a shape held for the count, not a measured
    // choice.
    #[inline(never)]
    pub(super) fn log_write(&self, w: Writing<'_>, id: usize, new: bool) {
        if self.log_range {
            debug_assert!(
                new && id + 1 == self.len(),
                "an ordered table's writes are its entries, in order"
            );
            return;
        }
        self.log.push(w, id as u32 | ((new as u32) << 31));
    }

    pub(super) fn index(&self) -> Option<&Index> {
        let p = self.head.index.load(AtomicOrdering::Acquire);
        // SAFETY: an index the writer published, freed only past every
        // reader that could hold it.
        (!p.is_null()).then(|| unsafe { &*p })
    }

    pub(super) fn len(&self) -> usize {
        if self.slim_entries {
            return self.slim.len();
        }
        // A shared table whose inserts leave the length to its readers:
        // carried over the entries written
        // before it is read, so a walk meets every entry written below the
        // first one claimed and not yet written, as an insert that carried
        // it would have left it.
        if let Some(st) = self.shared.as_deref().filter(|st| st.lazy_len) {
            self.advance_shared(st);
        }
        self.entries.len()
    }

    /// The slab's length once every entry claimed before this call is
    /// written: the keys a walk of the table takes (`Reader::mem_len`).
    /// `len` stops below the first entry claimed and not yet written, and
    /// the entries above that one may be of writes that have returned, the
    /// calling thread's own among them. The wait is for another writer's
    /// few stores between its claim and its entry's head, where nothing can
    /// fail and no caller's code runs.
    pub(super) fn len_written(&self) -> usize {
        // An ordered table first, as in `log_end`.
        if self.slim_entries {
            return self.slim.len();
        }
        match self.shared.as_deref() {
            Some(st) => self.len_claimed(st),
            None => self.entries.len(),
        }
    }

    /// Shared: `len_written`. Out of line, where no walk of the one
    /// writer's table goes.
    #[cold]
    #[inline(never)]
    fn len_claimed(&self, st: &SharedTable) -> usize {
        // A write that returned before this call claimed before it, so the
        // count read here is past it whatever the order: the claim and this
        // load are of one word.
        let claimed = st.claimed.load(AtomicOrdering::Acquire);
        loop {
            self.advance_shared(st);
            let len = self.entries.len();
            if len >= claimed {
                return len;
            }
            #[cfg(test)]
            shared_table::length_waits();
            crate::sync::spin_loop();
        }
    }

    /// Whether the table holds nothing a read could find: no entry, or for
    /// a shared table none claimed. A shared table's length waits at the
    /// first entry claimed and not yet written (`advance_shared`), so it
    /// reads zero while entries above that one are written and named by the
    /// index; a read that took it for empty skipped the table and missed a
    /// writer's own put, and a flush that did would leave a write out of
    /// what it made durable.
    pub(super) fn is_empty(&self) -> bool {
        match self.shared.as_deref() {
            Some(st) => st.claimed.load(AtomicOrdering::Acquire) == 0,
            None => self.len() == 0,
        }
    }

    /// Entry `id`, whichever shape it is kept in.
    pub(super) fn entry(&self, id: usize) -> Entry<'_> {
        if self.records {
            // The entry's head is its record's offset, plus one.
            let r = self.entries.get(id).head.load(AtomicOrdering::Acquire) - 1;
            return self.rec_entry(r as usize);
        }
        if !self.slim_entries {
            return Entry::fat(self.entries.get(id));
        }
        let w = *self.slim.get(id);
        if w & SLIM_FAT != 0 {
            return Entry::fat(self.entries.get((w & !SLIM_FAT) as usize));
        }
        self.slim_entry(w)
    }

    /// Writer: entry `id` as the twenty-four byte entry a hash table
    /// keeps, for the chain's head and count it stores to; an ordered
    /// table's entries are written once and never reached here.
    pub(super) fn fat(&self, id: usize) -> &MemEntry {
        debug_assert!(!self.slim_entries, "a slim entry is never stored to");
        self.entries.get(id)
    }

    /// A slim word's entry: the key at
    /// `RECORD_KEY_AT` in its record, the head the record's tail as the
    /// append packed it (`push_record`), one value.
    pub(super) fn slim_entry(&self, w: u64) -> Entry<'_> {
        let rec = (w >> SLIM_REC_SHIFT) as usize;
        let klen = ((w >> SLIM_KLEN_SHIFT) & 0xffff) as u16;
        let vlen = (w & 0xffff) as u32;
        let (ext, _) = MemTable::stream_ext(vlen as usize);
        let tail_at = flatindex::record_tail_at(usize::from(klen), &[ext], self.stream_compact);
        Entry {
            head: REF_STREAM | ref_pack((rec + tail_at) as u64, vlen),
            key_off: (rec + flatindex::RECORD_KEY_AT) as u32,
            klen,
            kept: 1,
            _table: std::marker::PhantomData,
        }
    }

    pub(super) fn key_of(&self, e: Entry<'_>) -> &[u8] {
        self.key_at(e.key_off, e.key_len())
    }

    /// The key an entry's span names: in `keys`, or, for a table that
    /// reads its keys in place, in the stream unless the span carries
    /// `KEYS_BIAS`.
    pub(super) fn key_at(&self, off: u32, len: u32) -> &[u8] {
        if self.records {
            return self.vals.slice(off as usize, len as usize);
        }
        if self.keys_in_stream {
            if off & KEYS_BIAS == 0 {
                return self.stream_bytes(off as usize, len as usize);
            }
            return self.keys.slice((off & !KEYS_BIAS) as usize, len as usize);
        }
        self.keys.slice(off as usize, len as usize)
    }

    /// A hint to fetch a key's bytes; nothing is read.
    pub(super) fn prefetch_key(&self, off: u32, len: u32) {
        if self.keys_in_stream {
            if off & KEYS_BIAS == 0 {
                self.stream_prefetch(off as usize, len as usize);
            } else {
                self.keys
                    .prefetch((off & !KEYS_BIAS) as usize, len as usize);
            }
            return;
        }
        self.keys.prefetch(off as usize, len as usize);
    }

    /// A hint to fetch an entry's line; nothing is read.
    pub(super) fn prefetch_entry(&self, id: usize) {
        if self.slim_entries {
            let w: *const u64 = self.slim.get(id);
            prefetch_lines(w as *const u8, std::mem::size_of::<u64>());
            return;
        }
        let e: *const MemEntry = self.entries.get(id);
        prefetch_lines(e as *const u8, std::mem::size_of::<MemEntry>());
    }

    /// A hint to fetch the first `bytes` of the chunk at `off` -- its
    /// header and the start of its value; nothing is read.
    pub(super) fn prefetch_chunk(&self, off: u64, bytes: usize) {
        if off == NO_CHUNK {
            return;
        }
        if self.stream {
            // The value inside its record, as `value_at` finds it. The
            // first shape of the stream left this path on the arena's
            // plain offsets, and a scan over a run in progress with the
            // block cache on indexed the arena's block table by a tagged
            // head: the test that opens a direct run after a landing the
            // writer has not seen, which no stream test had reached.
            let at = ((off & !REF_TAGS & !REF_STREAM) >> REF_LEN_BITS) as usize;
            let len = ((off & REF_LEN_MASK) as usize).min(bytes);
            if off & REF_ARENA2 != 0 {
                self.vals2.prefetch(at, len);
            } else {
                self.vals.prefetch(at, len);
            }
            return;
        }
        self.vals.prefetch(off as usize, bytes);
    }

    /// The shared table takes no write from here on, its writers waited
    /// out (`settled`): what it holds of tombstones is what they laid.
    /// Whether this call settled it.
    pub(super) fn mark_settled(&self) -> bool {
        let first = !self.settled.swap(true, AtomicOrdering::AcqRel);
        if first && self.records {
            self.tombs.fetch_sub(1, AtomicOrdering::Release);
        }
        first
    }

    pub(super) fn key_bytes(&self) -> usize {
        self.keys.used()
    }

    pub(super) fn value_bytes(&self) -> usize {
        self.vals.used()
    }

    pub(super) fn tombs(&self) -> usize {
        self.tombs.load(AtomicOrdering::Acquire)
    }

    /// The most keys of the table a delete may have left without a value: of
    /// a shared table, which counts no further than one, all of them. Never
    /// fewer; a billion puts over a value read as one more.
    #[cfg(feature = "cipher")]
    pub(super) fn deleted(&self) -> usize {
        match self.tombs() / DELETED {
            0 => 0,
            _ if self.shared.is_some() => self.len(),
            n => n,
        }
    }

    /// The offset of the entry's newest chunk, or `NO_CHUNK`.
    pub(super) fn head(e: Entry<'_>) -> u64 {
        e.head
    }

    /// Writer: the entries from `n` on forgotten, by whoever reads the table
    /// from here on; see `Slab::truncate`. A read under `Isolation::Dirty`
    /// that began before is held to a count above `n` and reads them still
    /// (`Reader::len_bound`), so they and their records stay as they lie:
    /// nothing is written in the table after this (`uncut`), and its memory
    /// goes with the table, past the pin such a read has.
    pub(super) fn truncate_entries(&self, mut w: Writing<'_>, n: usize) {
        if self.stream {
            // The uncommitted records go with their entries: the stream
            // back to the last commit's marker.
            self.vals.rewind(
                w.by_ref(),
                self.stream_committed.load(AtomicOrdering::Acquire),
            );
            self.stream_payload.store(
                self.stream_payload_committed.load(AtomicOrdering::Relaxed),
                AtomicOrdering::Relaxed,
            );
        }
        if self.slim_entries {
            // The fat entries the truncated words point at go with them.
            let fat_gone = (n..self.slim.len())
                .filter(|&i| *self.slim.get(i) & SLIM_FAT != 0)
                .count();
            self.entries
                .truncate(w.by_ref(), self.entries.len() - fat_gone);
            self.slim.truncate(w, n);
            return;
        }
        self.entries.truncate(w, n);
    }

    /// Writer, a checked build's: an ordered table nothing was cut from
    /// (`truncate_entries`), before anything is laid in its stream. A cut
    /// takes the stream's tail back, so what was laid next would go over
    /// records a read may be at.
    #[cfg(debug_assertions)]
    pub(super) fn uncut(&self) {
        assert_eq!(
            self.slim.len(),
            self.slim.pushed.load(AtomicOrdering::Relaxed),
            "memtable: a write into a run that was cut"
        );
    }

    /// Writer: what is written is committed.
    pub(super) fn commit(&self, w: Writing<'_>) {
        // A shared table's every write is visible as it lands: no mark.
        if self.shared.is_some() {
            return;
        }
        let (log, len, wm) = self.staged_at(w);
        self.marks.put(log, len, wm);
    }

    /// Writer: the three quantities a commit made now would mark
    /// (`commit`), which are the last commit's wherever nothing has been
    /// written since: what the writer names to its upkeep at a commit
    /// whose mark waits for its sync (`Db::hand_over_upkeep`).
    #[inline(always)]
    pub(super) fn staged_at(&self, w: Writing<'_>) -> (usize, usize, u64) {
        if self.shared.is_some() {
            return self.committed_at();
        }
        // With references a head is a position in one of two arenas or
        // in the file, none of them one order, and an entry has the one
        // chunk it was appended with: what hides a staged entry from a
        // handle is the count, and nothing a watermark could add.
        let wm = if self.stream {
            u64::MAX
        } else {
            self.vals.tail(w) as u64
        };
        (self.log_len(), self.len(), wm)
    }

    /// The last commit's log length, entry count and watermark, all three
    /// of one commit. Three words stored one after another are not read
    /// as one by another thread, in whichever order either side takes
    /// them: a handle that took a commit's log length and the watermark
    /// before it settled that commit's writes into its blocks under a
    /// watermark that hid them, read on past them in the log, and kept
    /// the old values for the rest of the state. The mark the count names
    /// was finished before it was named, and it is written again only
    /// by the commit after next, which names the other one first: so a
    /// read that finds the count unmoved across its loads read one commit.
    /// A reader never waits on the writer; it goes round again only when
    /// two commits landed inside its three loads.
    pub(super) fn committed_at(&self) -> (usize, usize, u64) {
        // Writers on every thread, each its own commit: a shared table
        // promises its readers no isolation (`Options::shared_writers`), and
        // every entry written and chunk published is a commit's. The count
        // a lookup is bounded by is no count at all: the index names an
        // entry only once it is written, and the slab's length, which a
        // walk takes (`Reader::mem_len`), waits at the first entry claimed
        // and not yet written -- as a lookup's bound it hid a writer's own
        // put from its next read for as long as another writer held an
        // entry below it open.
        if self.shared.is_some() {
            return (self.len(), usize::MAX, SEE_ALL);
        }
        self.marks.take()
    }

    /// Where the writes made so far end, the staged ones with them: the log
    /// length, the entry count and the watermark a read under
    /// `Isolation::Dirty` is held to for its length (`Reader::dirty_at`).
    /// The writer marks a commit and no other write, so the three are taken
    /// from what every write leaves: its log entry, pushed last, and its
    /// chunk, at an offset above every earlier write's.
    ///
    /// With nothing staged they are the commit's own. Otherwise the last
    /// write logged names its entry, whose newest chunk is that write's, or
    /// one still being made to the same key; the watermark ends at it. The
    /// log unmoved across the loads says that no other write came between,
    /// so every write below the length lies below the watermark, and none
    /// above but that one, which only its own key shows. An entry the count
    /// takes in of a write not yet logged holds no chunk below the
    /// watermark, and reads as a key the table does not have. And while a
    /// batch is dropped where it lies (`unlink_staged`), the last entry may
    /// be one put back at an older chunk than another key's committed one,
    /// or at none: the watermark is never short of the commit's. An ordered
    /// table's entries are its log, and hide a write by the count alone; a
    /// shared table's reads are unbounded, as they are under `Latest`.
    ///
    /// Out of line, where no read under a commit goes.
    #[cold]
    #[inline(never)]
    pub(super) fn written_at(&self) -> (usize, usize, u64) {
        if self.shared.is_some() {
            return (usize::MAX, usize::MAX, SEE_ALL);
        }
        if self.log_range {
            let n = self.len();
            return (n, n, SEE_ALL);
        }
        loop {
            let n = self.log.len();
            let at = self.committed_at();
            if at.0 == n {
                return at;
            }
            #[cfg(test)]
            super::dirty::look(super::dirty::At::LogRead);
            if n > 0 {
                let (id, _) = self.log_at(n - 1);
                let wm = MemTable::head(self.entry(id)).wrapping_add(1).max(at.2);
                let len = self.len();
                if self.log.len() == n {
                    return (n, len, wm);
                }
            }
        }
    }

    /// The write log's length at the last commit.
    pub(super) fn committed_log(&self) -> usize {
        self.committed_at().0
    }

    /// `committed_log` for a note that compares the position and nothing
    /// more (`Reader::note_read`): for a shared table whose length its
    /// readers carry, the length as it was last carried, since carrying it
    /// at every handle's read was a fence and the loads of two words every
    /// inserting writer writes on every get.
    pub(super) fn log_mark(&self) -> usize {
        if self.shared.as_deref().is_some_and(|st| st.lazy_len) {
            self.entries.len()
        } else {
            self.committed_log()
        }
    }

    /// The entry count at the last commit: at most the table's length,
    /// which a shared table's commit count is unbounded by.
    pub(super) fn committed_len(&self) -> usize {
        self.committed_at().1.min(self.len())
    }

    /// Writer: the entry for `key`, made if the table lacks it -- its key
    /// copied, its first chunk pushed with no predecessor -- or found,
    /// with a chunk pushed onto its chain. `value` is `None` for a
    /// tombstone. `rd` is for an index rebuild's retirement. A hashed
    /// table's, with room made for it (`room`): an ordered table's
    /// appends are `append_ordered`'s.
    pub(super) fn write(
        &self,
        mut w: Writing<'_>,
        hash: u64,
        key: &[u8],
        value: Option<&[u8]>,
        rd: &Readers,
    ) {
        debug_assert!(
            !self.ordered,
            "an ordered memtable's appends are append_ordered's"
        );
        if let Some(id) = self.probe(hash, key) {
            let e = self.fat(id);
            let prev = e.chain_head();
            let off = match value {
                Some(v) => self.push_chunk(w.by_ref(), prev, v),
                None => self.push_tomb(w.by_ref(), prev),
            };
            e.head.store(off + 1, AtomicOrdering::Release);
            #[cfg(test)]
            super::dirty::look(super::dirty::At::HeadStored);
            // After the head and before the log, with a release
            // (`count_kept`). One value more leaves the mark as it stands.
            match value {
                Some(_) => {
                    e.kept.store(
                        e.kept.load(AtomicOrdering::Relaxed) + 1,
                        AtomicOrdering::Release,
                    );
                }
                None => e.kept.store(TOMB_BELOW, AtomicOrdering::Release),
            }
            #[cfg(test)]
            super::dirty::look(super::dirty::At::Counted);
            self.log_write(w, id, false);
            return;
        }
        let id = self.new_entry(w.by_ref(), hash, key, value);
        self.index_insert(w.by_ref(), hash, id, rd);
        self.log_write(w, id, true);
    }

    pub(super) fn append(&self, w: Writing<'_>, hash: u64, key: &[u8], value: &[u8], rd: &Readers) {
        self.write(w, hash, key, Some(value), rd)
    }

    /// The bytes of the value arena an append of `value` takes in a hashed
    /// table: one chunk.
    #[inline(always)]
    pub(super) fn append_bytes(value: &[u8]) -> usize {
        CHUNK_HDR + value.len()
    }

    /// The bytes of the value arena a put of `value` takes: a tombstone
    /// and a chunk in one reservation (`push_tomb_chunk`), whether the key
    /// is held or not; an overwrite takes none of them.
    #[inline(always)]
    pub(super) fn put_bytes(value: &[u8]) -> usize {
        2 * CHUNK_HDR + value.len()
    }

    /// The bytes of the value arena a delete takes: a tombstone.
    pub(super) const DELETE_BYTES: usize = CHUNK_HDR;

    /// Writer, the one writer's hashed table: whether a batch whose frames
    /// take `n` bytes of a log is sure to fit in what is left of what the
    /// table addresses. A record's frame is longer than its key and what the
    /// value arena keeps of it (`FRAME_HEADER`, a sequence and a kind), so
    /// `n` bounds the batch in either arena, and by the shortest frame its
    /// records in the two slabs. An empty table is not asked: it holds any
    /// batch that a table held.
    pub(super) fn takes(&self, mut w: Writing<'_>, n: usize) -> bool {
        const _: () = assert!(CHUNK_HDR <= FRAME_HEADER + 9);
        let records = n / (FRAME_HEADER + 9);
        let numbers = SLAB_BLOCKS << SLAB_SHIFT;
        self.vals.takes(w.by_ref(), n)
            && self.keys.takes(w, n)
            && self.log.len() + records <= numbers
            && self.len() + records <= numbers
    }

    /// Writer, the one writer's hashed table: room made for one write --
    /// an append, a put or a delete -- of a key `klen` bytes long whose
    /// chunks take `chunks` bytes of the value arena (`append_bytes`,
    /// `put_bytes`, `DELETE_BYTES`), before the write's log append: the
    /// value arena's tail and the key arena's, the entry slab's next block
    /// and the write log's, and the index doubled where one more entry
    /// would take it past half load. Every block the write could need is
    /// made here, whether its key turns out held or new, so the write
    /// after the append cannot fail; a block the kernel or the allocator
    /// will not give is the error, with nothing of the write taken and
    /// what was made kept for the next. The tests are the ones the write
    /// itself made at each structure, moved ahead of the append.
    #[inline(always)]
    pub(super) fn room(
        &self,
        mut w: Writing<'_>,
        klen: usize,
        chunks: usize,
        rd: &Readers,
    ) -> std::io::Result<()> {
        debug_assert!(
            !self.ordered && !self.stream && self.shared.is_none() && !self.log_range,
            "the one writer's hashed table"
        );
        self.vals.room(w.by_ref(), chunks)?;
        self.keys.room(w.by_ref(), klen)?;
        self.entries.room(w.by_ref())?;
        if self.log.begins_block() {
            self.log_block(w.by_ref())?;
        }
        let idx = self.index().expect("a hashed table has an index");
        if index_full(self.len() + 1, idx.slots.len()) {
            self.rebuild_index(w, rd)?;
            self.note_doubling();
        }
        Ok(())
    }

    /// A tombstone and then `value` on `key`'s chain, one probe for both:
    /// what a put is, and half the misses of a delete then an append at
    /// thirty million keys.
    ///
    /// A key the table does not hold yet, which is most of a write mix's
    /// puts after a seal has emptied the table, gets its entry with both
    /// chunks laid down in one reservation (`new_put_entry`), where a
    /// tombstone's entry and then the value's chunk were two reservations
    /// and five lookups of a block, and goes into the index at the slot
    /// where the probe for it found none (`index_insert_at`), where the
    /// insert walked the probe's slots again.
    #[inline(always)]
    pub(super) fn put(
        &self,
        mut w: Writing<'_>,
        hash: u64,
        key: &[u8],
        value: &[u8],
        rd: &Readers,
    ) {
        assert!(!self.ordered, "a put never reaches an ordered memtable");
        let vacant = match self.probe_or_vacant(hash, key) {
            Ok(id) => {
                let e = self.fat(id);
                let head = e.chain_head();
                let off = self.push_tomb_chunk(w.by_ref(), head, value);
                e.head.store(off + 1, AtomicOrdering::Release);
                #[cfg(test)]
                super::dirty::look(super::dirty::At::HeadStored);
                e.kept.store(TOMB_BELOW | 1, AtomicOrdering::Release);
                self.log_write(w, id, false);
                return;
            }
            Err(slot) => slot,
        };
        let id = self.new_put_entry(w.by_ref(), hash, key, value);
        self.index_insert_at(w.by_ref(), hash, id, vacant, rd);
        self.log_write(w, id, true);
    }

    /// End every value of `key` before this point: a tombstone chunk at the
    /// head of the chain, and the live count back to zero. A key never seen
    /// before gets an entry too, because the tombstone has older sources to
    /// mask even when this memtable holds nothing of its own.
    pub(super) fn delete(&self, w: Writing<'_>, hash: u64, key: &[u8], rd: &Readers) {
        assert!(
            !self.ordered,
            "a delete never reaches an ordered memtable: the store leaves order first"
        );
        self.write(w, hash, key, None, rd)
    }

    /// Writer: every write of this table a commit has covered made again
    /// in `fresh`, an empty table of the one writer's, and the bytes the
    /// writes are charged toward the seal as the store charges them
    /// (`Db::append_pinned`, `put_pinned`, `delete`): each entry the last
    /// commit counted, its chain below that commit's watermark, oldest
    /// first. What a dropped batch leaves the store reading where it is not
    /// taken out of the table that holds it (`Db::drop_staged`).
    ///
    /// A put is made again as its delete and its append, which read as it
    /// does, and never through `put`: a second caller takes `put` out of
    /// the store's own (`Db::put_pinned`), 25 instructions a put by
    /// `cost`.
    /// `fresh` is left marked committed to its end. A block the kernel or
    /// the allocator will not give `fresh` is the error, `fresh` left for
    /// its maker to drop.
    #[cold]
    #[inline(never)]
    pub(super) fn copy_committed(
        &self,
        mut w: Writing<'_>,
        fresh: &MemTable,
        rd: &Readers,
    ) -> std::io::Result<usize> {
        debug_assert!(
            !self.ordered && !self.stream && self.shared.is_none(),
            "the one writer's hashed table"
        );
        debug_assert!(!fresh.ordered && fresh.shared.is_none() && fresh.is_empty());
        let (_, len, wm) = self.committed_at();
        let (mut bytes, mut puts) = (0, 0);
        let mut offs: Vec<u64> = Vec::new();
        for id in 0..len.min(self.len()) {
            let e = self.entry(id);
            let key = self.key_of(e);
            offs.clear();
            let mut at = MemTable::head(e);
            while at != NO_CHUNK {
                if at < wm {
                    offs.push(at);
                }
                at = self.chunk_prev(at);
            }
            debug_assert!(
                !offs.is_empty() || self.unwritten.load(AtomicOrdering::Relaxed) > 0,
                "an entry a commit counted holds a chunk of it"
            );
            let hash = fresh.hash(key);
            let mut i = offs.len();
            while i > 0 {
                i -= 1;
                let at = offs[i];
                if !self.is_tomb(at) {
                    let v = self.value_at(at as usize);
                    fresh.room(w.by_ref(), key.len(), MemTable::append_bytes(v), rd)?;
                    fresh.append(w.by_ref(), hash, key, v, rd);
                    bytes += key.len() + v.len();
                } else {
                    fresh.room(w.by_ref(), key.len(), MemTable::DELETE_BYTES, rd)?;
                    fresh.delete(w.by_ref(), hash, key, rd);
                    bytes += key.len() + 16;
                    let above = if i > 0 { offs[i - 1] } else { NO_CHUNK };
                    puts += usize::from(self.under_its_value(at, above));
                }
            }
        }
        // A put's tombstone made again by a delete is counted as a put's.
        let tombs = fresh.tombs.load(AtomicOrdering::Relaxed);
        fresh
            .tombs
            .store(tombs - puts * (DELETED - 1), AtomicOrdering::Relaxed);
        // Every write laid here is one a commit covered: marked so, before
        // any reader has the table, or a handle would read none of it and
        // the next drop would copy nothing.
        fresh.commit(w);
        Ok(bytes)
    }

    /// Writer: every write past the last commit's mark taken out of the
    /// chains where it lies, and the mark moved past what it leaves
    /// (`Db::drop_staged`). For each entry the log names past the mark, the
    /// head goes back to the newest chunk below the commit's watermark, and
    /// the count of its values with it, which a count of a frozen table's
    /// key takes from the entry. Nothing is written over: a handle under
    /// `Isolation::Dirty` may hold any of the entries and chunks, and they
    /// stay as they are, a hole in the arenas the next batch begins past.
    ///
    /// The entries put back are then logged again, as writes are: every
    /// form, snapshot and list made of the table is current to a position
    /// of the log and reads again the keys logged past it, so one that
    /// took a staged value -- the writer's own, or a copy of the chains
    /// under a handle that reads what is staged -- is corrected as it is
    /// for any write.
    ///
    /// The heads first, then the log's length, then the mark, each stored
    /// with a release. A read takes its commit's mark before a head: under
    /// a mark from before this one the hole's chunks are at or past its
    /// watermark, and under this one or a later one the head it finds is
    /// one put back, or a later write's over it. So no read asks anything
    /// more.
    ///
    /// An entry the batch made keeps its number and its place in the index,
    /// with no chunk: the table says nothing of its key, neither a value
    /// nor a tombstone, and the older sources answer. A later write of the
    /// key finds it. What takes the table's entries for keys it holds asks
    /// `unwritten` (`entries_held`, `slots_in_key_order`).
    ///
    /// The greatest key the drop left with no chunk, made by this batch or
    /// by one dropped before it, for the caller's own greatest; `Err`, with nothing changed, where the log cannot be given room.
    #[cold]
    #[inline(never)]
    pub(super) fn unlink_staged(&self, mut w: Writing<'_>) -> std::io::Result<Option<&[u8]>> {
        debug_assert!(
            !self.ordered && !self.stream && self.shared.is_none() && !self.log_range,
            "the one writer's hashed table"
        );
        let (log, len, wm) = self.committed_at();
        let end = self.log_len();
        self.log.room_for(w.by_ref(), end - log)?;
        let mut greatest: Option<&[u8]> = None;
        let mut hole = self.vals.tail(w.by_ref()) - wm as usize;
        let (mut tombs, mut deletes) = (0, 0);
        for i in log..end {
            let (id, _) = self.log_at(i);
            let e = self.fat(id);
            let mut at = e.chain_head();
            if at == NO_CHUNK || at < wm {
                // Put back at an earlier write of the batch.
                continue;
            }
            let (mut values, mut ended) = (0, false);
            let mut above = NO_CHUNK;
            while at != NO_CHUNK && at >= wm {
                let tomb = self.is_tomb(at);
                tombs += usize::from(tomb);
                deletes += usize::from(tomb && !self.under_its_value(at, above));
                ended |= tomb;
                values += u32::from(!ended);
                above = at;
                at = self.chunk_prev(at);
            }
            let kept = if ended {
                // The batch ended the key's values, so the entry's count is
                // of the batch's alone.
                let (mut n, mut c) = (0u32, at);
                while c != NO_CHUNK && !self.is_tomb(c) {
                    n += 1;
                    c = self.chunk_prev(c);
                }
                if c == NO_CHUNK {
                    n
                } else {
                    TOMB_BELOW | n
                }
            } else {
                e.kept.load(AtomicOrdering::Relaxed) - values
            };
            e.kept.store(kept, AtomicOrdering::Release);
            e.head.store(at.wrapping_add(1), AtomicOrdering::Release);
            #[cfg(test)]
            super::dirty::look(super::dirty::At::HeadBack);
            if at == NO_CHUNK {
                greatest = greatest.max(Some(self.key_of(Entry::fat(e))));
            }
            if id >= len {
                debug_assert_eq!(at, NO_CHUNK, "a key no commit wrote");
                hole += ENTRY_LAID + self.key_of(Entry::fat(e)).len();
                self.unwritten.fetch_add(1, AtomicOrdering::Release);
            }
            self.log_write(w.by_ref(), id, false);
        }
        #[cfg(debug_assertions)]
        self.put_back_to
            .store(self.log_len(), AtomicOrdering::Release);
        hole += LOGGED * (self.log_len() - log);
        if self.bare_to.load(AtomicOrdering::Relaxed) == log {
            self.bare_to.store(self.log_len(), AtomicOrdering::Relaxed);
        }
        self.hole_bytes.fetch_add(hole, AtomicOrdering::Relaxed);
        // The words above may have begun a block of the log, which the next
        // write then finds made (`log_block`).
        self.note_records();
        self.commit(w);
        // The deletes it is sure of, and the rest from the puts while there
        // are any: a delete an append of its key followed at once lies as a
        // put does and was counted as a delete, so what stays counted as
        // deletes is no fewer than there are (`deleted`).
        let was = self.tombs.load(AtomicOrdering::Relaxed);
        let held = was / DELETED + was % DELETED;
        assert!(
            was / DELETED >= deletes && held >= tombs && tombs >= deletes,
            "a tombstone laid and not counted: {held} held, {tombs} dropped, {deletes} deletes"
        );
        let left = held - tombs;
        let deleted = (was / DELETED - deletes).min(left);
        let now = deleted * DELETED + (left - deleted);
        self.tombs.store(now, AtomicOrdering::Release);
        Ok(greatest)
    }

    /// Whether the tombstone at `at` lies right under a value, the chunk at
    /// `above`, the next of its chain, as a put lays the two
    /// (`push_tomb_chunk`): its key was not left without a value.
    fn under_its_value(&self, at: u64, above: u64) -> bool {
        above == at + CHUNK_HDR as u64 && !self.is_tomb(above)
    }

    /// Whether the hole a rollback would leave (`unlink_staged`), with the
    /// ones before it, would outweigh what the last commit left written:
    /// the table is made again instead (`copy_committed`), which costs no
    /// more than the batches that left the holes did. By the bytes of the
    /// chunks, the entries and the log's words together: a batch of many
    /// new keys leaves few bytes of values. The keys' own bytes are counted
    /// once their batch is dropped.
    ///
    /// And by number: a scan walks every entry in its range, so the entries
    /// that hold nothing stay as many as the ones that do, and
    /// `HOLLOW_FREE` more. Over partitions a hole that is small beside what
    /// stands under the table is left all the same (`Db::hole_stands`).
    pub(super) fn outweighed(&self, w: Writing<'_>) -> bool {
        let laid = |log: usize, len: usize, vals: usize| LOGGED * log + ENTRY_LAID * len + vals;
        let (log, len, wm) = self.committed_at();
        let left = laid(log, len, wm as usize);
        let hole = laid(self.log_len(), self.len(), self.vals.tail(w)) - left;
        let holes = self.hole_bytes.load(AtomicOrdering::Relaxed);
        let gone = self.unwritten.load(AtomicOrdering::Relaxed);
        hole + holes > left.saturating_sub(holes)
            || gone + self.len() - len > len.saturating_sub(gone) + HOLLOW_FREE
    }

    /// What the holes in the table would come to with what is staged now
    /// left as one more (`outweighed`): their bytes, and the entries that
    /// hold nothing.
    pub(super) fn holes_with_staged(&self, w: Writing<'_>) -> (usize, usize) {
        let (log, len, wm) = self.committed_at();
        let new = self.len() - len;
        let hole =
            LOGGED * (self.log_len() - log) + ENTRY_LAID * new + self.vals.tail(w) - wm as usize;
        (
            hole + self.hole_bytes.load(AtomicOrdering::Relaxed),
            new + self.unwritten.load(AtomicOrdering::Relaxed),
        )
    }

    /// Whether a table of the one writer's holds nothing, neither a value
    /// nor a delete: an empty one, and one whose every batch was dropped
    /// where it lay (`unlink_staged`), its entries named by no source.
    #[inline(always)]
    pub(super) fn holds_nothing(&self) -> bool {
        debug_assert!(self.shared.is_none(), "a handle's write is in no log");
        self.log_len() == self.bare_to.load(AtomicOrdering::Relaxed)
    }

    /// Whether the table has entries, each of a dropped batch alone.
    pub(super) fn bare(&self) -> bool {
        self.bare_to.load(AtomicOrdering::Relaxed) != 0 && self.holds_nothing()
    }

    /// The entries that hold a chunk, which are all of them but where a
    /// rollback left one without (`unwritten`).
    pub(super) fn entries_held(&self) -> usize {
        let n = self.len();
        if self.unwritten.load(AtomicOrdering::Acquire) == 0 {
            return n;
        }
        (0..n).filter(|&i| self.holds(i)).count()
    }

    /// Whether entry `id` holds a chunk (`unwritten`).
    fn holds(&self, id: usize) -> bool {
        MemTable::head(self.entry(id)) != NO_CHUNK
    }

    /// Whether `slots`, each entry named at most once, are the entries that
    /// hold a chunk and no others (`entries_held`): as many, and in a table
    /// a rollback may have left an entry without one in, each asked, since
    /// one such named for one that holds a chunk leaves the count equal.
    #[inline(never)]
    pub(super) fn all_held(&self, mut slots: impl ExactSizeIterator<Item = u32>) -> bool {
        slots.len() == self.entries_held()
            && (self.unwritten.load(AtomicOrdering::Acquire) == 0
                || slots.all(|i| self.holds(i as usize)))
    }

    /// Writer: a new entry, its key and first chunk written, published by
    /// the slab's length; the index is the caller's.
    // Out of line as the base left it (bd8ef95), for the cost gate's
    // count by function: a shape held for the count, not a measured
    // choice.
    #[inline(never)]
    pub(super) fn new_entry(
        &self,
        mut w: Writing<'_>,
        hash: u64,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> usize {
        debug_assert!(
            !self.stream && !self.slim_entries,
            "a hashed table's entry; an ordered table's is append_ordered's"
        );
        let (off, kept, key_off) = match value {
            Some(v) => (
                self.push_chunk(w.by_ref(), NO_CHUNK, v),
                1,
                self.copy_key(w.by_ref(), key),
            ),
            None => (
                self.push_tomb(w.by_ref(), NO_CHUNK),
                TOMB_BELOW,
                self.copy_key(w.by_ref(), key),
            ),
        };
        debug_assert!(
            key.len() <= usize::from(u16::MAX),
            "a key fits a record's length word"
        );
        self.entries.push(
            w,
            MemEntry {
                hash: (hash >> 32) as u32,
                key_off,
                klen: key.len() as u16,
                head: AtomicU64::new(off + 1),
                kept: AtomicU32::new(kept),
            },
        )
    }

    /// Writer: an ordered table's entry for `key` above its last, its
    /// record laid in the stream, where the memtable's hash is taken only
    /// for an entry that keeps it -- a fat one; a slim word carries none
    /// (`push_record`).
    ///
    /// The run's file is this table's log, so its room is made before
    /// anything of the record is published: the slim slab's next block
    /// first, then the record's bytes in the stream (`push_record`), and
    /// the key's copy and the fat entry's block where the record needs
    /// them. A block the kernel or the allocator will not give is the
    /// error, with the stream back where it was and nothing published.
    pub(super) fn append_ordered(
        &self,
        mut w: Writing<'_>,
        key: &[u8],
        value: &[u8],
    ) -> std::io::Result<()> {
        debug_assert!(self.ordered, "an ordered table's append");
        #[cfg(debug_assertions)]
        self.uncut();
        debug_assert!(
            self.stream && self.slim_entries && self.keys_in_stream && self.log_range,
            "an ordered table is a stream of slim entries"
        );
        debug_assert!(
            self.is_empty() || self.key_of(self.entry(self.len() - 1)) < key,
            "an ordered memtable takes each key above its last"
        );
        debug_assert!(
            !self.under_run(key),
            "a key of a run is above every key the store held as it opened"
        );
        debug_assert!(
            key.len() <= usize::from(u16::MAX),
            "a key fits a record's length word"
        );
        if self.slim.begins_block() {
            self.slim_block(w.by_ref())?;
        }
        let (off, rec) = self.push_record(w.by_ref(), key, value)?;
        // The key where the record holds it, unless it runs across two
        // blocks or past the bias: then a copy.
        let at = rec + flatindex::RECORD_KEY_AT;
        let in_place = at + key.len() <= KEYS_BIAS as usize && !self.vals.straddles(at, key.len());
        if !in_place {
            if let Err(e) = self.keys.room(w.by_ref(), key.len()) {
                self.unpush_record(w, rec, key, value);
                return Err(e);
            }
        }
        // A word where the record holds the key in place, the value in
        // place and short enough, and the record's offset fits.
        let word = if in_place {
            self.slim_pack(off, at as u32, key.len())
        } else {
            None
        };
        if word.is_none() {
            if let Err(e) = self.entries.room(w.by_ref()) {
                self.unpush_record(w, rec, key, value);
                return Err(e);
            }
        }
        let key_off = if in_place {
            at as u32
        } else {
            self.copy_key(w.by_ref(), key)
        };
        let id = match word {
            Some(word) => self.slim.push(w.by_ref(), word),
            None => {
                let fat = self.entries.push(
                    w.by_ref(),
                    MemEntry {
                        hash: (self.hash(key) >> 32) as u32,
                        key_off,
                        klen: key.len() as u16,
                        head: AtomicU64::new(off + 1),
                        kept: AtomicU32::new(1),
                    },
                );
                self.slim.push(w.by_ref(), SLIM_FAT | fat as u64)
            }
        };
        self.log_write(w, id, true);
        Ok(())
    }

    /// Writer: `key` copied into `keys`, and the span's offset, marked as a
    /// copy where the table's keys are otherwise read in the stream.
    pub(super) fn copy_key(&self, w: Writing<'_>, key: &[u8]) -> u32 {
        let key_off = self.keys.reserve(w, key.len());
        self.keys.write(key_off, key);
        // Where the arena ends (`ByteArena::ending_at`).
        let off = u32::try_from(key_off).expect("a memtable's keys stay under four gigabytes");
        debug_assert!(off & KEYS_BIAS == 0 || !self.keys_in_stream);
        if self.keys_in_stream {
            off | KEYS_BIAS
        } else {
            off
        }
    }

    /// Writer: the entry a put makes of a key the table does not hold, its
    /// tombstone and its value over it laid down in one reservation
    /// (`push_tomb_chunk`), its key copied, published by the slab's
    /// length; the index is the caller's. The entry `new_entry` makes with
    /// a tombstone and `push_chunk` then gives its value, the two chunks
    /// side by side wherever a block's end does not part them.
    pub(super) fn new_put_entry(
        &self,
        mut w: Writing<'_>,
        hash: u64,
        key: &[u8],
        value: &[u8],
    ) -> usize {
        debug_assert!(
            !self.ordered && !self.stream && !self.slim_entries,
            "a put's entry is a hashed table's"
        );
        debug_assert!(
            key.len() <= usize::from(u16::MAX),
            "a key fits a record's length word"
        );
        let off = self.push_tomb_chunk(w.by_ref(), NO_CHUNK, value);
        let key_off = self.copy_key(w.by_ref(), key);
        self.entries.push(
            w,
            MemEntry {
                hash: (hash >> 32) as u32,
                key_off,
                klen: key.len() as u16,
                head: AtomicU64::new(off + 1),
                kept: AtomicU32::new(TOMB_BELOW | 1),
            },
        )
    }

    /// The slim word for a stream record whose head is `head`, whose key
    /// is at `key_off` and `klen` long; `None` where the record needs the
    /// fat entry: a key copied (`KEYS_BIAS`), a value copied across a
    /// seam (`REF_ARENA2`) or longer than the word's field, or a record
    /// past the offset the word holds.
    pub(super) fn slim_pack(&self, head: u64, key_off: u32, klen: usize) -> Option<u64> {
        if key_off & KEYS_BIAS != 0 || head & REF_ARENA2 != 0 {
            return None;
        }
        let vlen = head & REF_LEN_MASK;
        let rec = key_off as usize - flatindex::RECORD_KEY_AT;
        if vlen > 0xffff || klen > 0xffff || rec >= 1 << 31 {
            return None;
        }
        Some(((rec as u64) << SLIM_REC_SHIFT) | ((klen as u64) << SLIM_KLEN_SHIFT) | vlen)
    }

    /// Writer: entry `id` into the index at `hash`, which `room` has
    /// doubled where the entry would take it past half load.
    // Out of line as the base left it (bd8ef95), for the cost gate's
    // count by function: a shape held for the count, not a measured
    // choice.
    #[inline(never)]
    pub(super) fn index_insert(&self, _: Writing<'_>, hash: u64, id: usize, _: &Readers) {
        let idx = self.index().expect("a hashed table has an index");
        debug_assert!(
            !index_full(self.len(), idx.slots.len()),
            "memtable: an insert past half load with no room made for it (`room`)"
        );
        let mut i = slot_of(hash, idx.mask);
        while idx.slots[i].load(AtomicOrdering::Relaxed) != 0 {
            i = (i + 1) & idx.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Live);
        }
        idx.slots[i].store(Index::word(hash, id), AtomicOrdering::Release);
    }

    /// Writer: entry `id` into the index at `vacant`, the slot where a
    /// probe for its key just found none (`probe_or_vacant`), which is the
    /// slot `index_insert` would walk to: only the writer inserts, and
    /// nothing has since -- the doubling `room` makes comes before the
    /// probe.
    pub(super) fn index_insert_at(
        &self,
        _: Writing<'_>,
        hash: u64,
        id: usize,
        vacant: usize,
        _: &Readers,
    ) {
        let idx = self.index().expect("a hashed table has an index");
        debug_assert!(
            !index_full(self.len(), idx.slots.len()),
            "memtable: an insert past half load with no room made for it (`room`)"
        );
        debug_assert_eq!(
            idx.slots[vacant].load(AtomicOrdering::Relaxed),
            0,
            "the probe's vacant slot is vacant at the insert"
        );
        idx.slots[vacant].store(Index::word(hash, id), AtomicOrdering::Release);
    }

    /// Whether the index's next doubling is `within` so many entries and
    /// would take the table past its top, the old index standing beside the
    /// new one until every entry is in it. A doubling is inside a write,
    /// which no top refuses, and is the most a table takes at once: at a
    /// million entries sixteen megabytes stand and thirty-two are asked for.
    #[cold]
    #[inline(never)]
    pub(super) fn doubling_passes_top(&self, within: impl FnOnce(usize) -> usize) -> bool {
        let Some(idx) = self.index().filter(|_| self.shared.is_none()) else {
            return false;
        };
        let slots = idx.slots.len();
        let left = (slots / 2).saturating_sub(self.len());
        // The new index, and the block the entries take on the way to it.
        let takes = slots * 2 * 8 + (1 << ARENA_SHIFT);
        left <= within(slots) && self.charge.left() < takes
    }

    /// Writer: a commit asked to count what is left to the index's doubling
    /// (`Db::room_floor`), where it is less than a block of the log away and
    /// has no room: at a block of the log, and at the doubling before it.
    #[cold]
    #[inline(never)]
    fn note_doubling(&self) {
        if self.doubling_passes_top(|_| SLAB_BLOCK) {
            self.charge.ask();
        }
    }

    /// Writer: an index twice the size with every slot of the old one in it,
    /// published, the old one retired at the epoch the publish bumps.
    ///
    /// The old index is not an argument: what the rebuild needs of it is
    /// read in a scope of its own, so no reference to it is live, above all
    /// none protected as an argument, when it is boxed into `retired` and
    /// `reclaim` may free it. Taken as `&Index`, that free was undefined
    /// behaviour on every growth of the index (Miri, under Stacked and Tree
    /// Borrows). A block the kernel or the allocator will not give is the
    /// error, with the old index standing.
    #[cold]
    #[inline(never)]
    pub(super) fn rebuild_index(
        &self,
        mut w: Writing<'_>,
        rd: &Readers,
    ) -> std::io::Result<&Index> {
        let (cap, src) = {
            let old = self.index().expect("a hashed table has an index");
            (old.slots.len() * 2, old.slots.src.clone())
        };
        let fresh = Index::with_slots(cap, src)?;
        let moved = fresh.fill_from(self.index().expect("a hashed table has an index"));
        debug_assert_eq!(moved, self.len(), "a slot of the index for each entry");
        let fresh = Box::into_raw(Box::new(fresh));
        let old = self.head.index.swap(fresh, AtomicOrdering::AcqRel);
        let tag = rd.bump();
        // SAFETY: `old` was published by this table and is owned by it
        // until freed here or in `Drop`.
        let old = unsafe { Box::from_raw(old) };
        self.retired.with(w.by_ref(), |r| r.push((tag, old)));
        self.reclaim(w, rd);
        // SAFETY: just published, freed only past every reader.
        Ok(unsafe { &*fresh })
    }

    /// The slots of the index of a table the one writer grows; zero for any
    /// other.
    pub(super) fn own_slots(&self) -> usize {
        let own = self.index().filter(|_| self.shared.is_none());
        own.map_or(0, |i| i.slots.len())
    }

    /// The index of a table nothing is in yet made at `slots`, half of what
    /// the full table before it came to, so that its writes meet the last of
    /// the doublings between and not each of them. A doubling is one commit's,
    /// and from the first index on (`INDEX_FIRST_SLOTS`) they were eight to
    /// ten a table: more than one commit in a hundred of a load, whose
    /// longest hundredth they were. Not the whole of it, which a table of
    /// fewer keys than the last would leave empty.
    ///
    /// Left at the first size where the block is an eighth of what the
    /// table's top leaves it or more, and where it is refused: the doublings
    /// ask again as they come.
    #[cold]
    #[inline(never)]
    pub(super) fn index_ahead(&mut self, slots: usize) {
        debug_assert!(self.is_empty() && self.shared.is_none(), "nothing in it");
        let Some(first) = self.index() else { return };
        let bytes = slots * std::mem::size_of::<AtomicU64>();
        if slots <= first.slots.len() || bytes >= self.charge.left() / 8 {
            return;
        }
        let Ok(made) = Index::with_slots(slots, first.slots.src.clone()) else {
            return;
        };
        let first = std::mem::replace(self.head.index.get_mut(), Box::into_raw(Box::new(made)));
        // SAFETY: the table's own, made by `Box` with it, and no other
        // thread has the table yet.
        drop(unsafe { Box::from_raw(first) });
    }

    /// Writer: free the retired indexes no reader can still hold, in one
    /// read of the table for the whole list, since a read of it is a
    /// sweep, with the barrier a sweep issues.
    pub(super) fn reclaim(&self, w: Writing<'_>, rd: &Readers) {
        let oldest = rd.oldest_reaching(self.born);
        self.retired.with(w, |r| r.retain(|(tag, _)| oldest < *tag));
    }

    pub(super) fn push_chunk(&self, w: Writing<'_>, prev: u64, value: &[u8]) -> u64 {
        // One lookup of the block for the header and the value, where a
        // `write` each was three.
        let len = CHUNK_HDR + value.len();
        let off = self.vals.reserve(w, len);
        self.vals.fill(off, len, |b| {
            b[..8].copy_from_slice(&prev.to_le_bytes());
            b[8..CHUNK_HDR].copy_from_slice(&(value.len() as u32).to_le_bytes());
            b[CHUNK_HDR..].copy_from_slice(value);
        });
        off as u64
    }

    /// The record a direct run writes for one value: inline, a fixed run
    /// of the value itself, or of a one-byte length for an empty value --
    /// what `encode_run` and `end_with` make of one value -- and its
    /// tail's length.
    pub(super) fn stream_ext(value_len: usize) -> (Ext, usize) {
        if value_len == 0 {
            (
                Ext {
                    block: Ext::INLINE,
                    off: 0,
                    len: 1,
                    last: 0,
                    count: 1,
                },
                1,
            )
        } else {
            (
                Ext {
                    block: Ext::INLINE,
                    off: 0,
                    len: value_len as u32,
                    last: 0,
                    count: 1 | Ext::FIXED,
                },
                value_len,
            )
        }
    }

    /// Writer, `stream` only: `key`'s record with `value` laid out at the
    /// stream's end, byte for byte what the segment writer writes for it;
    /// the head for the entry, naming the value inside the record, or its
    /// copy in `vals2` where the value runs across two blocks, and where
    /// the record starts in the stream.
    ///
    /// A block the kernel or the allocator will not give -- the stream's,
    /// or `vals2`'s for a value across a seam -- is the error, with the
    /// stream where it was (`unpush_record`).
    // Out of line as the base left it (bd8ef95), for the cost gate's
    // count by function: a shape held for the count, not a measured
    // choice.
    #[inline(never)]
    pub(super) fn push_record(
        &self,
        mut w: Writing<'_>,
        key: &[u8],
        value: &[u8],
    ) -> std::io::Result<(u64, usize)> {
        debug_assert!(self.stream);
        let (ext, tail_len) = MemTable::stream_ext(value.len());
        let rec_len = flatindex::record_len_for(key.len(), &[ext], tail_len, self.stream_compact)
            .expect("a direct run takes keys and values a record holds");
        let off = self.vals.reserve_contig(w.by_ref(), rec_len)?;
        // Writer-only, so a load and a store.
        self.stream_payload.store(
            self.stream_payload.load(AtomicOrdering::Relaxed) + (key.len() + value.len()) as u64,
            AtomicOrdering::Relaxed,
        );
        let one = [0u8; 1];
        let tail: &[u8] = if value.is_empty() { &one } else { value };
        let tail_at = if self.vals.straddles(off, rec_len) {
            let mut scratch = vec![0u8; rec_len];
            let at = flatindex::record_into(&mut scratch, key, &[ext], tail, self.stream_compact);
            self.vals.write_contig(off, &scratch);
            at
        } else {
            let compact = self.stream_compact;
            self.vals.write_with(off, rec_len, |rec| {
                flatindex::record_into_lean(rec, key, &[ext], tail, compact)
            })
        };
        let voff = off + tail_at;
        if value.is_empty() {
            return Ok((REF_STREAM | ref_pack(voff as u64, 0), off));
        }
        if self.vals.straddles(voff, value.len()) {
            if let Err(e) = self.vals2.room(w.by_ref(), value.len()) {
                self.unpush_record(w, off, key, value);
                return Err(e);
            }
            let copy = self.vals2.reserve(w.by_ref(), value.len());
            self.vals2.write(copy, value);
            return Ok((
                REF_STREAM | REF_ARENA2 | ref_pack(copy as u64, value.len() as u32),
                off,
            ));
        }
        Ok((REF_STREAM | ref_pack(voff as u64, value.len() as u32), off))
    }

    /// Writer, `stream` only: the record `push_record` laid at `rec` for
    /// `key` and `value` taken back, before anything names it: the stream
    /// rewound to it and its bytes out of the payload. What an append
    /// refused a block leaves.
    #[cold]
    #[inline(never)]
    pub(super) fn unpush_record(&self, w: Writing<'_>, rec: usize, key: &[u8], value: &[u8]) {
        self.vals.rewind(w, rec);
        self.stream_payload.store(
            self.stream_payload.load(AtomicOrdering::Relaxed) - (key.len() + value.len()) as u64,
            AtomicOrdering::Relaxed,
        );
    }

    /// `stream` only: entry `e`'s record as the segment writer accounts
    /// for it -- its length, its tail's offset within it, its value's
    /// length -- from the one definition of the layout the append used.
    pub(super) fn stream_record_shape(&self, e: Entry<'_>) -> (usize, usize, u32) {
        debug_assert!(self.stream);
        let vlen = (MemTable::head(e) & REF_LEN_MASK) as u32;
        let (ext, tail_len) = MemTable::stream_ext(vlen as usize);
        let klen = e.key_len() as usize;
        let rec_len = flatindex::record_len_for(klen, &[ext], tail_len, self.stream_compact)
            .expect("a direct run's record fits the flat index");
        (
            rec_len,
            flatindex::record_tail_at(klen, &[ext], self.stream_compact),
            vlen,
        )
    }

    /// `stream` only: `len` bytes of the stream at `at`, from the arena
    /// where it still holds them, else from the run's file, which holds
    /// every block the arena has given up (`ByteArena::recycle_below`).
    pub(super) fn stream_bytes(&self, at: usize, len: usize) -> &[u8] {
        debug_assert!(self.stream);
        if let Some(s) = self.vals.try_slice(at, len) {
            return s;
        }
        let base = self.stream_base.load(AtomicOrdering::Acquire) as usize;
        let end = base + at + len;
        // Not a debug assertion: past that length the mapping may hold no
        // page, and the kernel's answer to that is a signal.
        assert!(
            end as u64 <= self.run_flushed.load(AtomicOrdering::Acquire),
            "a recycled block's bytes are on the file"
        );
        let run = self.run().expect("a recycled block has a run to read");
        &run.map[base + at..end]
    }

    /// `stream` only: a hint to fetch `len` bytes of the stream at `at`,
    /// where `stream_bytes` would read them; nothing is read.
    pub(super) fn stream_prefetch(&self, at: usize, len: usize) {
        debug_assert!(self.stream);
        if let Some(s) = self.vals.try_slice(at, len) {
            prefetch_lines(s.as_ptr(), len);
            return;
        }
        let base = self.stream_base.load(AtomicOrdering::Acquire) as usize;
        let end = base + at + len;
        if end as u64 > self.run_flushed.load(AtomicOrdering::Acquire) {
            return;
        }
        if let Some(run) = self.run() {
            if end <= run.map.len() {
                prefetch_lines(run.map[base + at..end].as_ptr(), len);
            }
        }
    }

    /// `stream` only: `out` filled from the stream at `at`, across blocks.
    pub(super) fn stream_read_contig(&self, at: usize, out: &mut [u8]) {
        let bl = self.vals.block_len();
        let mut p = at;
        let mut rest = out;
        while !rest.is_empty() {
            let part = rest.len().min(bl - (p & (bl - 1)));
            rest[..part].copy_from_slice(self.stream_bytes(p, part));
            p += part;
            rest = &mut rest[part..];
        }
    }

    /// `stream` only: whether the stream at `at` holds `bytes`.
    pub(super) fn stream_eq_contig(&self, at: usize, bytes: &[u8]) -> bool {
        let bl = self.vals.block_len();
        let mut p = at;
        let mut rest = bytes;
        while !rest.is_empty() {
            let part = rest.len().min(bl - (p & (bl - 1)));
            if self.stream_bytes(p, part) != &rest[..part] {
                return false;
            }
            p += part;
            rest = &rest[part..];
        }
        true
    }

    /// Writer, `stream` with `recycle`: the file offset the stream's
    /// first byte landed at, before any block is recycled.
    pub(super) fn set_stream_base(&self, base: u64) {
        self.stream_base.store(base, AtomicOrdering::Release);
    }

    /// Writer, `stream` with `recycle`, once a commit: the stream's
    /// blocks wholly below the file's `written` bytes, which the device has
    /// taken (`AlignedWriter::file_taken`), given up, their
    /// records read through the run's mapping from here on
    /// (`ByteArena::recycle_below`), the mapping covering `written` and
    /// `run_flushed` published at it first. Returns the blocks taken.
    #[inline(never)]
    pub(super) fn recycle_stream(&self, w: Writing<'_>, written: u64, rd: &Readers) -> usize {
        debug_assert!(self.stream && self.recycle);
        let base = self.stream_base.load(AtomicOrdering::Relaxed);
        if written <= base {
            return 0;
        }
        debug_assert!(self.run_flushed.load(AtomicOrdering::Relaxed) >= written);
        self.vals
            .recycle_below(w, (written - base) as usize, rd, self.born)
    }

    /// `stream` only: the record stream and where it ends.
    pub(super) fn stream_arena(&self) -> &ByteArena {
        debug_assert!(self.stream);
        &self.vals
    }

    pub(super) fn stream_tail(&self, w: Writing<'_>) -> usize {
        self.vals.tail(w)
    }

    /// `stream` only: where entry `i`'s record starts in the stream, which
    /// is the file's record section's offset of it. From the head for a
    /// record whose value is in place -- the value's offset less the
    /// tail's place in the record -- and for one whose value straddled
    /// into the second arena (`REF_ARENA2`), from the record before it:
    /// its end, or the marker a commit laid behind it when the next
    /// record's header is not there, since a record's header is its key's
    /// length and its extent count, neither zero, where a marker begins
    /// with four zero bytes.
    pub(super) fn stream_rec_off(&self, i: usize) -> usize {
        self.stream_rec_off_of(i, self.entry(i))
    }

    /// `stream` only: entry `i`'s key and where its record starts, what a
    /// finish's pass asks of every key (`StreamKeys`). A slim word that is
    /// no fat entry's holds both, the
    /// record's offset and the key's length, the key being at
    /// `RECORD_KEY_AT` in its record, so they are read off the word: the
    /// entry's view decoded the value's head and its place in the record
    /// as well, for a pass that reads neither: the source's answer for a
    /// key, its hash among it, took 204 instructions and takes 140. Every
    /// other entry goes the view's way.
    // Always inline, as `StreamKeys::at` is: a call in the finish's pass
    // otherwise, 45 instructions a key by `scripts/cost.sh`.
    #[inline(always)]
    pub(super) fn stream_key_rec(&self, i: usize) -> (&[u8], usize) {
        debug_assert!(self.stream);
        if self.slim_entries && self.keys_in_stream {
            let w = *self.slim.get(i);
            if w & SLIM_FAT == 0 {
                let rec = (w >> SLIM_REC_SHIFT) as usize;
                let klen = ((w >> SLIM_KLEN_SHIFT) & 0xffff) as usize;
                let key = self.stream_bytes(rec + flatindex::RECORD_KEY_AT, klen);
                #[cfg(debug_assertions)]
                {
                    let e = self.entry(i);
                    debug_assert!(
                        key == self.key_of(e) && rec == self.stream_rec_off_of(i, e),
                        "a slim word's key and record are its entry's"
                    );
                }
                return (key, rec);
            }
        }
        let e = self.entry(i);
        (self.key_of(e), self.stream_rec_off_of(i, e))
    }

    /// `stream_rec_off` with entry `i` in hand.
    pub(super) fn stream_rec_off_of(&self, i: usize, e: Entry<'_>) -> usize {
        debug_assert!(self.stream);
        if self.keys_in_stream && e.key_off & KEYS_BIAS == 0 {
            // The key's place names the record's: the stream's layout.
            return e.key_off as usize - flatindex::RECORD_KEY_AT;
        }
        let head = MemTable::head(e);
        let (_, tail_at, _) = self.stream_record_shape(e);
        if head & REF_ARENA2 == 0 {
            return (((head & !REF_TAGS & !REF_STREAM) >> REF_LEN_BITS) as usize) - tail_at;
        }
        assert!(
            i > 0,
            "the first record starts the stream and straddles nothing"
        );
        let prev = self.entry(i - 1);
        let end = self.stream_rec_off(i - 1) + self.stream_record_shape(prev).0;
        let klen = e.key_len() as usize;
        let mut hdr = [0u8; 4];
        let starts_at = |at: usize, hdr: &mut [u8; 4]| {
            self.stream_read_contig(at, hdr);
            hdr[0..2] == (klen as u16).to_le_bytes()
                && hdr[2..4] != [0, 0]
                && self.stream_eq_contig(at + 4, self.key_of(e))
        };
        if starts_at(end, &mut hdr) {
            end
        } else {
            debug_assert!(
                starts_at(end + DIRECT_MARK_LEN, &mut hdr),
                "a record follows the one before it, or the marker behind that one"
            );
            end + DIRECT_MARK_LEN
        }
    }

    /// Writer, `stream` only: the stream is committed to `at`, its marker
    /// included.
    pub(super) fn set_stream_committed(&self, at: usize) {
        self.stream_committed.store(at, AtomicOrdering::Release);
        self.stream_payload_committed.store(
            self.stream_payload.load(AtomicOrdering::Relaxed),
            AtomicOrdering::Relaxed,
        );
    }

    /// Writer, `stream` only: the stream back to where its last record ends,
    /// nothing of it committed, for a run begun again over the table
    /// (`Db::run_commit_failed`), which lays its first marker there: what the
    /// run that was given up had of a marker, its place or all of it, goes.
    #[cold]
    #[inline(never)]
    pub(super) fn stream_unmarked(&self, w: Writing<'_>) {
        if let Some(last) = self.len().checked_sub(1) {
            let (rec, ..) = self.stream_record_shape(self.entry(last));
            self.vals.rewind(w, self.stream_rec_off(last) + rec);
        }
        self.stream_committed.store(0, AtomicOrdering::Release);
        self.stream_payload_committed
            .store(0, AtomicOrdering::Relaxed);
    }

    /// `stream` only, writer: the key and value bytes of the records the
    /// stream holds, committed or not.
    pub(super) fn stream_payload(&self) -> u64 {
        self.stream_payload.load(AtomicOrdering::Relaxed)
    }

    pub(super) fn push_tomb(&self, w: Writing<'_>, prev: u64) -> u64 {
        let off = self.vals.reserve(w, CHUNK_HDR);
        self.vals.fill(off, CHUNK_HDR, |b| {
            b[..8].copy_from_slice(&prev.to_le_bytes());
            b[8..].copy_from_slice(&TOMB_LEN.to_le_bytes());
        });
        self.note_tomb(DELETED);
        off as u64
    }

    /// Writer: one more tombstone in the table, `by` a put's `1` or a
    /// delete's `DELETED`. A load and a store, the table having one writer.
    #[inline]
    pub(super) fn note_tomb(&self, by: usize) {
        self.tombs.store(
            self.tombs.load(AtomicOrdering::Relaxed) + by,
            AtomicOrdering::Relaxed,
        );
    }

    /// Writer: a tombstone over `prev` and `value` over the tombstone, the
    /// two chunks a put makes of a key the table holds, in one
    /// reservation and one block lookup; the value's chunk is returned,
    /// the tombstone the header's length before it. What `push_tomb` and
    /// then `push_chunk` lay down, except that the two are never parted
    /// by a block's end.
    pub(super) fn push_tomb_chunk(&self, w: Writing<'_>, prev: u64, value: &[u8]) -> u64 {
        debug_assert!(!self.stream, "a hashed table's chunks");
        let len = 2 * CHUNK_HDR + value.len();
        let off = self.vals.reserve(w, len);
        let chunk = (off + CHUNK_HDR) as u64;
        self.vals.fill(off, len, |b| {
            b[..8].copy_from_slice(&prev.to_le_bytes());
            b[8..CHUNK_HDR].copy_from_slice(&TOMB_LEN.to_le_bytes());
            b[CHUNK_HDR..CHUNK_HDR + 8].copy_from_slice(&(off as u64).to_le_bytes());
            b[CHUNK_HDR + 8..2 * CHUNK_HDR].copy_from_slice(&(value.len() as u32).to_le_bytes());
            b[2 * CHUNK_HDR..].copy_from_slice(value);
        });
        self.note_tomb(1);
        chunk
    }

    pub(super) fn chunk_prev(&self, off: u64) -> u64 {
        #[cfg(test)]
        super::count_kept::stepped();
        if self.stream {
            // One value a key, in its record: no chain.
            return NO_CHUNK;
        }
        u64::from_le_bytes(
            self.vals
                .slice(off as usize, 8)
                .try_into()
                .expect("eight bytes"),
        )
    }

    pub(super) fn chunk_len(&self, off: u64) -> u32 {
        if self.stream {
            return (off & REF_LEN_MASK) as u32;
        }
        u32::from_le_bytes(
            self.vals
                .slice(off as usize + 8, 4)
                .try_into()
                .expect("four bytes"),
        )
    }

    /// The mapping of the run's segment, once the writer has published one.
    pub(super) fn run(&self) -> Option<&RunMap> {
        let p = self.run.load(AtomicOrdering::Acquire);
        // SAFETY: a mapping the writer published, freed only past every
        // reader that could hold it (`set_run`, `Drop`).
        (!p.is_null()).then(|| unsafe { &*p })
    }

    /// Writer: the run's mapping, the one replaced retired under the
    /// readers' epoch, as `rebuild_index` retires an index.
    pub(super) fn set_run(&self, w: Writing<'_>, map: RunMap, rd: &Readers) {
        let fresh = Box::into_raw(Box::new(map));
        let old = self.run.swap(fresh, AtomicOrdering::AcqRel);
        if !old.is_null() {
            let tag = rd.bump();
            // SAFETY: `old` was published by this table and is owned by
            // it until freed here or in `Drop`.
            let old = unsafe { Box::from_raw(old) };
            let oldest = rd.oldest_reaching(self.born);
            self.retired_runs.with(w, |r| {
                r.push((tag, old));
                r.retain(|(t, _)| oldest < *t);
            });
        }
    }

    /// Writer: the file length every read through its mapping stays below.
    pub(super) fn set_run_flushed(&self, len: u64) {
        self.run_flushed.store(len, AtomicOrdering::Release);
    }

    pub(super) fn is_tomb(&self, off: u64) -> bool {
        self.chunk_len(off) == TOMB_LEN
    }

    /// What `slots_in_key_order` sorts, of a table a dropped batch may have
    /// left an entry without a chunk in: a key only such a batch wrote is
    /// none of the table's.
    #[cold]
    #[inline(never)]
    fn held_prefixes(&self, n: usize, recs: &mut blocks::BigVec<(u64, u64, u32)>) {
        for i in (0..n).filter(|&i| self.holds(i)) {
            let (a, b) = key_prefix(self.key_of(self.entry(i)));
            recs.push((a, b, i as u32));
        }
    }

    /// Every entry in key order: an LSD radix sort over the keys' first
    /// sixteen bytes as two words, the sort the scan snapshot uses, then a
    /// comparison sort inside each run of equal prefixes, which the
    /// suite's keys never have. The comparison sort of the whole table
    /// read two arena keys a compare, five million compares at three
    /// hundred thousand keys, and was a fifth of the seal.
    ///
    /// `mapped` is where the sort's two arrays of a record a key and the
    /// order it answers live: fifty-two bytes a
    /// key between them, on the seal's thread, for the length of the sort.
    pub(super) fn slots_in_key_order(&self, mapped: blocks::Maps) -> blocks::BigVec<u32> {
        let n = self.len();
        let mut recs: blocks::BigVec<(u64, u64, u32)> =
            blocks::BigVec::with_capacity(n, blocks::Site::SortRecs, mapped);
        // Asked once a table and not once a key.
        if self.unwritten.load(AtomicOrdering::Acquire) == 0 {
            for i in 0..n {
                let (a, b) = key_prefix(self.key_of(self.entry(i)));
                recs.push((a, b, i as u32));
            }
        } else {
            self.held_prefixes(n, &mut recs);
        }
        let mut scratch = blocks::BigVec::new(blocks::Site::SortScratch, mapped);
        radix_by_prefix(&mut recs, &mut scratch);
        let mut i = 0;
        while i < recs.len() {
            let mut j = i + 1;
            while j < recs.len() && (recs[j].0, recs[j].1) == (recs[i].0, recs[i].1) {
                j += 1;
            }
            if j - i > 1 {
                recs[i..j].sort_unstable_by(|x, y| {
                    self.key_of(self.entry(x.2 as usize))
                        .cmp(self.key_of(self.entry(y.2 as usize)))
                });
            }
            i = j;
        }
        let mut order = blocks::BigVec::with_capacity(recs.len(), blocks::Site::SortOrder, mapped);
        for r in recs.iter() {
            order.push(r.2);
        }
        order
    }

    /// The key's live values, oldest first, and whether a tombstone ends
    /// the chain -- in which case everything older, here and in every older
    /// source, is dead. Chunks at or past `wm` are skipped: a reader's
    /// watermark, or `SEE_ALL`.
    pub(super) fn live_chain(&self, e: Entry<'_>, wm: u64) -> (Vec<usize>, bool) {
        let mut offs = Vec::with_capacity(e.values() as usize);
        let tomb = self.live_offs_into(e, &mut offs, wm);
        (offs, tomb)
    }

    /// `live_chain` into a caller's buffer, oldest first, allocating nothing
    /// after the buffer has grown once; returns whether a tombstone cut it.
    pub(super) fn live_offs_into(&self, e: Entry<'_>, out: &mut Vec<usize>, wm: u64) -> bool {
        out.clear();
        let mut at = MemTable::head(e);
        let mut tomb = false;
        while at != NO_CHUNK {
            if at >= wm {
                at = self.chunk_prev(at);
                continue;
            }
            if self.is_tomb(at) {
                tomb = true;
                break;
            }
            out.push(at as usize);
            at = self.chunk_prev(at);
        }
        out.reverse();
        tomb
    }

    /// The newest of `e`'s chain under `wm`: `Some(None)` where it is a
    /// tombstone, `None` where the chain has nothing there.
    pub(super) fn chain_newest(&self, e: Entry<'_>, wm: u64) -> Option<Option<&[u8]>> {
        let mut at = MemTable::head(e);
        while at != NO_CHUNK && at >= wm {
            at = self.chunk_prev(at);
        }
        if at == NO_CHUNK {
            return None;
        }
        Some((!self.is_tomb(at)).then(|| self.value_at(at as usize)))
    }

    /// The live values of `e`'s chain and whether a tombstone ends it, as
    /// `live_chain` finds them, for a caller that wants their number: a
    /// long chain's from what the entry keeps (`count_kept`), a short one's
    /// by its walk.
    pub(super) fn chain_counted(
        &self,
        hash: u64,
        key: &[u8],
        e: Entry<'_>,
        wm: u64,
    ) -> (u64, bool) {
        if e.values() > COUNT_WALKED {
            if let Some(kept) = self.count_kept(hash, key, wm) {
                return kept;
            }
        }
        let (live, tomb) = self.live_chain(e, wm);
        (live.len() as u64, tomb)
    }

    /// The live values of `key`'s chain and whether a tombstone ends it,
    /// from the entry; `None` where the entry does not say it of `wm`: a
    /// chunk at or past `wm` heads the chain, or for a handle one at or
    /// past the last commit's watermark, another thread writes the key, or
    /// the table is not the one writer's hashed one.
    ///
    /// The head and the count with its tombstone's mark are two words, and
    /// a handle reads them beside the writer. A head below a commit's
    /// watermark was logged, its count stored, before the watermark was
    /// published, so the count read is of that head or of a later write. A
    /// dirty handle's `wm` says less: it may end at a write still being
    /// made (`written_at`), whose count is not stored yet, so a staged head
    /// is walked. A later write's count is seen by its head, which was
    /// stored before it -- or, where a rollback has put the old head back
    /// since, by the log, which had the write before the rollback began.
    #[cold]
    #[inline(never)]
    pub(super) fn count_kept(&self, hash: u64, key: &[u8], wm: u64) -> Option<(u64, bool)> {
        if self.ordered || self.stream || self.slim_entries || self.shared.is_some() {
            return None;
        }
        let e = self.fat(self.probe(hash, key)?);
        let log = self.log_len();
        let head = e.chain_head();
        if head == NO_CHUNK || head >= wm {
            return None;
        }
        if wm != SEE_ALL && head >= self.committed_at().2 {
            return None;
        }
        #[cfg(test)]
        super::dirty::look(super::dirty::At::CountHead);
        let kept = e.kept.load(AtomicOrdering::Acquire);
        #[cfg(test)]
        super::dirty::look(super::dirty::At::CountRead);
        (e.chain_head() == head && self.log_len() == log)
            .then_some((u64::from(kept & !TOMB_BELOW), kept & TOMB_BELOW != 0))
    }

    /// The chunk of a put's one value: `e`'s chain under `wm` where it is
    /// one live value above a tombstone, which is what `live_offs_into`
    /// answers for it with one offset and the mask -- every older source
    /// masked and the run that value alone. `None` for every other chain,
    /// which a caller reads through `live_offs_into`.
    #[inline]
    pub(super) fn put_value_off(&self, e: Entry<'_>, wm: u64) -> Option<u64> {
        let mut at = MemTable::head(e);
        while at != NO_CHUNK && at >= wm {
            at = self.chunk_prev(at);
        }
        if at == NO_CHUNK || self.is_tomb(at) {
            return None;
        }
        let mut below = self.chunk_prev(at);
        while below != NO_CHUNK && below >= wm {
            below = self.chunk_prev(below);
        }
        (below != NO_CHUNK && self.is_tomb(below)).then_some(at)
    }

    /// `live_offs_into` for a short chain, into a buffer on the caller's
    /// frame: the live chunks newest first in `buf`, how many, and whether
    /// a tombstone cut the chain; `None` for a chain of more live chunks
    /// than `buf` holds, which `live_chain` reads. A key written by `put`
    /// has one, and a point read of it allocated and freed a vector for
    /// that one offset, 49 instructions of the allocator's by callgrind.
    #[inline]
    pub(super) fn live_offs_small(
        &self,
        e: Entry<'_>,
        wm: u64,
        buf: &mut [usize; LIVE_SMALL],
    ) -> Option<(usize, bool)> {
        let mut at = MemTable::head(e);
        let mut n = 0;
        while at != NO_CHUNK {
            if at >= wm {
                at = self.chunk_prev(at);
                continue;
            }
            if self.is_tomb(at) {
                return Some((n, true));
            }
            if n == LIVE_SMALL {
                return None;
            }
            buf[n] = at as usize;
            n += 1;
            at = self.chunk_prev(at);
        }
        Some((n, false))
    }

    /// `live_offs_small` for a hashed table, the values themselves where
    /// that finds their offsets: the key's live values newest first in
    /// `buf`, how many, and whether a tombstone cut the chain; `None` for
    /// more live values than `buf` holds. A hashed table's every chunk is
    /// in `vals` under its plain offset, so a chunk's header is one
    /// lookup of its block, its predecessor and its length together, and
    /// its value a second, where the offsets' walk and `value_at` behind
    /// it looked the block up for the length, for the predecessor, and
    /// for the length again before the value: five lookups of a block for
    /// a key a `put` wrote, a value and the tombstone under it, where
    /// this makes three.
    #[inline(always)]
    pub(super) fn live_small_hashed<'t>(
        &'t self,
        e: Entry<'t>,
        wm: u64,
        buf: &mut [std::mem::MaybeUninit<&'t [u8]>; LIVE_SMALL],
    ) -> Option<(usize, bool)> {
        debug_assert!(
            !self.rewrites_now(),
            "a value of a table that rewrites in place read without its record's lock"
        );
        self.live_small_locked(e, wm, buf)
    }

    /// `live_small_hashed` for a reader that holds the key's lock, or of a
    /// table that does not rewrite: no write of the key can be in flight.
    pub(super) fn live_small_locked<'t>(
        &'t self,
        e: Entry<'t>,
        wm: u64,
        buf: &mut [std::mem::MaybeUninit<&'t [u8]>; LIVE_SMALL],
    ) -> Option<(usize, bool)> {
        debug_assert!(
            !self.ordered && !self.stream,
            "a hashed table's chunks are in its arena, under plain offsets"
        );
        let mut at = MemTable::head(e);
        let mut n = 0;
        while at != NO_CHUNK {
            let c = self.vals.chunk(at as usize);
            if at < wm {
                if c.len == TOMB_LEN {
                    return Some((n, true));
                }
                if n == LIVE_SMALL {
                    return None;
                }
                buf[n].write(c.value());
                n += 1;
            }
            at = c.prev;
        }
        Some((n, false))
    }

    /// Whether a tombstone sits anywhere in the key's chain below `wm`.
    pub(super) fn has_tomb(&self, e: Entry<'_>, wm: u64) -> bool {
        let mut at = MemTable::head(e);
        while at != NO_CHUNK {
            if at < wm && self.is_tomb(at) {
                return true;
            }
            at = self.chunk_prev(at);
        }
        false
    }

    pub(super) fn value_at(&self, off: usize) -> &[u8] {
        debug_assert!(
            !self.rewrites_now(),
            "a value of a table that rewrites in place read without its record's lock"
        );
        if self.stream {
            let len = self.chunk_len(off as u64);
            debug_assert_ne!(len, TOMB_LEN, "a tombstone has no value");
            let off = off as u64;
            let at = ((off & !REF_TAGS & !REF_STREAM) >> REF_LEN_BITS) as usize;
            if off & REF_ARENA2 != 0 {
                return self.vals2.slice(at, len as usize);
            }
            return self.stream_bytes(at, len as usize);
        }
        // In the block the header is in: an empty value that ends its block
        // has no byte in it, and its own offset is the next block's, which
        // may not be made.
        let c = self.vals.chunk(off);
        debug_assert_ne!(c.len, TOMB_LEN, "a tombstone has no value");
        c.value()
    }

    /// No bound on the entries a lookup may answer: the writer's own, and
    /// a frozen table's, whose entries are all committed and final.
    pub(super) const ALL: usize = usize::MAX;

    /// The entry holding `key` among the first `upto`: the entry count of
    /// the commit the reader holds (`Reader::len_bound`), since an entry
    /// past it is a key that commit does not hold -- staged by the writer
    /// or committed after -- and a direct run's exit truncates its
    /// uncommitted tail below the length a reader may have loaded
    /// (`truncate_entries`).
    pub(super) fn get(&self, key: &[u8], upto: usize) -> Option<Entry<'_>> {
        self.slot_of(key, upto).map(|i| self.entry(i))
    }

    /// `get` with the hash `prefetch` returned.
    pub(super) fn get_with(&self, hash: u64, key: &[u8], upto: usize) -> Option<Entry<'_>> {
        if self.ordered {
            return self.get(key, upto);
        }
        self.probe_entry(hash, key)
            .filter(|&(i, _)| i < upto)
            .map(|(_, e)| e)
    }

    /// The entry number holding `key`, if the table has it among the
    /// first `upto`; see `get`.
    ///
    /// An ordered table's entries are in key order, so its first and
    /// last entries fence it: a key outside them is answered by two
    /// compares, and the first entry's line is hot. Every read of a key
    /// the table cannot hold used to walk the whole binary search -- a
    /// live ordered tail of ten thousand keys beside a partition cost
    /// every read of the partition's keys fourteen steps to find nothing.
    pub(super) fn slot_of(&self, key: &[u8], upto: usize) -> Option<usize> {
        if self.ordered {
            let n = self.held_to(upto);
            if n == 0 {
                return None;
            }
            match self.key_of(self.entry(0)).cmp(key) {
                Ordering::Greater => return None,
                Ordering::Equal => return Some(0),
                Ordering::Less => {}
            }
            match self.key_of(self.entry(n - 1)).cmp(key) {
                Ordering::Less => return None,
                Ordering::Equal => return Some(n - 1),
                Ordering::Greater => {}
            }
            let (mut lo, mut hi) = (1usize, n - 1);
            while lo < hi {
                let m = lo + (hi - lo) / 2;
                match self.key_of(self.entry(m)).cmp(key) {
                    Ordering::Less => lo = m + 1,
                    Ordering::Greater => hi = m,
                    Ordering::Equal => return Some(m),
                }
            }
            return None;
        }
        self.probe(self.hash(key), key).filter(|&i| i < upto)
    }

    /// Whether `key` is below every key an ordered table holds or will hold,
    /// by what the run was opened above (`above`): the common read beside a
    /// run, told from the key alone. A key it does not say so of may be below
    /// them still (`run_entry`).
    #[inline(always)]
    pub(super) fn under_run(&self, key: &[u8]) -> bool {
        debug_assert!(self.ordered, "a run's table");
        fence_word(key) < self.above
    }

    /// What an ordered table held to its first `upto` entries says of `key`:
    /// `None` where the key is below all it holds, so that the older sources
    /// alone may hold it, and else its entry for the key, if it has one, as
    /// the one source that may. A run opens above the store's greatest key
    /// and its keys rise (`Db::goes_direct`), and nothing older gains a key
    /// while it stands.
    pub(super) fn run_entry(&self, key: &[u8], upto: usize) -> Option<Option<Entry<'_>>> {
        debug_assert!(self.ordered, "a run's table");
        if self.held_to(upto) == 0 || key < self.key_of(self.entry(0)) {
            return None;
        }
        Some(self.get(key, upto))
    }

    /// A hint to fetch the slot line `key` probes first, and its hash for
    /// the probe: issued at the top of a write or a read, the store's
    /// bookkeeping before the probe -- the WAL frame, the fences -- runs
    /// while the line comes in. At thirty million keys the slot and the
    /// entry behind it are both misses, and this is to hide the first.
    /// Until `hint_slot` it asked for a line of the hash's low bits, which
    /// no probe reads, so the gain it was written for was never the
    /// hint's. Asked for the probe's own line, it moved no cell of the
    /// suite's rungs past what the comparator beside it moved, in two
    /// sittings of three alternated runs a rung (`a54478a` against
    /// `a54478a` with the hint's slot alone made the probe's, by `bench ab
    /// --arms supdb,lmdb-nosync --reps 1` at 10,000 to 300,000 keys): the
    /// reads at 300,000 keys 1.17x and 1.21x, the comparator's 1.30x and
    /// 0.76x.
    ///
    /// Inlined always: the merge of long keys and keyed hashes, under a
    /// hint alone, compiled it out of line in the put, the append and the
    /// delete (`cost`'s `work`, 145,000 calls of 26 instructions), a call
    /// around the table's hash that FNV-1a's inlined word never paid.
    #[inline(always)]
    pub(super) fn prefetch(&self, key: &[u8]) -> u64 {
        self.prefetch_hashed(self.hash(key))
    }

    /// `prefetch` for a key whose hash (`mem_hash`) the caller has.
    #[inline(always)]
    pub(super) fn prefetch_hashed(&self, hash: u64) -> u64 {
        if let Some((idx, i)) = self.hint_slot(hash) {
            prefetch_lines(idx.slots[i..].as_ptr() as *const u8, 64);
        }
        hash
    }

    /// The slot a probe for `hash` starts at (`slot_of`), with the index it
    /// is of: what a hint ahead of the probe asks for. It took the hash's
    /// low bits, where every probe takes its high half, and so asked for a
    /// line no probe read.
    #[inline(always)]
    pub(super) fn hint_slot(&self, hash: u64) -> Option<(&Index, usize)> {
        self.index().map(|idx| (idx, slot_of(hash, idx.mask)))
    }

    /// This table's hash of `key`, under the store's seed.
    #[inline(always)]
    pub(super) fn hash(&self, key: &[u8]) -> u64 {
        self.head.seed.table_hash(key)
    }

    /// `hash` for a key whose word the read took (`KeyWord`): that word
    /// where it was taken under this table's seed, the live table's, and
    /// the key hashed again under this one's otherwise, since each table
    /// draws its own.
    #[inline(always)]
    pub(super) fn hash_with(&self, key: &[u8], kw: KeyWord) -> u64 {
        if kw.seed == self.head.seed.words() {
            kw.h
        } else {
            self.hash(key)
        }
    }

    /// `probe` for the writer's put: the entry holding `key`, or the vacant
    /// slot its probe ended at, for `index_insert_at`.
    pub(super) fn probe_or_vacant(
        &self,
        hash: u64,
        key: &[u8],
    ) -> std::result::Result<usize, usize> {
        let idx = self.index().expect("a hashed table has an index");
        let mut i = slot_of(hash, idx.mask);
        loop {
            let s = idx.slots[i].load(AtomicOrdering::Acquire);
            if s == 0 {
                return Err(i);
            }
            if s >> 32 == hash >> 32 && s & 0xffff_ffff != SLOT_TENTATIVE {
                let id = ((s & 0xffff_ffff) - 1) as usize;
                let e = self.entry(id);
                if crate::flatindex::key_eq(self.key_of(e), key) {
                    return Ok(id);
                }
            }
            i = (i + 1) & idx.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Live);
        }
    }

    pub(super) fn probe(&self, hash: u64, key: &[u8]) -> Option<usize> {
        self.probe_entry(hash, key).map(|(id, _)| id)
    }

    /// `probe` with the entry its key compare decoded, which is what a
    /// read takes next: decoded once where a read that took the number
    /// decoded it again, twenty-one instructions of a get the live table
    /// answers (`bench/examples/point_ops.rs`, `POINT_OPS_CLASSES=1`).
    pub(super) fn probe_entry(&self, hash: u64, key: &[u8]) -> Option<(usize, Entry<'_>)> {
        let idx = self.index()?;
        let mut i = slot_of(hash, idx.mask);
        loop {
            let s = idx.slots[i].load(AtomicOrdering::Acquire);
            if s == 0 {
                return None;
            }
            // The tag is the half the entry keeps, so the key decides. A
            // tentative word (`SLOT_TENTATIVE`) is a shared table's insert
            // still being laid down, which a read reads past: the put has
            // not happened yet.
            if s >> 32 == hash >> 32 && s & 0xffff_ffff != SLOT_TENTATIVE {
                let (id, e) = self.slot_entry(s & 0xffff_ffff);
                self.ask_head(e);
                if crate::flatindex::key_eq(self.key_of(e), key) {
                    return Some((id, e));
                }
            }
            i = (i + 1) & idx.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Live);
        }
    }
}

impl MemTable {
    /// Whether the table is shared (`SharedTable`) and a put found it full:
    /// the owner's cue to freeze it.
    pub(super) fn full(&self) -> bool {
        self.full.load(AtomicOrdering::Relaxed)
    }

    /// Writer: the write log's next block made (`Slab::room`), and the
    /// table's records read against their bound past it (`note_records`), and
    /// its index's doubling against its top (`note_doubling`).
    /// Out of the room's line, which a hook run there took an instruction
    /// more of at every write: the room tests the block and calls this at
    /// one write in a block's.
    #[cold]
    #[inline(never)]
    pub(super) fn log_block(&self, w: Writing<'_>) -> std::io::Result<()> {
        self.log.room(w)?;
        self.note_records();
        self.note_doubling();
        Ok(())
    }

    /// `log_block` for an ordered table, whose entries are its log: the
    /// slim slab's next block, and `note_entries` past it.
    #[cold]
    #[inline(never)]
    pub(super) fn slim_block(&self, w: Writing<'_>) -> std::io::Result<()> {
        self.slim.room(w)?;
        self.note_entries();
        Ok(())
    }

    /// Writer: at a new block of a table's entries, where they are its log
    /// (`log_range`: an ordered table), what `note_records` does at a new
    /// block of a hashed table's log.
    #[cold]
    #[inline(never)]
    pub(super) fn note_entries(&self) {
        if self.log_range {
            self.note_records();
        }
    }

    /// Writer: at a new block of the table's log, the table marked full
    /// where its records -- each write's key and value, as the table holds
    /// them, and `RECORD_OVERHEAD` -- reach `recs_bound`. Never inline:
    /// every write's push reaches it at one write in a block's.
    #[cold]
    #[inline(never)]
    pub(super) fn note_records(&self) {
        let recs = self.key_bytes() + self.value_bytes() + RECORD_OVERHEAD * self.log_len();
        if recs >= self.recs_bound.load(AtomicOrdering::Relaxed) {
            self.full.store(true, AtomicOrdering::Relaxed);
        }
    }

    /// The bytes of a segment's records the table's entries take at the
    /// most, a run up to `inline_max` bytes inline: by its writes, as
    /// `note_records` counts them, and by its keys where a shared table
    /// counts no writes.
    pub(super) fn records_most(&self, inline_max: usize) -> usize {
        let past = if self.shared.is_some() {
            self.len().saturating_mul(record_past_key(inline_max))
        } else {
            RECORD_OVERHEAD * self.log_len()
        };
        past.saturating_add(self.key_bytes() + self.value_bytes())
    }

    /// Shared: `w` to `key` from the writer whose strides `l` holds, beside
    /// every other writer; false, and nothing written, where the table is
    /// full and is the owner's to freeze. See `SharedTable`. `rd` is the
    /// store's reader table, whose epoch says when a replaced chain's bytes
    /// may be written again; without it nothing is reused.
    pub(super) fn write_shared(
        &self,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        hash: u64,
        key: &[u8],
        w: SharedWrite<'_>,
    ) -> std::io::Result<bool> {
        let st = self.shared.as_deref().expect("a shared table's");
        if l.uid != st.uid {
            *l = TableLocal {
                uid: st.uid,
                rewrites: l.rewrites,
                ..TableLocal::default()
            };
        }
        assert!(
            key.len() <= usize::from(u16::MAX),
            "a key fits a record's length word"
        );
        let idx = self.index().expect("a hashed table has an index");
        let tag = hash & !0xffff_ffff;
        let mut i = slot_of(hash, idx.mask);
        loop {
            let s = idx.slots[i].load(AtomicOrdering::Acquire);
            if s == 0 {
                match self.insert_shared(st, l, rd, idx, i, hash, key, w) {
                    SharedInsert::Done => return Ok(true),
                    SharedInsert::Full => return self.full_answer(),
                    // The slot again: it holds a key now.
                    SharedInsert::Lost => continue,
                }
            }
            if s & !0xffff_ffff == tag {
                if s & 0xffff_ffff == SLOT_TENTATIVE {
                    // An insert in flight with this tag may be of this key:
                    // a second entry for it is what the word is against, so
                    // the slot is read again until the insert publishes, or
                    // the table is full, where it may never
                    // (`slot_refused`).
                    if self.full.load(AtomicOrdering::Acquire) {
                        return self.full_answer();
                    }
                    std::hint::spin_loop();
                    continue;
                }
                let (id, e) = self.slot_entry(s & 0xffff_ffff);
                self.ask_head(e);
                if crate::flatindex::key_eq(self.key_of(e), key) {
                    return self.chain_shared(st, l, rd, id, e, w);
                }
            }
            i = (i + 1) & idx.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Live);
        }
    }

    /// Shared, on condition (`Reader::put_if`, `Reader::rmw`): `w` over
    /// `key` where it holds what `expect` asks. Where the table holds the key, checked and
    /// written under the key's stripe (`chain_shared_if`). Where it does
    /// not, the slot the key would take is answered (`SharedIf::Vacant`)
    /// for the caller to read the key's values below the table and, where
    /// they are what it asks, to lay the write down at that slot
    /// (`insert_shared_if`), which a writer that takes the slot first
    /// refuses.
    pub(super) fn write_shared_if(
        &self,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        hash: u64,
        key: &[u8],
        w: SharedWrite<'_>,
        expect: Expect<'_>,
    ) -> SharedIf {
        let st = self.shared.as_deref().expect("a shared table's");
        if l.uid != st.uid {
            *l = TableLocal {
                uid: st.uid,
                rewrites: l.rewrites,
                ..TableLocal::default()
            };
        }
        let idx = self.index().expect("a hashed table has an index");
        let tag = hash & !0xffff_ffff;
        let mut i = slot_of(hash, idx.mask);
        loop {
            let s = idx.slots[i].load(AtomicOrdering::Acquire);
            if s == 0 {
                return SharedIf::Vacant(i);
            }
            if s & !0xffff_ffff == tag {
                if s & 0xffff_ffff == SLOT_TENTATIVE {
                    // An insert in flight with this tag may be of this key,
                    // or one the table had no room for.
                    if self.full.load(AtomicOrdering::Acquire) {
                        return SharedIf::Done(CondWrite::Full);
                    }
                    std::hint::spin_loop();
                    continue;
                }
                let (id, e) = self.slot_entry(s & 0xffff_ffff);
                self.ask_head(e);
                if crate::flatindex::key_eq(self.key_of(e), key) {
                    return SharedIf::Done(self.chain_shared_if(st, l, rd, id, e, w, expect));
                }
            }
            i = (i + 1) & idx.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Live);
        }
    }

    /// `write_shared_if`'s write of a key the table did not hold, at slot
    /// `i`, which the probe found vacant: `Lost` where another writer took
    /// the slot first, whose key may be this one, for the caller to probe
    /// again; the key's newest value below the table was `expect`, read in
    /// the pin this runs in, whose sources nothing writes.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_shared_if(
        &self,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        i: usize,
        hash: u64,
        key: &[u8],
        w: SharedWrite<'_>,
    ) -> SharedInsert {
        let st = self.shared.as_deref().expect("a shared table's");
        let idx = self.index().expect("a hashed table has an index");
        self.insert_shared(st, l, rd, idx, i, hash, key, w)
    }

    /// Shared: `w` at the head of entry `id`'s chain under the entry's
    /// stripe, its count kept as the one writer keeps it: one value after a
    /// put, none after a delete, one more after an append.
    ///
    /// Where the table recycles, a put or a delete lays its tombstone over
    /// nothing: a shared table's readers are isolated from no write, so
    /// nothing reads past the tombstone, and the chain it replaces is
    /// garbage the moment the head moves, for the writer to reuse once the
    /// readers that may have loaded the old head are gone (`TableLocal`).
    pub(super) fn chain_shared(
        &self,
        st: &SharedTable,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        id: usize,
        e: Entry<'_>,
        w: SharedWrite<'_>,
    ) -> std::io::Result<bool> {
        let c = self.key_cells(st, id, e);
        let v = self.lock_key(c.lock, HeldBy::Writer);
        self.chain_write_locked(st, l, rd, &c, v, w)
    }

    /// `chain_shared` on condition: under the entry's stripe, `w` laid down
    /// only where the chain is what `expect` asks -- its newest value the one
    /// at its head, or none where a tombstone heads it -- the check
    /// and the write in the one hold, so that no write of the key comes
    /// between them. Where nothing is asked, what the chain was is the
    /// caller's to read, so `w` is laid beside it and never over its bytes.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn chain_shared_if(
        &self,
        st: &SharedTable,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        id: usize,
        e: Entry<'_>,
        w: SharedWrite<'_>,
        expect: Expect<'_>,
    ) -> CondWrite {
        let c = self.key_cells(st, id, e);
        let v = self.lock_key(c.lock, HeldBy::Writer);
        let head = c.head.load().at();
        // An entry is published with its chain's head written
        // (`insert_shared`), so a chain the probe found has one; the chunk
        // at its head is the key's newest write, and under the lock no
        // write of the key is in flight.
        debug_assert!(head != NO_CHUNK, "a published entry has a chain");
        let newest = match expect {
            Expect::Newest(newest) => newest,
            Expect::Any(over) => {
                over.set(head);
                return match self.chain_lay_locked(st, l, rd, &c, (v, head), w) {
                    true => CondWrite::Applied,
                    false => CondWrite::Full,
                };
            }
        };
        let met = newest
            == (head != NO_CHUNK)
                .then(|| self.vals.chunk(head as usize))
                .and_then(|ch| (ch.len != TOMB_LEN).then(|| ch.value()));
        // The compare was made under the lock, and was as long as a write of
        // what it compared with (`give_way`).
        let compared = newest.map_or(0, <[u8]>::len);
        if !met {
            shared_unlock(c.lock, v);
            self.give_way(c.lock, compared);
            return CondWrite::Refused;
        }
        // Full for a block refused is answered by the caller
        // (`MemTable::refused_or`).
        let done = self
            .chain_write_locked(st, l, rd, &c, v, w)
            .unwrap_or(false);
        // A write as long as the compare gives the turn up itself, where it
        // is made.
        if compared > LEAN_COPY && !(done && shared_chunk_len(w) > LEAN_COPY) {
            self.give_way_asked(c.lock);
        }
        match done {
            true => CondWrite::Applied,
            false => CondWrite::Full,
        }
    }

    /// The values of the chain from `head`, newest first, into `out`, down to
    /// its newest tombstone, and whether one ended it: a chain a write of the
    /// key has been laid over (`Expect::Any`), whose bytes no write reaches
    /// again and no range of which is reused under the caller's pin
    /// (`TableLocal`), so that they are read where they lie with no lock held.
    pub(super) fn laid_over<'t>(&'t self, head: u64, out: &mut Vec<&'t [u8]>) -> bool {
        let mut at = head;
        while at != NO_CHUNK {
            let c = self.vals.chunk(at as usize);
            if c.len == TOMB_LEN {
                return true;
            }
            out.push(c.value());
            at = c.prev;
        }
        false
    }

    /// `chain_shared` past the stripe's lock, which this releases: `v` the
    /// lock's reading when it was taken.
    pub(super) fn chain_write_locked(
        &self,
        st: &SharedTable,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        c: &KeyCells<'_>,
        v: u32,
        w: SharedWrite<'_>,
    ) -> std::io::Result<bool> {
        let head = c.head.load().at();
        if let SharedWrite::Put(value) = w {
            if self.rewrite_in_place(head, value) {
                shared_release(c.lock, v);
                l.rewrites += 1;
                self.give_way(c.lock, value.len());
                return Ok(true);
            }
        }
        if self.chain_lay_locked(st, l, rd, c, (v, head), w) {
            return Ok(true);
        }
        self.full_answer()
    }

    /// `w` laid beside the chain from `head`, which it is put over, and the
    /// stripe's lock, taken at `v`, released; false, with nothing written and
    /// the lock given back, where the table is full.
    #[inline(always)]
    fn chain_lay_locked(
        &self,
        st: &SharedTable,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        c: &KeyCells<'_>,
        (v, head): (u32, u64),
        w: SharedWrite<'_>,
    ) -> bool {
        let drops = st.recycles && !matches!(w, SharedWrite::Append(_));
        let below = if drops { NO_CHUNK } else { head };
        let Some(chunk) = self.chunks_shared(st, l, rd, below, w) else {
            shared_unlock(c.lock, v);
            return false;
        };
        c.head.publish(self.head_laid(chunk, below, w));
        let count = match w {
            SharedWrite::Put(_) => 1,
            SharedWrite::Delete => 0,
            SharedWrite::Append(_) => c.count.load(AtomicOrdering::Relaxed) + 1,
        };
        c.count.store(count, AtomicOrdering::Relaxed);
        shared_release(c.lock, v);
        self.give_way(c.lock, shared_chunk_len(w));
        if let (true, Some(rd)) = (drops, rd) {
            if let Some((off, len)) = self.lone_write(head) {
                l.retire(off, len, rd, self.born);
            }
        }
        true
    }

    /// The lock of a key's record, or of its stripe, taken as `shared_lock`
    /// takes it, for a write of the key or for a read past its tries
    /// (`read_again`), which `by` says.
    #[inline(always)]
    pub(super) fn lock_key(&self, lock: &AtomicU32, by: HeldBy) -> u32 {
        match shared_try(lock, by) {
            Some(v) => v,
            None => self.wait_key(lock, by),
        }
    }

    /// `lock_key` of a lock another holds: looked at `LOCK_LOOKS` times more,
    /// and then waited for among those the table counts at that lock
    /// (`SharedTable::asked`).
    #[cold]
    #[inline(never)]
    fn wait_key(&self, lock: &AtomicU32, by: HeldBy) -> u32 {
        for _ in 0..LOCK_LOOKS {
            crate::sync::spin_loop();
            if let Some(v) = shared_try(lock, by) {
                return v;
            }
        }
        let st = self.shared.as_deref().expect("a shared table's");
        let asked = st.asked.of(lock);
        asked.fetch_add(1, AtomicOrdering::Relaxed);
        #[cfg(test)]
        shared_table::lock_asked();
        let v = shared_lock(lock, by);
        asked.fetch_sub(1, AtomicOrdering::Relaxed);
        v
    }

    /// Past a write's hold of a key's `lock`, under which it wrote `len`
    /// bytes: its turn of the processor given up once, where they are more
    /// than a lean read copies and a thread waits for that lock
    /// (`SharedTable::asked`). A writer that puts a long value over and over
    /// holds the lock for nearly all of its time, and so holds it whenever its
    /// turn ends: a thread that waits for the lock on the same processor would
    /// find it held at every turn of its own.
    #[inline(always)]
    fn give_way(&self, lock: &AtomicU32, len: usize) {
        if len > LEAN_COPY {
            self.give_way_asked(lock);
        }
    }

    /// `give_way` past a long value.
    #[inline(never)]
    fn give_way_asked(&self, lock: &AtomicU32) {
        let st = self.shared.as_deref().expect("a shared table's");
        if st.asked.of(lock).load(AtomicOrdering::Relaxed) != 0 {
            #[cfg(test)]
            shared_table::gave_way();
            give_turn();
        }
    }

    /// Shared: the words a writer changes key `id`'s chain through -- its
    /// lock, its head and its count -- in the stripe table and the entry,
    /// or in the key's record (`MemTable::records`).
    pub(super) fn key_cells<'t>(
        &'t self,
        st: &'t SharedTable,
        id: usize,
        e: Entry<'_>,
    ) -> KeyCells<'t> {
        if self.records {
            let r = e.key_off as usize - REC_HDR;
            return KeyCells {
                lock: self.rec_word32(r + REC_LOCK),
                head: self.rec_head(r),
                count: self.rec_word32(r + REC_COUNT),
            };
        }
        let f = self.fat(id);
        KeyCells {
            lock: &st.vers[id & (SHARED_STRIPES - 1)],
            head: HeadCell(&f.head),
            count: &f.kept,
        }
    }

    /// Shared: the word of a chain that `w`, laid at `chunk` over `below`, is
    /// the head of, for the key's record or its entry.
    #[inline(always)]
    fn head_laid(&self, chunk: u64, below: u64, w: SharedWrite<'_>) -> HeadWord {
        if self.records {
            HeadWord::laid(chunk, below, w)
        } else {
            HeadWord::of(chunk)
        }
    }

    /// Shared: `key`'s values read and `value` put over them in one probe
    /// and one hold of the entry's stripe, where the live chain holds a
    /// tombstone and so the whole of what the key reads: the values after
    /// the tombstone are left in `old`, for the caller's closure once the
    /// stripe is given back. `Whole(false)` where the table is full;
    /// `Spread` where the key has no entry here or a chain no tombstone
    /// ends, whose read takes older sources too, and nothing is read or
    /// written.
    pub(super) fn rmw_shared<'t>(
        &'t self,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        hash: u64,
        key: &[u8],
        value: &[u8],
        old: &mut OldValues<'t>,
    ) -> SharedRmw {
        let st = self.shared.as_deref().expect("a shared table's");
        if l.uid != st.uid {
            *l = TableLocal {
                uid: st.uid,
                rewrites: l.rewrites,
                ..TableLocal::default()
            };
        }
        let Some((id, e)) = self.probe_entry(hash, key) else {
            return SharedRmw::Spread;
        };
        let c = self.key_cells(st, id, e);
        let v = self.lock_key(c.lock, HeldBy::Writer);
        // Read again under the lock: the probe's view of the chain may be a
        // writer's older one.
        let e = if self.records {
            self.rec_entry(e.key_off as usize - REC_HDR)
        } else {
            self.entry(id)
        };
        let head = MemTable::head(e);
        // Under the key's lock no write of the key is in flight, so the
        // chain's bytes are read as they lie.
        let Some((n, true)) = self.live_small_locked(e, SEE_ALL, &mut old.live) else {
            shared_unlock(c.lock, v);
            return SharedRmw::Spread;
        };
        old.n = n;
        // A value past `LEAN_COPY` is put beside the old one, below, which
        // its closure is then given where it lies: nothing of a caller's
        // length is copied or allocated under the lock.
        let short = value.len() <= LEAN_COPY;
        if self.rewrites && short && n == 1 && self.overwrites(head, value) {
            // Copied out ahead of the bytes that go over it, under the lock
            // no writer of this key can take.
            let v0 = self.vals.chunk(head as usize).value();
            let over = old.over.insert(Replaced::new());
            // SAFETY: the value's bytes, which no writer of the key can
            // change while this one holds its lock.
            unsafe { over.keep(v0.as_ptr(), v0.len()) };
            self.rewrite_at(head, value);
            shared_release(c.lock, v);
            l.rewrites += 1;
            return SharedRmw::Whole(true);
        }
        // The old values stay where they are past the head's move, which no
        // write reaches again, and under this thread's pin no range of them
        // is reused (`TableLocal`).
        let w = SharedWrite::Put(value);
        SharedRmw::Whole(self.chain_lay_locked(st, l, rd, &c, (v, head), w))
    }

    /// A test's: an overwrite inside the record's lock waits while
    /// `Reader::hold_rewrites` holds it.
    #[cold]
    pub(super) fn hold_rewrite(&self) {
        self.rewrite_hold.fetch_or(2, AtomicOrdering::AcqRel);
        while self.rewrite_hold.load(AtomicOrdering::Acquire) & 1 != 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.rewrite_hold.fetch_and(!2, AtomicOrdering::AcqRel);
    }

    /// Shared, rewriting (`MemTable::rewrites`), under the key's lock: `value`
    /// written over the chain's value where the chain is one put's -- its
    /// value of `value`'s length over a tombstone over nothing -- and the
    /// table is not closed to it (`closed`), as a sequence lock's writer
    /// writes: the lock odd since the caller took it, a release fence, the
    /// bytes, and the caller's even store after. False, nothing written,
    /// where any of that does not hold.
    pub(super) fn rewrite_in_place(&self, head: u64, value: &[u8]) -> bool {
        if !self.overwrites(head, value) {
            return false;
        }
        self.rewrite_at(head, value);
        true
    }

    /// Whether `rewrite_in_place` may write `value` over the value at
    /// `head`: read under the key's lock, which the caller holds to the
    /// write's end.
    #[inline(always)]
    pub(super) fn overwrites(&self, head: u64, value: &[u8]) -> bool {
        // The closed flag is read after the lock is taken, sequentially
        // consistent beside the freeze's store of it and its bump: a writer
        // that reads it open pinned before the freeze's bump, so the freeze
        // waits for its write; one that pins after reads it closed.
        if !self.rewrites || head == NO_CHUNK || self.closed.load(AtomicOrdering::SeqCst) {
            return false;
        }
        let c = self.vals.chunk(head as usize);
        if c.len == TOMB_LEN || c.len as usize != value.len() || c.prev == NO_CHUNK {
            return false;
        }
        let t = self.vals.chunk(c.prev as usize);
        t.len == TOMB_LEN && t.prev == NO_CHUNK
    }

    /// `value` over the value at `head`, which `overwrites` allowed.
    #[inline(always)]
    pub(super) fn rewrite_at(&self, head: u64, value: &[u8]) {
        seq_write_begin();
        if self.rewrite_hold.load(AtomicOrdering::Acquire) & 1 != 0 {
            self.hold_rewrite();
        }
        self.vals.overwrite_racy(head as usize, value);
    }

    /// Shared records: whether the table may hold a record of a key of this
    /// hash (`Index::may_hold`).
    #[inline(always)]
    pub(super) fn may_hold(&self, hash: u64) -> bool {
        self.index().is_some_and(|i| i.may_hold(hash))
    }

    /// Shared records, the lean path: the record
    /// holding `key` in a table of records, as its offset in the value arena
    /// and the address of its first byte, from the index slot and one lookup
    /// of its block; `Ok(None)` where the table holds no record of the key.
    /// A slot an insert is still laying down under this key's tag is read
    /// past by a reader, for whom the insert has not happened, and is
    /// `Err(())` to a writer, whose layered path waits it out: a second
    /// record for the key is what the tentative word is against.
    #[inline(always)]
    pub(super) fn lean_find(
        &self,
        hash: u64,
        key: &[u8],
        writing: bool,
    ) -> std::result::Result<Option<(usize, *const u8)>, ()> {
        debug_assert!(self.records, "a table of records'");
        let Some(idx) = self.index() else {
            return Ok(None);
        };
        let tag = hash >> 32;
        let mut i = slot_of(hash, idx.mask);
        loop {
            let s = idx.slots[i].load(AtomicOrdering::Acquire);
            if s == 0 {
                return Ok(None);
            }
            if s >> 32 == tag {
                let low = s & 0xffff_ffff;
                if low == SLOT_TENTATIVE {
                    if writing {
                        return Err(());
                    }
                } else {
                    let r = ((low - 1) * 8) as usize;
                    // The header alone: the record's key may be shorter than
                    // the one asked for, and the record its block's last.
                    let (b, w) = self.vals.block(r, REC_HDR);
                    // SAFETY: inside the block, as `block` checked for the
                    // header, which is written before its slot names it.
                    let p = unsafe { b.add(w) } as *const u8;
                    self.ask_record(p, key.len());
                    // SAFETY: as above, two bytes of the header.
                    let klen = unsafe { std::ptr::read_unaligned(p.add(REC_KLEN) as *const u16) };
                    if usize::from(klen) == key.len() {
                        // SAFETY: the record's own key, of the length its
                        // header says: one reservation holds the two, so the
                        // block that holds the one holds the other, and both
                        // are written before the slot names the record.
                        let k = unsafe { std::slice::from_raw_parts(p.add(REC_HDR), key.len()) };
                        if crate::flatindex::key_eq(k, key) {
                            debug_assert!(idx.may_hold(hash), "a record its slot names is marked");
                            return Ok(Some((r, p)));
                        }
                    }
                }
            }
            i = (i + 1) & idx.mask;
            crate::flatindex::count_step(crate::flatindex::Steps::Live);
        }
    }

    /// Shared records, lean: the lines of the record at `p` past its first,
    /// where a put of a value of `LEAN_AHEAD` bytes or fewer lies, asked for
    /// as the key compare loads the first: a
    /// record names its value through its head, so the core can ask for the
    /// value's lines only once the first line has come, where FASTER's
    /// record has its value at a fixed offset and both are asked at once.
    #[inline(always)]
    pub(super) fn ask_record(&self, p: *const u8, klen: usize) {
        if !self.shared.as_deref().is_some_and(|st| st.head_ahead) {
            return;
        }
        let end = REC_HDR + klen + 2 * CHUNK_HDR + LEAN_AHEAD;
        let mut off = 64 - (p as usize & 63);
        while off < end {
            // SAFETY: a hint, which faults on no address. The line may lie past
            // the block's end, where `add` may not step.
            #[cfg(target_arch = "x86_64")]
            unsafe {
                std::arch::x86_64::_mm_prefetch(
                    p.wrapping_add(off) as *const i8,
                    std::arch::x86_64::_MM_HINT_T0,
                );
            }
            off += 64;
        }
    }

    /// Shared records, lean: the chain at `head`, the word of the record at
    /// `p`, whose offset is `r`, where it is the whole
    /// of the key's read -- a value over a tombstone, which masks everything
    /// older, as the value's address and length and whether the tombstone
    /// lies over nothing, as one put's does (`rewrite_in_place` overwrites
    /// only that shape); `Deleted` for a tombstone, none; `Alone` for one
    /// append's, which masks nothing; `Other` for any
    /// other chain, which the layered path reads. From the word alone where it
    /// says the chain is one put's (`HeadWord::one`). Chunk headers are written
    /// before the head that names them and never after, and the bytes a
    /// pinned reader may hold are not reused under it (`TableLocal`), so the
    /// headers read here are whole whatever a writer of the key is doing;
    /// only a value's bytes are ever written in place, under the record's
    /// lock.
    #[inline(always)]
    pub(super) fn lean_chain(&self, r: usize, p: *const u8, head: HeadWord) -> LeanChain {
        let at = head.at();
        if let Some(len) = head.one() {
            // The record's own first write, or one laid since in the block the
            // record is in: no lookup of the block.
            let v = if (at as usize ^ r) >> self.vals.shift == 0 {
                let off = (at as isize - r as isize) + CHUNK_HDR as isize;
                // SAFETY: the value's chunk is in the record's block, by the
                // two offsets, and its header and `len` bytes lie in it whole,
                // as one reservation, which no block's end cuts: written
                // before the word that names them.
                unsafe { p.offset(off) }
            } else {
                let (b, w) = self.vals.block(at as usize, CHUNK_HDR + len);
                // SAFETY: inside the block, as `block` checked.
                unsafe { b.add(w + CHUNK_HDR) }
            };
            return LeanChain::One(v, len, true);
        }
        if at == NO_CHUNK {
            return LeanChain::Other;
        }
        let c = self.vals.chunk(at as usize);
        if c.len == TOMB_LEN {
            return LeanChain::Deleted;
        }
        let len = c.len as usize;
        assert!(len <= c.room, "memtable arena: a read past its block");
        if c.prev == NO_CHUNK {
            return LeanChain::Alone(c.value, len);
        }
        let t = self.vals.chunk(c.prev as usize);
        if t.len != TOMB_LEN {
            return LeanChain::Other;
        }
        LeanChain::One(c.value, len, t.prev == NO_CHUNK)
    }

    /// Shared records, lean: the lock and the head of the record at `p`,
    /// at offset `r` of the value arena, an address and an offset
    /// `lean_find` gave.
    #[inline(always)]
    pub(super) fn lean_words(&self, r: usize, p: *const u8) -> (&AtomicU32, HeadCell<'_>) {
        // On the offset, which `lean_find` made a multiple of eight, so the
        // compiler drops it; the address is the block's, aligned at least
        // as much (`REC_HDR`'s assertion).
        assert!(r.is_multiple_of(8), "a record is eight-aligned");
        // SAFETY: a record's header, aligned as asserted, in a block that
        // lives as long as the table.
        unsafe {
            (
                AtomicU32::from_ptr(p.add(REC_LOCK) as *mut u32),
                HeadCell(AtomicU64::from_ptr(p.add(REC_HEAD) as *mut u64)),
            )
        }
    }

    /// Shared records, lean: `key`'s read from this table where it ends
    /// there: its one value given to `f` where its chain is one put's, or
    /// none where it is one delete's, either masking every older source. A
    /// table that rewrites in place has the value copied onto this frame
    /// between two equal, even readings of the record's lock, as a sequence
    /// lock's reader reads it (`copy_chain`), and copied again, a few times at
    /// the most, where another held the lock or a write of the key came between
    /// them (`lean_read_again`); one that does not, a frozen
    /// table's way, gives it where it lies. `Above` where the chain is one
    /// append's, its value left in `buf` for the caller to give once it has
    /// given the older sources'. `Absent` where the table holds
    /// no record of the key; `General` for any other chain, and a value
    /// longer than the frame's copy, which the layered read takes.
    #[inline(always)]
    pub(super) fn lean_read<F: FnMut(&[u8])>(
        &self,
        hash: u64,
        key: &[u8],
        buf: &mut LeanFrame,
        f: &mut F,
    ) -> LeanRead {
        let (r, p) = match self.lean_find(hash, key, false) {
            Ok(Some(rp)) => rp,
            Ok(None) => return LeanRead::Absent,
            Err(()) => return LeanRead::General,
        };
        let (lock, head) = self.lean_words(r, p);
        let chain = || self.lean_chain(r, p, head.load());
        if !self.rewrites_now() {
            match chain() {
                LeanChain::One(v, len, _) => {
                    // SAFETY: a value's bytes, which nothing writes again in
                    // a table that does not rewrite.
                    f(unsafe { std::slice::from_raw_parts(v, len) });
                    return LeanRead::Done(1);
                }
                LeanChain::Deleted => return LeanRead::Done(0),
                // Left in the frame, by the one copy, below.
                LeanChain::Alone(..) => {}
                LeanChain::Other => return LeanRead::General,
            }
        }
        // The copy's length and whether the chain is one append's, where the
        // first stands.
        let mut kept = None;
        if let Some(v) = seq_begin::<false, _>(lock, 1) {
            let (src, len, alone) = match chain() {
                LeanChain::One(src, len, _) if len <= LEAN_COPY => (src, len, false),
                LeanChain::Alone(src, len) if len <= LEAN_COPY => (src, len, true),
                // A head is loaded once and the chunks it names never
                // change, so a tombstone at the head ends the read however
                // the lock reads.
                LeanChain::Deleted => return LeanRead::Done(0),
                _ => return LeanRead::General,
            };
            // SAFETY: the value's bytes in their block (`lean_chain` held the
            // length to the room) and the frame, which holds them; bytes a
            // writer may be writing, by atomic stores (`racy_copy_in`), kept
            // only where the lock says none was.
            unsafe { racy_copy_out(src, buf.as_mut_ptr() as *mut u8, len) };
            #[cfg(test)]
            shared_table::lean_copied();
            if seq_kept::<false, _>(lock, v) {
                kept = Some((len, alone));
            }
        }
        let (len, alone) = match kept {
            Some(read) => read,
            None => match self.lean_read_again(r, p, buf) {
                Ok(read) => read,
                Err(ends) => return ends,
            },
        };
        if alone {
            return LeanRead::Above(len);
        }
        // SAFETY: the first `len` bytes of the frame, copied above.
        f(unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, len) });
        LeanRead::Done(1)
    }

    /// `lean_read` of the record at `p`, whose offset is `r`, past a first
    /// look that met another's hold of its lock or a write of the key: copied
    /// as `read_again` says, the value's length and whether its chain is one
    /// append's, or the read's end where the chain is none the frame holds.
    #[cold]
    #[inline(never)]
    fn lean_read_again(
        &self,
        r: usize,
        p: *const u8,
        buf: &mut LeanFrame,
    ) -> std::result::Result<(usize, bool), LeanRead> {
        let (lock, head) = self.lean_words(r, p);
        let to = buf.as_mut_ptr() as *mut u8;
        let take = || self.lock_key(lock, HeldBy::Reader);
        read_again(lock, READ_TRIES - 1, take, || {
            let (src, len, alone, over) = match self.lean_chain(r, p, head.load()) {
                LeanChain::One(src, len, over) if len <= LEAN_COPY => (src, len, false, over),
                LeanChain::Alone(src, len) if len <= LEAN_COPY => (src, len, true, false),
                LeanChain::Deleted => return (Err(LeanRead::Done(0)), false),
                _ => return (Err(LeanRead::General), false),
            };
            // SAFETY: as in `lean_read`, whose frame this is.
            unsafe { racy_copy_out(src, to, len) };
            (Ok((len, alone)), over)
        })
    }

    /// Shared records, lean: `value` written over `key`'s value where the
    /// table rewrites and the key's chain is one put's of `value`'s length,
    /// under the record's lock, the value it replaces kept in `old` first:
    /// the in-place put (`rewrite_in_place`) and read-modify-write
    /// (`rmw_shared`) of the layered path, through the record's address.
    /// `Absent`, nothing read or written, where the table has no record of
    /// the key, and `Other` for any other key, shape or table, and for a
    /// value to keep past `LEAN_COPY`, whose write the layered path makes.
    #[inline(always)]
    pub(super) fn lean_overwrite(
        &self,
        l: &mut TableLocal,
        hash: u64,
        key: &[u8],
        value: &[u8],
        old: Option<&mut Replaced>,
    ) -> LeanWrite {
        if !self.rewrites {
            return LeanWrite::Other;
        }
        let (r, p) = match self.lean_find(hash, key, true) {
            Ok(Some(rp)) => rp,
            Ok(None) => return LeanWrite::Absent,
            Err(()) => return LeanWrite::Other,
        };
        let (lock, head) = self.lean_words(r, p);
        let v = self.lock_key(lock, HeldBy::Writer);
        // Read after the lock is taken, as `rewrite_in_place` reads it.
        if self.closed.load(AtomicOrdering::SeqCst) {
            shared_unlock(lock, v);
            return LeanWrite::Other;
        }
        let LeanChain::One(at, len, true) = self.lean_chain(r, p, head.load()) else {
            shared_unlock(lock, v);
            return LeanWrite::Other;
        };
        if len != value.len() {
            shared_unlock(lock, v);
            return LeanWrite::Other;
        }
        if let Some(old) = old {
            if len > LEAN_COPY {
                shared_unlock(lock, v);
                return LeanWrite::Other;
            }
            // SAFETY: the value's bytes, `LEAN_COPY` at most, which no
            // writer of the key can change while this one holds its lock.
            unsafe { old.keep(at, len) };
        }
        seq_write_begin();
        if self.rewrite_hold.load(AtomicOrdering::Acquire) & 1 != 0 {
            self.hold_rewrite();
        }
        // SAFETY: the value's bytes in their block (`lean_chain` held the
        // length to the room), this writer's under the record's lock;
        // readers copy them by atomic loads (`racy_copy_out`) between two
        // readings of it.
        unsafe { racy_copy_in(value.as_ptr(), at as *mut u8, len) };
        shared_release(lock, v);
        l.rewrites += 1;
        self.give_way(lock, len);
        LeanWrite::Done
    }

    /// Shared, rewriting: entry `e`'s chain, its record's current one,
    /// copied into `out` oldest first, and whether a tombstone cut it. A
    /// value a write may go over where it lies (`ChainCopy::one_put`) is copied
    /// between two equal, even readings of the record's lock, as a sequence
    /// lock's reader reads: a writer that held it, or that overwrote the value
    /// or moved the head between them, makes the copy again, a few times at the
    /// most (`copy_chain_again`). The bytes are copied by atomic loads while a
    /// writer may be writing them by atomic stores (`racy_copy_out`,
    /// `racy_copy_in`) and kept only where the lock says none was, as
    /// crossbeam's `AtomicCell` reads a value too large for an atomic. The copy
    /// of any other chain is kept whatever the lock says, which is asked first:
    /// a read that meets no write asks nothing of the chain's shape.
    pub(super) fn copy_chain(&self, e: Entry<'_>, out: &mut ChainCopy) -> bool {
        debug_assert!(self.records, "a table that rewrites keeps records");
        let r = e.key_off as usize - REC_HDR;
        let lock = self.rec_word32(r + REC_LOCK);
        let mut kept = None;
        if let Some(v) = seq_begin::<false, _>(lock, 1) {
            let tomb = self.chain_copied(r, out);
            #[cfg(test)]
            shared_table::lean_copied();
            if seq_kept::<false, _>(lock, v) || !out.one_put(tomb) {
                kept = Some(tomb);
            }
        }
        let tomb = match kept {
            Some(tomb) => tomb,
            None => self.copy_chain_again(r, out),
        };
        out.oldest_first();
        tomb
    }

    /// `copy_chain` of the record at `r` past a first look that met another's
    /// hold of its lock or a write of the key, copied as `read_again` says:
    /// newest first.
    #[cold]
    #[inline(never)]
    fn copy_chain_again(&self, r: usize, out: &mut ChainCopy) -> bool {
        let lock = self.rec_word32(r + REC_LOCK);
        let take = || self.lock_key(lock, HeldBy::Reader);
        read_again(lock, READ_TRIES - 1, take, || {
            let tomb = self.chain_copied(r, out);
            (tomb, out.one_put(tomb))
        })
    }

    /// One copy of the chain of the record at `r` into `out`, newest first,
    /// from one load of its head, and whether a tombstone cut it.
    #[inline(always)]
    fn chain_copied(&self, r: usize, out: &mut ChainCopy) -> bool {
        out.bytes.clear();
        out.ends.clear();
        let mut at = self.rec_head(r).load().at();
        while at != NO_CHUNK {
            let c = self.vals.chunk(at as usize);
            if c.len == TOMB_LEN {
                return true;
            }
            c.copy_racy_into(&mut out.bytes);
            out.ends.push(out.bytes.len());
            at = c.prev;
        }
        false
    }

    /// Entry `e`'s chain as it stands, for whatever a read asks of it after
    /// (`Look`).
    #[inline]
    pub(super) fn look<'t>(&self, e: Entry<'t>) -> Look<'t> {
        Look {
            e,
            copy: if self.rewrites_now() {
                Some(self.look_copied(e))
            } else {
                None
            },
        }
    }

    /// `look` in a table that rewrites in place.
    #[cold]
    #[inline(never)]
    pub(super) fn look_copied(&self, e: Entry<'_>) -> Box<(ChainCopy, bool)> {
        let mut copy = ChainCopy::default();
        let tomb = self.copy_chain(e, &mut copy);
        Box::new((copy, tomb))
    }

    /// Whether a tombstone sits in the chain `l` looked at, below `wm`.
    #[inline]
    pub(super) fn look_tomb(&self, l: &Look<'_>, wm: u64) -> bool {
        match &l.copy {
            Some(c) => c.1,
            None => self.has_tomb(l.e, wm),
        }
    }

    /// The live values of the chain `l` looked at, oldest first, to `f`,
    /// from its newest tombstone on, as `live_offs_into` and `value_at` read
    /// them, or from the copy the look made.
    pub(super) fn look_values(
        &self,
        l: &Look<'_>,
        wm: u64,
        scratch: &mut Vec<usize>,
        mut f: impl FnMut(&[u8]),
    ) {
        if let Some(c) = &l.copy {
            for v in c.0.values() {
                f(v);
            }
            return;
        }
        self.live_offs_into(l.e, scratch, wm);
        for &off in scratch.iter() {
            f(self.value_at(off));
        }
    }

    /// Shared: the bytes of a chain that is one put's -- a tombstone over
    /// nothing and a value just after it -- or one delete's, a tombstone
    /// over nothing, as an offset and a length within one block of the
    /// arena; `None` for any other chain, which is left where it lies
    /// until the table is sealed. A value laid by an append just after a
    /// lone tombstone reads as a put's, and the two are garbage together
    /// all the same; the block test keeps a range that two reservations
    /// made across a block's end from being handed out as one.
    ///
    /// A record's own first chunks are handed out like any others once the
    /// head has moved off them: the range is the pair's bytes and starts
    /// past the record's header and key. A guard that kept them back was
    /// an equivalent mutant, no test able to tell it apart.
    pub(super) fn lone_write(&self, head: u64) -> Option<(usize, usize)> {
        if head == NO_CHUNK {
            return None;
        }
        let c = self.vals.chunk(head as usize);
        let (off, len) = if c.len == TOMB_LEN {
            if c.prev != NO_CHUNK {
                return None;
            }
            (head as usize, CHUNK_HDR)
        } else {
            let tomb = (head as usize).checked_sub(CHUNK_HDR)?;
            if c.prev != tomb as u64 {
                return None;
            }
            let t = self.vals.chunk(tomb);
            if t.len != TOMB_LEN || t.prev != NO_CHUNK {
                return None;
            }
            (tomb, 2 * CHUNK_HDR + c.len as usize)
        };
        (off >> self.vals.shift == (off + len - 1) >> self.vals.shift).then_some((off, len))
    }

    /// Shared: the chunks `w` lays over `prev` in one reservation of the
    /// writer's stride -- a put's tombstone and its value over it, an
    /// append's value, a delete's tombstone -- and the one a head names;
    /// `None` where the arena is at its cap, the table marked full.
    pub(super) fn chunks_shared(
        &self,
        st: &SharedTable,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        prev: u64,
        w: SharedWrite<'_>,
    ) -> Option<u64> {
        let len = shared_chunk_len(w);
        let reused = match rd {
            Some(_) if st.recycles => l.reuse(len),
            _ => None,
        };
        let Some(off) = reused.or_else(|| {
            self.vals
                .reserve_shared(&mut l.vals, len, st.cap_bytes, |e| st.refuse(e))
        }) else {
            self.full.store(true, AtomicOrdering::Release);
            return None;
        };
        Some(self.fill_chunks(off, prev, w))
    }

    /// Shared: the bytes of a write laid at `off` over `prev`, which the
    /// caller reserved: `shared_chunk_len` of them. The head they make.
    #[inline(always)]
    pub(super) fn fill_chunks(&self, off: usize, prev: u64, w: SharedWrite<'_>) -> u64 {
        let len = shared_chunk_len(w);
        self.vals.fill(off, len, |b| {
            b[..8].copy_from_slice(&prev.to_le_bytes());
            match w {
                SharedWrite::Put(v) => {
                    b[8..CHUNK_HDR].copy_from_slice(&TOMB_LEN.to_le_bytes());
                    b[CHUNK_HDR..CHUNK_HDR + 8].copy_from_slice(&(off as u64).to_le_bytes());
                    b[CHUNK_HDR + 8..2 * CHUNK_HDR]
                        .copy_from_slice(&(v.len() as u32).to_le_bytes());
                    b[2 * CHUNK_HDR..].copy_from_slice(v);
                }
                SharedWrite::Append(v) => {
                    b[8..CHUNK_HDR].copy_from_slice(&(v.len() as u32).to_le_bytes());
                    b[CHUNK_HDR..].copy_from_slice(v);
                }
                SharedWrite::Delete => {
                    b[8..CHUNK_HDR].copy_from_slice(&TOMB_LEN.to_le_bytes());
                }
            }
        });
        // The count says only that there is a tombstone, past the one a
        // shared table begins with (`tombs`), and a word every put stores to
        // is a line every writer's core takes.
        match w {
            SharedWrite::Append(_) => {}
            SharedWrite::Put(_) => {
                if self.tombs.load(AtomicOrdering::Relaxed) < 2 {
                    self.tombs.fetch_add(1, AtomicOrdering::Relaxed);
                }
            }
            SharedWrite::Delete => self.note_shared_delete(),
        }
        match w {
            SharedWrite::Put(_) => (off + CHUNK_HDR) as u64,
            SharedWrite::Append(_) | SharedWrite::Delete => off as u64,
        }
    }

    /// Shared: a delete, by the one the count goes to (`deleted`).
    fn note_shared_delete(&self) {
        if self.tombs.load(AtomicOrdering::Relaxed) < DELETED {
            self.tombs.fetch_add(DELETED, AtomicOrdering::Relaxed);
        }
    }

    /// Shared: a new entry for `key` at the vacant slot `i`, the slot
    /// claimed with a tentative word before anything is laid down.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_shared(
        &self,
        st: &SharedTable,
        l: &mut TableLocal,
        rd: Option<&Readers>,
        idx: &Index,
        i: usize,
        hash: u64,
        key: &[u8],
        w: SharedWrite<'_>,
    ) -> SharedInsert {
        if self.full.load(AtomicOrdering::Relaxed) {
            return SharedInsert::Full;
        }
        // Half load, as the one writer's index keeps, checked before the
        // slot is claimed: a number once claimed is always written, since
        // the slab's length waits at a number nobody writes. Writers that
        // pass together take the load a few entries past half.
        if (st.claimed.load(AtomicOrdering::Relaxed) + 1) * 2 > idx.slots.len() {
            self.full.store(true, AtomicOrdering::Relaxed);
            return SharedInsert::Full;
        }
        let tentative = (hash & !0xffff_ffff) | SLOT_TENTATIVE;
        if idx.slots[i]
            .compare_exchange(
                0,
                tentative,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            )
            .is_err()
        {
            return SharedInsert::Lost;
        }
        #[cfg(test)]
        shared_table::slot_claimed();
        if self.records {
            return self.insert_record(st, l, idx, i, hash, key, w);
        }
        let reserved = self
            .keys
            .reserve_shared(&mut l.keys, key.len(), st.cap_bytes, |e| st.refuse(e))
            .and_then(|k| self.chunks_shared(st, l, rd, NO_CHUNK, w).map(|c| (k, c)));
        let Some((key_off, chunk)) = reserved else {
            return self.slot_refused();
        };
        self.keys.write(key_off, key);
        // Before the claim, since nothing between a claim and its entry's
        // head may fail: a walk waits for the head (`len_written`).
        let key_off = u32::try_from(key_off).expect("a memtable's keys stay under four gigabytes");
        let Some(id) = st.made(self.claim_shared(st)) else {
            return self.slot_refused();
        };
        #[cfg(test)]
        shared_table::hold_after_claim();
        let p = self.entries.slot_shared(id);
        // SAFETY: entry `id` is this writer's alone, in a zeroed block, and
        // read by nobody until its head is non-zero (`advance_shared`) or the
        // slot names it, both stored after the fields with a release.
        unsafe {
            std::ptr::addr_of_mut!((*p).hash).write((hash >> 32) as u32);
            std::ptr::addr_of_mut!((*p).key_off).write(key_off);
            std::ptr::addr_of_mut!((*p).klen).write(key.len() as u16);
            (*p).kept.store(
                u32::from(!matches!(w, SharedWrite::Delete)),
                AtomicOrdering::Relaxed,
            );
            (*p).head.store(chunk + 1, AtomicOrdering::Release);
        }
        idx.slots[i].store(Index::word(hash, id), AtomicOrdering::Release);
        if !st.lazy_len {
            self.advance_shared(st);
        }
        SharedInsert::Done
    }

    /// Shared: an insert that claimed its slot and found no room, with no
    /// entry number claimed: the table is full, and the slot keeps its
    /// tentative word for the table's life. Another writer may have stepped
    /// past the word and made its key at a later slot, whose probe a slot
    /// vacant again would end short; and a writer that read the slot vacant
    /// before the claim would take it with its own key standing further on.
    /// A reader reads past the word, and a writer of its tag reads that the
    /// table is full (`MemTable::write_shared`), which is stored first.
    #[cold]
    #[inline(never)]
    pub(super) fn slot_refused(&self) -> SharedInsert {
        self.full.store(true, AtomicOrdering::Release);
        SharedInsert::Full
    }

    /// Shared records: `insert_shared` past its claim of slot `i`, the key
    /// laid as one record -- its header, the key, its first write -- in one
    /// reservation of the value arena, its entry naming the record, and the
    /// slot published naming the record, so that a probe goes from the slot
    /// to the key, its chain's head and, for a put, its value, on the lines
    /// the record starts on.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_record(
        &self,
        st: &SharedTable,
        l: &mut TableLocal,
        idx: &Index,
        i: usize,
        hash: u64,
        key: &[u8],
        w: SharedWrite<'_>,
    ) -> SharedInsert {
        let at = REC_HDR + key.len();
        let Some(r) = self.vals.reserve_shared_aligned(
            &mut l.vals,
            at + shared_chunk_len(w),
            st.cap_bytes,
            |e| st.refuse(e),
        ) else {
            return self.slot_refused();
        };
        let low = r / 8 + 1;
        if (low as u64) >= SLOT_TENTATIVE || r + REC_HDR >= u32::MAX as usize {
            // A record past where a slot and an entry can name it, in a
            // table whose cap lets its values run past four gigabytes.
            return self.slot_refused();
        }
        let count = u32::from(!matches!(w, SharedWrite::Delete));
        self.vals.fill(r, at, |b| {
            b[..REC_HDR].fill(0);
            b[REC_COUNT..REC_COUNT + 4].copy_from_slice(&count.to_le_bytes());
            b[REC_KLEN..REC_KLEN + 2].copy_from_slice(&(key.len() as u16).to_le_bytes());
            b[REC_HDR..].copy_from_slice(key);
        });
        let head = self.fill_chunks(r + at, NO_CHUNK, w);
        let Some(id) = st.made(self.claim_shared(st)) else {
            return self.slot_refused();
        };
        #[cfg(test)]
        shared_table::hold_after_claim();
        self.vals.fill(r + REC_ID, 4, |b| {
            b.copy_from_slice(&(id as u32).to_le_bytes())
        });
        self.rec_head(r).publish(HeadWord::laid(head, NO_CHUNK, w));
        // The slot before the entry's head: a walk takes the entry from its
        // head on and waits for it from the claim (`len_written`), so that
        // every key a walk hands over is one a probe begun after it finds. A
        // probe goes from the slot to the record alone -- its number, its
        // key and its chain, all written above -- and to no entry, whose
        // head it may be ahead of.
        idx.name_record(i, hash, low as u64);
        let p = self.entries.slot_shared(id);
        // SAFETY: entry `id` is this writer's alone, in a zeroed block, and
        // read by nobody until its head is non-zero (`advance_shared`),
        // stored after its fields with a release.
        unsafe {
            std::ptr::addr_of_mut!((*p).hash).write((hash >> 32) as u32);
            std::ptr::addr_of_mut!((*p).key_off).write((r + REC_HDR) as u32);
            std::ptr::addr_of_mut!((*p).klen).write(key.len() as u16);
            (*p).head.store(r as u64 + 1, AtomicOrdering::Release);
        }
        #[cfg(test)]
        shared_table::entry_headed();
        if !st.lazy_len {
            self.advance_shared(st);
        }
        SharedInsert::Done
    }

    /// Shared: the next entry number claimed, its slab block made first.
    /// A number once claimed is always written, since the slab's length
    /// waits at a number nobody writes: so the block a number falls in is
    /// made before the number is claimed, by a compare-and-swap that
    /// claims only the number the block was made for, and a block the
    /// kernel or the allocator will not give is the error with nothing
    /// claimed, as none is where the slab addresses no more.
    pub(super) fn claim_shared(&self, st: &SharedTable) -> std::io::Result<Option<usize>> {
        let mut id = st.claimed.load(AtomicOrdering::Relaxed);
        loop {
            if !self.entries.room_shared(id)? {
                return Ok(None);
            }
            match st.claimed.compare_exchange_weak(
                id,
                id + 1,
                AtomicOrdering::Relaxed,
                AtomicOrdering::Relaxed,
            ) {
                Ok(_) => return Ok(Some(id)),
                Err(now) => id = now,
            }
        }
    }

    /// Shared: a write that found the table full -- `Ok(false)`, the
    /// caller's to commit and write again -- or, where a block refused
    /// filled it, the refusal (`shared_refusal`). Out of line, where only
    /// a full table goes.
    #[cold]
    #[inline(never)]
    pub(super) fn full_answer(&self) -> std::io::Result<bool> {
        match self.shared_refusal() {
            Some(e) => Err(e),
            None => Ok(false),
        }
    }

    /// Shared: `done`, or where it is `Full` for a block refused, the
    /// refusal (`shared_refusal`).
    #[inline]
    pub(super) fn refused_or(&self, done: CondWrite) -> Result<CondWrite> {
        if matches!(done, CondWrite::Full) {
            if let Some(e) = self.shared_refusal() {
                return Err(e);
            }
        }
        Ok(done)
    }

    /// Shared: the refusal a write of the table met, where one did
    /// (`SharedTable::refused`): what a write that finds the table full
    /// answers in place of the full table's `false`.
    #[cold]
    #[inline(never)]
    pub(super) fn shared_refusal(&self) -> Option<std::io::Error> {
        let st = self.shared.as_deref()?;
        let r = st.refused.lock().unwrap_or_else(|e| e.into_inner());
        r.as_ref().map(|(k, m)| std::io::Error::new(*k, m.clone()))
    }

    /// Shared: the slab's length moved over every entry written below the
    /// first one not yet written, by whichever writer gets there.
    ///
    /// The fence is what makes "whichever writer" true. Two writers that
    /// each store their entry's head and then load the other's can each
    /// miss the other's under release and acquire alone: the one below
    /// sees nothing above its entry and stops, the one above sees the
    /// entry below unwritten and stops, and the length waits under a
    /// written entry until some later insert, which a freeze at quiet may
    /// never have. Between the stores -- the claim, the entry's block, its
    /// head -- and the loads here, a sequentially consistent fence orders
    /// any two writers' fences one before the other, and the second's
    /// loads see every store the first made before its own: so the writer
    /// whose fence is last of those that wrote carries the length to the
    /// claimed count. The freeze holds that in a checked build
    /// (`shared_whole`).
    pub(super) fn advance_shared(&self, st: &SharedTable) {
        #[cfg(test)]
        if ADVANCE_BARE.with(|b| b.get()) {
            return self.advance_shared_in::<false>(st);
        }
        self.advance_shared_in::<true>(st)
    }

    /// `advance_shared`, with its fence where `FENCED`, and without it in
    /// the bare copy its litmus runs on a thread that asks for it
    /// (`ADVANCE_BARE`) to show what the fence is for.
    #[inline(always)]
    pub(super) fn advance_shared_in<const FENCED: bool>(&self, st: &SharedTable) {
        if FENCED {
            std::sync::atomic::fence(AtomicOrdering::SeqCst);
        }
        loop {
            let n = self.entries.len.load(AtomicOrdering::Acquire);
            if n >= st.claimed.load(AtomicOrdering::Acquire) {
                return;
            }
            match self.entries.peek_shared_head(n) {
                Some(h) if h.load(AtomicOrdering::Acquire) != 0 => {
                    let _ = self.entries.len.compare_exchange(
                        n,
                        n + 1,
                        AtomicOrdering::AcqRel,
                        AtomicOrdering::Relaxed,
                    );
                }
                _ => return,
            }
        }
    }
}

impl MemTable {
    /// Shared: whether no write has come to the table, and the table is open
    /// to one (`Reader::leave_idle`, whose close a snapshot goes by). A write
    /// that returned before this call claimed its entry before it, and the
    /// claim and this load are of one word, so one found here is of a write
    /// this call began beside, or before.
    pub(super) fn unwritten(&self, st: &SharedTable) -> bool {
        st.claimed.load(AtomicOrdering::SeqCst) == 0
            && st.idle_tag.load(AtomicOrdering::Acquire) == 0
    }

    /// Shared: whether the slab's length has reached every entry claimed,
    /// which it must have once every writer is out of the table; true of a
    /// table no writer shares.
    pub(super) fn shared_whole(&self) -> bool {
        self.shared
            .as_deref()
            .is_none_or(|st| self.entries.len() == st.claimed.load(AtomicOrdering::SeqCst))
    }
}

#[cfg(test)]
thread_local! {
    /// A litmus's: this thread's `advance_shared` without its fence
    /// (`two_writers_inserting_at_once_without_the_fence_can_leave_the_length_short`).
    /// A switch and not a const: the litmus reaches `advance_shared`
    /// through a whole shared write (`MemTable::write_shared`), and a const
    /// carried there would compile a second copy of the writer's path for
    /// one test. Read only in test builds.
    pub(super) static ADVANCE_BARE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The looks at a stripe's or a record's lock another holds before whoever
/// meets it does more than look: a read makes its copy all the same
/// (`read_again`), and one that takes the lock has the table count it among
/// those who wait (`MemTable::wait_key`). Several times as long as a write of
/// a short value holds the lock.
pub(super) const LOCK_LOOKS: u32 = 64;

/// The bit a shared table's lock word has while somebody holds the lock. A
/// free word is a version of what the lock guards, a whole number of
/// `LOCK_STEP`, and a held one is the version the lock was taken at with its
/// holder's bits (`HeldBy`).
pub(super) const LOCK_HELD: u32 = 1;
/// The bit it has beside that one while the holder is a reader.
const LOCK_READER: u32 = 2;
/// From one version to the next, past both bits.
pub(super) const LOCK_STEP: u32 = 4;
const _: () = assert!(LOCK_STEP == (LOCK_HELD | LOCK_READER) + 1);

/// Who holds a shared table's lock, by the bits its word has for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum HeldBy {
    /// A write of the key, which may change what the lock guards.
    Writer = LOCK_HELD,
    /// A read past its tries (`read_again`), which changes nothing.
    Reader = LOCK_HELD | LOCK_READER,
}

/// A shared table's stripe taken from even to odd, or nothing where another
/// holds it, a writer or a reader; the even word it held, for the release:
/// `v` stored back where nothing changed (`shared_unlock`), the next version
/// past a change (`shared_release`), each a release.
#[inline(always)]
pub(super) fn shared_try<W: crate::sync::LockWord>(lock: &W, by: HeldBy) -> Option<u32> {
    let v = lock.load(AtomicOrdering::Relaxed);
    if v & LOCK_HELD == 0
        && lock
            .compare_exchange_weak(
                v,
                v + by as u32,
                AtomicOrdering::Acquire,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
    {
        return Some(v);
    }
    None
}

/// `shared_try`, waiting while another holds the stripe. Between a stripe's
/// take and its release nothing of a caller's runs and nothing is waited for
/// but the kernel's memory, so that every hold waited out here ends: a closure
/// run under a stripe could ask for that stripe, or for one whose holder asks
/// for this one.
#[inline(always)]
pub(super) fn shared_lock<W: crate::sync::LockWord>(lock: &W, by: HeldBy) -> u32 {
    loop {
        if let Some(v) = shared_try(lock, by) {
            return v;
        }
        crate::sync::spin_loop();
    }
}

/// A stripe taken at `v` given back with nothing changed.
#[inline(always)]
pub(super) fn shared_unlock<W: crate::sync::LockWord>(lock: &W, v: u32) {
    lock.store(v, AtomicOrdering::Release);
}

/// A stripe taken at `v` given back past a change: the next version, which a
/// reader that read `v` before the change reads again unequal, zero past the
/// last.
#[inline(always)]
pub(super) fn shared_release<W: crate::sync::LockWord>(lock: &W, v: u32) {
    lock.store(v.wrapping_add(LOCK_STEP), AtomicOrdering::Release);
}

/// The sequence lock's writer, holding the stripe, before its first store
/// over bytes a reader may be copying (`racy_copy_in`): a release fence, so
/// that no such store is seen by a reader that read the word even before
/// the hold took it.
#[inline(always)]
pub(super) fn seq_write_begin() {
    crate::sync::fence(AtomicOrdering::Release);
}

/// A lock's word as a sequence lock's reader goes by it: as it stands at a
/// read's first look, which every read makes, and where the read looks `AGAIN`
/// (`read_again`) with a reader's hold taken off. Nothing is written under
/// that hold, so a copy made beside it is as whole as one made beside none:
/// the hold is a read-modify-write of the last release, by which whoever reads
/// the held word has what the last writer wrote, and a writer that comes after
/// it leaves another word.
#[inline(always)]
fn seq_word<const AGAIN: bool>(word: u32) -> u32 {
    let reader = HeldBy::Reader as u32;
    if AGAIN && word & reader == reader {
        word - reader
    } else {
        word
    }
}

/// The sequence lock's reader of a shared table's stripe or record, its
/// first half: the lock read even (`seq_word`), or nothing where each of
/// `looks` looks finds it held; the reading to hand `seq_kept` once what the
/// lock guards has been read by atomic accesses alone (`racy_copy_out`, a
/// head's acquire). The writer's side: `shared_lock`, a release fence before
/// the first store of what readers copy (`seq_write_begin`), the release of
/// the next version (`shared_release`).
#[inline(always)]
pub(super) fn seq_begin<const AGAIN: bool, W: crate::sync::LockWord>(
    lock: &W,
    looks: u32,
) -> Option<u32> {
    for _ in 0..looks {
        let v = seq_word::<AGAIN>(lock.load(AtomicOrdering::Acquire));
        if v & LOCK_HELD == 0 {
            return Some(v);
        }
        stripe_waited();
        crate::sync::spin_loop();
    }
    None
}

thread_local! {
    /// A test's: the count this thread's reads add to each time they find
    /// a stripe held by another and wait (`count_stripe_waits`).
    pub(super) static STRIPE_WAITS: std::cell::RefCell<Option<std::sync::Arc<AtomicU64>>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's seam: each wait of this thread's reads at a stripe another
/// thread holds adds one to `count`, so that a test sees the read waiting
/// rather than giving it a stretch of wall to come to the wait in; `None`
/// stops the count. Asked only on the waiting path.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub fn count_stripe_waits(count: Option<std::sync::Arc<AtomicU64>>) {
    STRIPE_WAITS.with(|w| *w.borrow_mut() = count);
}

/// This thread's turn of its processor given up, for a thread that may be
/// waiting for one: whoever's write this one waits out (`Shared::write_out`),
/// or whoever waits for a key's lock this one has held
/// (`MemTable::give_way`).
pub(super) fn give_turn() {
    std::thread::yield_now();
}

/// `seq_begin`'s wait, counted where a test asked (`count_stripe_waits`).
/// Out of line: no read that does not wait pays for it.
#[cold]
#[inline(never)]
pub(super) fn stripe_waited() {
    // Gone where the wait is a read's at its thread's end.
    let _ = STRIPE_WAITS.try_with(|w| {
        if let Some(c) = w.borrow().as_ref() {
            c.fetch_add(1, AtomicOrdering::Relaxed);
        }
    });
}

/// The sequence lock's reader, its second half: whether what was read
/// since `seq_begin` answered `v` is whole -- no writer held the lock or
/// changed what it guards meanwhile -- and may be kept; a read that is not
/// is made again (`read_again`). Two halves, not one function over a
/// closure, so that the reader's loop and what it does with a kept copy
/// stay where its caller wrote them, in the instructions too
/// (`scripts/cost.sh`'s shared reads).
#[inline(always)]
pub(super) fn seq_kept<const AGAIN: bool, W: crate::sync::LockWord>(lock: &W, v: u32) -> bool {
    crate::sync::fence(AtomicOrdering::Acquire);
    seq_word::<AGAIN>(lock.load(AtomicOrdering::Relaxed)) == v
}

/// The copies a read makes of a value other threads write in place before it
/// takes the record's lock for one (`read_again`), its first among them. Few,
/// since each that is thrown away cost the read the value's length, and a
/// write of the key waits no longer for each read past them than for another
/// write.
pub(super) const READ_TRIES: u32 = 4;

/// The sequence lock's reader once it has met a hold of `lock`, or a write
/// came into its copy: `copy`, which answers what it read and whether a write
/// may go over that where it lies, made up to `tries` times, until one is
/// made between two equal, even readings of `lock`, to which another reader's
/// hold is none (`seq_word`), or is one no write goes over, whole whoever
/// holds the lock; and then once more under the lock, which `take` takes for a
/// reader (`HeldBy::Reader`) and which is given back with nothing changed. So a
/// read ends however often its key is written and however long each write holds
/// the lock; the writes it holds up under the lock wait for a copy of one put's
/// value, as they wait for each other's; and no read waits for it but one that
/// writes have brought to the lock as well.
///
/// Nothing waits in a ring for a read that holds the lock: `copy` runs nothing
/// of a caller's and takes no other, what a caller is handed it is handed past
/// the lock, and whoever waits for the lock -- a write of the key, another
/// read -- holds none (`shared_lock`). A freeze waits for the writes in
/// flight and not for this, whose hold on a table frozen meanwhile keeps
/// nobody from what it is to read.
#[inline]
pub(super) fn read_again<W: crate::sync::LockWord, T>(
    lock: &W,
    tries: u32,
    take: impl FnOnce() -> u32,
    mut copy: impl FnMut() -> (T, bool),
) -> T {
    for _ in 0..tries {
        let v = seq_begin::<true, _>(lock, LOCK_LOOKS);
        let (read, over) = copy();
        #[cfg(test)]
        shared_table::lean_copied();
        if !over || v.is_some_and(|v| seq_kept::<true, _>(lock, v)) {
            return read;
        }
    }
    let v = take();
    let (read, _) = copy();
    #[cfg(test)]
    shared_table::held_copied();
    shared_unlock(lock, v);
    read
}

/// A stream table as the keys of its run's segment (`KeySource`): the
/// entries in key order, their keys, and each record's start in the
/// stream, which the writer took as the file's record section.
pub(super) struct StreamKeys<'t>(pub(super) &'t MemTable);

impl KeySource for StreamKeys<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }

    #[inline(always)]
    fn key_at(&self, i: usize) -> &[u8] {
        self.0.key_of(self.0.entry(i))
    }

    // Always inline: with the seal's source beside it the compiler made
    // this a call in the finish's pass, 22 instructions a key more by
    // `scripts/cost.sh`.
    #[inline(always)]
    fn at(&self, i: usize) -> (&[u8], u32) {
        let (key, rec) = self.0.stream_key_rec(i);
        (
            key,
            u32::try_from(rec).expect("a record section the flat index addresses"),
        )
    }
}

/// Published bytes of a snapshot's arena read through the block the last
/// read found, so a walk over a copy laid in one block -- every seal's --
/// looks its block up once and not at every key and every run
/// (`SnapArena::slice` looks it up each time).
pub(super) struct SnapView<'a> {
    pub(super) arena: &'a SnapArena,
    pub(super) lo: std::cell::Cell<usize>,
    pub(super) hi: std::cell::Cell<usize>,
    pub(super) p: std::cell::Cell<*const u8>,
}

impl<'a> SnapView<'a> {
    pub(super) fn new(arena: &'a SnapArena) -> SnapView<'a> {
        SnapView {
            arena,
            lo: std::cell::Cell::new(0),
            hi: std::cell::Cell::new(0),
            p: std::cell::Cell::new(std::ptr::null()),
        }
    }

    /// The `len` published bytes at `off`; none touch no block.
    #[inline]
    pub(super) fn bytes(&self, off: u32, len: u32) -> &'a [u8] {
        if len == 0 {
            return &[];
        }
        let (off, len) = (off as usize, len as usize);
        if off < self.lo.get() || off + len > self.hi.get() {
            self.find(off, len);
        }
        // SAFETY: inside a block of the arena, which lives as long as the
        // arena and is never moved, bytes written before the entry that
        // names them was published, as `SnapArena::slice` reads them.
        unsafe { std::slice::from_raw_parts(self.p.get().add(off - self.lo.get()), len) }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn find(&self, off: usize, len: usize) {
        let (lo, cap, p) = self.arena.block_at(off);
        assert!(
            off + len <= lo + cap,
            "snapshot arena: a read past its block"
        );
        self.lo.set(lo);
        self.hi.set(lo + cap);
        self.p.set(p);
    }

    pub(super) fn key_of(&self, e: &SnapKey) -> &'a [u8] {
        self.bytes(e.off, e.len)
    }

    /// `SnapArena::run`.
    #[inline]
    pub(super) fn run(&self, off: u32) -> (u32, &'a [u8]) {
        let head = self.bytes(off, 8);
        let n = u32::from_le_bytes(head[..4].try_into().expect("four bytes"));
        let bytes = u32::from_le_bytes(head[4..].try_into().expect("four bytes"));
        (n, self.bytes(off + 8, bytes))
    }
}

/// A seal's piece as the keys of its segment (`KeySource`), where the seal
/// laid its records a batch at a time from the table's copy
/// (`Options::seal_lays_runs`): the copy's entries of the piece in key
/// order, their keys read where the copy keeps them, and each record's
/// start in the record section as the seal laid it.
pub(super) struct SealKeys<'s> {
    pub(super) view: SnapView<'s>,
    pub(super) ents: &'s [SnapKey],
    pub(super) offs: &'s [u32],
}

impl KeySource for SealKeys<'_> {
    fn len(&self) -> usize {
        self.ents.len()
    }

    fn key_at(&self, i: usize) -> &[u8] {
        self.view.key_of(&self.ents[i])
    }

    fn at(&self, i: usize) -> (&[u8], u32) {
        (self.view.key_of(&self.ents[i]), self.offs[i])
    }
}

impl Drop for MemTable {
    fn drop(&mut self) {
        let p = self.head.index.load(AtomicOrdering::Relaxed);
        if !p.is_null() {
            // SAFETY: published by this table, owned by it.
            drop(unsafe { Box::from_raw(p) });
        }
        let r = self.run.load(AtomicOrdering::Relaxed);
        if !r.is_null() {
            // SAFETY: as the index: published by this table, owned by it.
            drop(unsafe { Box::from_raw(r) });
        }
        // The retired indexes and runs drop with their cells.
    }
}
