//! The one state a reader takes, the structures the writer and the segment work
//! share, and the lists that free what a state replaced.
//!
//! A thing is kept while somebody can still reach it, in three steps, each of
//! which takes the epoch on by one or reads it, sequentially consistent
//! (`loom_models` explores them):
//!
//! 1. *Published.* The epoch is taken before the publish (`Readers::birth`):
//!    whoever finds the thing reads the epoch after that at no less. So a
//!    snapshot, which reads the epoch once its state is loaded, ends no
//!    sooner than anything it can reach was born
//!    (`a_snapshots_end_is_gone_before_the_next_ones_pin`).
//! 2. *Retired.* The epoch is taken once the thing is replaced
//!    (`retire_in`): a pin at that epoch or later finds what replaced it. So
//!    a sweep frees what no pin from before it reaches, by the pin's epoch
//!    and, where it has one, its end
//!    (`a_pin_holds_what_it_read_past_a_publish`).
//! 3. *Swept.* By whoever retires it, by an engine thread's operation and a
//!    snapshot's release at their end
//!    (`a_snapshots_release_beside_a_quiet_sweep_leaves_nothing_behind`),
//!    and by the thread that goes quiet last, which waits out the reads that
//!    sweep nothing (`sweep_quiet_lists`,
//!    `a_handles_read_ending_beside_a_quiet_sweep_leaves_nothing_behind`).
//!
//! What a word names that is replaced in place in a state that stands has no
//! epoch a snapshot could compare (`REACHED_OPEN`, `IN_PLACE`): a snapshot's
//! handle looks at it under a second pin, as any read
//! (`a_snapshots_looks_at_what_is_replaced_in_place_hold_what_they_load`),
//! and moved inside an operation it loads its next state with no end
//! (`a_snapshot_taken_inside_an_operation_holds_its_own_state_alone`). A long
//! scan, which walks the published forms, ends as a snapshot does and holds
//! the forms beside (`Reader::scan_ends`).

use super::*;

/// Whether a raw walk asks for its records ahead of it, for a store whose
/// partitions hold `data_bytes` of keys and values (`Shared::raw_ahead`):
/// where they pass the last-level cache the platform reports. Within it the
/// records a walk reads are the cache's, and asked for they cost the
/// threaded scans at three hundred thousand keys a tenth.
pub(super) fn raw_ahead_on(data_bytes: u64) -> bool {
    data_bytes > llc_bytes()
}

/// The last-level cache's bytes as the platform reports them, read once:
/// the line `raw_ahead_on` draws, past which a raw
/// walk's records come from memory rather than the cache. The size of the
/// highest-level data or unified cache under
/// `/sys/devices/system/cpu/cpu0/cache`, and 32 MiB where nothing says.
// The door (tests/data/door.txt): a /sys read of the machine (G3: Memory).
#[allow(clippy::disallowed_methods)]
pub(super) fn llc_bytes() -> u64 {
    static LLC: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LLC.get_or_init(|| {
        let mut best: Option<(u32, u64)> = None;
        for i in 0..16 {
            let dir = format!("/sys/devices/system/cpu/cpu0/cache/index{i}");
            let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).ok();
            let Some(level) = read("level").and_then(|s| s.trim().parse::<u32>().ok()) else {
                break;
            };
            if read("type").is_some_and(|t| t.trim() == "Instruction") {
                continue;
            }
            let Some(bytes) = read("size").and_then(|s| cache_size_bytes(s.trim())) else {
                continue;
            };
            if best.is_none_or(|(l, _)| level > l) {
                best = Some((level, bytes));
            }
        }
        best.map_or(32 << 20, |(_, b)| b)
    })
}

/// A cache size as sysfs writes it -- `48K`, `2048K`, `32M` -- in bytes.
pub(super) fn cache_size_bytes(s: &str) -> Option<u64> {
    let (num, mul) = match s.as_bytes().last()? {
        b'K' => (&s[..s.len() - 1], 1u64 << 10),
        b'M' => (&s[..s.len() - 1], 1 << 20),
        b'G' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    num.parse::<u64>().ok().map(|n| n * mul)
}

#[cfg(test)]
mod raw_ahead_tests {
    use super::*;

    /// The sizes sysfs writes, and what is not one.
    #[test]
    fn a_cache_size_reads_as_sysfs_writes_it() {
        assert_eq!(cache_size_bytes("48K"), Some(48 << 10));
        assert_eq!(cache_size_bytes("2048K"), Some(2 << 20));
        assert_eq!(cache_size_bytes("266240K"), Some(272_629_760));
        assert_eq!(cache_size_bytes("32M"), Some(32 << 20));
        assert_eq!(cache_size_bytes("1G"), Some(1 << 30));
        assert_eq!(cache_size_bytes("4096"), Some(4096));
        assert_eq!(cache_size_bytes(""), None);
        assert_eq!(cache_size_bytes("K"), None);
        assert_eq!(cache_size_bytes("lots"), None);
        assert!(llc_bytes() > 0);
    }

    /// The ask is past the cache alone: a store within the cache walks
    /// without it.
    #[test]
    fn a_raw_walk_asks_ahead_only_past_the_cache() {
        assert!(!raw_ahead_on(0));
        assert!(!raw_ahead_on(llc_bytes()));
        assert!(raw_ahead_on(llc_bytes() + 1));
    }
}

/// The most of a raw walk's records `Reader::raw_scan` asks for at
/// its start: a scan of a hundred of the suite's records is thirteen
/// kilobytes, and a walk past this much has the hardware's own stream.
pub(super) const SCAN_RAW_AHEAD_CAP: usize = 16 << 10;

/// The partitions of a segment set added up. A level-0 piece counts in
/// neither: a piece sealed from updates holds keys a partition holds.
#[derive(Clone, Copy, Default)]
pub(super) struct PartTotals {
    pub(super) keys: usize,
    pub(super) blocks: usize,
}

impl PartTotals {
    pub(super) fn of(segs: &[std::sync::Arc<Seg>]) -> PartTotals {
        let parts = segs.iter().take_while(|s| s.level > 0);
        parts.fold(PartTotals::default(), |t, s| PartTotals {
            keys: t.keys + s.blob.keys(),
            blocks: t.blocks + s.blocks(),
        })
    }
}

/// What a reader reads: the store as of a publish. The writer builds a
/// new one at every seal, join, merge or freeze and swaps it in whole,
/// so a reader that loaded the old one keeps it, unchanged, until its
/// operation ends; the old one is freed past every pinned reader.
pub(super) struct State {
    /// Live segments. Partitioned (L1) first and disjoint, then L0 oldest
    /// to newest: a key's values come back in append order because a merge
    /// preserves it and everything L0 holds is newer than everything L1
    /// holds.
    pub(super) segs: Vec<std::sync::Arc<Seg>>,
    pub(super) mem: std::sync::Arc<MemTable>,
    /// The seals in flight, oldest first: each frozen memtable stays
    /// readable while a thread writes it out -- newer than every segment
    /// and than the tables before it, older than those after it and than
    /// `mem` -- and the landing retires the front (`Maint::land`), since
    /// seals land in the order they were handed. At most `FROZEN_CAP`. A
    /// table a `sync` handed without a freeze is a seal in flight too,
    /// and stays `mem` until the landing or the writer's next write
    /// replaces it.
    pub(super) frozen: Vec<std::sync::Arc<MemTable>>,
    /// Bumped at every publish: what a scan snapshot and a block table
    /// are keyed by, so either is rebuilt when the segments or the
    /// memtables change under it.
    pub(super) gen: u64,
    /// The generation of the last publish that changed what a block's form
    /// is made of, the partitions, the pieces or the tables: every publish
    /// but one of the segment work's over the segments that stood, by
    /// identity and in their places, as a return to the plain mapping is
    /// (`Maint::key_check_return`). What the builder ahead's forms are held to (`Ahead::gen`).
    pub(super) forms_gen: u64,
    /// The epoch the state was published at (`Db::swap_state`): a
    /// snapshot whose end is short of it (`Slot::upto`) holds an older
    /// state and cannot reach this one.
    pub(super) born: u64,
    /// The live tables before `mem` over the store's life: bumped by
    /// every publish that replaces the live table -- a freeze, a switch,
    /// a landing that empties a handed one -- so the writer's upkeep can
    /// tell, from the count at its last look, which tables were live in
    /// between.
    pub(super) lives: u64,
    /// The live tables those publishes replaced, oldest first, the last
    /// the one live before `mem`, from the one live at the writer's
    /// upkeep's last look (`Shared::upkeep_lives`) on: a look reads the
    /// writes it has not read from each, a landing having retired it or
    /// not. Empty where the upkeep reads none (`Db::replaced_from`). Behind
    /// a lock, since the look that has read a table drops it where the
    /// state stands (`Reader::note_over`) rather than at the next publish,
    /// which a store only read may not make for seconds: the table a
    /// landing replaced and the seal's snapshot copy it holds, a hundred
    /// megabytes each at ten million keys, stood through a pass of scans
    /// under a bound that could not spare them. A publish copies the list
    /// from where the look stood when it read that, and swaps its state in
    /// later: a look in between dropped its tables from the state being
    /// replaced, so the publish trims its own list after its swap by where
    /// the look stands then (`Db::swap_state`), and the look trims
    /// whichever state is current after it has stored where it stands.
    pub(super) replaced: std::sync::Mutex<Vec<std::sync::Arc<MemTable>>>,
    /// Mean bytes a key costs across the live segments, kept rather than
    /// recomputed because `scan` asks it on every call and a fold over the
    /// segments there measured 5% of an in-core scan. Refreshed by
    /// `sort_segs`, which every mutation of `segs` already ends with.
    pub(super) mean_key_bytes: usize,
    /// The partitions' key and value bytes (`Seg::data`), refreshed with
    /// the segment set: what the seal is sized against, so the cadence
    /// does not move when the record format changes the file's density.
    pub(super) data_bytes: u64,
    /// The partitions' keys and blocks (`PartTotals`), refreshed with the
    /// segment set: a commit, a pass and a scan ask for them, and a walk of
    /// the partitions there is a price that grows with the store.
    pub(super) part_totals: PartTotals,
    /// Whether every level-0 piece is aligned to a partition -- its fence
    /// one partition's -- and with it which order the pieces of `segs` have
    /// (`sort_segs`, which refreshes it): by range and then by age, or by
    /// age alone.
    pub(super) l0_aligned: bool,
    /// How many of `segs` are partitions, which sort first.
    pub(super) parts: usize,
    /// Each partition's run of pieces, by the partition's place: in
    /// `segs[parts..]` where every piece is aligned to one (`l0_aligned`),
    /// and in `placed` otherwise; empty where no piece stands or no
    /// partition does, and then a read consults every piece there is.
    /// Taken once where the segments are published (`State::placing`) for
    /// the point read that asks at every key (`pieces_placed`,
    /// `Reader::read_placed`).
    pub(super) piece_runs: Vec<(u32, u32)>,
    /// The pieces that meet each partition's range, oldest first, one
    /// partition's after another's, where a piece is aligned to none: such
    /// a piece is in the run of every partition it meets. Empty where every
    /// piece is aligned.
    pub(super) placed: std::sync::Arc<[std::sync::Arc<Seg>]>,
    /// The upper fence of every partition but the last, which has none,
    /// as a word and a length (`fence_word`), for the point read's search
    /// (`State::part_of`); empty where a
    /// fence is longer than a word, and then the search compares bytes.
    /// Taken once where the segments are published (`State::placing`).
    pub(super) fence_words: std::sync::Arc<[(u128, u8)]>,
    /// Whether any live segment holds a tombstone, found once here: a
    /// read asked it of every segment, forty-one pointer chases a read
    /// at thirty million keys.
    pub(super) segs_tombs: bool,
    /// Whether any live partition holds a record with no value
    /// (`Seg::bare`), which only a partition an older release promoted
    /// does: a scan takes the merge paths while one stands, which count the
    /// keys they hand over where a partition's walks count its ranks.
    pub(super) segs_bare: bool,
    /// Whether a scan may walk the partitions by their blocks: the first
    /// segment a partition, and none bare (`segs_bare`). Taken once where
    /// the segments are published, as `segs_bare` is, where a scan asked
    /// both of every call (`Reader::scan_body`), a read of the segments'
    /// first and of the flag beside the question it already made.
    pub(super) parts_scan: bool,
    /// Per partition, the id of the blob whose block boundaries it
    /// shares: its own for a partition that met none to share them with,
    /// its predecessor's for one a publish kept or rewrote over the same
    /// keys. What a cache of a partition's blocks is keyed by, so a table
    /// built over one partition is carried to the next wherever the
    /// blocks are the same ones, across however many publishes it missed
    /// and wherever the partition now stands; the segment it was built
    /// over may be gone by then, and a position says nothing.
    pub(super) layout: Vec<u64>,
    /// The canonical block forms of this state, a slot per
    /// block of every partition, null where none is installed; see
    /// `CanonicalForm`. A slot that has held one never goes back to null
    /// while its state stands: a scan reads `forms_complete` once, at its
    /// start, and takes a null slot after it for a block with no unsealed
    /// key. What is taken back leaves a mark (`Reader::publish_marker`).
    pub(super) forms: Vec<Box<[AtomicPtr<CanonicalForm>]>>,
    /// This state's sorted unsealed keys, built by whichever
    /// handle wanted them first and adopted by the rest. A handle that
    /// builds its own sorts every unsealed key: at a hundred thousand
    /// keys each updated once, 9 ms, and with the organiser running, the
    /// builder's thread and the reading thread sorted the same 63,242
    /// keys inside one pass. The pointer is an `Arc` this state owns, so
    /// a handle adopts by cloning it under its pin; a swap retires the
    /// reference the state gives up past every pin that reaches it,
    /// since a handle can be between the load and the clone. It only
    /// ever moves forward, to a snapshot over more of the memtable.
    pub(super) snap: AtomicPtr<Snapshot>,
    /// Scans over this state by handles the caller made -- not the
    /// writer's own and not the builder's. The regime the canonical
    /// forms are maintained under: the structure costs the writer at
    /// every commit and is read by whoever holds a handle, so it pays
    /// where other handles read this state and loses where the writer
    /// reads its own store. Asking whether a handle is live at the
    /// instant of a commit is the wrong question and was tried -- a
    /// workload that writes in one phase and reads through handles in
    /// another answers no at every commit, and the threaded scan mix
    /// measured 1.537x for the arm that maintains regardless. A scan is
    /// the evidence, and it is kept for the state's life, so a seal or a
    /// merge would ask again -- so a publish carries it forward. It does
    /// not need to decay: `maintain_forms` already returns where nothing
    /// has been scanned since the last commit, so a store whose readers
    /// have gone quiet stops paying without this having to forget. Kept
    /// per state and not carried, the threaded scan mix at three hundred
    /// thousand keys measured 1.49x for the arm that maintains
    /// regardless, because a seal there lands often enough that the
    /// writer commits several times before a handle reads again.
    pub(super) reader_scans: AtomicU64,
    /// The write log position every canonical form is
    /// current to, `FORMS_AT_NONE` while the table is not maintained.
    pub(super) forms_at: AtomicUsize,
    /// Whether every block an unsealed key overlays has a
    /// canonical form, so a null slot is a clean block.
    pub(super) forms_complete: std::sync::atomic::AtomicBool,
    /// Scans any handle has made over this state on the
    /// block path. The regime the canonical forms are maintained for is
    /// a store being range-read *now*: the writer maintains them at a
    /// commit only when a scan has happened since the last one, so a
    /// run of writes nobody reads between pays nothing and a mix that
    /// scans between its writes pays at each. Counted by the scan and
    /// read by the writer's commit, so the regime is the store's
    /// behaviour and not a setting. Whether a store was scanned at all
    /// was the first rule, and it kept maintenance on through eight
    /// thousand updates with no scan among them: the suite's A and F
    /// paid 30% and 43% for forms nothing read.
    pub(super) scans: AtomicU64,
    pub(super) forms_bytes: AtomicUsize,
    /// The bytes of the forms carried from this state into the one that
    /// replaced it (`State::carry_published`): they wait with that one.
    pub(super) forms_carried: AtomicUsize,
}

/// `State::forms_at` while no canonical form is kept: the position of no
/// commit, and not `usize::MAX`, which is the position a handle at
/// `Isolation::Dirty` reads at. A scan then asks whether the forms are at its
/// position with one compare, whatever its isolation.
pub(super) const FORMS_AT_NONE: usize = usize::MAX - 1;

/// What a reader takes for a published form newer than the position it
/// reads at: a wide mark, which every reader of a slot builds its own for.
pub(super) static NEWER_FORM: Cached = Cached::Wide(WideBlock {
    sorted: Vec::new(),
    seen: 0,
    covered: false,
    walks: 0,
    rent_keys: 0,
    heavy: false,
    short: false,
    counted_by: CountedBy::new(),
});

/// A block form the writer keeps current at every commit,
/// for every reader: the range-read structure written at ingest. A
/// reader at the table's position walks it as one structure and builds
/// nothing; a reader elsewhere builds its own as before. The writer
/// never patches a published form in place: it patches its own copy
/// and swaps that in, retiring the old one against the reader epoch.
pub(super) struct CanonicalForm {
    pub(super) form: std::sync::Arc<Cached>,
    pub(super) bytes: usize,
    /// The write log position the form was published current to: a reader
    /// takes it only at that position or after (`Reader::canonical`). The
    /// table's position (`State::forms_at`) is asked once, at a scan's
    /// start, and the slots are swapped in place by whoever publishes,
    /// the slots first and the position after, so a publish landing
    /// inside a scan put the next commit's forms in the hands of a reader
    /// at the commit before it: a snapshot read a write made after it.
    pub(super) at: usize,
}

impl State {
    /// The published forms carried from this state into `next`, a state
    /// over the same memtables: each partition's slots copied where `next`
    /// shares its blocks (`State::layout`), each a form of its own around
    /// the same block, so this state keeps and frees its own and nothing
    /// is moved from under a writer publishing into it meanwhile. A
    /// sparse form of a partition rewritten under the same blocks splices
    /// at ranks in the old records, so it is carried as a marker -- not
    /// clean, build it -- since with the table complete an empty slot
    /// reads as clean. `next` stays current to no commit (`forms_at`)
    /// until the writer publishes into it, and a form published here after
    /// its slot was copied is this state's alone: the writer finds so at
    /// its next look at the log (`Reader::rebase_tables`). It needs no
    /// writer's state, so whichever thread publishes may call it, pinned,
    /// since a slot it reads may be replaced and retired under it.
    pub(super) fn carry_published(
        &self,
        next: &mut State,
        by_capacity: bool,
        restamp: Option<usize>,
    ) -> u64 {
        let np_cur = self.segs.partition_point(|s| s.level > 0);
        let np = next.segs.partition_point(|s| s.level > 0);
        if self.forms.len() < np_cur
            || self.layout.len() != np_cur
            || next.forms.len() < np
            || next.layout.len() != np
        {
            return 0;
        }
        let mut bytes = 0usize;
        let mut rebases = 0u64;
        for p in 0..np {
            // A layout is one partition's, and its successors' at the same
            // lower fence (`Db::layout_of`), so the partition here that may
            // hold it is found by that fence.
            let lo = next.segs[p].lo.as_slice();
            let q = match lo.is_empty() {
                true => 0,
                false => {
                    self.segs[..np_cur].partition_point(|s| s.lo.is_empty() || s.lo.as_slice() < lo)
                }
            };
            if self.layout.get(q) != Some(&next.layout[p]) {
                debug_assert!(
                    np_cur > 64 || !self.layout.contains(&next.layout[p]),
                    "a layout moved to another lower fence"
                );
                continue;
            }
            if self.forms[q].len() != next.forms[p].len() {
                continue;
            }
            let rebased = self.segs[q].blob.id() != next.segs[p].blob.id();
            rebases += u64::from(rebased);
            for (b, slot) in self.forms[q].iter().enumerate() {
                let ptr = slot.load(AtomicOrdering::Acquire);
                if ptr.is_null() {
                    continue;
                }
                // SAFETY: the caller is pinned, and a form retired from a
                // slot is freed only past every pinned reader.
                let src = unsafe { &*ptr };
                let form = &src.form;
                // A form keeps the position it was published at where the
                // next state's log is this one's, and is current to the
                // fresh table's first position where it is not (a freeze).
                let at = restamp.unwrap_or(src.at);
                let form = if rebased && matches!(**form, Cached::Sparse(_)) {
                    std::sync::Arc::new(Cached::Wide(WideBlock {
                        sorted: Vec::new(),
                        seen: 0,
                        covered: false,
                        walks: 0,
                        rent_keys: 0,
                        heavy: false,
                        short: false,
                        counted_by: CountedBy::new(),
                    }))
                } else {
                    form.clone()
                };
                let form_bytes = if by_capacity {
                    form.cap_bytes()
                } else {
                    form.bytes()
                };
                bytes += form_bytes;
                let carried = Box::into_raw(Box::new(CanonicalForm {
                    form,
                    bytes: form_bytes,
                    at,
                }));
                next.forms[p][b].store(carried, AtomicOrdering::Relaxed);
            }
        }
        next.forms_bytes = AtomicUsize::new(bytes);
        self.forms_carried.store(bytes, AtomicOrdering::Relaxed);
        rebases
    }
}

impl State {
    /// The bytes that wait with this state as it is handed over: its forms
    /// but those the next was made with, and the files of the segments a
    /// merge has replaced that no state handed over before it held
    /// (`Seg::left`). Where another holds some of it still, the writer's
    /// cache a form or a caller a segment, it is too high, and freeing the
    /// state lets a reference go.
    fn kept_alone(&self) -> usize {
        let forms = self.forms_bytes.load(AtomicOrdering::Relaxed);
        let carried = self.forms_carried.load(AtomicOrdering::Relaxed);
        let left = |s: &&std::sync::Arc<Seg>| s.left.swap(false, AtomicOrdering::Relaxed);
        let segs = self.segs.iter().filter(left).map(|s| s.file_bytes());
        let segs = segs.sum::<u64>() as usize;
        forms.saturating_sub(carried).saturating_add(segs)
    }

    /// What of a state no pin holds takes long to free, handed over where it
    /// is past `room`, what is left of what its sweep frees itself
    /// (`FREED_HERE`), and taken off that where it is not: its forms, and
    /// the segments that go with it, whose files a merge has unlinked and
    /// whose last mapping gives their blocks back to the device. Nothing is
    /// left once a state's went over, so a segment two states of a sweep
    /// hold goes over with both and is never the sweep's to let go last. The
    /// tables go with the state: a table's blocks are the next table's.
    /// Nothing is handed over where as much waits as may (`GIVEN_MOST`) and
    /// the partitions' bytes beside it, and the state goes whole where it was
    /// found: a merge of the whole store leaves as much in one state, or a
    /// freeze of a store scanned whole, and the state after it is not a
    /// commit's to free for that.
    pub(super) fn hand_parts(&mut self, freer: &Freer, room: &mut usize) {
        #[cfg(test)]
        PARTS_READ.with(|n| n.set(n.get() + 1));
        let bytes = self.forms_bytes.load(AtomicOrdering::Relaxed);
        // Its second hold on the pieces first, or none reads as its last.
        self.placed = Default::default();
        if *room > 0 {
            let last = |s: &&std::sync::Arc<Seg>| std::sync::Arc::strong_count(s) == 1;
            let segs = self.segs.iter().filter(last).map(|s| s.file_bytes());
            let cost = bytes.saturating_add(segs.sum::<u64>() as usize);
            if cost < *room {
                *room -= cost;
                return;
            }
        }
        let waits = freer.states.given_bytes.load(AtomicOrdering::Relaxed);
        let most = GIVEN_MOST.saturating_add(self.data_bytes as usize);
        if waits >= most || !freer.ready() {
            return;
        }
        *room = 0;
        let parts = StateParts {
            alone: self.kept_alone(),
            forms: StateForms(std::mem::take(&mut self.forms)),
            #[cfg(feature = "testing")]
            bytes,
            _segs: std::mem::take(&mut self.segs),
            tables: Vec::new(),
        };
        freer.states.hand(RetireNode::alone(parts), freer);
    }
}

/// What a state hands over of itself (`State::hand_parts`): its forms, of
/// `bytes` for a test's census, and its segments. Or a handle's block cache
/// dropped whole (`Freer::take_tables`), which no other handle reaches: a
/// form another holds too outlives it by its own count.
pub(super) struct StateParts {
    /// The bytes that wait with it (`State::kept_alone`).
    pub(super) alone: usize,
    pub(super) forms: StateForms,
    #[cfg(feature = "testing")]
    pub(super) bytes: usize,
    pub(super) _segs: Vec<std::sync::Arc<Seg>>,
    pub(super) tables: Vec<BlockTable>,
}

impl Drop for State {
    fn drop(&mut self) {
        // A state is freed past every pin that reaches it
        // (`Pins::holds`), so nothing walks its forms now.
        drop(StateForms(std::mem::take(&mut self.forms)));
        let p = self.snap.load(AtomicOrdering::Relaxed);
        if !p.is_null() {
            // SAFETY: published into this state, which has owned the
            // reference since and is freed past every reader.
            drop(unsafe { std::sync::Arc::from_raw(p as *const Snapshot) });
        }
    }
}

/// A state's published forms, its slots, on their way to being freed: past
/// every pin that reaches the state.
pub(super) struct StateForms(pub(super) Vec<Box<[AtomicPtr<CanonicalForm>]>>);

impl Drop for StateForms {
    fn drop(&mut self) {
        for slot in self.0.iter().flat_map(|f| f.iter()) {
            let p = slot.load(AtomicOrdering::Relaxed);
            if !p.is_null() {
                #[cfg(test)]
                FORMS_FREED.with(|n| n.set(n.get() + 1));
                // SAFETY: installed by the writer, owned by the state since.
                drop(unsafe { Box::from_raw(p) });
            }
        }
    }
}

/// The store-level word that says which form a read takes (`zselect`):
/// `GATE_RAW`, `GATE_CENSUS` or `GATE_Z`, pinned at the raw form by
/// `ZPages::Off` and at the compact form by `ZPages::Always`, and moved by
/// the controller's tick alone under `ZPages::Auto`. On a line of its own,
/// since every dispatch to the form loads it and nothing a read does may
/// write a line another thread writes.
///
/// The word holds the gate plus one, and zero (`ZGATE_IDLE`) for the raw
/// gate while the segment work sleeps with no deadline (`Maint::fall_asleep`):
/// every read whose handle has the census to look at already compares the
/// word with the raw gate's, so the first such read after the thread went
/// to sleep takes the slow path it takes for any other gate, and wakes the
/// thread there (`Reader::wake_idle_work`), at no instruction a read pays
/// while the thread is awake. That read writes the line once a sleep.
///
/// Beside it, the stretches of the compact form serving so far, one begun
/// at each move of the gate to the form (`ZGate::stretch`).
#[repr(align(128))]
pub(super) struct ZGate(pub(super) std::sync::atomic::AtomicU8, AtomicU64);

/// `ZGate`'s words: the raw gate with the segment work asleep, the raw
/// gate, and the compact form's.
pub(super) const ZGATE_IDLE: u8 = 0;
pub(super) const ZGATE_RAW: u8 = zselect::GATE_RAW + 1;
pub(super) const ZGATE_Z: u8 = zselect::GATE_Z + 1;

/// The writes the handles that held one reader slot have asked of a shared
/// live table, refused ones and a claim (`Db::writer`) among them
/// (`Shared::write_counts`): written by the handle that holds the slot
/// alone, a plain load and store, on a line of its own, and summed under
/// the writers' list's lock where the store asks whether a handle has
/// written (`Shared::handle_writes`).
///
/// Beside the count, whether a write of the handle's is in flight, which is
/// what a freeze of the shared table waits for
/// (`Db::wait_shared_writers_out`, `write_begins`). Not the slot's pin: a
/// read holds that too, a cursor's or one whose callback runs, for as long
/// as its caller likes and on whichever thread, the writer's own among them.
///
/// And whether the slot's pin is a snapshot's, taken outside any operation
/// of its handle, for the quiet sweep, which waits out a read in flight and
/// sleeps on a snapshot (`sweep_quiet_lists`): set after the pin and cleared
/// before the unpin. Here and not in the slot, whose four lines are full.
///
/// And the reads and scans the handle made over a store with pieces and no
/// partition (`Options::adaptive_shape`, `Reader::merge_asked`).
///
/// And the count as it stood when the handle last asked for a table to write,
/// by a write refused for want of one or by its claim: while the two are one
/// the handle has yet to come back for it (`Shared::handle_waits`).
#[repr(align(128))]
pub(super) struct WriteCount {
    pub(super) count: AtomicU64,
    pub(super) refused: AtomicU64,
    pub(super) writing: crate::sync::AtomicBool,
    pub(super) snapshot: std::sync::atomic::AtomicBool,
    pub(super) unshaped: AtomicU64,
}

impl WriteCount {
    pub(super) fn new() -> WriteCount {
        WriteCount {
            count: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            writing: crate::sync::AtomicBool::new(false),
            snapshot: std::sync::atomic::AtomicBool::new(false),
            unshaped: AtomicU64::new(0),
        }
    }
}

impl ZGate {
    pub(super) fn new(zpages: ZPages) -> ZGate {
        let word = match zpages {
            ZPages::Always => ZGATE_Z,
            ZPages::Off | ZPages::Auto => ZGATE_RAW,
        };
        ZGate(std::sync::atomic::AtomicU8::new(word), AtomicU64::new(0))
    }

    /// The gate (`zselect::GATE_*`), the raw one while the segment work
    /// sleeps.
    pub(super) fn load(&self) -> u8 {
        self.word().saturating_sub(1)
    }

    /// The word itself, for the tests an operation's start makes.
    #[inline(always)]
    pub(super) fn word(&self) -> u8 {
        self.0.load(AtomicOrdering::Relaxed)
    }

    /// Whether the gate serves the compact form.
    #[inline(always)]
    pub(super) fn is_z(&self) -> bool {
        self.word() == ZGATE_Z
    }

    /// Whether the gate serves the raw form with the census off, the
    /// segment work awake or not.
    #[inline(always)]
    pub(super) fn is_raw(&self) -> bool {
        self.word() <= ZGATE_RAW
    }

    /// The gate moved, by the controller's tick alone or a test's seam. A
    /// move to the compact form begins a stretch, counted before the gate
    /// shows it.
    pub(super) fn store(&self, gate: u8) {
        if gate == zselect::GATE_Z && !self.is_z() {
            self.1.fetch_add(1, AtomicOrdering::Relaxed);
        }
        self.0.store(gate + 1, AtomicOrdering::Release);
    }

    /// The stretch of the compact form serving now, or the last there was:
    /// what a handle's count of the pages it touched is a count of
    /// (`Reader::zfootprint_track`), since a handle that did nothing while
    /// the raw form served in between has not seen its stretch end.
    pub(super) fn stretch(&self) -> u64 {
        self.1.load(AtomicOrdering::Relaxed)
    }

    /// The segment work's, as it goes to sleep with no deadline: the raw
    /// gate marked so, and false under any other gate, whose reads wake the
    /// thread by its flag alone (`Maint::fall_asleep`).
    pub(super) fn sleep(&self) -> bool {
        self.0
            .compare_exchange(
                ZGATE_RAW,
                ZGATE_IDLE,
                AtomicOrdering::SeqCst,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
    }

    /// The mark taken off, by the read that finds it or by the thread
    /// once awake: true for the one that took it.
    pub(super) fn wake(&self) -> bool {
        self.0
            .compare_exchange(
                ZGATE_IDLE,
                ZGATE_RAW,
                AtomicOrdering::SeqCst,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
    }
}

/// Whether a partition's raw pages go at its attach
/// (`Options::zpages_drop_raw`): only where the gate serves the form, at
/// the attach where the gate already does (`Always`, `Auto` in COMPACT);
/// otherwise the gate's turn to the form drops every attached partition's
/// at once -- `Auto`'s build, whose reads go to the raw form until the
/// install, and the return from a trial, whose reads refilled them.
pub(super) fn z_drop_now(opts: &Options, shared: &Shared) -> bool {
    opts.zpages_drop_raw && shared.zgate.is_z()
}

/// Whether `ZPages::Auto` cannot run under these options and behaves as
/// `Off`: the controller's tick is the segment work's thread's, the cell a
/// read follows is freed through the epoch, and what it weighs -- the
/// refaults beside the budget -- is read from Linux's files alone.
pub(super) fn z_auto_inert(opts: &Options) -> bool {
    opts.zpages == ZPages::Auto && (!opts.publish_in_background || !cfg!(target_os = "linux"))
}

/// What every handle on one store shares: the state, the reader table
/// the writer frees against, and the mappings' advice mode.
pub(super) struct Shared {
    pub(super) state: crate::sync::AtomicPtr<State>,
    /// The cache a store under a cipher reads its files through
    /// (`pager::Pager`), and nothing for any other store: what a read asks
    /// at its end, since a file that did not read answers as a key that
    /// is not there (`Reader::sound`).
    pub(super) pager: Option<pager::PagerRef>,
    /// The reader table: slots for reader handles, and the epoch the
    /// writer bumps at each publish.
    pub(super) readers: Readers,
    /// States a publish replaced, freed once no pin reaches them: none
    /// older than the epoch each was retired at with an end past the epoch
    /// it was published at (`Pins::holds`). The writer and the segment work
    /// both publish, so both push.
    pub(super) retired: RetireList<Box<State>>,
    /// Which form a read takes (`ZGate`).
    pub(super) zgate: ZGate,
    /// The store's pool of blocks its tables gave back,
    /// turned off with the gate.
    pub(super) block_pool: Option<std::sync::Arc<blocks::BlockPool>>,
    /// The store's kept mappings for its pieces' own buffers, on while
    /// its tables are out of reach of their room and emptied where a job
    /// starts with them in reach (`Shared::job_buffers`); none where the
    /// store keeps no room.
    pub(super) piece_pool: Option<std::sync::Arc<blocks::BlockPool>>,
    /// The pool beside the store's count of its tables' blocks' bytes,
    /// which every table the store makes is charged to (`blocks::Charge`).
    pub(super) table_pool: TablePool,
    /// Whether a raw walk asks for its records ahead of it
    /// (`raw_ahead_on`): the partitions' key and value bytes past the
    /// last-level cache. Set at the open and at
    /// every segment publish, beside `State::data_bytes`, and read relaxed:
    /// a hint a walk takes or leaves.
    pub(super) raw_ahead: std::sync::atomic::AtomicBool,
    /// The out-of-core asks' counts (`AskCounts`), on a line of their own.
    pub(super) asks: AskCounts,
    /// What the segment mappings are advised by, a bit each: whether the
    /// store is in a phase of reads far apart (`ADVICE_FAR`), and whether
    /// the page cache has room standing unused for the files such reads
    /// bring in (`ADVICE_FILL`, `Maint::fill_look`). The mappings are
    /// `MADV_RANDOM` in the first without the second (`advice_maps_random`),
    /// and but for those left the kernel's advice (`Seg::near`): by a long scan
    /// that walked them, or in a stretch of commits with nobody reading
    /// (`Maint::quiet_look`).
    /// One word for the whole store rather than one per segment, because
    /// the phase is a property of what the caller is doing and not of
    /// which file answers, and a read in the phase asks one word; and one
    /// word for the two bits, since what a scan leaves a segment rests on
    /// both.
    pub(super) advice: std::sync::atomic::AtomicU8,
    /// The segments long scans have left the kernel's advice, for the point
    /// read that ends the phase to put back (`Reader::scan_enters`). Not
    /// owned: one a merge retires goes when its states do.
    pub(super) near: std::sync::Mutex<Vec<std::sync::Weak<Seg>>>,
    /// Canonical forms the writer replaced, each with the
    /// epoch it was replaced at, freed once no pin older than that epoch
    /// follows a word replaced in place (`Reader::reach`).
    pub(super) retired_forms: RetireList<RetiredForm>,
    /// Snapshots a publish replaced, freed as the forms beside them are.
    /// Any handle may push here.
    pub(super) retired_snaps: RetireList<RetiredSnap>,
    /// Scan snapshots built over this store's life, which is
    /// what publishing one is meant to bring down; for a test.
    pub(super) snap_builds: AtomicU64,
    /// Snapshots kept across a publish that left their memtables, by the
    /// looks that had no tables to carry (`Reader::snapshot_stands`).
    pub(super) snap_stood: AtomicU64,
    /// A landing's same-blocks questions (`Db::same_blocks`), by how each
    /// was answered: from the ordered indexes, from the records.
    pub(super) same_blocks_asked: [AtomicU64; 2],
    /// Frozen tables sorted by a reader because nothing had sorted them
    /// yet (`Reader::frozen_snapshot`); the seal's own sorts are
    /// `SealCounts::seal_sorts`.
    pub(super) frozen_sorts: AtomicU64,
    /// A read over a store with no partition happened since the segment
    /// work last looked (`Options::adaptive_shape`): set by the read that
    /// finds it clear, which wakes the thread, cleared by the look.
    pub(super) unshaped_wake: std::sync::atomic::AtomicBool,
    /// The segment work's thread, for a read to wake.
    pub(super) maint_thread: std::sync::OnceLock<std::thread::Thread>,
    /// Whether the segment work sleeps with no deadline (`Maint::fall_asleep`):
    /// read by whoever changes what it would look at and finds no other
    /// way to wake it (`Reader::wake_idle_work`), and the counts of it.
    pub(super) idle_asleep: IdleFlag,
    pub(super) idle: IdleCounts,
    /// The segment work's thread's CPU clock, in nanoseconds, as of its
    /// last turn of its loop: what its seals' landings, merges and piece
    /// rankings have cost, read by the suite beside the upkeep thread's.
    pub(super) maint_cpu_ns: AtomicU64,
    /// For a measurement: nanoseconds the fill's dense conversions spent
    /// building the copy, and in the whole conversion -- the form taken
    /// out, the copy built, listed and published -- over the store's
    /// life; see `Db::convert_us`.
    pub(super) convert_build_ns: AtomicU64,
    pub(super) convert_total_ns: AtomicU64,
    /// The maintenance pass's steps, nanoseconds over the store's life, for
    /// a decomposition of what a scan waits for (`Stats::pass_us`): the
    /// log read and settle; the snapshot's and runs' refresh with the
    /// builds ahead installed and the settled blocks built; the
    /// complete-table fill's walk over the blocks; and the forms that
    /// fill built. Then the blocks the fill walked and the passes stamped.
    pub(super) pass_ns: [AtomicU64; 4],
    pub(super) fill_walked: AtomicU64,
    pub(super) fill_passes: AtomicU64,
    /// Fills that stopped at a block for the writer (`Reader::fill_wanted`).
    pub(super) fill_cuts: AtomicU64,
    /// The forms, or the passes of them, that could not be made
    /// (`Reader::form_not_made`).
    pub(super) forms_not_made: AtomicU64,
    /// Fills the upkeep thread left for a later pass because the writer
    /// had posted a newer commit (`Reader::fill_deferred`).
    pub(super) fill_deferred: AtomicU64,
    /// Passes due by a fill owed and by nothing else
    /// (`FormsState::fill_owed`): the passes that had filed nothing.
    pub(super) fill_owed_due: AtomicU64,
    /// Partitions the builder ahead left to the scans for the page cache
    /// holding too few of their pages.
    pub(super) ahead_cold: AtomicU64,
    /// Ordered indexes the open rebuilt from their segments
    /// (`Seg::open_ord`); see `Db::ord_rebuilt`.
    #[cfg(feature = "testing")]
    pub(super) ord_rebuilt: AtomicU64,
    /// Ordered indexes a live store rebuilt as it installed a segment it
    /// wrote, a seal's, a merge's or a promotion's; see
    /// `Db::ord_rebuilt_at_install`.
    pub(super) ord_rebuilt_at_install: AtomicU64,
    /// Under `KeyCheck::AtFirstRead`: the segments returned to the plain
    /// mapping once every piece was verified, the pieces the segment work
    /// verified ahead of the reads, the kernel asks it made for them and
    /// the bytes they asked for (`Maint::key_check_step`,
    /// `Db::key_check_counts`).
    pub(super) key_returns: [AtomicU64; 4],
    /// The first piece of a key section that failed its word, kept for the
    /// store until it is opened again (`StoreChecks`): every read's end
    /// through the checks answers it (`Reader::lazy_end`).
    pub(super) store_checks: std::sync::Arc<crate::flatindex::StoreChecks>,
    /// The bits every handle's two bytes take at its constructor's end
    /// (`Reader::paged_bits`): `ATTN_PAGED` where the store is under a
    /// cipher (`pager`), and `ATTN_LAZY` where its open left a segment on
    /// the checks of its key section (`KeyCheck::AtFirstRead`), whose
    /// reads then end through the slow end that answers a piece's
    /// failure. Set at the open; `ATTN_LAZY` goes once every segment is
    /// returned to the plain mapping (`Maint::key_check_step`), and a
    /// handle then drops it at its next slow end (`Reader::lazy_end`).
    pub(super) attn_bits: std::sync::atomic::AtomicU8,
    /// The partitions the open walked for a record with no value, the slot
    /// it took saying nothing of them (`MANIFEST_CLEAN`), and of those the
    /// ones that held one (`Seg::walk_bare`); see `Db::bare_walks`.
    #[cfg(feature = "testing")]
    pub(super) bare_walks: [AtomicU64; 2],
    /// The pieces the open found below the fence their names give and
    /// widened (`Db::widen_below_fence`); see `Db::pieces_widened`.
    #[cfg(feature = "testing")]
    pub(super) pieces_widened: usize,
    /// A test's: the store writes as a release from before `Seg::bare`
    /// did (`Db::write_as_older_release`).
    pub(super) as_older: std::sync::atomic::AtomicBool,
    /// A test's: the first conditional write of a key the live table lacks
    /// to reach its insert waits there while bit 0 stands
    /// (`Reader::hold_cond_inserts`); bit 1 says one is waiting.
    pub(super) cond_hold: std::sync::atomic::AtomicU8,
    /// What building and attaching form files did over the store's life
    /// (`Options::zpages`), counted by the thread that did it; a read's
    /// own counts are on its slot's line. See `Db::zpage_counts`.
    pub(super) z: zfile::ZEvents,
    /// Form files taken out of their cells -- out of service after a page
    /// failed a check, and retired before the partition's is built again
    /// -- each under the epoch its retirement bumped, freed past every
    /// pin that reaches the segment they were of; a reader that
    /// loaded the pointer before the take may be walking it.
    pub(super) retired_z: RetireList<RetiredZ>,
    /// Copies of partitions' heads given up where a form file came to
    /// serve the partition (`Options::heads_owned`), each under the epoch
    /// its giving up bumped, freed past every pin that reaches the segment
    /// by the look that gives them up (`Maint::z_heads_look`), on a later
    /// turn.
    pub(super) retired_heads: RetireList<std::sync::Arc<HeadsBuf>>,
    /// Copies of heads made, copies given up, and of the copies made
    /// those made for a grant of the records' place alone, the model
    /// saying the raw form does not fit.
    pub(super) heads_events: [AtomicU64; 4],
    /// The dead names given to retired form files (`zfile::zpg_dead_name`).
    pub(super) next_dead: AtomicU64,
    /// A test's holds on the builder's thread (`ZHOLD_START`,
    /// `ZHOLD_RENAME`), shared with the build's plan.
    pub(super) zbuild_hold: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// A test's holds on the sampler's thread and the rewarm's
    /// (`ZThread`).
    pub(super) zthread_hold: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// How long a thread held so stays, once a crash has ended its hold,
    /// before it leaves, in microseconds (`Reader::hold_zpage_thread`).
    pub(super) zthread_leave: AtomicU64,
    /// Whether the tests' crash has ended the store, and the count of its
    /// threads that write its files or read them through a mapping
    /// (`Life`), shared with a build's plan.
    pub(super) life: std::sync::Arc<Life>,
    /// Builds at a merge's output finish in flight
    /// (`Options::zpages_build_at_finish`), bumped before each starts.
    pub(super) z_finish_live: std::sync::atomic::AtomicUsize,
    /// The threads of the builds at a merge's finish, kept to be joined:
    /// those that ended at each spawn, and the rest at the close
    /// (`Maint::stop`), so that none runs on past it. Taken by a merge's
    /// thread at a spawn and by the close, never by a foreground thread.
    pub(super) z_finish_threads: std::sync::Mutex<Vec<crate::bytes::ThreadHandle<()>>>,
    /// Who waits for a slot for a build at a merge's finish, or for every
    /// such build to end (`z_finish_wait`): merges' threads and the
    /// segment work's, woken at each build's end.
    pub(super) z_finish_wakers: Wakers<8>,
    /// Who waits for the front seal's next phase (`Maint::join_seal`,
    /// `Maint::drain_early`): the thread holding the segment work,
    /// the writer's inline or its own. Woken where the seal's segments
    /// are in place, where they are synced and at its thread's end
    /// (`SealReadable`).
    pub(super) seal_wakers: Wakers<2>,
    /// Who waits for room in the frozen list or for its handed table's
    /// landing (`Db::land_seal`, `Db::take_fresh_mem`): the writer, woken
    /// at each publish of the segment work's and at a stop of its queue.
    pub(super) room_wakers: Wakers<2>,
    /// Who waits for a merge's end (`Maint::start_compact`'s join): the
    /// thread holding the segment work, woken at each merge's end.
    pub(super) merge_wakers: Wakers<2>,
    /// Who waits for the form file builder's job, a build or a warm, to
    /// end: the second form's settle (`MaintAsk::ZSettle`), woken at each
    /// job's end.
    pub(super) z_job_wakers: Wakers<2>,
    /// A settle's wait for what was handed over to be let go of
    /// (`Shared::let_go`), woken past the frees (`Shared::free_given`).
    pub(super) given_wakers: Wakers<1>,
    /// A test's: the builder's next build (1) or warm (2) panics as it
    /// starts (`ZJobEnd::panics`).
    #[cfg(test)]
    pub(super) panic_zjob: std::sync::atomic::AtomicU8,
    /// A test's: the next build at a merge's finish panics as it starts.
    #[cfg(test)]
    pub(super) panic_finish: std::sync::atomic::AtomicBool,
    /// A test's: the next build at a merge's finish fails to spawn.
    #[cfg(test)]
    pub(super) fail_finish_spawn: std::sync::atomic::AtomicBool,
    /// A test's: which of the store's next threads the system refuses, a
    /// bit each (`REFUSE_SEAL` and those after it), taken by
    /// the spawn it refuses (`Shared::store_thread`).
    #[cfg(test)]
    pub(super) refuse_threads: std::sync::atomic::AtomicU8,
    /// A test's: which of the store's own threads panics next, a bit each
    /// (`PANIC_PASS`, `PANIC_SETTLE`, `PANIC_AHEAD`), taken by the thread
    /// as it panics.
    #[cfg(test)]
    pub(super) panics: std::sync::atomic::AtomicU8,
    /// The store's directory refused a run's link for good: its next runs
    /// are copied with none asked (`Db::name_run`).
    pub(super) no_links: std::sync::atomic::AtomicBool,
    /// A test's: the error a promotion's links are refused with from here
    /// on, zero for none, and how many were asked for since.
    #[cfg(test)]
    pub(super) refuse_links: (std::sync::atomic::AtomicI32, std::sync::atomic::AtomicU64),
    /// A test's: raised by the close as it joins a build at a merge's
    /// finish (`Maint::stop`), so that a test sees the close at its join
    /// and not only not returned yet.
    #[cfg(test)]
    pub(super) finish_joining: std::sync::atomic::AtomicBool,
    /// The same of a build of the segment work's own (`Maint::join_forms`).
    #[cfg(test)]
    pub(super) form_joining: std::sync::atomic::AtomicBool,
    /// A test's: a build at a merge's finish that has said it ended
    /// (`ZFinishEnd`) stays there, its thread not yet gone, while this is
    /// set: what the thread still holds past its word is then read.
    #[cfg(test)]
    pub(super) finish_end_pause: std::sync::atomic::AtomicBool,
    /// A test's: a builder ahead passes this before it builds anything, also
    /// as the store goes, which `ahead_hold` holds no builder through.
    #[cfg(test)]
    pub(super) ahead_gate: std::sync::Arc<std::sync::Mutex<()>>,
    /// A test's: the merges the segment work has gone to join (`join_merge`).
    #[cfg(test)]
    pub(super) joins_begun: AtomicUsize,
    #[cfg(all(test, feature = "cipher"))]
    pub(super) grace_hold: std::sync::Arc<GraceHold>,
    /// A test's: the trim's thread passes this as it ends.
    #[cfg(test)]
    pub(super) trim_gate: std::sync::Arc<std::sync::Mutex<()>>,
    /// The outputs those builds are of, by the name each had at its finish,
    /// from its slot taken to its thread's end: an output being built at
    /// its finish is a build in flight -- not built ahead again, and in
    /// flight for the sample's count -- until its file is on disk, asked of
    /// its form file under whatever name a promotion gives the output
    /// since (`Maint::z_finishing`).
    pub(super) z_finish_names: std::sync::Mutex<Vec<String>>,
    /// The form files those builds wrote, by name, with whether each is
    /// raw-tailed: the coding a merge's plan carried when it started, which
    /// the segment work takes into its record of the files' codings
    /// (`Maint::z_ahead_coding`) at its next look, so that a file in the
    /// coding a later pick refuses is not counted as covering its partition.
    /// None for a stride file, which the record holds no entry for
    /// (`z_coded_entry`). Beside it the build's word on the stride form
    /// (`zfile::Outcome::stride_code`), which the output's segment, not live
    /// while its finish builds, is given at the attach that installs the
    /// file (`Maint::z_finish_stride`).
    pub(super) z_finish_coded: std::sync::Mutex<Vec<FinishCoded>>,
    /// The stride files a build of this process wrote, read back from the
    /// device and named and left on disk for a later attach -- a build ahead
    /// not wanted yet, a build at a merge's output finish -- by name, each
    /// with the word the build's trailer carries (`zfile::Built::left_seal`,
    /// none for a build that kept its pages and read back the cache, which
    /// an attach checks page by page): the attach that first installs one
    /// (`Maint::z_attach_on_disk`) is the build's own attach come late, and
    /// holds the file to that word as the collect and `Db::z_give` hold a
    /// file they install at once (`Options::zpages_stride_trust_built`). Taken by that attach, and
    /// held to the live partitions' names as the codings' record is
    /// (`Maint::z_take_finish_codings`), since a file whose partition a
    /// merge retired never reaches it. A later attach of the same file, on
    /// the way back from a release, checks its pages as any re-attach of a
    /// file this process installed does.
    pub(super) z_left_seals: std::sync::Mutex<std::collections::HashMap<String, u32>>,
    /// A test's: the next form file build fails as a write error would.
    pub(super) fail_zbuild: std::sync::atomic::AtomicBool,
    /// A test's: the next rank before a return to the plain mapping
    /// fails as a key's read would (`Maint::key_check_return`).
    pub(super) fail_return_rank: std::sync::atomic::AtomicBool,
    /// A test's request that a served partition be converted between the
    /// block and the stride forms, the partition's place among the served
    /// ones plus one, zero for none (`Db::zpages_convert_ask`,
    /// `Maint::z_convert_asked`).
    pub(super) z_convert_ask: AtomicU64,
    /// A test's: every partition a form file serves is noted as dropped at
    /// the segment work's next look (`Db::zpages_redrop_owe`,
    /// `Maint::z_redrop_look`).
    pub(super) z_redrop_owe: std::sync::atomic::AtomicBool,
    /// Direct runs whose mapping was grown past the file's end, for a
    /// recycled record stream; see `Db::run_remaps`.
    pub(super) run_remaps: AtomicU64,
    /// Stream blocks given up for recycling over this store's life; see
    /// `Db::stream_recycled`.
    pub(super) stream_recycled: AtomicU64,
    /// The ordered runs whose commits went to the log as well, and those
    /// commits: every one under a cipher and none of a plain store's,
    /// counted where the log is written; see `Db::direct_runs`.
    pub(super) runs: [AtomicU64; 2],
    /// The sequence of the last manifest the store published, stored by
    /// the publish once the slot or the rename is durable; see
    /// `Db::manifest_seq`.
    pub(super) manifest_seq: AtomicU64,
    /// The sequence a manifest that is on the device covers, as this
    /// process has made one so: stored by the segment work once a slot
    /// or a rename is durable, with the sequence that manifest carries,
    /// and never with the one a readable landing has only published
    /// (`Maint::note_covered`). The writer drops the frames its log
    /// holds below it (`Db::log_trim`, `SyncPolicy::Explicit`). An
    /// open begins it at what the slot it took covers, which it synced; a
    /// creation at zero.
    pub(super) log_covered: AtomicU64,
    /// Patches that found the form shared with a published copy and had
    /// to copy it before writing (`Arc::make_mut` on a shared form).
    pub(super) forms_cloned: AtomicU64,
    /// Patches the settle wrote in place and sparse forms it converted.
    pub(super) settle_placed: AtomicU64,
    pub(super) settle_converted: AtomicU64,
    /// Writes a settle read from its batch's gathered records.
    pub(super) settle_gathered: AtomicU64,
    /// Reads that took a canonical form, over this store's life. The
    /// count beside it on `State` is that state's and is zero again at
    /// every publish, so reading it at the end of a pass says what
    /// happened since the last seal and nothing about the pass: it read
    /// zero where a pass had taken forms all along, and this exists so a
    /// measurement cannot make that mistake.
    pub(super) form_takes: AtomicU64,
    /// Partitions whose forms were carried across a merge that rewrote
    /// them over the same keys.
    pub(super) forms_rebased: AtomicU64,
    /// Sparse forms kept across such a rewrite with their deltas' cuts
    /// resolved again, and the deltas resolved
    /// (`Options::rebase_recuts_sparse`).
    pub(super) forms_recut: AtomicU64,
    pub(super) deltas_recut: AtomicU64,
    /// The times the fills' room went while the commit's fill would have
    /// built the shed forms again, and nothing was shed.
    pub(super) settle_sheds_declined: AtomicU64,
    /// Scans that reached the test for walking the forms, and the ones
    /// that passed it. A mechanism that holds 1,562 forms and is taken
    /// by no read is not slow, it is off, and these say which clause
    /// turns it off.
    pub(super) canon_tried: AtomicU64,
    pub(super) canon_hit: AtomicU64,
    pub(super) rd_scans: AtomicU64,
    pub(super) rd_blocks: AtomicU64,
    /// Scans over the store through any handle, for the writer to tell
    /// how long ago the last one was; the state's own count restarts at
    /// every publish.
    pub(super) scans_life: AtomicU64,
    /// Scans over the store the block path did not serve -- no cache, or
    /// none yet with no partition to hang it on -- a handle's said once
    /// per commit as with `scans_life`, which counts only the block
    /// path's: the two together are every scan, which is what a seal
    /// asks before it builds its copy (`Options::seal_snapshot_far`).
    pub(super) scans_merged: AtomicU64,
    /// A merge's inputs by where its first pass read their keys: off the
    /// ordered index's heads, and off the records
    /// (`Db::merge_key_sources`).
    pub(super) merge_head_inputs: AtomicU64,
    pub(super) merge_record_inputs: AtomicU64,
    /// The windows a merge's second pass asked the kernel for ahead of
    /// its walk, and their bytes (`Options::merge_read_ahead_cipher`;
    /// `Db::merge_ahead`).
    pub(super) merge_ahead_asks: AtomicU64,
    pub(super) merge_ahead_bytes: AtomicU64,
    /// The syncs merge writers made behind them (`SegmentOptions::sync_ahead`).
    pub(super) merge_syncs: AtomicU64,
    /// The most bytes of blocks or records one seal's or merge's writer
    /// held in memory at once (`SegmentWriter::held_most`), and the times
    /// they went from holding the one to the other.
    pub(super) writer_held: AtomicU64,
    pub(super) writer_turns: AtomicU64,
    /// The outputs a merge ended ahead of a key whose record could take
    /// them past the key section's limit (`Emitter::cut`).
    pub(super) merge_cap_cuts: AtomicU64,
    /// A test's cut point short of the limit (`Db::set_merge_cut_bytes`),
    /// zero for none: read by each merge as it starts.
    pub(super) merge_cut_bytes: AtomicUsize,
    /// The partitions a store keeps in place of `JOIN_PARTS`, where not 0.
    #[cfg(test)]
    pub(super) join_parts: AtomicU64,
    /// A test's: armed (1), the next merge output's id is kept (2), and
    /// the output after it is named by it (`Shared::twin_id`): the files
    /// an older release's reserved ids left two outputs in, one id and one
    /// covered sequence, so one ordered index's name.
    #[cfg(test)]
    pub(super) twin_next_merge: std::sync::atomic::AtomicU8,
    /// How long a second of the segment work's clock is ([`SECOND`]).
    #[cfg(test)]
    pub(super) second: Option<std::time::Duration>,
    #[cfg(test)]
    pub(super) last_merge_first: AtomicU64,
    /// The merge outputs whose writers started a helper.
    pub(super) merge_helpers: AtomicU64,
    /// Whether the writer's last seal was near reads, a drain's counted
    /// near: the segment work's landings take the pieces' ranks and
    /// bounds only then.
    pub(super) reads_near: std::sync::atomic::AtomicBool,
    /// The store's scan count (`Maint::scan_life`) at which the writer's
    /// last seal found two stores' worth of writes since the last scan
    /// (`reads_around`), `u64::MAX` before any: scans are near from the
    /// store's first scan until such a seal, and near again at the next
    /// scan, which moves the count past it. The builds ahead at landing
    /// wait while they are near (`Options::zpages_land_scans_far`). A
    /// count and not a flag the seal sets, since a burst too small to seal
    /// sets nothing: a flag left the write-only load's reading standing
    /// through the passes after it, and the builds ahead ran on beside
    /// their scans.
    pub(super) scans_far_at: AtomicU64,
    /// Scans and point reads through any handle but the writer's, a
    /// handle's said once per commit as with `scans_life`, where the idle
    /// seals follow the reads (`Options::seal_idle`); the writer counts
    /// its own apart (`Reader::mode_note`).
    pub(super) mode_scans: AtomicU64,
    pub(super) mode_points: AtomicU64,
    /// Of the handles the caller made and still holds, the ones that have
    /// scanned: whom the forms are published
    /// for (`Reader::publishing`).
    pub(super) scan_handles: AtomicUsize,
    /// The caller's handles that keep block tables: the live ones less
    /// those claimed past the cache's budget (`Reader::tables_refused`),
    /// which make none for their lives. What is kept or made for the
    /// handles' tables -- a landing's bounds, the writer's forms -- is
    /// kept or made for these.
    pub(super) table_handles: AtomicUsize,
    /// The cap a fresh shared live table's values take
    /// (`Options::shared_writers`): the seal's threshold at the writer's last
    /// commit, which the segment work's landings make tables at too.
    pub(super) shared_cap: AtomicUsize,
    /// The reader slots of the handles that have written a shared table,
    /// which a freeze waits out (`Db::close_shared`).
    pub(super) writer_slots: std::sync::Mutex<Vec<usize>>,
    /// Each reader slot's count of the shared writes its handles asked,
    /// by the slot's index (`WriteCount`).
    pub(super) write_counts: Grown<WriteCount>,
    /// The writes of the handles that have left `writer_slots`, added
    /// under its lock as each leaves, so that what `handle_writes` sums
    /// never goes down.
    pub(super) writes_departed: AtomicU64,
    /// The writer's own reader slot, which it pins for each of its
    /// operations and a close begun by a scan
    /// waits out (`Reader::settle_idle`); `usize::MAX` until the open has
    /// claimed it.
    pub(super) writer_pin: AtomicUsize,
    /// The closes scans began over a shared live table no handle wrote, and
    /// those settled (`Reader::leave_idle`): `Stats::share_closed` and
    /// `Stats::share_settled`.
    pub(super) share_idle: [AtomicU64; 2],
    /// Whether the store shares its live table on demand
    /// (`Options::shares`), resolved at the open.
    pub(super) shares: bool,
    /// Whether the writer's own puts ask for the shared table
    /// (`Options::puts_share`), kept beside `shares`.
    pub(super) puts_share: bool,
    /// Whether the store is closing, or gone (`Db::end_writes`): a handle's
    /// write that no table is there to take asks it, and is refused where
    /// it would be answered to come again after a commit.
    pub(super) ended: std::sync::atomic::AtomicBool,
    /// Whether a seal's ordered index carries its piece's facts
    /// (`KeyCheck::AtFirstRead`), read by the seal's job from the state
    /// it already holds rather than captured beside it.
    pub(super) index_facts: bool,
    /// What a read of a store with no partition, and a scan the block cache
    /// did not serve, asks besides its count (`Reader::count_unshaped`), in
    /// one byte, so that a store that asks nothing pays one test (`cost`):
    /// `MERGE_ASKS_SHAPE` and `MERGE_ASKS_SHARE` as the options resolve them
    /// at the open (`merge_asks_of`), and in `COPY_BITS` whether the reads
    /// may ask for the segments of a flush answered ahead of their syncs from
    /// memory (`Options::drain_lands_copied`): `COPY_OPEN` from the answer,
    /// `COPY_ASKED` by the read that asks, which wakes the segment work, and
    /// `COPY_SHUT` once it has looked or they are given.
    pub(super) read_asks: std::sync::atomic::AtomicU8,
    /// The tables the writer has installed for the handles and the shared
    /// tables it has retired for its own (`Db::share`, `Db::unshare`), and
    /// the seals that chose the one writer's table for the next
    /// (`Db::seal`): `Db::share_counts`.
    pub(super) share_counts: [AtomicU64; 3],
    /// The bytes of the shared tables made whole at their install:
    /// `Db::share_populated`.
    pub(super) share_populated: AtomicU64,
    /// A test's: how long a handle's shared write waits between taking the
    /// state and writing its table, in microseconds (`Db::hold_shared_writes`).
    pub(super) shared_write_hold_us: AtomicU64,
    /// A test's: the shared writes that have entered that wait.
    pub(super) shared_writes_held: AtomicU64,
    /// A test's: a freeze's grace held between its read of the writers' list
    /// and its reads of their slots, for as long as bit 0 stands
    /// (`Db::hold_shared_grace`); bit 1 says the grace is waiting there,
    /// and bit 6 that a grace since has come to wait for a write in flight
    /// (`Reader::shared_grace_waits`).
    pub(super) shared_grace_hold: std::sync::atomic::AtomicU8,
    /// Whether the writer keeps no block forms just now
    /// (`Options::scan_forms_off_unreused`), mirrored where the segment
    /// work can read it: with no handle live, nothing makes a table, and
    /// a landing leaves its pieces' bounds (`Options::land_bounds_read`).
    pub(super) writer_forms_off: std::sync::atomic::AtomicBool,
    /// Whether the writer's last commit came after no read at all since
    /// the commit before, no read having come since: what lets a third
    /// merge start (`Options::merge_parallel_quiet`), and of a step of the
    /// controller, beside `commits_read`, whether nobody read in it
    /// (`Maint::z_loading`). Set by the writer's
    /// commit and cleared by the first read through the writer or a
    /// handle (`Reader::note_read`).
    pub(super) write_quiet: std::sync::atomic::AtomicBool,
    /// The writer's commits that found a read since the commit before
    /// (`Db::note_read_mode`), by the writer alone. `write_quiet` is of the
    /// last two commits, and a reader slower than they come reads between
    /// two of many.
    pub(super) commits_read: AtomicU64,
    /// Blocks materialised, by a handle the caller made and by the
    /// engine's own. These were added to size what sharing the block
    /// tables between handles would be worth, the last structure thought
    /// to be built per handle, and the answer is nothing: over a pass at
    /// a hundred thousand keys a caller's handles materialise none at
    /// all, and every one of the 2,801 is the writer's or the builder's.
    /// A reader takes a canonical form or walks a clean block; the
    /// per-handle rebuild went away when the forms went into the state.
    /// They stay because that is worth knowing again after any change
    /// to what a read may adopt.
    pub(super) blk_reader: AtomicU64,
    pub(super) blk_engine: AtomicU64,
    /// Blocks built on the upkeep thread's passes, within `blk_engine`;
    /// the writer's own builds are the difference.
    pub(super) blk_upkeep: AtomicU64,
    /// What happened to the writer's tables and the builder ahead, for a
    /// measurement of a burst: tables dropped whole (`drop_blocks`),
    /// builders started and stopped before they finished, forms
    /// installed from a builder, writes a settle found no table for, and
    /// the fill's dense conversions against its builds of blocks with no
    /// form.
    pub(super) forms_events: [AtomicU64; 13],
    /// Snapshots carried forward by merging a batch into the
    /// run rather than sorting everything again; the count that should
    /// rise where `snap_builds` stops.
    pub(super) snap_extends: AtomicU64,
    /// Builds that kept a key's place as an offset and copied the keys
    /// in the table's order, of `snap_builds`: every build that copies no
    /// runs.
    pub(super) snap_lean_builds: AtomicU64,
    /// Snapshots republished with their stale runs copied again
    /// (`Snapshot::refreshed`).
    pub(super) snap_refreshes: AtomicU64,
    /// The next segment id: the writer's seals and the segment work's
    /// merges draw from one counter.
    pub(super) next_seg: AtomicU64,
    /// What the segment work did, wherever it runs: see `SealWaits`, and
    /// the nanoseconds of each landing and each merge's landing.
    pub(super) seal_counts: SealCounts,
    /// The ordered indexes landed or composed by an open whose files are
    /// not written yet (`Options::ords_behind`).
    pub(super) ords: std::sync::Arc<OrdsOwed>,
    /// A flush's drain stamped step by step (`SUPDB_DRAIN_STEPS`).
    pub(super) drain_steps: DrainSteps,
    /// Seals handed to the segment work and not yet durable, and whether a
    /// merge is in flight: what `Db::in_flight` answers. The seals are a
    /// queue, landed in the order they were handed -- a seal's WAL retires
    /// only after its own manifest, and the manifest's covered sequence is
    /// a maximum -- each in two phases: its segments published to readers
    /// once its thread has them in place and synced
    /// (`Maint::land_readable`), and the manifest once the thread has
    /// returned (`Maint::land_durable`), where the seal is counted out. The writer waits for room in the frozen
    /// list before its next freeze, not on this: a table a `sync` handed
    /// without a freeze (`Db::hand_tail`) is a seal in flight that holds
    /// no place in the list.
    /// Whoever decides against the count reads it before the state
    /// (`seals_first_partition`, `land_seal`, `take_fresh_mem`), so a count
    /// of zero is one whose landings the state shows, and a table still
    /// waiting beside it is a landing that failed.
    pub(super) in_seal: AtomicUsize,
    /// The partition merges in flight (`Maint::compacting`).
    pub(super) in_merge: AtomicUsize,
    /// Their inputs' bytes, as each merge's start summed them: what is
    /// still to be merged, read beside `in_merge`
    /// (`Db::merge_in_flight_bytes`).
    pub(super) in_merge_bytes: AtomicU64,
    /// The merges put off for want of room, and the last one's code, zero
    /// once a merge has landed since (`Stats::merges_put_off`).
    pub(super) merges_put_off: AtomicU64,
    pub(super) merge_put_off_for: std::sync::atomic::AtomicI32,
    /// Whether the store is short of memory: its partitions' raw bytes
    /// over the budget, as the segment work last looked
    /// (`Options::forms_fit_when_short`).
    pub(super) forms_short: std::sync::atomic::AtomicBool,
    /// A test's: bits under which a seal thread waits, so a test can hold
    /// the store at a point of the seal and ask what it sees there.
    /// `SEAL_HOLD_LANDING` holds it before its segments are renamed into
    /// place, the frozen table still what reads see; `SEAL_HOLD_SYNC` once
    /// they are in place and before their syncs; `SEAL_HOLD_DURABLE`
    /// between its two phases, the segments published and no manifest
    /// naming them (`Db::hold_seal_landing`, `Db::hold_seal_sync`,
    /// `Db::hold_seal_durable`).
    pub(super) seal_hold: std::sync::atomic::AtomicU16,
    /// A test's: the instant a hold of `SEAL_HOLD_LANDING` lifts itself,
    /// where one was set with a bound (`Db::hold_seal_landing_until`), and
    /// whether one did (`Db::seal_landing_hold_expired`).
    #[cfg(feature = "testing")]
    pub(super) seal_landing_bound: std::sync::Mutex<(Option<std::time::Instant>, bool)>,
    /// A test's: the threads waiting at a hold of `SEAL_HOLD_LANDING`,
    /// `SEAL_HOLD_SYNC` or `SEAL_HOLD_ORDS` (`Reader::seals_at_landing_hold`).
    #[cfg(feature = "testing")]
    pub(super) seals_at_landing: AtomicUsize,
    /// A test's: the clock of `Maint::failing` stopped while set: a range
    /// whose merge or promotion failed stays out of the plans.
    #[cfg(test)]
    pub(super) failing_stays: std::sync::atomic::AtomicBool,
    /// A test's: the joins of a seal's thread begun, each counted before it
    /// waits (`Reader::seal_joins_begun`).
    #[cfg(feature = "testing")]
    pub(super) seal_joins_begun: AtomicU64,
    /// A test's: the slots drains left owed while `SEAL_HOLD_OWED_SLOT`
    /// was held and no synced publish has superseded (`Db::owed_slots_held`).
    pub(super) owed_slots_held: AtomicU64,
    /// A test's holds on the merge (`MERGE_HOLD_*`): the merge thread held
    /// before its landing (`Db::hold_merge_landing`) or before it reads
    /// anything (`Db::hold_merge_start`), and the planner made to join a
    /// merge in flight before it plans (`Db::plan_joins_merge`), which is
    /// the window a landing otherwise falls in by chance.
    pub(super) merge_hold: std::sync::atomic::AtomicU8,
    /// A test's hold on the segment work before a plan of the merges
    /// (`PLAN_HOLD`), and the bit it sets while it waits there.
    pub(super) plan_hold: std::sync::atomic::AtomicU8,
    /// A test's hold on the forms' position (`Db::hold_forms_position`):
    /// while set, a publish swaps the forms into their slots and leaves
    /// `forms_at` and `forms_complete` as they were, which is the state a
    /// reader meets between a publish's slots and its position.
    pub(super) forms_position_hold: std::sync::atomic::AtomicBool,
    /// A test's hold on the builder ahead (`Db::hold_ahead`): while set, a
    /// builder waits with the forms it has built in hand.
    #[cfg(feature = "testing")]
    pub(super) ahead_hold: std::sync::atomic::AtomicBool,
    /// A builder ahead has come to `ahead_hold` and stands in it, past every
    /// place it ends at by itself.
    #[cfg(test)]
    pub(super) ahead_stands: std::sync::atomic::AtomicBool,
    /// The segment work's failure is kept (`Shared::wedge`): a seal
    /// failed -- its landing, or the step that makes its segments durable,
    /// which comes before it, or the presync of a
    /// closing run's records -- or a manifest slot's write or fdatasync, or
    /// any other sync or barrier of the store's files (`vault::SyncFailed`).
    /// No seal lands from here until the store is reopened, and the
    /// segment work writes no manifest from its first look after it
    /// (`Maint::seals_stopped`, `Maint::seal_between_phases`). A manifest
    /// written after it would name a segment whose bytes or whose
    /// directory entry may not be on the device, or cover the failed
    /// seal's sequence with its segments unnamed, and a reopen would skip
    /// the WAL that holds its writes; and the fsync is not tried again,
    /// since Linux reports a writeback error once and a retry answers `Ok`
    /// over pages it marked clean. Readers go on reading what was
    /// published. The writer's waits for room in the frozen list read this
    /// and fail instead of waiting on a landing that will not come, and the
    /// writer keeps the failure the first time it looks (`Db::lost`), so
    /// that every commit, `sync`, `flush` and `settle` answers it; a reopen
    /// replays every WAL the manifest does not cover and sweeps the
    /// segments it does not name.
    pub(super) seal_wedged: crate::sync::AtomicBool,
    /// A drain was answered with its seal's segments in place and their
    /// readable landing still to come (`Maint::drain_early`): set by the
    /// segment work before the answer, and cleared by it at that landing. A
    /// look at the store's segments waits for the landing or for the
    /// queue's stop, after which none comes (`await_owed_landing`).
    pub(super) landing_owed: std::sync::atomic::AtomicBool,
    /// Who waits for it.
    pub(super) owed_wakers: Wakers<2>,
    /// Why the queue stopped: the first failure's kind, and what failed and
    /// why in its own words, which the store's answer carries
    /// (`Shared::kept_err`).
    pub(super) wedge_cause: std::sync::Mutex<Option<(&'static str, std::io::Error)>>,
    /// A test's: the next readable landing fails as a `Seg::open` would.
    pub(super) fail_landing: std::sync::atomic::AtomicBool,
    /// A test's: the seams of a closing run's presync, one byte the
    /// presync loads once (`PRESYNC_FAIL`, `PRESYNC_HOLD`): the next
    /// presync reports a failure as a failed fdatasync would, and while
    /// held the writer's presync waits before it syncs, saying so
    /// (`PRESYNC_WAITING`) for as long as it waits.
    pub(super) presync_seam: std::sync::atomic::AtomicU8,
    /// A test's: the files the open that made this store fsynced, each
    /// pushed once its fsync returned, the directory as `.`, in the order
    /// the fsyncs returned -- the slot that names pending segments durable
    /// among them, so its place says what was durable before it; none at
    /// `Db::create` (`Db::open_synced_files`).
    #[cfg(feature = "testing")]
    pub(super) open_synced: Vec<String>,
    /// A test's: the inode of the run's file and the bytes the file held
    /// when an injected presync failed (`Db::failed_presync_extent`).
    pub(super) failed_presync: std::sync::Mutex<Option<(u64, u64)>>,
    /// A test's: told of every slot write the segment work makes, before
    /// it is made (`Db::watch_slot_writes`), while `slot_watching` is set.
    #[cfg(feature = "testing")]
    pub(super) slot_watch: std::sync::Mutex<Option<SlotWatch>>,
    pub(super) slot_watching: std::sync::atomic::AtomicU8,
    /// A test's: the next slot write the segment work makes while a
    /// drain's slot is owed its fdatasync is torn (`Db::tear_next_slot_write`).
    pub(super) tear_slot: std::sync::atomic::AtomicBool,
    /// A test's: the next fdatasync of a slot the segment work makes fails
    /// (`Db::fail_next_slot_sync`).
    pub(super) fail_slot_sync: std::sync::atomic::AtomicBool,
    /// A test's: per slot file, the sequence the last fdatasync of it this
    /// process saw return covered -- the open's, and while `slot_watching`
    /// is set the segment work's (`SlotWrite::synced`).
    pub(super) slot_synced: [AtomicU64; 2],
    /// Whether the open took one manifest slot of two, the other failing
    /// its check (`Db::slot_fell_back`).
    #[cfg(feature = "testing")]
    pub(super) slot_fell_back: bool,
    /// A test's: the next seal's directory fsync for its names
    /// fails, as a device error would (`Db::fail_next_seal_dir_sync`).
    pub(super) fail_seal_dir_sync: std::sync::atomic::AtomicBool,
    /// A test's: a seal thread's next step that makes a segment durable --
    /// its envelope under a cipher, its data's fsync -- fails, as a device
    /// error would (`Db::fail_next_seal_sync`).
    pub(super) fail_seal_sync: std::sync::atomic::AtomicBool,
    /// A test's: the writer's next directory barrier fails
    /// (`Db::fail_next_dir_barrier`).
    pub(super) fail_dir_barrier: std::sync::atomic::AtomicBool,
    /// Names a failed directory barrier was for, given a guard
    /// (`Db::guard_names`), over the store's life.
    pub(super) dir_guards: AtomicU64,
    /// The names of the log files and run temp names the segment work
    /// has retired (`Maint::retire_covered`), each noted before the file
    /// is unlinked or renamed, since a durable manifest covers it: the
    /// writer reads the absence of one it tracks as no name owed
    /// (`Db::guard_names`), and any other absence as a name lost. Taken
    /// by the writer as it forgets those files (`Db::forget_retired`). A lock
    /// the two take for a push or a look and nothing else, as `spare_run`.
    pub(super) retired_names: std::sync::Mutex<Vec<std::ffi::OsString>>,
    /// A test's: the segment work's next sync of the directory for a run's
    /// file made ahead fails (`Db::fail_next_spare_sync`).
    pub(super) fail_spare_sync: std::sync::atomic::AtomicBool,
    /// An error of the segment work's, for the writer's next commit to
    /// return: one slot, the first error kept.
    pub(super) maint_err: crate::sync::AtomicPtr<std::io::Error>,
    /// Every failure left there since the store's close began (`Db::close`),
    /// which no commit comes after, what waited then among them (`begin_close`).
    /// `None` in a store that is not closing.
    pub(super) met_closing: std::sync::Mutex<Option<Vec<std::io::Error>>>,
    /// Whether a `fork` left the store to this process's parent.
    pub(super) forked: forked::Forked,
    /// The store is closing: the segment work's thread joins what is in
    /// flight and lands nothing more, as a writer dropped mid-seal did.
    pub(super) maint_stop: std::sync::atomic::AtomicBool,
    /// A retired WAL renamed to a spare for the writer's next rotation
    /// (`Options::recycle_wal`), or null: offered by the segment work once
    /// the manifest covers the WAL, taken by the writer. One slot and a
    /// swap each way, since one spare is enough.
    pub(super) spare_wal: AtomicPtr<PathBuf>,
    /// The file made ahead for the next run of ordered ingest
    /// (`RunSpare`). Behind a lock the writer takes where a run begins and
    /// the segment work takes for each step it moves the slot by, so the
    /// writer never makes the file the other thread is making. No commit
    /// takes it.
    pub(super) spare_run: std::sync::Mutex<RunSpare>,
    /// A test's: a landing's sync of the directory waits here before it
    /// calls the file it made ready (`Db::hold_spare_named`).
    pub(super) spare_named_hold: std::sync::atomic::AtomicBool,
    /// A store opened, whose first spare the segment work makes at its
    /// first turn with a sync of the directory for it alone: there is no
    /// landing to make it at, and the open is no place for the sync.
    pub(super) spare_run_first: std::sync::atomic::AtomicBool,
    /// The store was closed, which leaves no run's file made ahead: the
    /// drop removes the one that waits, behind the segment work's join
    /// (`Db::close_inner`).
    pub(super) spare_run_off: std::sync::atomic::AtomicBool,
    /// Snapshots the seal thread published over the frozen table it was
    /// writing; for a test.
    pub(super) snap_sealed: AtomicU64,
    /// Snapshots the seal thread set on the table it was writing
    /// (`FrozenSnaps`), frozen or handed, counted after the set so a test
    /// that sees the count sees the cell; for a test.
    pub(super) snap_on_table: AtomicU64,
    /// Asks to give the forms up a settle heard between the writes it
    /// applies (`Options::settle_apply_looks`); for a test.
    pub(super) apply_abandons: AtomicU64,
    /// The bytes of the runs settles wrote into forms, counted where a
    /// test reads them, and the values builds and settles were handed past
    /// what a form holds (`Reader::form_bounds`).
    #[cfg(feature = "testing")]
    pub(super) settle_run_bytes: AtomicU64,
    #[cfg(feature = "testing")]
    pub(super) forms_refused: AtomicU64,
    /// A test's (`Reader::move_forms_at_resume`).
    pub(super) resume_forms: std::sync::atomic::AtomicBool,
    /// The writer's upkeep while it is lent to the upkeep thread; see
    /// `Upkeep::Background`.
    pub(super) upkeep: Lend,
    /// `State::lives` at the writer's upkeep's last look at the log: the
    /// tables live from there on are the ones a look may still have to
    /// read, and `State::replaced` keeps those. Nothing before a look.
    /// Loom's under `cfg(loom)` (`crate::sync`), for the model of a look
    /// beside a publish (`look_stands`).
    pub(super) upkeep_lives: crate::sync::AtomicU64,
    /// The memory the store may have (`Db::room_of`) that the three
    /// quantities under it were last resolved against, `u64::MAX` for none
    /// read: the open's, then what a look finds in its place
    /// (`Db::limit_moved`).
    pub(super) mem_limit: AtomicU64,
    /// `Options::upkeep_keep_bytes` as resolved against `mem_limit`: the bytes the
    /// tables kept for the upkeep's look may take, `u64::MAX` where
    /// nothing bounds them but the count.
    pub(super) keep_bytes: AtomicU64,
    /// `Options::frozen_bytes` as resolved against `mem_limit`: the bytes the frozen
    /// tables may take before a freeze waits for a landing, more than any
    /// tables hold where nothing bounds them but the count.
    pub(super) frozen_bytes: AtomicU64,
    /// The seal's divisor as the open made it (`Reader::seal_threshold`):
    /// `DATA_PER_FILE.0` times `4 * l0_trigger`, which the data's bytes
    /// times `DATA_PER_FILE.1` is divided by for the growth. Made once, so
    /// a commit's threshold divides once.
    pub(super) seal_div: u64,
    /// The block cache's automatic budget as resolved against `mem_limit`
    /// (`Options::scan_cache_auto`), zero for none.
    pub(super) auto_cache_bytes: AtomicUsize,
    /// The most a trim lets stand (`Trim::rest`): a sixteenth of the memory
    /// available, resolved again as it moves (`Db::limit_moved`), or none
    /// past the stride where that cannot be read.
    pub(super) trim_most: AtomicUsize,
    /// Caller's handles claimed with no block tables (`tables_refused`).
    pub(super) tables_refusals: AtomicU64,
    /// The times a handle's automatic budget bound.
    pub(super) cache_bindings: AtomicU64,
    /// The times a handle's automatic budget grew into the room the
    /// partitions leave instead of binding (`Options::scan_cache_auto_room`).
    pub(super) cache_growths: AtomicU64,
    /// Looks that cut a grown budget for want of memory, and cuts given back
    /// whole (`Reader::hold_grown`).
    pub(super) cache_cuts: [AtomicU64; 2],
    /// The times a handle's automatic budget was granted the raw records'
    /// place (`Options::scan_cache_copies_fit`), and the times a grant was
    /// taken back for a point read come near.
    pub(super) cache_copies_grants: AtomicU64,
    pub(super) cache_copies_revokes: AtomicU64,
    /// The grants of the raw records' place that stand
    /// (`Options::scan_cache_copies_fit`), the writer's side's and each
    /// caller's handle's: counted where one is made and where it is given
    /// back (`Reader::give_copies_back`), for the segment work's look at
    /// the heads, which cannot read a handle's own record of it.
    pub(super) copies_stand: std::sync::atomic::AtomicUsize,
    /// The bytes asked for the builds of wide blocks' copies in progress, of
    /// every handle (`Reader::copy_room`).
    pub(super) copies_building: std::sync::Arc<AtomicUsize>,
    /// Whether the store reads as far from point reads: none in its life,
    /// or as many writes since the last as there were of them
    /// (`PointsNear`). Published by the writer's commit
    /// (`Db::points_far_now`) and cleared at once by the first point read
    /// after it, the writer's or a handle's (`Reader::note_read`). Read by
    /// the cache's grant of the records' place and the chain through
    /// writes.
    pub(super) points_far: std::sync::atomic::AtomicBool,
    /// The writer's own cache budget has bound, so its tables hold no form
    /// for the blocks it sheds (`Reader::bind_cache`): what the chain
    /// through writes reads (`Maint::forms_uncovered`).
    pub(super) cache_bound_any: std::sync::atomic::AtomicBool,
    /// The store's scans (`Shared::scans_all`) when the writer asked the
    /// thread to give up its forms, `u64::MAX` when nothing is asked: a
    /// publish kept fewer tables than the upkeep was behind, or keeping
    /// the forms has cost more than building them again with no scan to
    /// use them (`Db::unscanned_look`). A scan since makes the ask stale:
    /// the writer's look has dropped the tables by then, and the scan wants
    /// forms again. Or `DROP_ASKED`, which none does.
    pub(super) abandon_at: AtomicU64,
    /// The store's scans when the upkeep thread last gave up its forms,
    /// `u64::MAX` before it ever has: while the count is still that, the
    /// forms were not worth their upkeep since the last scan, and the
    /// store is far from scans whatever the count of writes says.
    pub(super) outran_at: AtomicU64,
    /// The times the upkeep thread gave its forms up, on an ask and on
    /// what its own pin held.
    pub(super) abandons: AtomicU64,
    /// The writer's tables dropped whole, by the site that asked
    /// (`Reader::drop_blocks_for`), and `rebase_tables`'s refusals by the
    /// check that refused: a probe's counts (`Stats::forms_drops`).
    pub(super) drop_reasons: [AtomicU64; 16],
    pub(super) rebase_refusals: [AtomicU64; 16],
    pub(super) abandons_pinned: AtomicU64,
    /// The asks `Db::unscanned_look` made.
    pub(super) abandons_unscanned: AtomicU64,
    /// `Options::scan_forms_off_unreused`: the times a handle gave its
    /// forms up and took them back, and the scans it made without them.
    pub(super) forms_off_entries: AtomicU64,
    pub(super) forms_off_exits: AtomicU64,
    pub(super) forms_off_scans: AtomicU64,
    /// `Options::scan_forms_off_stale_writes`: the exits made at a commit
    /// for a reading gone stale, counted among `forms_off_exits` too.
    pub(super) forms_off_stale: AtomicU64,
    /// Tables a landing has retired, the live one a seal was handed or
    /// the oldest frozen one: what a pass pinned before the landing holds
    /// and nobody else does.
    pub(super) tables_landed: AtomicU64,
    /// A test's (`Db::hold_upkeep_pass`): bit 1 holds the upkeep thread
    /// before it begins a pass, bit 2 holds it inside one, pinned, and bit
    /// 4 inside a settle's apply (`Db::hold_upkeep_applying`), and bit 16
    /// inside a settle, between the keys whose blocks it finds, bit 32
    /// before the fill and bit 64 before each block it would build, each
    /// until the writer wants its upkeep; and whether it is waiting at any.
    pub(super) upkeep_hold_at: std::sync::atomic::AtomicU8,
    pub(super) upkeep_holding: std::sync::atomic::AtomicBool,
    /// A test's (`Db::hold_landing_swap`, `Db::look_after_a_landing`): bit
    /// 1 holds the publish that lands a seal's table between the state it
    /// has made and its swap, bit 2 holds a look before it stores where it
    /// stands; and the bits being waited at.
    pub(super) kept_hold: std::sync::atomic::AtomicU8,
    pub(super) kept_holding: std::sync::atomic::AtomicU8,
    /// `Options::forms_trim_bytes`: a handle has freed enough forms that
    /// the trim thread is to look at what the allocator holds free, and
    /// the thread to wake; what its looks found (`Trim`), which the segment
    /// work's look reads too (`Maint::trim_ask`); and the trims made.
    pub(super) trim_wanted: std::sync::atomic::AtomicBool,
    /// The bytes of forms the writer gave up (`Reader::give_up_blocks`) over
    /// the store's life, and those of them a look was asked for: the retire list holds their published copies
    /// until every read that could be walking one has ended, so it is asked
    /// once the list has emptied (`Shared::trim_swept`).
    pub(super) trim_owed: AtomicU64,
    pub(super) trim_asked: AtomicU64,
    /// The bytes of forms given up since the controller's last step
    /// (`Maint::z_refilling`); whether the trim asked is one of theirs, and
    /// whether it has been made and the records are to be asked back into
    /// its room (`Maint::z_refill_look`).
    pub(super) room_given: AtomicU64,
    /// The blocks the store's scans have walked by the block path
    /// (`Reader::note_walked`): what the forms' upkeep is weighed against.
    pub(super) blocks_walked: AtomicU64,
    /// Nanoseconds waited for the device on the forms' account: by the reads
    /// on faults the block cache's own bytes made
    /// (`Maint::z_faults_are_the_caches`), and by the landings for the
    /// boundary records their walks read (`RecordWaits`).
    pub(super) fault_ns: AtomicU64,
    pub(super) trim_refills: std::sync::atomic::AtomicBool,
    pub(super) refill_due: std::sync::atomic::AtomicBool,
    pub(super) trim_thread: std::sync::OnceLock<crate::bytes::ThreadWaker>,
    /// The trim thread in flight, where whoever starts it puts it: the
    /// writer at the open of a store that fits its forms from the start,
    /// the segment work at the look that first finds the store short
    /// (`Options::forms_fit_when_short`), or a sweep with more to free than
    /// it does itself (`Freer::ready`); the writer's close marks it
    /// closed and joins the thread, so a start after that is refused, as
    /// one after a crash is.
    pub(super) trimmer: std::sync::Mutex<TrimSlot>,
    pub(super) trim: std::sync::Mutex<Trim>,
    pub(super) trims: AtomicU64,
    /// The looks a landing asked of the trim thread because the room no
    /// longer held the live table (`Maint::publish_segs_with`), and what
    /// the trims took off the process's resident bytes beyond the
    /// allocator's use (`heap::resident_beyond_use`), before less after.
    pub(super) room_trim_asks: AtomicU64,
    pub(super) trim_returned: AtomicU64,
    /// The next look is a landing's, for the room, with no stride to wait
    /// for but what turnover lets stand (`Trim::rest`); or that of a store about to go quiet, whose freed memory
    /// nothing is about to take again (`TrimFor`).
    pub(super) trim_for_room: std::sync::atomic::AtomicBool,
    pub(super) trim_for_quiet: std::sync::atomic::AtomicBool,
    /// The bytes of forms the callers' handles left as they went
    /// (`Reader::leave_forms`) since the segment work last looked at what
    /// is resident.
    pub(super) handles_freed: AtomicUsize,
    /// Of `handles_freed`, the memos', which are in no count of what the
    /// caches hold: told to the trim at the segment work's next look
    /// (`Trim::freed`).
    pub(super) memos_freed: AtomicUsize,
    /// The most the store has held in its caches since its last trim
    /// (`Shared::own_bytes`): the most of the allocator's free memory that
    /// is the store's own, and what the segment work's looks
    /// (`Maint::trim_ask`) and its close (`TrimAtClose`) trim by.
    pub(super) own_most: AtomicUsize,
    /// The looks the thread made at the allocator, those that trimmed and
    /// those that found too little free to, and the time they took
    /// altogether, in nanoseconds.
    pub(super) trim_looks: AtomicU64,
    pub(super) trim_ns: AtomicU64,
    /// A test's: while set the trim thread waits where a trim would begin,
    /// as a trim that took long would keep it, and `trim_begun` counts the
    /// requests it has taken up (`Db::hold_trim`).
    pub(super) trim_hold: std::sync::atomic::AtomicBool,
    pub(super) trim_begun: AtomicU64,
    /// A test's: while the first is set the trim thread stands at the head
    /// of its turn and frees nothing it was handed, to its end where the
    /// store closes meanwhile; the second says it stands there; and the
    /// third ends it there by a panic.
    #[cfg(test)]
    pub(super) free_hold: [std::sync::atomic::AtomicBool; 3],
    /// What the sweep of the retired snapshots and forms at the end of an
    /// engine thread's operation (`Options::forms_fit_sweep`: the
    /// writer's, the segment work's, the upkeep thread's pass) left
    /// waiting, and the operation ends since that skipped the sweep for
    /// finding as many waiting: the same number says a reader's pin held
    /// them, and says nothing of whether it has gone. Read and written
    /// relaxed by whichever thread's operation ends, and a race costs a
    /// sweep or skips one.
    pub(super) fit_swept: AtomicUsize,
    pub(super) fit_skips: std::sync::atomic::AtomicU32,
}

/// The store is in a phase of reads far apart (`Shared::advice`).
pub(super) const ADVICE_FAR: u8 = 1;
/// The page cache has room standing unused for what those reads bring in
/// (`Shared::advice`).
pub(super) const ADVICE_FILL: u8 = 2;

impl Shared {
    /// The list of the segments long scans walked (`Shared::near`), under
    /// its lock.
    pub(super) fn near(&self) -> std::sync::MutexGuard<'_, Vec<std::sync::Weak<Seg>>> {
        self.near.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Segment `s` put on a list of the segments whose advice is owed a change
/// (`Shared::near`, `Maint::quiet`), which owns none of them: those that
/// merges have retired since are let go before the list grows, and the room
/// they had with them, so that it is bounded by twice the segments that were
/// alive as it was last full, a replaced state's till that is freed among
/// them.
pub(super) fn list_seg(list: &mut Vec<std::sync::Weak<Seg>>, s: &std::sync::Arc<Seg>) {
    if list.len() == list.capacity() {
        list.retain(|s| s.strong_count() > 0);
        list.shrink_to(2 * list.len());
    }
    list.push(std::sync::Arc::downgrade(s));
}

/// Whether the segment mappings are `MADV_RANDOM` under `word`
/// (`Shared::advice`).
#[inline]
pub(super) fn advice_maps_random(word: u8) -> bool {
    word & (ADVICE_FAR | ADVICE_FILL) == ADVICE_FAR
}

/// A mapping's length, a paged one's included, whose slice is empty.
pub(super) fn map_len(map: &MmapBytes) -> usize {
    crate::bytes::Bytes::len(map) as usize
}

/// The share of a whole mapping a read would find in memory now, asked of
/// it (`Bytes::resident_share`); zero where it will not say.
pub(super) fn map_resident_share(map: &MmapBytes) -> f64 {
    crate::bytes::Bytes::resident_share(map, 0, map_len(map)).unwrap_or(0.0)
}

/// A rewarm's asks for the raw form's files,
/// on the rewarm's thread: each file mapped by its path, so the thread
/// holds nothing a landing retires, asked for whole where the page cache
/// holds under `HOT_RAW_RESIDENT` of it and the bytes it lacks fit what
/// is left of `room`; a file that does not fit is left and counted short,
/// and a smaller one after it may still be asked. A file gone since the
/// look is passed over.
pub(super) fn raw_rewarm_ask(
    shared: &Shared,
    files: Vec<PathBuf>,
    mut room: u64,
    trace: bool,
    late: Option<std::time::Duration>,
) -> Vec<MmapBytes> {
    let (mut asked, mut bytes, mut short) = (0u64, 0u64, 0u64);
    let mut maps = Vec::new();
    for p in files {
        let Ok(map) = vault::map(&p) else {
            continue;
        };
        let len = map_len(&map);
        let share = map_resident_share(&map);
        if len == 0 || share >= HOT_RAW_RESIDENT {
            continue;
        }
        let missing = ((1.0 - share) * len as f64) as u64;
        if missing > room {
            short += 1;
            continue;
        }
        room -= missing;
        match late.filter(|_| asked == 0) {
            // A test's: the first file asked late (`ZInject::ask_first_late`).
            // Counted and kept to be joined at the close, as a build at a
            // merge's finish is (`Shared::z_finish_threads`): left, it
            // mapped the store's file after the store had gone.
            Some(d) => {
                let p = p.clone();
                let life = shared.life.clone();
                let builder = thread_named("supdb-zask-late");
                let spawned = shared.life.thread(builder, move || {
                    std::thread::sleep(d);
                    if life.dead() {
                        return;
                    }
                    if let Ok(m) = vault::map(&p) {
                        let _ = crate::bytes::Bytes::advise_willneed(&m, 0, map_len(&m));
                    }
                });
                if let Ok(h) = spawned {
                    shared
                        .z_finish_threads
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(h);
                }
            }
            None => {
                let _ = crate::bytes::Bytes::advise_willneed(&map, 0, len);
            }
        }
        asked += 1;
        bytes += missing;
        maps.push(map);
    }
    if asked > 0 {
        zfile::ZEvents::add(&shared.z.raw_rewarms, 1);
    }
    zfile::ZEvents::add(&shared.z.raw_rewarm_files, asked);
    zfile::ZEvents::add(&shared.z.raw_rewarm_bytes, bytes);
    zfile::ZEvents::add(&shared.z.raw_rewarm_short, short);
    if trace {
        eprintln!(
            "zrewarm raw asked {asked} mb {:.1} short {short} room_left_mb {:.1}",
            bytes as f64 / 1e6,
            room as f64 / 1e6
        );
    }
    maps
}

/// What the trim asks of glibc's allocator: the bytes it holds free in its
/// arenas, and the return of the whole pages inside its free chunks to
/// the system. The free count is `mallinfo2`'s, looked up by name when
/// first asked for and not linked against: the symbol is new in glibc
/// 2.33, and a reference to it kept the engine from linking on any older
/// one, trim or no trim. Elsewhere there is no count, and so no trim.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(super) mod heap {
    type Mallinfo2 = unsafe extern "C" fn() -> libc::mallinfo2;

    // The door (tests/data/door.txt): dlsym of the allocator's count (G3: Memory).
    #[allow(clippy::disallowed_methods)]
    fn mallinfo2() -> Option<Mallinfo2> {
        static FOUND: std::sync::OnceLock<Option<Mallinfo2>> = std::sync::OnceLock::new();
        *FOUND.get_or_init(|| {
            // SAFETY: a lookup by a NUL-terminated name in the global
            // scope, which answers null for a name it does not have.
            let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallinfo2".as_ptr()) };
            // SAFETY: the symbol of this name is the function of this type.
            (!p.is_null())
                .then(|| unsafe { std::mem::transmute::<*mut libc::c_void, Mallinfo2>(p) })
        })
    }

    /// The anonymous bytes this process has resident: its resident pages
    /// less those of files and shared memory, `/proc/self/statm`'s second
    /// number less its third. No lock of the allocator's and no walk.
    // The door (tests/data/door.txt): a /proc read for the trim (G3: Memory).
    #[allow(clippy::disallowed_methods)]
    pub fn resident_anon() -> Option<usize> {
        let text = std::fs::read_to_string("/proc/self/statm").ok()?;
        let mut n = text.split(' ').skip(1).map(|n| n.parse::<usize>().ok());
        let (all, shared) = (n.next()??, n.next()??);
        // SAFETY: a constant's read.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as usize;
        Some(all.saturating_sub(shared) * page)
    }

    /// The anonymous bytes this process holds resident, and those of them
    /// beyond what the allocator has in use: less `mallinfo2`'s in-use
    /// bytes in the arenas and its mmapped chunks.
    /// Free chunks' resident pages, mostly; the stacks and the binary's data
    /// are a constant a difference of two readings absorbs, and an
    /// allocation not yet touched counts as in use and not as resident, so
    /// the reading runs under the truth and never over it. None where either
    /// reading cannot be had.
    /// The allocator's count walks every free chunk under its arena's lock.
    pub fn resident() -> Option<super::Resident> {
        let f = mallinfo2()?;
        let anon = resident_anon()?;
        // SAFETY: reads the allocator's own totals under its own locks.
        let mi = unsafe { f() };
        // The engine's own mapped blocks are anonymous bytes the
        // allocator knows nothing of, so what of them
        // is resident comes out too, read from the kernel and never the
        // blocks whole: a store's tables in flight map tens of megabytes
        // they have barely written, and taken out whole they read a dead
        // arena of thirty-two megabytes as seven.
        let beyond = anon
            .saturating_sub(mi.uordblks.saturating_add(mi.hblkhd))
            .saturating_sub(super::blocks::mapped_resident_bytes());
        Some(super::Resident { beyond, anon })
    }

    pub fn resident_beyond_use() -> Option<usize> {
        resident().map(|r| r.beyond)
    }

    /// The pages inside every free chunk of every arena given back,
    /// each arena's lock held while its pages are.
    pub fn trim() {
        // SAFETY: releases the allocator's own free memory under its own
        // locks.
        unsafe { libc::malloc_trim(0) };
    }

    /// A fixed mmap threshold for the process (`Options::malloc_mmap_threshold`).
    pub fn set_mmap_threshold(bytes: usize) {
        let n = bytes.min(i32::MAX as usize) as libc::c_int;
        // SAFETY: a tunable of the allocator, set under its own lock.
        unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, n) };
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(super) mod heap {
    pub fn resident_anon() -> Option<usize> {
        None
    }

    pub fn resident() -> Option<super::Resident> {
        None
    }

    pub fn resident_beyond_use() -> Option<usize> {
        None
    }

    pub fn trim() {}

    pub fn set_mmap_threshold(_bytes: usize) {}
}

/// The process's anonymous bytes resident, and those of them the allocator
/// has not in use (`heap::resident`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Resident {
    pub(super) beyond: usize,
    pub(super) anon: usize,
}

impl Resident {
    fn used(&self) -> usize {
        self.anon.saturating_sub(self.beyond)
    }
}

/// Who asked for a look at the allocator: a handle's frees or the segment
/// work's look, which wait for a stride; a landing, for a room that fell
/// short, which waits for no more than what turnover has shown is taken
/// again (`Trim::rest`); and the segment work about to go quiet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrimFor {
    Stride,
    Room,
    Quiet,
}

/// How long the segment work's look goes without the allocator's word on
/// the ground that nothing it can see for itself moved (`Trim::worth`).
pub(super) const TRIM_LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(60);

/// What the trim is due by (`Options::forms_trim_bytes`): what is resident
/// beyond the allocator's use, against what the last trim left of it. The
/// bytes the allocator holds free do not say it: a page given back is as
/// free as it was, so once a trim has been made that count does not rise
/// when the pages are taken again and freed again.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Trim {
    /// Beyond use after the last trim, lowered to what a look since found
    /// where that was less, so that a cache grown into the free memory is
    /// not waited on for a trim it no longer needs.
    pub(super) floor: usize,
    /// The stride in force past the option's, zero for none: doubled where
    /// what a trim gave back was taken again by the next time one was due,
    /// up to a bound (`Shared::trim_most`), and halved where a store gone
    /// quiet gives back what nothing took. A trim's pages cost a fault each
    /// to take again, and the writer waits for the trim where it frees into
    /// an arena in its turn, so memory in turnover is let stand as far as
    /// its turnover reaches.
    pub(super) rest: usize,
    /// The least let stand while the store is at work: a quarter of the
    /// bound on `rest`.
    pub(super) least: usize,
    /// What the last trim gave back, the anonymous bytes it left, and the
    /// most a look has seen since (`Trim::saw`), until `rest` has been judged
    /// by them.
    pub(super) gave: Option<(usize, usize, usize)>,
    /// The last look: what it read, the bytes the caches held beside it,
    /// and when.
    pub(super) looked: Option<(Resident, usize, std::time::Instant)>,
    /// The bytes of the handles' memos freed as they went over the store's
    /// life, and as many of them as the last look was made after. A memo is
    /// in no count of the caches (`Shared::cached_bytes`): resident at the
    /// look and still, it showed as nothing moved (`worth`), and a store at
    /// rest kept the memos of every handle that had gone.
    pub(super) freed: usize,
    pub(super) freed_then: usize,
}

impl Trim {
    /// The bytes beyond use a trim is due at.
    fn due_at(&self, stride: usize, of: TrimFor) -> usize {
        self.floor.saturating_add(match of {
            TrimFor::Stride => stride.max(self.least).max(self.rest),
            TrimFor::Room => self.rest,
            TrimFor::Quiet => stride,
        })
    }

    /// The anonymous bytes resident as a look finds them. What was given
    /// back is told to be taken again by the most since, and not by what
    /// stands when a trim is next due: a cache may have grown over it and
    /// gone by then.
    pub(super) fn saw(&mut self, anon: usize) {
        if let Some((_, _, most)) = &mut self.gave {
            *most = anon.max(*most);
        }
    }

    /// Whether as many anonymous bytes are resident as a store gone quiet
    /// would give back a trim's worth of.
    pub(super) fn could(&self, anon: usize, stride: usize) -> bool {
        anon >= self.due_at(stride, TrimFor::Quiet)
    }

    /// Whether a look at the allocator could find a trim due, asked without
    /// one: where the anonymous bytes resident (`anon`) are as many, and
    /// have grown and the caches' bytes (`cached`) have shrunk by half of
    /// what the last look was short of it, or that look is old. The half is
    /// for what is freed that the caches do not count.
    pub(super) fn worth(
        &self,
        anon: usize,
        cached: usize,
        stride: usize,
        of: TrimFor,
        now: std::time::Instant,
    ) -> bool {
        let due = self.due_at(stride, of);
        if anon < due {
            return false;
        }
        let Some((was, had, at)) = self.looked else {
            return true;
        };
        let moved = anon.saturating_sub(was.anon) + had.saturating_sub(cached) + self.memos_left();
        moved >= due.saturating_sub(was.beyond) / 2
            || now.saturating_duration_since(at) >= TRIM_LOOK_AGAIN
    }

    /// The bytes of memos freed since the last look.
    pub(super) fn memos_left(&self) -> usize {
        self.freed.wrapping_sub(self.freed_then)
    }

    /// `look` for the trim thread, on a copy put back, so that the segment
    /// work's look, which tells the shared one what it saw (`saw`), waits
    /// for no trim; a peak it told meanwhile of what the last trim left is
    /// kept, where this look has not judged it, and so are the least a moved
    /// limit set (`Db::limit_moved`) and what handles have freed, which is
    /// the next look's. `most` is read under the lock, at the copy and as it
    /// is put back: a limit that moves before either is held to there, and
    /// one that moves after bounds `rest` itself.
    pub(super) fn look_of(
        shared: &std::sync::Mutex<Trim>,
        stride: usize,
        most: &AtomicUsize,
        of: TrimFor,
        read: impl Fn() -> Option<(Resident, usize, std::time::Instant)>,
        trim: impl FnOnce(),
    ) -> Option<usize> {
        let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
        let most = || most.load(AtomicOrdering::Relaxed);
        let (mut own, bound) = {
            let shared = lock();
            (*shared, most())
        };
        let gave = own.look(stride, bound, of, read, trim);
        let mut now = lock();
        if let (None, Some((_, _, seen)), Some(_)) = (gave, now.gave, own.gave) {
            own.saw(seen);
        }
        own.rest = own.rest.min(most().max(stride));
        (own.least, own.freed) = (now.least, now.freed);
        *now = own;
        gave
    }

    /// One look at what is resident beyond use (`read`), and the pages given
    /// back (`trim`) where that is due: what the trim gave back, or none
    /// where it was not due. What a thread frees while the trim runs may lie
    /// in an arena it has passed, so as much as went out of use between the
    /// two readings does not count as left by the trim, nor does more than
    /// stood before it. `most` bounds `rest`.
    pub(super) fn look(
        &mut self,
        stride: usize,
        most: usize,
        of: TrimFor,
        read: impl Fn() -> Option<(Resident, usize, std::time::Instant)>,
        trim: impl FnOnce(),
    ) -> Option<usize> {
        let looked = read()?;
        let held = looked.0;
        self.looked = Some(looked);
        self.freed_then = self.freed;
        self.saw(held.anon);
        self.floor = self.floor.min(held.beyond);
        if held.beyond < self.due_at(stride, of) {
            return None;
        }
        if let Some((gave, left, seen)) = self.gave.take() {
            self.rest = if seen.saturating_sub(left) >= gave / 2 {
                let from = stride.max(self.least);
                (self.rest * 2).max(from).min(most.max(stride))
            } else if of == TrimFor::Quiet {
                self.rest / 2
            } else {
                self.rest
            };
            if held.beyond < self.due_at(stride, of) {
                return None;
            }
        }
        trim();
        let after = read()?;
        self.looked = Some(after);
        let freed = held.used().saturating_sub(after.0.used());
        self.floor = after.0.beyond.saturating_sub(freed).min(held.beyond);
        let gave = held.beyond - self.floor;
        self.gave = Some((gave, after.0.anon, after.0.anon));
        Some(gave)
    }
}

/// Give the system the pages the allocator holds free, if they are due
/// (`Trim::look`). Pages, not chunks: glibc releases
/// the whole pages inside every free chunk of every arena, not only a
/// heap's top.
pub(super) fn trim_free_memory(shared: &Shared, stride: usize, of: TrimFor) {
    let t = std::time::Instant::now();
    let read = || heap::resident().map(|r| (r, shared.cached_bytes(), std::time::Instant::now()));
    let gave = Trim::look_of(
        &shared.trim,
        stride,
        &shared.trim_most,
        of,
        read,
        heap::trim,
    );
    if let Some(gave) = gave {
        shared.trims.fetch_add(1, AtomicOrdering::Relaxed);
        shared
            .own_most
            .store(shared.cached_bytes(), AtomicOrdering::Relaxed);
        shared
            .trim_returned
            .fetch_add(gave as u64, AtomicOrdering::Relaxed);
    }
    shared.trim_looks.fetch_add(1, AtomicOrdering::Relaxed);
    shared
        .trim_ns
        .fetch_add(t.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
}

/// The trim of a store that closes, dropped after everything the store
/// owned (`Db::trim_at_close`), whose memory is the allocator's by then: the
/// free pages given back where they are a stride more than the last close
/// left, a handle's still open keeping what it keeps. Only for a store that
/// held a stride since its last trim (`own`): the look and the trim each
/// take the lock of every arena in turn, and hold it for as long as what
/// the whole program has free in it takes to walk.
pub(super) struct TrimAtClose {
    pub(super) stride: usize,
    /// `Shared::own_bytes`, as the store began to close.
    pub(super) own: usize,
}

impl TrimAtClose {
    pub(super) fn new(stride: usize) -> TrimAtClose {
        TrimAtClose { stride, own: 0 }
    }
}

impl Drop for TrimAtClose {
    fn drop(&mut self) {
        static LEFT: AtomicUsize = AtomicUsize::new(0);
        let stride = self.stride;
        if stride == 0 || self.own < stride {
            return;
        }
        let left = LEFT.load(AtomicOrdering::Relaxed);
        let Some(held) = heap::resident_beyond_use() else {
            return;
        };
        let mut left = left.min(held);
        if held >= left.saturating_add(stride) {
            heap::trim();
            left = heap::resident_beyond_use().unwrap_or(left);
        }
        LEFT.store(left, AtomicOrdering::Relaxed);
    }
}

/// The monotonic clock in seconds, as the suite's lag marks print it, for
/// the engine's traces to be read against the passes they ran beside.
pub(super) fn mono_secs() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// The trim thread (`Options::forms_trim_bytes`): asleep until a sweep
/// hands it something, a handle has freed a stride of forms or the segment
/// work's look asks, then a look at the allocator, and a trim if one is due
/// (`Trim`). A thread of its own and not the segment work's, which a trim of tens of milliseconds
/// held from landing a seal or answering a flush; and not niced, since it
/// holds an arena's lock for as long as it trims it and a thread that
/// could be preempted holding one is the one that keeps the rest waiting.
///
/// It frees what the sweeps hand over (`Freer`), what a sweep's own thread
/// would wait on, a commit's among them; and of what was handed over before
/// a look was asked for, before that look.
pub(super) fn trim_loop(shared: &Shared, stop: &std::sync::atomic::AtomicBool, stride: usize) {
    let unwound = AtUnwind(&shared.readers.freer);
    while !stop.load(AtomicOrdering::Acquire) {
        #[cfg(test)]
        if shared.frees_held(stop) {
            break;
        }
        // What the look is for is taken with the word that asks for it, and
        // before what was handed over: each is said after the frees it is
        // of were, so those are made by the look that takes it. One said
        // since waits for its own word.
        let looks = stride > 0 && shared.trim_wanted.swap(false, AtomicOrdering::AcqRel);
        let taken =
            |f: &std::sync::atomic::AtomicBool| looks && f.swap(false, AtomicOrdering::AcqRel);
        let room = taken(&shared.trim_for_room);
        // The room of forms given up is the records', who are asked back
        // into it: all but the stride goes, as of a store gone quiet.
        let refills = taken(&shared.trim_refills);
        let quiet = taken(&shared.trim_for_quiet) || refills;
        shared.free_given();
        if looks {
            shared.trim_begun.fetch_add(1, AtomicOrdering::Release);
            while shared.trim_hold.load(AtomicOrdering::Acquire)
                && !stop.load(AtomicOrdering::Acquire)
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let of = match (room, quiet) {
                (true, _) => TrimFor::Room,
                (_, true) => TrimFor::Quiet,
                _ => TrimFor::Stride,
            };
            trim_free_memory(shared, stride, of);
            if refills {
                if room {
                    trim_free_memory(shared, stride, TrimFor::Quiet);
                }
                shared.refill_due.store(true, AtomicOrdering::Release);
                if let Some(t) = shared.maint_thread.get() {
                    t.unpark();
                }
            }
            continue;
        }
        std::thread::park();
    }
    std::mem::forget(unwound);
    #[cfg(test)]
    drop(shared.trim_gate.lock());
}

/// The trim thread gone by a panic: nothing more is handed to it, and what
/// was waits for the close. Dropped by an unwinding alone.
struct AtUnwind<'a>(&'a Freer);

impl Drop for AtUnwind<'_> {
    fn drop(&mut self) {
        self.0.close(|| ());
    }
}

/// The trim thread in flight: its handle and the flag that stops it.
pub(super) struct Trimmer {
    pub(super) handle: Option<crate::bytes::ThreadHandle<()>>,
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Where the trim thread is kept (`Shared::trimmer`): the thread, once
/// started, and whether the store has closed it.
#[derive(Default)]
pub(super) struct TrimSlot {
    pub(super) trimmer: Option<Trimmer>,
    pub(super) closed: bool,
}

/// The trim thread started, unless one runs, the store has closed it, or
/// the stride is zero: one thread for whoever frees forms to ask, and a
/// request made before it starts is waiting for it (`Shared::trim_wanted`).
pub(super) fn start_trimmer(shared: &std::sync::Arc<Shared>, opts: &Options) {
    // A forked child has none of the store's threads and takes none of its
    // locks.
    if opts.forms_trim_bytes > 0 && !shared.forked.here() {
        let slot = shared.trimmer.lock().unwrap_or_else(|e| e.into_inner());
        start_trim_thread(shared, opts.forms_trim_bytes, slot);
    }
}

/// `start_trimmer` whatever the stride: one of zero asks no look of the
/// thread, which frees what it is handed all the same (`Freer`).
fn start_trim_thread(
    shared: &std::sync::Arc<Shared>,
    stride: usize,
    mut slot: std::sync::MutexGuard<'_, TrimSlot>,
) {
    if slot.closed || slot.trimmer.is_some() {
        return;
    }
    let held = shared.clone();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    // Counted: the last mapping of a merged segment goes here, and in a
    // store of one file that looks at the room it leaves in the data file.
    let builder = thread_named("supdb-trim");
    let body = move || trim_loop(&held, &flag, stride);
    let spawned = shared.life.thread(builder, body);
    if let Ok(handle) = spawned {
        let _ = shared.trim_thread.set(handle.thread().clone());
        slot.trimmer = Some(Trimmer {
            handle: Some(handle),
            stop,
        });
    }
}

/// A replaced canonical form on its way to being freed. A
/// raw pointer, since a reader that loaded it before the replacement may
/// still be walking it; `Send` because the writer frees it from its own
/// thread once every such reader has left. Dropping it frees the form:
/// the sweep drops it past every such reader, and the store drops what
/// is left when its last handle goes. The sweeps once freed the pointee
/// by hand and the lists dropped only the pointers, so every form still
/// waiting when a store closed was never freed: a store the suite closed
/// at three hundred thousand keys left two hundred.
pub(super) struct RetiredForm(pub(super) *mut CanonicalForm);

/// A snapshot a publish replaced, as `RetiredForm`; it holds
/// one reference, taken by `Arc::into_raw` when it was published.
pub(super) struct RetiredSnap(pub(super) *const Snapshot);

/// A form file taken out of its segment's cell (`zfile::ZCell::take`), as
/// `RetiredForm`: dropping it gives up the cell's count of the form file,
/// past every reader that could have loaded the pointer, and frees it and
/// its mapping where no other cell holds it (`zfile::ZCell::share`).
pub(super) struct RetiredZ {
    pub(super) z: *mut zfile::ZFile,
    /// The segment it was attached to (`SegBlob::id`), where its file was
    /// left on disk under its name for the way back (`Maint::z_hot_back`),
    /// which takes this one again while it waits (`RetireList::take_back`).
    pub(super) back: Option<u64>,
}

impl RetiredZ {
    /// The form file's address, the list's hold of it given up: for its
    /// segment's cell again, where a reader that still walks it from
    /// before it was taken out finds it where it was.
    pub(super) fn into_raw(self) -> *mut zfile::ZFile {
        std::mem::ManuallyDrop::new(self).z
    }
}

impl Drop for RetiredZ {
    fn drop(&mut self) {
        // SAFETY: from `Arc::into_raw` in `ZCell`, taken out of the cell
        // with its count once by `take`, and the sweep drops it past every
        // pinned reader.
        drop(unsafe { std::sync::Arc::from_raw(self.z) });
    }
}

/// A partition's ordered-index heads copied into anonymous memory
/// (`Options::heads_owned`, `Seg::own_heads`): from the block allocator,
/// so a copy of a megabyte or two is a mapping given back at its drop and
/// counted with the store's other mapped blocks. Dropping it frees the
/// copy: with its segment, or through the retire list, past every reader
/// that could have loaded its address, where the segment gave it up.
/// Counted by whoever holds it, since a segment opened again over the same
/// bytes reads the copy its predecessor reads (`Seg::returned`).
pub(super) struct HeadsBuf {
    pub(super) p: *mut u8,
    pub(super) len: usize,
    /// The segment they are of (`SegBlob::id`), which takes them again
    /// while they wait (`RetireList::take_back`).
    pub(super) of: u64,
}

// SAFETY: plain bytes, written once before the address is published and
// only read after.
unsafe impl Send for HeadsBuf {}
// SAFETY: as `Send`'s.
unsafe impl Sync for HeadsBuf {}

impl Drop for HeadsBuf {
    fn drop(&mut self) {
        // SAFETY: from `blocks::alloc` with this length, mapped, and no
        // reader reads it after: see the type's doc.
        unsafe { blocks::free(self.p, self.len, true) };
    }
}

/// Whether the controller leaves the store raw at the census after a step
/// (`Maint::z_tick`, for `Maint::z_heads_look`), given whether it did
/// before and the raw form's predicted faults a read where the step had the
/// model's reading. A step out of SUSPECT, or one that asks for the
/// sampler's reading or decides a build, says it does not. A step in
/// SUSPECT with the model's reading says what the model says: the raw form
/// fits, and the census is the group's pressure and no misfit of the
/// store's -- the store that sits at the census for as long as its writes
/// make the group refault -- or it does not fit, and the controller is
/// weighing a purchase the reads' faults will make. A step between the
/// model's readings changes nothing.
pub(super) fn heads_left_raw(was: bool, d: &zselect::Decision, phi_raw: Option<f64>) -> bool {
    if d.phase != zselect::Phase::Suspect || d.sample || d.build {
        false
    } else {
        phi_raw.map_or(was, |phi| phi <= 0.0)
    }
}

#[cfg(test)]
mod heads_left_raw_tests {
    use super::*;

    const FITS: Option<f64> = Some(0.0);
    const MISFIT: Option<f64> = Some(0.3);

    fn step(phase: zselect::Phase, sample: bool, build: bool) -> zselect::Decision {
        zselect::Decision {
            phase,
            gate: phase.gate(),
            census: true,
            sample,
            build,
            retire: false,
            event: None,
        }
    }

    /// A crossing that ends in a purchase never reads as left raw: the
    /// step that enters SUSPECT asks for the sample, the steps while the
    /// reads' faults make the price have a model that says the raw form
    /// does not fit, and the step that buys decides a build.
    #[test]
    fn a_crossing_that_buys_is_never_left_raw() {
        use zselect::Phase::*;
        let mut left = false;
        for (d, phi) in [
            (step(Fits, false, false), FITS),
            (step(Suspect, true, false), MISFIT),
            (step(Suspect, false, false), None),
            (step(Suspect, false, false), MISFIT),
            (step(Suspect, false, false), None),
            (step(Building, false, true), MISFIT),
            (step(Building, false, true), None),
            (step(Compact, false, true), MISFIT),
            (step(Compact, false, false), FITS),
        ] {
            left = heads_left_raw(left, &d, phi);
            assert!(!left, "{d:?} model {phi:?}");
        }
    }

    /// A store that fits and sits at the census is left raw from the first
    /// step whose model says so, through the steps between readings, until
    /// a reading says it no longer fits or a step asks for a sample or a
    /// build or leaves SUSPECT.
    #[test]
    fn a_store_that_fits_at_the_census_is_left_raw_until_a_step_says_otherwise() {
        use zselect::Phase::*;
        let mut left = heads_left_raw(false, &step(Suspect, true, false), FITS);
        assert!(!left, "the sample asked for");
        left = heads_left_raw(left, &step(Suspect, false, false), None);
        assert!(!left, "no reading of the model yet");
        left = heads_left_raw(left, &step(Suspect, false, false), FITS);
        assert!(left, "the model says the raw form fits");
        left = heads_left_raw(left, &step(Suspect, false, false), None);
        assert!(left, "a step between readings changes nothing");
        assert!(
            !heads_left_raw(left, &step(Suspect, false, false), MISFIT),
            "the model says it no longer fits"
        );
        assert!(
            !heads_left_raw(left, &step(Suspect, true, false), FITS),
            "a sample asked for again"
        );
        assert!(
            !heads_left_raw(left, &step(Suspect, false, true), FITS),
            "a build decided"
        );
        assert!(
            !heads_left_raw(left, &step(Fits, false, false), FITS),
            "back to FITS"
        );
        assert!(
            !heads_left_raw(left, &step(Building, false, false), FITS),
            "building"
        );
    }
}

/// How many partitions' heads one look copies (`Maint::z_heads_look`): a
/// copy is a read of the index's file where its pages have gone, on the
/// thread every landing goes through.
pub(super) const HEADS_A_LOOK: usize = 4;

/// The end of a pin that has none (`Slot::upto`), and `RetireNode::born` of
/// what no pin with an end holds, whenever it was published: a published scan
/// snapshot. The slot it stood in (`State::snap`) is looked at only under a
/// pin with no end (`Reader::reach`).
pub(super) const REACHED_OPEN: u64 = u64::MAX;

/// The bit, past every epoch, of an end that holds the published forms
/// whenever they were published: a long scan's (`Reader::scan_ends`), which
/// walks them where they lie. And `RetireNode::born` of a form, which no
/// other end holds: a snapshot's handle looks at the slot it stood in
/// (`State::forms`) under a pin with no end (`Reader::reach`). What is kept of
/// them has a bound of its own (`Reader::held_forms_past`).
pub(super) const IN_PLACE: u64 = 1 << 63;

/// Whether a pin that ends at `upto` holds what was published at `born`.
#[inline(always)]
pub(super) fn end_reaches(upto: u64, born: u64) -> bool {
    born | (upto & IN_PLACE) <= upto
}

/// What a sweep asks of the pins: the reader table (`Readers`), or a
/// test's stand-in.
pub(super) trait PinTable {
    /// See `Readers::stands`.
    fn stands(&self, by: usize, at: u64, born: u64) -> bool;
    /// See `Readers::pins_for`.
    fn pins_for(&self, lowest: u64) -> Pins;
    /// A sweep whose every item waits for the pin that held it before.
    fn answered(&self) {}
    /// Who frees what a sweep's own thread is not to wait for.
    fn freer(&self) -> Option<&Freer> {
        None
    }
}

/// What a sweep of one list frees itself at most, in bytes, of the lists
/// that hand over (`RetireList::dear`, `State::hand_parts`): a
/// replaced state goes with a form for every block an unsealed key overlays,
/// each some frees of its own, and with the files of the segments merged
/// since, and the sweep is the end of a commit or a read.
pub(super) const FREED_HERE: usize = 1 << 20;

/// The least a form counts for toward it: a mark has no bytes, nor one the
/// writer's cache keeps any to give back, and each is a free all the same.
pub(super) const FREED_LEAST: usize = 256;

/// What one list has handed over and is not freed yet at most, in bytes
/// (`RetireList::given_bytes`), for a sweep to hand it more: past it a
/// sweep frees what it finds itself. The thread that frees also trims, for
/// as long as that takes, and nothing else holds what waits for it to any
/// bound: forms in memory, and in the files of segments and of their forms
/// room on the disk, which a store in one file grows by and keeps for what
/// it writes later.
pub(super) const GIVEN_MOST: usize = 32 << 20;

/// Whom a sweep hands what it is not to free itself (`RetireList::see_off`):
/// the trim thread, started by the first sweep that asks. Not where the
/// store has no threads of its own (`Options::publish_in_background`), nor
/// past the start of its close.
pub(super) struct Freer {
    /// From the store's making to its close.
    pub(super) open: crate::sync::AtomicBool,
    /// The store, and the trim's stride.
    pub(super) store: std::sync::OnceLock<(std::sync::Weak<Shared>, usize)>,
    /// What states handed over of themselves (`State::hand_parts`), and the
    /// block caches handles dropped (`Freer::take_tables`):
    /// `RetireList::given` alone, nothing being retired here.
    pub(super) states: RetireList<StateParts>,
}

impl Default for Freer {
    fn default() -> Freer {
        Freer {
            open: crate::sync::AtomicBool::new(false),
            store: std::sync::OnceLock::new(),
            states: RetireList::of_parts(),
        }
    }
}

impl Freer {
    pub(super) fn arm(&self, shared: &std::sync::Arc<Shared>, stride: usize) {
        let _ = self.store.set((std::sync::Arc::downgrade(shared), stride));
        self.open.store(true, AtomicOrdering::Release);
    }

    /// Whether a thread is there to free what is handed over, started if it
    /// was not; not where another thread has the lock of its start, which
    /// this one, a commit's maybe, does not wait for.
    #[cold]
    #[inline(never)]
    fn ready(&self) -> bool {
        let Some((shared, stride)) = self.store.get() else {
            return false;
        };
        let Some(shared) = shared.upgrade() else {
            return false;
        };
        if shared.trim_thread.get().is_none() {
            use std::sync::TryLockError::{Poisoned, WouldBlock};
            let slot = match shared.trimmer.try_lock() {
                Ok(slot) => slot,
                Err(Poisoned(e)) => e.into_inner(),
                Err(WouldBlock) => return false,
            };
            start_trim_thread(&shared, *stride, slot);
        }
        shared.trim_thread.get().is_some()
    }

    /// A handle's block cache of `bytes`, dropped whole and out of its
    /// counts, freed by the thread where it is more than a sweep frees itself
    /// (`FREED_HERE`), and here where it is not, where as much waits as may
    /// (`GIVEN_MOST`), or where there is no thread. What drops it is a commit
    /// or a read: the first put after scans of three million keys freed the
    /// blocks they had made inside itself, 13 to 29 ms.
    pub(super) fn take_tables(&self, tables: Vec<BlockTable>, bytes: usize) {
        let waits = self.states.given_bytes.load(AtomicOrdering::Relaxed);
        if bytes < FREED_HERE || waits >= GIVEN_MOST || !self.ready() {
            return;
        }
        let parts = StateParts {
            alone: bytes,
            forms: StateForms(Vec::new()),
            #[cfg(feature = "testing")]
            bytes,
            _segs: Vec::new(),
            tables,
        };
        self.states.hand(RetireNode::alone(parts), self);
    }

    /// Something has been put where the thread takes it: the thread woken,
    /// or `free` called where the store has begun to close, whose last look
    /// (`close`) may have come before. The put and that look are both
    /// read-modify-writes of the list's head: the later reads the earlier's,
    /// so the look finds what was put or this reads the store closed.
    pub(super) fn given(&self, free: impl FnOnce()) {
        if !self.open.load(AtomicOrdering::Acquire) {
            free();
            return;
        }
        let shared = self.store.get().and_then(|(s, _)| s.upgrade());
        if let Some(t) = shared.as_ref().and_then(|s| s.trim_thread.get()) {
            t.unpark();
        }
    }

    /// Nothing is handed over from here on but what its giver frees itself
    /// (`given`); `last` is the store's look at what was, the thread gone,
    /// and comes after the store says so.
    pub(super) fn close(&self, last: impl FnOnce()) {
        self.open.store(false, AtomicOrdering::Release);
        last();
    }

    /// `RetireList::leave`'s, in a forked child, which has not the thread.
    pub(super) fn leave(&self) {
        self.open.store(false, AtomicOrdering::Relaxed);
        self.states.leave();
    }
}

impl PinTable for Readers {
    #[inline]
    fn stands(&self, by: usize, at: u64, born: u64) -> bool {
        Readers::stands(self, by, at, born)
    }
    #[inline]
    fn pins_for(&self, lowest: u64) -> Pins {
        Readers::pins_for(self, lowest)
    }
    fn answered(&self) {
        self.block_hits.fetch_add(1, AtomicOrdering::Relaxed);
    }
    fn freer(&self) -> Option<&Freer> {
        Some(&self.freer)
    }
}

/// Things replaced in what readers follow, each with the epoch it was
/// published at and the first epoch no reader pinned at or after can reach
/// it by, freed once no pin can reach it: none stands from before the
/// second epoch but a snapshot's that ends short of the first
/// (`Pins::holds`). Any thread
/// pushes and any thread sweeps, and none of them waits: a push is one
/// compare-and-swap onto the head, and a sweep takes the whole list with
/// one swap, frees what no pinned reader can reach, or hands it to who
/// does (`Freer`), and puts the rest back the same way. Two sweeps at once split the list between them, and what
/// one holds the other does not see; nothing is freed early, because only
/// a sweep that took an item decides it, and nothing is left behind,
/// because a sweep says that it came before it takes the list and reads
/// what the others said after it puts back what it kept (`asks`).
pub(super) struct RetireList<T> {
    pub(super) head: crate::sync::AtomicPtr<RetireNode<T>>,
    /// The sweeps that found the list in another sweep's hands, with
    /// something retired, and left their part to that sweep's look again
    /// (`asks`): what a test reads to tell a release whose sweep handed
    /// off from one that swept nothing (`Db::retired_found_taken`).
    pub(super) found_taken: crate::sync::AtomicU64,
    /// Items in the list or in a sweep's hands: for a caller to tell
    /// there is nothing to sweep without taking the list.
    pub(super) len: crate::sync::AtomicUsize,
    /// The sweeps so far, each counted before it takes the list. A sweep
    /// keeps an item on the word of the pins it read, and a reader that
    /// leaves after that read sweeps for itself: where its sweep found
    /// the list in the first one's hands it freed nothing, the first put
    /// the item back behind it, and the item stood until whatever sweep
    /// came next, which in a store gone quiet is none. A state a landing
    /// replaced stood so past a settle, held by nobody: the segment
    /// work's thread, leaving an operation of its loop, had read the
    /// writer's pin as the writer's own leave came (`tests/db.rs`,
    /// `a_reader_handle_sees_what_its_isolation_says`, once in a gate).
    /// So a sweep that put anything back reads this word after, and
    /// sweeps again where another sweep was counted meanwhile: that one
    /// counted itself after its reader's unpin, so the pins read again are
    /// read past the unpin. Each side writes and then reads what the other
    /// wrote, the store-buffering shape, so this word and the head's swap
    /// and splice are sequentially consistent. What orders it is the
    /// head's: the holder's splice reads the later sweep's take of the list,
    /// and so its count before it. This word's read after the put back
    /// weakened alone passes the sweeps' model, and the later sweep's count
    /// and take weakened fail it (`scripts/loom.sh`'s red input
    /// `later-sweep`).
    pub(super) asks: crate::sync::AtomicU64,
    /// A pin that held every item the last sweep put back, by its slot and
    /// its epoch (`kept_pin`); `KEPT_BY_NONE` where there was no one such
    /// pin. A sweep that finds it standing (`RetireList::kept_stands`)
    /// leaves the list as it is: read whole at every operation's end, a list
    /// a long read holds cost each operation what every publish since the
    /// read began had left in it. A sweep counted beside another says none,
    /// since it has a part of the list.
    pub(super) kept_by: crate::sync::AtomicU64,
    /// What the pin has to be to be believed. `whole` asks for one that holds
    /// what comes too, as one with no end does (`Slot::upto`): what is
    /// retired after is retired past it, so while it stands so there is
    /// nothing in the list to free, but
    /// for an item it does not hold that came late to the list: that one
    /// waits for the pin to go, whose holder sweeps. For another pin with an
    /// end it is the latest epoch an item kept was published at, and how many
    /// the sweep put back (`kept_list`), since the end says nothing of an
    /// item that has come since: the list is left while it is as long. As
    /// many are the same ones: an item goes by a sweep, past the pin that
    /// held it, or by `take_back`, which unsays this.
    ///
    /// Two words, which two sweeps may write one of each. Whatever pin they
    /// name is asked for as it stands when it is believed; and two sweeps
    /// that each have a part of the list each name a length short of it,
    /// until the one counted first has read the list again.
    ///
    /// Where more pins than one keep it, the length alone is said, and a
    /// sweep that finds as many, each held as it was, puts them back as it
    /// took them (`RetireList::kept_apart`).
    pub(super) kept_to: crate::sync::AtomicU64,
    /// The least end of a pin that holds whatever comes to the list while it
    /// stands: none at all (`REACHED_OPEN`), and for the replaced forms a long
    /// scan's too (`IN_PLACE`), beside which the list is left as beside a
    /// read, however many forms a commit replaces.
    pub(super) whole: u64,
    /// Told of an item a sweep finds no pin holds but snapshots' with an
    /// end (`Pins::ended`): what a snapshot does not read of it is given up
    /// there (`RetireList::of_states`).
    pub(super) alone: fn(&T),
    /// The bytes an item keeps, where the list is held to them
    /// (`RetireList::of_forms`), and what the items keep together: added
    /// at the push and taken off as each goes.
    pub(super) weight: fn(&T) -> usize,
    /// The word of what an item keeps that says which item its bytes are
    /// counted with, and the item's own name there (`CountedBy`): the one
    /// retired last of those that keep one thing, which every pin that holds
    /// another of them holds too. None for an item that keeps its bytes
    /// alone.
    pub(super) counted_by: fn(&T) -> Option<(&CountedBy, usize)>,
    pub(super) bytes: std::sync::Arc<AtomicUsize>,
    /// What no pin holds, handed over to be freed (`Freer`): out of `len`,
    /// and in `bytes` until it is.
    pub(super) given: crate::sync::AtomicPtr<RetireNode<T>>,
    /// What of `bytes` is there: garbage, and no pin's to hold. And of a
    /// list that is not weighed, what its items there say of themselves
    /// (`RetireList::bulk`).
    pub(super) given_bytes: AtomicUsize,
    /// The bytes an item handed over keeps until it is freed, of a list
    /// whose items are held to a bound there alone (`GIVEN_MOST`) and not
    /// weighed (`RetireList::weight`): the same whenever it is asked.
    pub(super) bulk: fn(&T) -> usize,
    /// How many were handed over and are not let go of yet, in `given` or in
    /// the hands of who frees them: what a settle waits for
    /// (`Shared::let_go`). Added to ahead of the hand-over and taken from
    /// past the frees.
    pub(super) given_len: crate::sync::AtomicUsize,
    /// The bytes freeing an item gives back, of a list whose items are
    /// handed over (`RetireList::dear`).
    pub(super) cost: fn(&T) -> usize,
    /// What of an item is handed over by itself, before the item is freed
    /// where it was found (`State::hand_parts`).
    pub(super) part: fn(&mut T, &Freer, &mut usize),
    /// Of a list that is weighed: the pin, by its slot and its epoch, of the
    /// operation that retired last (`RetireList::retired_in`), what the list
    /// kept from before it, and what of the bytes the last sweep left is held
    /// by others than the operation it was retired in: all of them once that
    /// pin is gone, and until then what was there before it.
    pub(super) op_slot: AtomicUsize,
    pub(super) op_at: AtomicU64,
    pub(super) before: AtomicUsize,
    pub(super) held: std::sync::Arc<AtomicUsize>,
    /// A test's hold (`Reader::hold_sweep_taken`): a sweep on the upkeep
    /// thread waits with the list taken, past its read of the pins and
    /// before it frees or puts anything back, while `TAKEN_HOLD` is set;
    /// `TAKEN_HOLDING` says one waits.
    #[cfg(feature = "testing")]
    pub(super) taken_hold: std::sync::atomic::AtomicU8,
}

/// `RetireList::taken_hold`'s bits.
#[cfg(feature = "testing")]
pub(super) const TAKEN_HOLD: u8 = 1;
#[cfg(feature = "testing")]
pub(super) const TAKEN_HOLDING: u8 = 2;

#[cfg(feature = "testing")]
thread_local! {
    /// Whether this thread is a store's upkeep thread, the one whose
    /// sweeps `RetireList::taken_hold` holds.
    pub(super) static ON_UPKEEP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// A test's: the retired items this thread's sweeps read.
    pub(super) static SWEPT_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A test's: the freed states whose parts this thread weighed.
    pub(super) static PARTS_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A test's: the published forms this thread freed, a replaced state's
    /// and those replaced in place.
    pub(super) static FORMS_FREED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) struct RetireNode<T> {
    /// The epoch the item was published at, or one before it, or, of what a
    /// word named that is replaced in place, `REACHED_OPEN` or `IN_PLACE`: a
    /// pin that ends short of it (`Slot::upto`) cannot reach the item
    /// (`end_reaches`).
    pub(super) born: u64,
    pub(super) epoch: u64,
    /// The pin the last sweep found holding the item, by its slot and its
    /// epoch, `usize::MAX` as the slot before the first: while it stands
    /// (`Readers::stands`) the item is held, and a sweep of nothing but
    /// such items walks no slot.
    pub(super) by: (usize, u64),
    /// Whether that pin stood at the look of the sweep in progress.
    pub(super) stood: bool,
    /// Whether that pin had an end as it was found (`Slot::upto`).
    pub(super) ended: bool,
    /// Held to be dropped, or taken back (`RetireList::take_back`).
    pub(super) _item: T,
    pub(super) next: *mut RetireNode<T>,
}

/// How many low bits of `RetireList::kept_by` are the slot, and of
/// `RetireList::kept_to` the length; an epoch lies above them.
const KEPT_BITS: u32 = 16;
const KEPT_LOW: u64 = (1 << KEPT_BITS) - 1;

/// `RetireList::kept_by` of no pin.
pub(super) const KEPT_BY_NONE: u64 = u64::MAX;

/// `low` and `epoch` as one word below `IN_PLACE`, or all ones where either
/// has no room there.
fn kept_word(epoch: u64, low: usize) -> u64 {
    if low as u64 >= KEPT_LOW || epoch >= IN_PLACE >> KEPT_BITS {
        return u64::MAX;
    }
    epoch << KEPT_BITS | low as u64
}

/// `RetireList::kept_by` of the pin of a slot at an epoch.
pub(super) fn kept_pin((slot, at): (usize, u64)) -> u64 {
    kept_word(at, slot)
}

/// `RetireList::kept_to` of a list of `len` items, the last published at
/// `born`, or `REACHED_OPEN` where the word has no room for it.
pub(super) fn kept_list(born: u64, len: usize) -> u64 {
    kept_word(born, len)
}

impl<T> RetireNode<T> {
    /// A chain of `item` alone, its epochs still to be set.
    pub(super) fn alone(item: T) -> *mut RetireNode<T> {
        Box::into_raw(Box::new(RetireNode {
            born: 0,
            epoch: 0,
            by: (usize::MAX, 0),
            stood: false,
            ended: false,
            _item: item,
            next: std::ptr::null_mut(),
        }))
    }
}

impl RetireList<Box<State>> {
    /// The replaced states' list. One held by pins with an end alone, a
    /// snapshot's among them, gives up the tables it lists for the upkeep's
    /// look (`State::replaced`), which an operation of the writer or its
    /// upkeep reads, under a pin with no end, and no other does.
    pub(super) fn of_states() -> RetireList<Box<State>> {
        let mut l: RetireList<Box<State>> = RetireList::new();
        l.alone = |st| st.replaced().clear();
        l.part = |st, freer, room| st.hand_parts(freer, room);
        l
    }
}

impl RetireList<RetiredForm> {
    /// The replaced forms' list, which counts their bytes for the writer to
    /// hold them to (`Reader::held_forms_past`).
    /// `own` has the store's counts of them (`StoreBytes::forms_kept`,
    /// `StoreBytes::forms_held`).
    pub(super) fn of_forms(own: &StoreBytes) -> RetireList<RetiredForm> {
        let mut l: RetireList<RetiredForm> = RetireList::new();
        l.whole = IN_PLACE;
        // SAFETY: the list's own until it drops it.
        l.weight = |f| unsafe { &*f.0 }.bytes;
        // SAFETY: as above.
        l.counted_by = |f: &RetiredForm| Some((unsafe { &*f.0 }.form.counted_by()?, f.0 as usize));
        l.cost = |f| {
            // SAFETY: as above.
            let f = unsafe { &*f.0 };
            // The writer's cache may share the block, and keep it.
            if std::sync::Arc::strong_count(&f.form) > 1 {
                return FREED_LEAST;
            }
            f.bytes.max(FREED_LEAST)
        };
        l.bytes = own.forms_kept.clone();
        l.held = own.forms_held.clone();
        l
    }

    /// Said ahead of a push, by the thread that has the writer's upkeep: the
    /// operation pinned at `slot` retires.
    pub(super) fn retired_in(&self, slot: usize, readers: &Readers) {
        let at = readers.slots[slot].epoch.load(AtomicOrdering::Relaxed);
        let was = (
            self.op_slot.load(AtomicOrdering::Relaxed),
            self.op_at.load(AtomicOrdering::Relaxed),
        );
        if was != (slot, at) {
            let kept = self.waiting();
            self.before.store(kept, AtomicOrdering::Relaxed);
            self.op_slot.store(slot, AtomicOrdering::Relaxed);
            self.op_at.store(at, AtomicOrdering::Relaxed);
        }
    }
}

impl RetireList<RetiredZ> {
    /// The form files' list: the last hold of one unmaps its file, unlinked
    /// by then or not. One handed over is not taken back (`z_take_back`),
    /// and is attached from its name again.
    pub(super) fn of_files() -> RetireList<RetiredZ> {
        let mut l: RetireList<RetiredZ> = RetireList::new();
        // SAFETY: the list's own until it drops it.
        l.cost = |r| unsafe { &*r.z }.file_bytes() as usize;
        // Too high for a file another cell holds, whose hold alone goes.
        l.bulk = l.cost;
        l
    }
}

impl RetireList<StateParts> {
    /// What states handed over of themselves (`Freer::states`).
    fn of_parts() -> RetireList<StateParts> {
        let mut l: RetireList<StateParts> = RetireList::new();
        l.bulk = |p| p.alone;
        l
    }
}

impl<T> RetireList<T> {
    /// The list emptied and nothing of it freed, by stores to its own words
    /// alone: what a child is left with as it is forked.
    pub(super) fn leave(&self) {
        self.head
            .store(std::ptr::null_mut(), AtomicOrdering::Relaxed);
        self.given
            .store(std::ptr::null_mut(), AtomicOrdering::Relaxed);
        self.len.store(0, AtomicOrdering::Relaxed);
        self.given_len.store(0, AtomicOrdering::Relaxed);
        // What a weighed list counts, its items' own words count with
        // (`CountedBy`), and those are left as they are.
        if self.bytes.load(AtomicOrdering::Relaxed) == 0 {
            self.given_bytes.store(0, AtomicOrdering::Relaxed);
        }
    }

    pub(super) fn new() -> RetireList<T> {
        RetireList {
            alone: |_| {},
            weight: |_| 0,
            counted_by: |_| None,
            bytes: Default::default(),
            given: crate::sync::AtomicPtr::new(std::ptr::null_mut()),
            given_bytes: AtomicUsize::new(0),
            bulk: |_| 0,
            given_len: crate::sync::AtomicUsize::new(0),
            cost: |_| 0,
            part: |_, _, _| {},
            op_slot: AtomicUsize::new(usize::MAX),
            op_at: AtomicU64::new(0),
            before: AtomicUsize::new(0),
            held: Default::default(),
            head: crate::sync::AtomicPtr::new(std::ptr::null_mut()),
            found_taken: crate::sync::AtomicU64::new(0),
            len: crate::sync::AtomicUsize::new(0),
            asks: crate::sync::AtomicU64::new(0),
            kept_by: crate::sync::AtomicU64::new(KEPT_BY_NONE),
            kept_to: crate::sync::AtomicU64::new(REACHED_OPEN),
            whole: REACHED_OPEN,
            #[cfg(feature = "testing")]
            taken_hold: std::sync::atomic::AtomicU8::new(0),
        }
    }

    /// The test's hold of a sweep with the list taken
    /// (`Reader::hold_sweep_taken`): on the upkeep thread, while set.
    #[cfg(feature = "testing")]
    pub(super) fn taken_held(&self) {
        let h = &self.taken_hold;
        if h.load(AtomicOrdering::Acquire) & TAKEN_HOLD == 0 || !ON_UPKEEP.with(|t| t.get()) {
            return;
        }
        h.fetch_or(TAKEN_HOLDING, AtomicOrdering::AcqRel);
        // A spin: a test holds it across a few of its own steps, and lifts
        // it on every way out (`tests/db.rs`, `LiftHolds`).
        while h.load(AtomicOrdering::Acquire) & TAKEN_HOLD != 0 {
            std::hint::spin_loop();
        }
        h.fetch_and(!TAKEN_HOLDING, AtomicOrdering::AcqRel);
    }

    pub(super) fn len(&self) -> usize {
        self.len.load(AtomicOrdering::Relaxed)
    }

    /// The length read sequentially consistent: by a thread about to go
    /// quiet, after raising the flag a retirement reads (`Shared::owe`),
    /// and by a snapshot's release after its unpin
    /// (`Readers::unpin_snapshot`), each the second access of its half of
    /// a store-buffering pair whose other half begins with the push.
    pub(super) fn len_quiet(&self) -> usize {
        self.len.load(AtomicOrdering::SeqCst)
    }

    /// Whether the list holds an item, and no sweep has it: for a test that is
    /// to take it, which asks for no sweep by looking.
    #[cfg(test)]
    pub(super) fn stands(&self) -> bool {
        !self.head.load(AtomicOrdering::Acquire).is_null()
    }

    /// `f` on every item, those handed over to be freed among them, for
    /// `Reader::memory_census`: the list is taken
    /// as a sweep takes it, walked, and put back whole, so a sweep or a
    /// push meanwhile finds the list empty or adds to its front, and
    /// nothing is freed that a sweep would not have. The list is swept
    /// after, as `take_back`'s is: a sweep that found it taken left its part,
    /// and in a store at rest no other comes. The trim thread that comes
    /// while what was handed over is in these hands makes its look without
    /// it, and is woken to free it after.
    pub(super) fn census(&self, pins: &impl PinTable, mut f: impl FnMut(&T)) {
        for head in [&self.given, &self.head] {
            let first = head.swap(std::ptr::null_mut(), AtomicOrdering::Acquire);
            if first.is_null() {
                continue;
            }
            let (mut last, mut q) = (first, first);
            while !q.is_null() {
                // SAFETY: taken off the list by the swap, so this walk's
                // alone.
                unsafe {
                    f(&(*q)._item);
                    last = q;
                    q = (*q).next;
                }
            }
            RetireList::splice_onto(head, first, last);
            // The thread that frees may have looked meanwhile, as a sweep
            // may have.
            if std::ptr::eq(head, &self.given) {
                if let Some(freer) = pins.freer() {
                    freer.given(|| self.free_given());
                }
            }
        }
        self.sweep(pins);
    }

    /// An item that waits here and that `want` says is wanted again, taken
    /// out for its caller to publish as it was: what a held snapshot keeps
    /// serves again, where a second beside it would wait for the snapshot
    /// in its turn. Only one retired as published at `born`, which is what
    /// its caller will retire it by again: the readers that held it hold it
    /// still, since it is retired at a later epoch than before and by the
    /// same birth. By a later one, a pin that ends between the two births
    /// would hold it no more. The list is swept after,
    /// since a sweep that came while it was in these hands left its part
    /// (`asks`).
    #[cold]
    #[inline(never)]
    pub(super) fn take_back(
        &self,
        pins: &impl PinTable,
        born: u64,
        want: impl Fn(&T) -> bool,
    ) -> Option<T> {
        if self.len() == 0 {
            return None;
        }
        let mut p = self.head.swap(std::ptr::null_mut(), AtomicOrdering::SeqCst);
        // With one gone and one come the list is as long and another list
        // (`kept_to`).
        self.kept_to.store(REACHED_OPEN, AtomicOrdering::Relaxed);
        let mut found = None;
        while !p.is_null() {
            // SAFETY: taken off the list by the swap, so this call's alone.
            let n = unsafe { &*p };
            let next = n.next;
            if found.is_none() && n.born == born && want(&n._item) {
                // SAFETY: made by `push`, and in nobody else's hands.
                let item = unsafe { Box::from_raw(p) }._item;
                let bytes = self.count_off(&item);
                self.bytes.fetch_sub(bytes, AtomicOrdering::Relaxed);
                found = Some(item);
                self.len.fetch_sub(1, AtomicOrdering::Relaxed);
            } else {
                self.splice(p, p);
            }
            p = next;
        }
        self.sweep(pins);
        found
    }

    /// An item's bytes counted (`RetireList::weight`), ahead of its push:
    /// with it from here on where an item before it that keeps the same thing
    /// has them counted already (`RetireList::counted_by`), and as waiting
    /// for a pin again where that one was handed over.
    #[inline]
    fn weigh(&self, item: &T) {
        let bytes = (self.weight)(item);
        if bytes == 0 {
            return;
        }
        let was = match (self.counted_by)(item) {
            Some((by, me)) => by.0.swap(me, AtomicOrdering::AcqRel),
            None => 0,
        };
        if was == 0 {
            self.bytes.fetch_add(bytes, AtomicOrdering::Relaxed);
        } else if was & COUNT_GIVEN != 0 {
            self.given_bytes.fetch_sub(bytes, AtomicOrdering::Relaxed);
        }
    }

    /// The bytes counted with an item that waits in the list: none where a
    /// later one has them.
    #[inline]
    fn weighs(&self, item: &T) -> usize {
        match (self.counted_by)(item) {
            Some((by, me)) if by.0.load(AtomicOrdering::Relaxed) != me => 0,
            _ => (self.weight)(item),
        }
    }

    /// The bytes that go as an item is freed, or is taken out of the list:
    /// none where a later one has them, and counted with nothing after.
    #[inline]
    fn count_off(&self, item: &T) -> usize {
        let bytes = (self.weight)(item);
        let Some((by, me)) = (self.counted_by)(item).filter(|_| bytes > 0) else {
            return bytes;
        };
        // This item's word, whether it was handed over or not: whoever hands
        // it over is done with it by now.
        let at = by.0.load(AtomicOrdering::Relaxed);
        let (all, one) = (AtomicOrdering::AcqRel, AtomicOrdering::Relaxed);
        let ours = at & !COUNT_GIVEN == me;
        match ours && by.0.compare_exchange(at, 0, all, one).is_ok() {
            true => bytes,
            false => 0,
        }
    }

    /// An item's bytes counted as handed over (`RetireList::given_bytes`),
    /// but where a later one has them: ahead of the word that says so, from
    /// which on such a one takes them back.
    fn count_given(&self, item: &T) {
        let bulk = (self.bulk)(item);
        self.given_bytes.fetch_add(bulk, AtomicOrdering::Relaxed);
        let bytes = (self.weight)(item);
        if bytes == 0 {
            return;
        }
        self.given_bytes.fetch_add(bytes, AtomicOrdering::Relaxed);
        let Some((by, me)) = (self.counted_by)(item) else {
            return;
        };
        let (all, one) = (AtomicOrdering::AcqRel, AtomicOrdering::Relaxed);
        let given = by.0.compare_exchange(me, me | COUNT_GIVEN, all, one);
        if given.is_err() {
            self.given_bytes.fetch_sub(bytes, AtomicOrdering::Relaxed);
        }
    }

    /// `item`, published at `born` or after it, which no reader pinned at
    /// `epoch` or later can reach.
    pub(super) fn push(&self, born: u64, epoch: u64, item: T) {
        self.weigh(&item);
        let node = RetireNode::alone(item);
        // SAFETY: just made, and not published yet.
        unsafe { ((*node).born, (*node).epoch) = (born, epoch) };
        // Sequentially consistent: the first access of the retirement's
        // half of two store-buffering pairs, whose second is its read of
        // the quiet side's flag (`Shared::owe`) or the quiet sweep's read of
        // the pins (`Readers::read_in_flight`); the other halves, the flag
        // and the length read after it, and a snapshot's release
        // (`Readers::unpin_snapshot`). The language model needs it so;
        // a mutant that weakens it to relaxed survives the loom group and
        // could not be shown on the processors: the sweep that follows
        // every push makes sequentially consistent read-modify-writes
        // (`asks`, the head's swap), a fence under loom's mapping
        // (`crate::sync`), a full barrier on x86-64, and on ARM a
        // store-release no later load-acquire passes.
        self.len.fetch_add(1, AtomicOrdering::SeqCst);
        self.splice(node, node);
    }

    /// The chain `first..=last` put on the front of the list.
    pub(super) fn splice(&self, first: *mut RetireNode<T>, last: *mut RetireNode<T>) {
        RetireList::splice_onto(&self.head, first, last);
    }

    fn splice_onto(
        at: &crate::sync::AtomicPtr<RetireNode<T>>,
        first: *mut RetireNode<T>,
        last: *mut RetireNode<T>,
    ) {
        let mut head = at.load(AtomicOrdering::Relaxed);
        loop {
            // SAFETY: the chain is this call's until the swap below
            // publishes it.
            unsafe { (*last).next = head };
            // Sequentially consistent, for the sweep that reads `asks`
            // after it.
            match at.compare_exchange_weak(
                head,
                first,
                AtomicOrdering::SeqCst,
                AtomicOrdering::Relaxed,
            ) {
                Ok(_) => return,
                Err(now) => head = now,
            }
        }
    }

    /// The chain from `first`, items no pin holds, freed: by this thread
    /// where it is little or that one is far behind (`GIVEN_MOST`), and
    /// otherwise by the one that is there for it. Where it looks little, it
    /// is asked again without the items that give nothing back
    /// (`RetireList::free_earlier`): until those are gone, what they share
    /// with a later one looks held by another.
    fn see_off(&self, mut first: *mut RetireNode<T>, pins: &impl PinTable) {
        let freer = pins.freer();
        let freer = freer.filter(|f| f.open.load(AtomicOrdering::Acquire));
        if let Some(f) = freer {
            let waits = self.given_bytes.load(AtomicOrdering::Relaxed);
            let much = waits < GIVEN_MOST
                && (self.dear(first) || self.free_earlier(&mut first) && self.dear(first));
            if much && f.ready() {
                self.hand(first, f);
                return;
            }
        }
        self.free(first, freer, &AtomicUsize::new(0));
    }

    /// The items of the chain from `first` that a later one has the bytes of
    /// (`RetireList::counted_by`) freed, which gives nothing back while that
    /// one stands, and the rest left as the chain; whether there were any.
    #[cold]
    #[inline(never)]
    fn free_earlier(&self, first: &mut *mut RetireNode<T>) -> bool {
        let mut earlier = std::ptr::null_mut();
        let mut at: *mut *mut RetireNode<T> = first;
        // SAFETY: the caller's chain, off the list, whose nodes are its alone;
        // `at` is where the chain names the node looked at.
        unsafe {
            while let Some(node) = (*at).as_mut() {
                let by = (self.counted_by)(&node._item);
                let by = by.map(|(by, me)| (by.0.load(AtomicOrdering::Relaxed), me));
                if by.is_some_and(|(by, me)| by != 0 && by != me) {
                    let p = *at;
                    *at = node.next;
                    node.next = earlier;
                    earlier = p;
                } else {
                    at = &mut node.next;
                }
            }
        }
        self.free(earlier, None, &AtomicUsize::new(0));
        !earlier.is_null()
    }

    /// Whether freeing the chain from `first` is more than a sweep does
    /// itself (`FREED_HERE`).
    fn dear(&self, first: *mut RetireNode<T>) -> bool {
        let (mut p, mut bytes) = (first, 0usize);
        while !p.is_null() && bytes < FREED_HERE {
            // SAFETY: the caller's chain, off the list.
            let node = unsafe { &*p };
            bytes = bytes.saturating_add((self.cost)(&node._item));
            p = node.next;
        }
        bytes >= FREED_HERE
    }

    /// The chain from `first` handed over.
    #[cold]
    #[inline(never)]
    pub(super) fn hand(&self, first: *mut RetireNode<T>, freer: &Freer) {
        let (mut last, mut n) = (first, 1);
        // Counted before the thread can free it.
        // SAFETY: the caller's chain, off the list, until the splice.
        unsafe {
            self.count_given(&(*last)._item);
            while let Some(next) = (*last).next.as_mut() {
                last = next;
                self.count_given(&(*last)._item);
                n += 1;
            }
        }
        self.given_len.fetch_add(n, AtomicOrdering::Relaxed);
        RetireList::splice_onto(&self.given, first, last);
        freer.given(|| self.free_given());
    }

    /// What was handed over, freed.
    pub(super) fn free_given(&self) {
        let first = self
            .given
            .swap(std::ptr::null_mut(), AtomicOrdering::SeqCst);
        let (mut p, mut n) = (first, 0);
        while !p.is_null() {
            // SAFETY: taken off the list by the swap, so this call's alone.
            let node = unsafe { &mut *p };
            let next = std::mem::replace(&mut node.next, std::ptr::null_mut());
            let bulk = (self.bulk)(&node._item);
            self.free(p, None, &self.given_bytes);
            self.given_bytes.fetch_sub(bulk, AtomicOrdering::Relaxed);
            p = next;
            n += 1;
        }
        // Released, so that whoever reads none left finds them let go of.
        self.given_len.fetch_sub(n, AtomicOrdering::Release);
    }

    /// The chain from `p`, which no pin holds, freed, one after another:
    /// what two items hold goes with the later, which has it alone by then
    /// and hands it to `freer` where there is one (`RetireList::part`).
    /// `of` is the count the bytes come off beside the list's.
    fn free(&self, mut p: *mut RetireNode<T>, freer: Option<&Freer>, of: &AtomicUsize) {
        let mut room = FREED_HERE;
        while !p.is_null() {
            // SAFETY: made by `push`, taken off the list by one swap, and in
            // nobody else's hands.
            let mut node = unsafe { Box::from_raw(p) };
            p = node.next;
            let bytes = self.count_off(&node._item);
            if let Some(f) = freer {
                (self.part)(&mut node._item, f, &mut room);
            }
            drop(node);
            if bytes > 0 {
                self.bytes.fetch_sub(bytes, AtomicOrdering::Relaxed);
                of.fetch_sub(bytes, AtomicOrdering::Relaxed);
            }
        }
    }

    /// See off every item no pin of `pins` can reach (`Pins::holds`,
    /// `see_off`), and keep the rest, each with the pin that holds it. The
    /// list is taken
    /// before the pins are read, never after: an item another thread retired between a read of the pins
    /// and the taking was judged against pins read before its retirement
    /// bumped the epoch, and a reader pinned at the epoch before, holding
    /// what the item is, was one those pins could miss. Taken first, every
    /// item's bump precedes the read of the pins, which is what the pin
    /// protocol (`Readers::pin`) asks of a sweep. An empty list asks
    /// nothing, and so does one whose every item waits for a pin that
    /// stands as the last sweep found it (`RetireNode::by`): under a
    /// snapshot held, the writer's every operation ends in such a sweep.
    /// `pins_for` is where the sweep's barrier is: it is told the lowest
    /// tag of the items no such pin holds, so it can answer without one
    /// when a pin with no end is below that tag (`Readers::pins_for`).
    ///
    /// A list whose every item one pin holds is not taken while that pin
    /// stands (`kept_by`). Asked after this sweep is counted, as
    /// the pins are read after it: of two leaves that each read the other's
    /// pin standing, the one counted later reads the other's unpin.
    pub(super) fn sweep(&self, pins: &impl PinTable) {
        self.sweep_taking(pins, |_| false, false);
    }

    /// Whether the pin the last sweep kept everything by stands still, and
    /// holds the list as it is now (`kept_by`).
    #[inline]
    pub(super) fn kept_stands(&self, pins: &impl PinTable) -> bool {
        let by = self.kept_by.load(AtomicOrdering::Relaxed);
        if by == KEPT_BY_NONE {
            return false;
        }
        let to = self.kept_to.load(AtomicOrdering::Relaxed);
        let (slot, at) = ((by & KEPT_LOW) as usize, by >> KEPT_BITS);
        if to >= IN_PLACE {
            return pins.stands(slot, at, to);
        }
        pins.stands(slot, at, to >> KEPT_BITS) && to & KEPT_LOW == self.len() as u64
    }

    /// Whether `took` items, each held as the last sweep left it, are what
    /// that sweep put back and weigh nothing: read again they say what it
    /// said, and go back as they came. Asked where no one pin answers for
    /// them (`kept_by`), so of what several keep between them.
    #[inline]
    fn kept_apart(&self, took: usize) -> bool {
        took > 1 && self.kept_to.load(AtomicOrdering::Relaxed) == took as u64 && self.waiting() == 0
    }

    /// Whether the pin the last sweep kept everything by stands still:
    /// nothing in the list is to be freed (`kept_by`), and what it
    /// weighs is said as a sweep that read it would. A sweep a
    /// test is to hold with the list taken takes it.
    fn all_held(&self, pins: &impl PinTable) -> bool {
        #[cfg(feature = "testing")]
        if self.taken_hold.load(AtomicOrdering::Acquire) & TAKEN_HOLD != 0
            && ON_UPKEEP.with(|t| t.get())
        {
            return false;
        }
        let stands = self.kept_stands(pins);
        // What it keeps is held by others than the operation in progress but
        // for what that one retired (`RetireList::held`).
        let weighed = self.waiting();
        if stands && weighed > 0 {
            let others = match self.begun(pins) {
                u64::MAX => weighed,
                _ => self.before.load(AtomicOrdering::Relaxed),
            };
            self.held
                .store(others.min(weighed), AtomicOrdering::Relaxed);
        }
        stands
    }

    /// `sweep`, and whether an item `holds` may be left: one this sweep
    /// kept, or whatever another sweep has in its hands.
    pub(super) fn sweep_holding(
        &self,
        pins: &impl PinTable,
        holds: impl FnMut(&T) -> bool,
    ) -> bool {
        self.sweep_taking(pins, holds, true)
    }

    /// The bytes of what waits in the list: what a sweep handed over waits
    /// for no pin, and is in `bytes` until the trim thread has freed it.
    /// That is read first: freed between the two, it is in neither, and the
    /// other way round it would be counted as a pin's.
    pub(super) fn waiting(&self) -> usize {
        let given = self.given_bytes.load(AtomicOrdering::Relaxed);
        (self.bytes.load(AtomicOrdering::Relaxed)).saturating_sub(given)
    }

    /// The epoch the operation that retired last is pinned at, or
    /// `u64::MAX` once it has ended.
    fn begun(&self, pins: &impl PinTable) -> u64 {
        let at = self.op_at.load(AtomicOrdering::Relaxed);
        match self.op_slot.load(AtomicOrdering::Relaxed) {
            usize::MAX => u64::MAX,
            slot if pins.stands(slot, at, REACHED_OPEN) => at,
            _ => u64::MAX,
        }
    }

    /// The sweep, which takes the list whatever holds it where it is to be
    /// asked of (`asked`).
    fn sweep_taking(
        &self,
        pins: &impl PinTable,
        mut holds: impl FnMut(&T) -> bool,
        asked: bool,
    ) -> bool {
        // Nothing retired, in the list or in a sweep's hands: acquired, so
        // that whoever asks for a trim on it asks past what was handed over.
        if self.len.load(AtomicOrdering::Acquire) == 0 {
            return false;
        }
        // Said before the list is taken, and so after the unpin this sweep
        // follows (`asks`).
        let mut said = self.asks.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        if !asked && self.all_held(pins) {
            pins.answered();
            return false;
        }
        loop {
            let mut p = self.head.swap(std::ptr::null_mut(), AtomicOrdering::SeqCst);
            if p.is_null() {
                // In the hands of a sweep that reads `asks` once it has
                // put back what it keeps, or being pushed by a thread
                // that sweeps after.
                self.found_taken.fetch_add(1, AtomicOrdering::Relaxed);
                return true;
            }
            let mut lowest = u64::MAX;
            let (mut q, mut end, mut took) = (p, p, 0);
            while !q.is_null() {
                #[cfg(test)]
                SWEPT_READ.with(|n| n.set(n.get() + 1));
                // SAFETY: taken off the list by the swap, so this sweep's
                // alone.
                let n = unsafe { &mut *q };
                n.stood = pins.stands(n.by.0, n.by.1, n.born);
                if !n.stood {
                    lowest = lowest.min(n.epoch);
                }
                (end, took) = (q, took + 1);
                q = n.next;
            }
            let found = (lowest != u64::MAX).then(|| pins.pins_for(lowest));
            if found.is_none() {
                pins.answered();
            }
            #[cfg(feature = "testing")]
            self.taken_held();
            if found.is_none() && !asked && self.kept_apart(took) {
                self.splice(p, end);
                let now = self.asks.load(AtomicOrdering::SeqCst);
                if now == said {
                    return false;
                }
                said = now;
                continue;
            }
            let (mut first, mut last) = (std::ptr::null_mut(), std::ptr::null_mut());
            let (mut gone, mut freed) = (std::ptr::null_mut(), 0);
            let (mut kept, mut held) = (0, false);
            // The epoch the operation that retired last is pinned at while it
            // goes on: what is tagged past it, it retired.
            let weighed = self.waiting();
            let begun = if weighed > 0 {
                self.begun(pins)
            } else {
                u64::MAX
            };
            let mut others = 0;
            // Of what is kept, the lowest tag, and the pin of the lowest
            // epoch that holds what comes too (`whole`), with the pin asked
            // of last.
            let (mut low, mut open) = (u64::MAX, (usize::MAX, u64::MAX));
            let mut asked_of = open;
            // And how often the pin was another than the item's before, and
            // the latest birth, and how many a pin with an end holds.
            let (mut pins_met, mut top, mut ended) = (0, 0, 0);
            while !p.is_null() {
                // SAFETY: taken off the list by the swap, so this sweep's
                // alone.
                let n = unsafe { &mut *p };
                let next = n.next;
                // What was found is of the items not held already: where a
                // pin below them all answered, it names no other.
                let by = match &found {
                    Some(found) if !n.stood => {
                        let by = found.holds(n.born, n.epoch);
                        n.ended = found.ended(n.epoch);
                        if by.is_some() && n.ended {
                            (self.alone)(&n._item);
                        }
                        by
                    }
                    _ => Some(n.by),
                };
                match by {
                    None => {
                        n.next = gone;
                        gone = p;
                        freed += 1;
                    }
                    Some(by) => {
                        kept += 1;
                        held |= holds(&n._item);
                        if n.epoch <= begun {
                            others += self.weighs(&n._item);
                        }
                        low = low.min(n.epoch);
                        top = top.max(n.born);
                        ended += usize::from(n.ended);
                        if by != asked_of {
                            asked_of = by;
                            pins_met += 1;
                            if by.1 < open.1 && pins.stands(by.0, by.1, self.whole) {
                                open = by;
                            }
                        }
                        n.by = by;
                        n.next = first;
                        if first.is_null() {
                            last = p;
                        }
                        first = p;
                    }
                }
                p = next;
            }
            if freed > 0 {
                self.see_off(gone, pins);
            }
            // What was handed over is not kept.
            if weighed > 0 {
                self.held.store(others, AtomicOrdering::Relaxed);
                if begun != u64::MAX {
                    self.before.store(others, AtomicOrdering::Relaxed);
                }
            }
            // Released, so that whoever reads the list empty and asks for a
            // trim (`Shared::trim_swept`) asks past what was handed over.
            // What this sweep did not take, another has in its hands or a
            // push is about to put here.
            held |= self.len.fetch_sub(freed, AtomicOrdering::Release) - freed > kept;
            if first.is_null() {
                return held;
            }
            // Of what this sweep took, which is the list only where no other
            // sweep has a part of it: else no pin that holds what comes is
            // said, and the next one asked for reads the list. What was said
            // of another pin may stand: it is true of the list it was said
            // of, and believed of no other (`kept_to`).
            let alone = self.asks.load(AtomicOrdering::Relaxed) == said;
            let says = match () {
                () if open.1 < low && !alone => Some((KEPT_BY_NONE, REACHED_OPEN)),
                () if open.1 < low => Some((kept_pin(open), self.whole)),
                () if !alone || ended == 0 => None,
                () if pins_met > 1 => Some((KEPT_BY_NONE, kept_list(0, kept))),
                () => Some((kept_pin(asked_of), kept_list(top, kept))),
            };
            if let Some((by, to)) = says {
                self.kept_by.store(by, AtomicOrdering::Relaxed);
                self.kept_to.store(to, AtomicOrdering::Relaxed);
            }
            self.splice(first, last);
            // Another sweep counted since this one's count found the list
            // in these hands, or came after the put back and has it now:
            // the pins are read again past its unpin, or the list is found
            // taken.
            let now = self.asks.load(AtomicOrdering::SeqCst);
            if now == said {
                return held;
            }
            said = now;
        }
    }
}

impl<T> Drop for RetireList<T> {
    fn drop(&mut self) {
        // Loads where `&mut self` would read them plainly: the model's
        // atomics (`crate::sync`) have no `get_mut`.
        for head in [&self.head, &self.given] {
            let mut p = head.load(AtomicOrdering::Relaxed);
            while !p.is_null() {
                // SAFETY: the list's own, and no handle is left to reach it.
                let node = unsafe { Box::from_raw(p) };
                p = node.next;
            }
        }
    }
}

// SAFETY: the nodes are reached only through the head, which the atomic
// operations above hand from thread to thread whole; an item is touched
// only to drop it, by the one sweep that took it.
unsafe impl<T: Send> Send for RetireList<T> {}
// SAFETY: as `Send`'s: no `&T` is handed out.
unsafe impl<T: Send> Sync for RetireList<T> {}

impl Drop for RetiredForm {
    fn drop(&mut self) {
        #[cfg(test)]
        FORMS_FREED.with(|n| n.set(n.get() + 1));
        // SAFETY: made by `Box::into_raw` at the publish, replaced in the
        // state since, and dropped only by a sweep past every reader that
        // could hold it or with the store, which no handle holds.
        drop(unsafe { Box::from_raw(self.0) });
    }
}

impl Drop for RetiredSnap {
    fn drop(&mut self) {
        // SAFETY: the reference the publish took, given up once, when no
        // handle can be between loading the pointer and cloning it.
        drop(unsafe { std::sync::Arc::from_raw(self.0) });
    }
}
// SAFETY: see the type's doc; the pointee is never touched through this
// wrapper except to free it past every pinned reader.
unsafe impl Send for RetiredForm {}
// SAFETY: as `RetiredForm`; the pointee is a `Snapshot`, which is `Send`
// and `Sync`, and only the sweep touches it after the swap.
unsafe impl Send for RetiredSnap {}
// SAFETY: as `RetiredForm`: the pointee is shared with no thread by the time
// the sweep drops it.
unsafe impl Send for RetiredZ {}

impl Drop for Shared {
    fn drop(&mut self) {
        #[cfg(all(test, feature = "cipher"))]
        {
            let on = panics::on();
            *self.grace_hold.ended_on.lock().unwrap() = Some(on.unwrap_or_default());
        }
        self.unlist();
        let p = self.state.load(AtomicOrdering::Relaxed);
        if !p.is_null() {
            // SAFETY: published by the writer, owned here.
            drop(unsafe { Box::from_raw(p) });
        }
        drop(self.take_spare());
        drop(self.take_maint_err());
    }
}

/// The threads a test has the system refuse (`Shared::refuse_threads`).
pub(super) const REFUSE_SEAL: u8 = 1;
pub(super) const REFUSE_MERGE: u8 = 2;
pub(super) const REFUSE_AHEAD: u8 = 4;
/// The segment work's own thread, made as the store is (`Db::go_away`):
/// asked for ahead of the store by `REFUSE_AT_MAKING`.
pub(super) const REFUSE_MAINT: u8 = 8;
pub(super) const REFUSE_NAMES: u8 = 16;

#[cfg(test)]
thread_local! {
    /// The threads refused to the stores this thread makes from here on.
    pub(super) static REFUSE_AT_MAKING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// A test's look at what is counted as a form is retired (`AT_RETIRED`).
#[cfg(test)]
pub(super) type AtRetired = Option<Box<dyn Fn(&Shared)>>;

#[cfg(test)]
thread_local! {
    /// Called on this thread past each form it retires.
    pub(super) static AT_RETIRED: std::cell::RefCell<AtRetired> =
        const { std::cell::RefCell::new(None) };
}

/// A test's look at the trim owed (`AT_TRIM_OWED`, `AT_TRIM_LOOKED`).
#[cfg(test)]
pub(super) type AtTrim = Option<Box<dyn Fn(&Shared)>>;

#[cfg(test)]
thread_local! {
    /// Called on this thread as a replaced state's bytes are owed, and
    /// between a look that found no copy and its ask.
    pub(super) static AT_TRIM_OWED: std::cell::RefCell<AtTrim> =
        const { std::cell::RefCell::new(None) };
    pub(super) static AT_TRIM_LOOKED: std::cell::RefCell<AtTrim> =
        const { std::cell::RefCell::new(None) };
}

/// Where a test has a thread of the store's panic (`Shared::panics`): the
/// upkeep's pass as it starts, and at the settle of the live table's
/// writes it has read, and the builder ahead as it starts.
#[cfg(test)]
pub(super) const PANIC_PASS: u8 = 1;
#[cfg(test)]
pub(super) const PANIC_SETTLE: u8 = 2;
#[cfg(test)]
pub(super) const PANIC_AHEAD: u8 = 4;

impl Shared {
    /// The memory as the store reads it now (`StoreBytes::budget`), with
    /// its own memory files out of the budget (`zselect::Budget::beside`).
    pub(super) fn budget(&self, opts: &Options) -> Option<zselect::Budget> {
        self.budget_of(opts, zfile::Usage::Left)
    }

    /// `Shared::budget`, with the group's usage where `usage` says, which
    /// the store's room is reckoned with (`Db::room_of`).
    pub(super) fn budget_of(&self, opts: &Options, usage: zfile::Usage) -> Option<zselect::Budget> {
        // What is written between the two readings is in both.
        let files = self.mem_files();
        let b = self.table_pool.3.budget(opts, usage)?;
        Some(files.map_or(b, |f| b.beside(f)))
    }

    /// What `st` names, for a reading of the tables' room: each table once,
    /// a frozen one being in the look's list too where the look has not
    /// read it. Of the tables nothing where no caller's pin stands: what the
    /// store then counts beside them is a table a landing has just replaced,
    /// which goes as the store's own operation ends.
    #[cold]
    #[inline(never)]
    pub(super) fn standing<'a>(&self, st: &'a State) -> Standing<'a> {
        if !self.readers.a_caller_holds() {
            return Standing::segs(&st.segs);
        }
        Standing {
            segs: &st.segs,
            tables: Some(Shared::named(st)),
        }
    }

    /// What the tables `st` names hold, each once, and of that their seals'
    /// copies.
    pub(super) fn named(st: &State) -> (usize, usize) {
        let kept = st.replaced();
        let mut named: Vec<&std::sync::Arc<MemTable>> = vec![&st.mem];
        for t in st.frozen.iter().chain(kept.iter()) {
            if !named.iter().any(|n| std::sync::Arc::ptr_eq(n, t)) {
                named.push(t);
            }
        }
        let sum = |of: fn(&blocks::Charge) -> usize| named.iter().map(|t| of(&t.charge)).sum();
        (sum(blocks::Charge::bytes), sum(blocks::Charge::copy_held))
    }

    /// Whether a table that `st` does not name stands: whether the tables'
    /// bytes past those named are more than the copies past those named.
    #[cold]
    #[inline(never)]
    pub(super) fn landed_table_stands(&self, st: &State) -> bool {
        let (named, their_copies) = Shared::named(st);
        let room = self.table_pool.2.as_ref();
        let copies = room.map_or(0, |r| r.copies.load(AtomicOrdering::Relaxed));
        let beside = self.own().tables.load(AtomicOrdering::Relaxed);
        beside.saturating_sub(named) > copies.saturating_sub(their_copies)
    }

    /// What the store's files hold of the memory where they are memory
    /// files, and none where they are the page cache's.
    #[cold]
    #[inline(never)]
    pub(super) fn mem_files(&self) -> Option<zselect::MemFiles> {
        let [held, announced, coming] = self.pager.as_ref()?.mem_files();
        Some(zselect::MemFiles {
            held,
            announced,
            coming,
        })
    }

    /// What the store holds of the memory, by owner.
    #[inline(always)]
    pub(super) fn own(&self) -> &StoreBytes {
        &self.table_pool.3
    }

    /// `second`, a wait of one second on the segment work's clock, as long
    /// as the store's test says it is ([`SECOND`]).
    #[inline(always)]
    pub(super) fn second(&self, second: std::time::Duration) -> std::time::Duration {
        #[cfg(test)]
        if let Some(of_test) = self.second {
            return of_test;
        }
        second
    }

    /// A test's (`twin_next_merge`): the id a merge output is named by,
    /// the output's own or, where the test asked for the twin, the one
    /// before it's.
    #[cfg(test)]
    pub(super) fn twin_id(&self, id: u64) -> u64 {
        match self.twin_next_merge.load(AtomicOrdering::Acquire) {
            1 => {
                self.last_merge_first.store(id, AtomicOrdering::Release);
                self.twin_next_merge.store(2, AtomicOrdering::Release);
                id
            }
            2 => {
                self.twin_next_merge.store(0, AtomicOrdering::Release);
                self.last_merge_first.load(AtomicOrdering::Acquire)
            }
            _ => id,
        }
    }

    /// Whether a caller's handle holds a snapshot: its reads are of a table
    /// that may take no more commits, and are said once a commit, so the
    /// writer finds none of them (`Reader::note_read`).
    pub(super) fn snapshot_held(&self) -> bool {
        let mut slots = self.write_counts.iter().skip(ENGINE_SLOTS);
        slots.any(|w| w.snapshot.load(AtomicOrdering::Relaxed))
    }

    /// Whether the handles that went left enough for the segment work to
    /// look at what is resident before it sleeps, or to be woken to.
    pub(super) fn handles_freed_due(&self, stride: usize) -> bool {
        stride > 0 && self.handles_freed.load(AtomicOrdering::SeqCst) >= stride.div_ceil(2)
    }

    /// The most the store has held since its last trim, what the caches
    /// hold now counted in: asked by a handle that goes before its forms do
    /// (`Reader::leave_forms`), by the segment work's looks and at the
    /// close.
    pub(super) fn own_bytes(&self) -> usize {
        let now = self.cached_bytes();
        self.own_most
            .fetch_max(now, AtomicOrdering::Relaxed)
            .max(now)
    }

    /// What the caches hold, the writer's and the handles', and the
    /// replaced forms that wait for a pin, whose fall is most of what the
    /// allocator is given back at once (`Trim::worth`).
    pub(super) fn cached_bytes(&self) -> usize {
        let own = self.own();
        own.handles.load(AtomicOrdering::Relaxed)
            + own.writers.load(AtomicOrdering::Relaxed)
            + self.retired_forms.bytes.load(AtomicOrdering::Relaxed)
    }

    /// The reads the handles made of a store with pieces and no partition
    /// (`Reader::merge_asked`), summed over their slots.
    pub(super) fn handles_unshaped(&self) -> u64 {
        self.write_counts
            .iter()
            .map(|c| c.unshaped.load(AtomicOrdering::Relaxed))
            .sum()
    }

    /// The writes every handle has asked of a shared live table, those
    /// that left the list with theirs, and whether a handle that has
    /// written is still alive (`writer_slots`): the store asks whether a
    /// handle has written since it last looked by whether the first has
    /// moved, so that a handle alive and idle -- a pool's connection that
    /// wrote once and now reads -- counts as writing no longer than it
    /// writes (`Reader::leave_idle`, `Db::share_look`).
    pub(super) fn handle_writes(&self) -> (u64, bool) {
        let w = self.writer_slots.lock().unwrap_or_else(|e| e.into_inner());
        let listed: u64 = w
            .iter()
            .map(|&s| self.write_counts[s].count.load(AtomicOrdering::Acquire))
            .sum();
        (
            self.writes_departed
                .load(AtomicOrdering::Relaxed)
                .wrapping_add(listed),
            !w.is_empty(),
        )
    }

    /// Whether a handle that is alive has asked for a table to write and not
    /// yet come back for it (`WriteCount::refused`). The table a commit
    /// installs for it is closed by no scan and left by no commit until a
    /// write has come to it (`Reader::leave_idle`, `Db::share_look`): each
    /// does so once it has found no handle writing twice, which short scans
    /// and a writer that commits without rest have done before the handle
    /// has made its write again, every time it asks.
    pub(super) fn handle_waits(&self) -> bool {
        let w = self.writer_slots.lock().unwrap_or_else(|e| e.into_inner());
        w.iter().any(|&s| {
            let c = &self.write_counts[s];
            c.refused.load(AtomicOrdering::Acquire) == c.count.load(AtomicOrdering::Acquire)
        })
    }

    /// The write in flight in `slot` waited out (`write_is_out`), by whoever
    /// has closed the table it may have read open: a freeze, a snapshot.
    /// `waits` is called once, where the wait outlasts a spin. A slot given
    /// back, its handle dropped since the caller listed it, has none.
    pub(super) fn write_out(&self, slot: usize, waits: impl Fn()) {
        let (s, word) = (&self.readers.slots[slot], &self.write_counts[slot].writing);
        let mut spins = 0u32;
        while !write_is_out(s, word) {
            spins += 1;
            if spins < 64 {
                std::hint::spin_loop();
            } else {
                if spins == 64 {
                    waits();
                }
                give_turn();
            }
        }
    }

    /// A job's writer told where its large arrays get their buffers, as
    /// the job starts: mappings of the engine's own once they are large,
    /// unmapped at the job's end.
    ///
    /// A piece's own buffers -- the block it is written through and its
    /// ordered index composed -- are mappings of their own only where the
    /// tables stand within the room's reach as the job starts
    /// (`Options::room_near`, the reading the room already holds): there a
    /// buffer given back to the kernel whole at the piece's end is room.
    /// Out of reach each piece's first write of a fresh mapping touched
    /// fresh pages, 0.006 to 0.009 a key of a load in core, so there they
    /// are the store's kept mappings (`Shared::piece_pool`), taken touched
    /// and given back at the piece's end. Not the allocator's: freed
    /// there they stand in the job's thread's arena, whose top no trim
    /// returns, and a load that began out of reach under 332 MiB carried
    /// thirty-four megabytes of them into reach, where the group killed
    /// it. What the store keeps it gives back itself: the first job that
    /// starts in reach turns the keeping off, which unmaps what is held,
    /// and a block still out with a job is unmapped at its drop.
    pub(super) fn job_buffers(&self, s: &mut SegmentOptions) {
        s.job_buffers.mapped = true;
        let near = Options::room_near(&self.table_pool);
        s.job_buffers.piece_mapped = near;
        if let Some(kept) = &self.piece_pool {
            if kept.is_on() == near {
                kept.set_on(!near);
            }
            s.job_buffers.kept = Some(kept.clone());
        }
    }

    /// Every scan over the store, the block path's and the merge path's:
    /// the count the seal's copy, the abandon's ask and the outrun mark
    /// are kept by.
    pub(super) fn scans_all(&self) -> u64 {
        self.scans_life.load(AtomicOrdering::Relaxed)
            + self.scans_merged.load(AtomicOrdering::Relaxed)
    }

    /// Whether scans are near (`scans_far_at`): a scan in the store's life,
    /// and none of the writer's seals since it has found the store two
    /// stores' worth of writes past it.
    pub(super) fn scans_near(&self) -> bool {
        let life = self.scans_all();
        life > 0 && self.scans_far_at.load(AtomicOrdering::Acquire) != life
    }

    /// Whether the thread has given its forms up since the store was last
    /// scanned, outrun by the writes or for want of a scan.
    pub(super) fn outran(&self) -> bool {
        let at = self.outran_at.load(AtomicOrdering::Acquire);
        at != u64::MAX && at == self.scans_all()
    }

    /// What the sweeps handed over (`Freer`), freed.
    pub(super) fn free_given(&self) {
        self.retired_forms.free_given();
        self.retired_z.free_given();
        self.readers.freer.states.free_given();
        // Past the counts it lowered, whichever thread this is.
        self.given_wakers.wake();
    }

    /// Everything replaced before the call that no caller's pin holds let go
    /// of: a settle's last step (`Db::settle`), outside its operation, whose
    /// handle pins slot `own`. The engine's own operations end, and the
    /// sweeps beside this one put back or see off what they have in hand;
    /// what the sweeps handed over is freed by its thread (`Freer`), which
    /// is waited for where there is one. What a reader, a snapshot or a
    /// cursor holds stays in the lists and is not waited for.
    pub(super) fn let_go(&self, own: Option<usize>) {
        let (rd, lists) = (&self.readers, self.quiet_lists());
        let below = rd.epoch.load(AtomicOrdering::SeqCst);
        let wait = self.given_wakers.enter();
        loop {
            // Read before the sweep, which then finds what those pins held
            // held by none.
            rd.sync_pins();
            let pinned = rd.engine_in_flight(below, own);
            let mut whole = true;
            for l in &lists {
                whole &= l.sweep_whole(rd);
            }
            if whole && !pinned {
                break;
            }
            wait.park_for(MAINT_LAND_POLL);
        }
        // Past the sweeps, which count what they hand over before they count
        // it out of the list, released: the fence is for the lengths read
        // above.
        std::sync::atomic::fence(AtomicOrdering::Acquire);
        // In any order: only a sweep hands over, and dropping what was handed
        // over frees it and gives no list anything.
        let states: &dyn QuietList = &rd.freer.states;
        let freed = || lists.iter().chain([&states]).all(|l| l.given_gone());
        loop {
            wait.arm();
            // Closed, the giver frees it, or the close does.
            if freed() || !rd.freer.open.load(AtomicOrdering::Acquire) {
                break;
            }
            wait.park();
        }
    }

    /// A test's hold on the frees (`free_hold`), waited out: whether the
    /// store closed meanwhile.
    #[cfg(test)]
    fn frees_held(&self, stop: &std::sync::atomic::AtomicBool) -> bool {
        let [held, stands, ends] = &self.free_hold;
        if ends.load(AtomicOrdering::Acquire) {
            panic!("{} the trim thread", panics::ASKED.trim_end());
        }
        while held.load(AtomicOrdering::Acquire) {
            if stop.load(AtomicOrdering::Acquire) {
                return true;
            }
            stands.store(true, AtomicOrdering::Release);
            std::thread::yield_now();
        }
        stands.store(false, AtomicOrdering::Release);
        false
    }

    /// The trim thread told to end, and its slot closed so that nothing
    /// starts it again; what is left of it, for whoever joins it.
    pub(super) fn end_trimmer(&self) -> Option<Trimmer> {
        let taken = {
            let mut slot = self.trimmer.lock().unwrap_or_else(|e| e.into_inner());
            slot.closed = true;
            slot.trimmer.take()
        }?;
        taken.stop.store(true, AtomicOrdering::SeqCst);
        if let Some(t) = self.trim_thread.get() {
            t.unpark();
        }
        Some(taken)
    }

    /// The trim thread asked for a look at what the allocator holds free
    /// (`Options::forms_trim_bytes`).
    pub(super) fn ask_trim(&self) {
        self.trim_wanted.store(true, AtomicOrdering::Release);
        if let Some(t) = self.trim_thread.get() {
            t.unpark();
        }
    }

    /// `bytes` of forms given up, or held by a state replaced since: a trim
    /// is owed for them once no copy stands (`trim_swept`).
    pub(super) fn owe_trim(&self, bytes: usize) {
        self.trim_owed
            .fetch_add(bytes as u64, AtomicOrdering::Release);
    }

    /// The look for forms given up (`Reader::give_up_blocks`), asked where
    /// nothing waits in the list that held their published copies and no
    /// replaced state holds a copy a landing carried
    /// (`State::carry_published`).
    ///
    /// Of the bytes owed before the look alone: those that come beside it
    /// are of copies it may not have seen, and stay owed. Both counts only
    /// grow, so that of two looks at once one asks.
    pub(super) fn trim_swept(&self) {
        let owed = self.trim_owed.load(AtomicOrdering::Acquire);
        if owed > self.trim_asked.load(AtomicOrdering::Relaxed)
            && self.retired_forms.len_quiet() == 0
            && !self.retired.sweep_holding(&self.readers, |st| {
                st.forms_bytes.load(AtomicOrdering::Relaxed) > 0
            })
        {
            #[cfg(test)]
            AT_TRIM_LOOKED.with_borrow(|f| f.iter().for_each(|f| f(self)));
            if self.trim_asked.fetch_max(owed, AtomicOrdering::Relaxed) < owed {
                self.trim_refills.store(true, AtomicOrdering::Release);
                self.ask_trim();
            }
        }
    }

    /// `path` noted retired, before it is unlinked or renamed: a durable
    /// manifest covers it.
    pub(super) fn note_retired(&self, path: &Path) {
        if let Some(n) = path.file_name() {
            self.retired_names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(n.to_os_string());
        }
    }

    /// Whether `path`, found absent, is a name the segment work retired
    /// (`note_retired`).
    pub(super) fn covered_retired(&self, path: &Path) -> bool {
        path.file_name().is_some_and(|n| {
            self.retired_names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|r| r == n)
        })
    }

    /// `spare` offered for the writer's next rotation; a spare already
    /// waiting keeps its place and this one is removed.
    pub(super) fn offer_spare(&self, spare: PathBuf) {
        let p = Box::into_raw(Box::new(spare));
        if self
            .spare_wal
            .compare_exchange(
                std::ptr::null_mut(),
                p,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            )
            .is_err()
        {
            // SAFETY: never published, still this call's.
            let spare = unsafe { Box::from_raw(p) };
            let _ = vault::remove_file(*spare);
        }
    }

    /// Whether the store last advised its segment mappings for reads far
    /// apart (`Reader::advise`).
    #[inline(always)]
    pub(super) fn advised_far(&self) -> bool {
        self.advice.load(AtomicOrdering::Relaxed) & ADVICE_FAR != 0
    }

    /// Every wait's floor (`Reader::set_wait_floor`).
    #[cfg(feature = "testing")]
    pub(super) fn set_wait_floor(&self, floor: std::time::Duration) {
        self.z_finish_wakers.set_floor(floor);
        self.seal_wakers.set_floor(floor);
        self.room_wakers.set_floor(floor);
        self.owed_wakers.set_floor(floor);
        self.merge_wakers.set_floor(floor);
        self.z_job_wakers.set_floor(floor);
        self.given_wakers.set_floor(floor);
    }

    /// The store keeps a failure of its segment work (`Db::lost`): the
    /// seal queue stopped for good (`seal_wedged`), `what` failed and `e`
    /// why kept as its cause -- the first failure, and no later one -- and
    /// the store's answer left for the writer in place of whatever error
    /// was waiting (`maint_err`).
    ///
    /// The order of the flag and the answer, and why the answer is swapped
    /// in over what waits, is `stop_over`'s.
    #[cold]
    #[inline(never)]
    pub(super) fn wedge(&self, what: &'static str, e: &std::io::Error) {
        // The flag set under the cause's lock, so a reader that sees it
        // and asks for the cause (`kept_err`) waits for the cause.
        let mut cause = self.wedge_cause.lock().unwrap_or_else(|p| p.into_inner());
        if cause.is_none() {
            *cause = Some((what, vault::copied(e)));
        }
        let old = stop_over(&self.seal_wedged, &self.maint_err, || {
            drop(cause);
            Box::into_raw(Box::new(self.kept_err()))
        });
        if !old.is_null() {
            // SAFETY: put by `put_maint_err` or here, and the swap made it
            // this call's.
            drop(unsafe { Box::from_raw(old) });
        }
        // The writer's wait for room reads the stop as its answer, and so
        // does the wait for a seal's phase (`Maint::seal_phase_wait`).
        // Three threads raise the stop: the one that holds the segment
        // work, the writer at its run's failed presync, before it hands
        // the drain that would wait, and a build at a merge's finish,
        // whose failed sync comes while the segment work may be parked
        // for a seal's names.
        self.room_wakers.wake();
        self.seal_wakers.wake();
        self.owed_wakers.wake();
    }

    /// The landing a drain left owed made, or never to come: the store
    /// crashed (`Db::crash`).
    #[cold]
    #[inline(never)]
    pub(super) fn landing_paid(&self) {
        self.landing_owed.store(false, AtomicOrdering::Release);
        self.owed_wakers.wake();
    }

    /// The landing a drain left owed (`landing_owed`) waited for, by what
    /// reports the store's segments: a program that looks at them after a
    /// flush finds the flush's, where the flush was answered some
    /// milliseconds before a reader could be given them. Called before the
    /// look is pinned, and not at all inside a read (`Reader::await_landing`).
    #[inline]
    pub(super) fn await_owed_landing(&self) {
        if self.landing_owed.load(AtomicOrdering::Acquire) {
            self.owed_landing_wait();
        }
    }

    #[cold]
    #[inline(never)]
    fn owed_landing_wait(&self) {
        let w = self.owed_wakers.enter();
        loop {
            w.arm();
            // A stopped queue's landing never comes, and what is owed is
            // left said: the wait reads the stop.
            if !self.landing_owed.load(AtomicOrdering::Acquire)
                || self.seal_wedged.load(AtomicOrdering::Acquire)
            {
                return;
            }
            w.park();
        }
    }

    /// What waits for a reader to leave that a sweep at an operation's end
    /// frees (`Reader::sweep_at_leave`): the count that sweep leaves
    /// behind, and the one the next end compares with it.
    #[inline]
    pub(super) fn fit_waiting(&self) -> usize {
        self.retired_snaps.len() + self.retired_forms.len() + self.retired_z.len()
    }

    /// The calling thread's panic, where a test asked for one at `bit`.
    #[cfg(test)]
    pub(super) fn panics_here(&self, bit: u8) {
        if self.panics.fetch_and(!bit, AtomicOrdering::AcqRel) & bit != 0 {
            panic!("a test's panic of the store's thread, {bit}");
        }
    }

    /// A thread of the store's to be made, by its name. In the tests'
    /// build one that `refuse_threads` names by `bit` asks for a stack no
    /// address space holds, so that the kernel refuses it as it does past a
    /// limit on threads or out of memory.
    pub(super) fn store_thread(&self, name: &'static str, bit: u8) -> StoreThread {
        let builder = thread_named(name);
        #[cfg(test)]
        if self.refuse_threads.fetch_and(!bit, AtomicOrdering::AcqRel) & bit != 0 {
            return builder.stack_size(1 << 50);
        }
        let _ = bit;
        builder
    }

    /// The store's answer once its segment work's failure is kept
    /// (`seal_wedged`): what failed and why, in the failure's own words
    /// and of its kind (`kept_answer`).
    #[cold]
    #[inline(never)]
    pub(super) fn kept_err(&self) -> std::io::Error {
        // Before the lock, which a thread of the parent's may have held.
        if self.forked.here() {
            return forked::refusal();
        }
        let cause = self.wedge_cause.lock().unwrap_or_else(|p| p.into_inner());
        match cause.as_ref() {
            Some((what, e)) => kept_answer(what, e),
            None => crate::error::marked(
                crate::ErrorKind::Kept,
                std::io::Error::other(format!("{KEPT_PREFIX}: {KEPT_SEAL}")),
            ),
        }
    }

    /// `e` kept for the writer's next commit, unless an error is waiting; or,
    /// once the store closes, for the close with every other (`met_closing`).
    /// A failed sync or barrier is kept before it comes here, never left
    /// to be answered once: the segment work's (`Maint::post`) and the
    /// writer's (`Db::owe`, through `Db::heard`).
    pub(super) fn put_maint_err(&self, e: std::io::Error) {
        // Held until the error is where it waits, for a close that begins
        // meanwhile. Not in a child, where a thread of the parent's may have
        // held it at the fork.
        let mut closing = (!self.forked.here()).then(|| self.met_closing());
        match closing.as_deref_mut().and_then(Option::as_mut) {
            Some(met) => met.push(e),
            None => {
                let p = Box::into_raw(Box::new(e));
                if !put_where_empty(&self.maint_err, p) {
                    // SAFETY: never published, still this call's.
                    drop(unsafe { Box::from_raw(p) });
                }
            }
        }
        drop(closing);
        // The writer's wait for room reads an error as its answer, where it is
        // not a close's.
        self.room_wakers.wake();
    }

    /// What a close has been left, whatever a panic under the lock left of
    /// it: a list is whole at every instant.
    fn met_closing(&self) -> std::sync::MutexGuard<'_, Option<Vec<std::io::Error>>> {
        self.met_closing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The store's close begins: what waits for a commit is the close's to
    /// tell, and everything left there from here on (`put_maint_err`), and no
    /// step of the close answers it. Made again, it takes what the stop of the
    /// seal queue has put there since (`wedge`). A child the store's process
    /// forked has the one refusal, which its first step answers.
    pub(super) fn begin_close(&self) {
        if !self.forked.here() {
            let mut met = self.met_closing();
            let waits = self.take_maint_err();
            met.get_or_insert_default().extend(waits);
        }
    }

    /// Every failure left for the close since it began.
    pub(super) fn left_closing(&self) -> Vec<std::io::Error> {
        if self.forked.here() {
            return self.take_maint_err().into_iter().collect();
        }
        self.begin_close();
        self.met_closing().take().unwrap_or_default()
    }

    /// A merge put off for want of room, `code` why (`no_room`).
    #[cold]
    #[inline(never)]
    pub(super) fn put_off(&self, code: i32) {
        self.merges_put_off.fetch_add(1, AtomicOrdering::Relaxed);
        self.merge_put_off_for.store(code, AtomicOrdering::Relaxed);
    }

    /// Whether an error of the segment work's waits (`take_maint_err`).
    #[inline(always)]
    pub(super) fn maint_err_waits(&self) -> bool {
        !self.maint_err.load(AtomicOrdering::Acquire).is_null()
    }

    /// The segment work's error, if one is waiting.
    pub(super) fn take_maint_err(&self) -> Option<std::io::Error> {
        let p = take_waiting(&self.maint_err);
        // SAFETY: put by `put_maint_err`, and the swap made it this call's.
        (!p.is_null()).then(|| *unsafe { Box::from_raw(p) })
    }

    /// The run's spare slot, whatever a panic under the lock left of it:
    /// the slot is a word, whole at every instant.
    pub(super) fn run_spare(&self) -> std::sync::MutexGuard<'_, RunSpare> {
        self.spare_run.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The spare waiting, if one is.
    pub(super) fn take_spare(&self) -> Option<PathBuf> {
        let p = self
            .spare_wal
            .swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
        // SAFETY: offered by `offer_spare`, and the swap made it this
        // call's alone.
        (!p.is_null()).then(|| *unsafe { Box::from_raw(p) })
    }
}
