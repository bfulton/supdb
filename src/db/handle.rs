//! The two handles, `Db` and `Reader`, the lock an open holds, the cursor, and
//! the pins every read enters by.

use super::*;

/// What a reader handle sees of the writer's work: the reader's choice,
/// and one mechanism. Chunks are appended to the memtable's value arena
/// in time order, so the arena's tail at the last commit is a watermark
/// that divides every key's chain into an uncommitted prefix and a
/// committed rest, and a read walks past what it does not honour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Isolation {
    /// Each read sees every commit before it, and nothing of the batch
    /// the writer is still staging. The default.
    #[default]
    Latest,
    /// Each read sees the store as it was at `Reader::snapshot`, whatever
    /// is written, sealed or merged after, until `Reader::release`.
    Snapshot,
    /// Each read sees the writer's staged batch too: what the store's own
    /// reads see, the read-your-writes contract `Db::read_all` set. Each
    /// read and each scan sees the batch as far as it had come when the
    /// read began, however long it is and whatever is staged meanwhile: of
    /// a transaction being staged (`Db::begin`), some writes and not others.
    /// One that began before a rollback keeps the batch that it dropped. A
    /// read made inside another's callback is of what that one is of, as
    /// under any isolation.
    Dirty,
}

/// One page of a walk taken a page at a time (`Reader::scan_page`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The keys the page handed over, each holding a value.
    pub keys: usize,
    /// Where the next page starts: the least key above the last one this
    /// page handed over, or `None` where the page reached the end of the
    /// store short of its limit.
    pub next: Option<Vec<u8>>,
}

/// A handle that reads the store: the read API, over the state the
/// writer publishes, with caches of its own -- the scan snapshot and the
/// block tables -- so that no two handles share anything but what the
/// writer published. A `Db` is one of these plus the writer; another
/// comes from `Db::reader`, is `Send`, and reads from whatever thread
/// holds it while the writer keeps writing, with no lock between them, but
/// that under [`Atomicity::Write`] a read may wait for a write being made to
/// its key, and a write for a read of its key.
pub struct Reader {
    pub(super) shared: std::sync::Arc<Shared>,
    /// Whether this handle is one the caller asked for, and so one the
    /// maintenance regime counts; the writer's own and the builder's are
    /// the engine's and are not.
    pub(super) counted: bool,
    /// What this handle's looks for an ask to give the forms up are to do
    /// (`abandon_asked`): nothing, the understudy's, or a rest alone, the
    /// writer's in a store under a cipher.
    pub(super) looks: u8,
    /// Whether this handle is the upkeep thread's understudy, for the
    /// counts that tell its builds from the writer's own.
    pub(super) understudy: bool,
    /// Nanoseconds this handle's scans spent in each phase before their
    /// walk, for a measurement of a pass's first scan: the upkeep taken
    /// back, the look at the log, the leftover settle, the snapshot
    /// refreshed, the builder started, and its forms installed.
    pub(super) scan_ns: std::cell::Cell<[u64; 6]>,
    /// `Options::scan_forms_off_unreused`: whether this handle keeps no
    /// forms, mirrored outside the forms the writer lends to its upkeep, so
    /// that a commit reads it without taking them back.
    pub(super) forms_off_now: std::cell::Cell<bool>,
    /// This handle's slot in the reader table, or none for the writer's
    /// own handle, under which nothing is ever freed.
    pub(super) slot: Option<usize>,
    /// The address of the slot `slot` or `pin_slot` names (`SlotLine`).
    pub(super) line: SlotLine,
    /// The writer's own slot in the reader table, apart from `slot`
    /// because everything that asks whether a handle is the writer asks
    /// `slot`: pinned, and the state held, for the length of each of the
    /// writer's operations, so a state another thread replaces is neither
    /// freed under it nor swapped from under it midway. None for a handle,
    /// which pins through `slot`.
    pub(super) pin_slot: Option<usize>,
    /// How deep in `enter` this handle is: the outermost call pins and
    /// the rest nest, so an operation that calls another does not leave
    /// the first unpinned when the second ends.
    pub(super) depth: std::cell::Cell<u32>,
    pub(super) isolation: std::cell::Cell<Isolation>,
    /// The isolation the handle's caller last asked for
    /// (`isolation_now`): `isolation`, or the one a call inside an
    /// operation moved the handle to (`moved`), kept beside the two so
    /// that a question of it is one load, as a question of `isolation`
    /// was before a handle could be moved.
    pub(super) asked: std::cell::Cell<Isolation>,
    /// Whether this handle's snapshot is one its caller took
    /// (`snapshot`), in a store under a cipher: then the handle holds
    /// nothing of the store's files between its reads, and says so to the
    /// cache (`Slot::page`). The engine's own uses of a held state
    /// (`pin_at`, the keeper's tick) read under their pin throughout and
    /// leave this off.
    pub(super) page_snap: std::cell::Cell<bool>,
    /// A snapshot taken inside an operation of this handle's, whose pin is
    /// that operation's until it ends: what a snapshot taken outside one
    /// says at once (`Reader::snapshot_settle`) is owed to the outermost
    /// operation's end (`leave_by`).
    pub(super) snap_owed: std::cell::Cell<bool>,
    /// The end of what this handle's snapshot holds, as its slot says it
    /// (`Slot::upto`), or where it holds none its cursors' (`cursor_upto`) or
    /// that of the call in progress (`ENDED`): `u64::MAX` where the handle has
    /// none of them.
    pub(super) upto: std::cell::Cell<u64>,
    /// Whether the handle looks at a word a publish replaces in place under
    /// a pin of its own (`Reader::reach`), and the slot of that pin: claimed
    /// at the first such look of a handle that holds a snapshot, and kept
    /// for the handle's life.
    pub(super) reaching: std::cell::Cell<bool>,
    pub(super) look_slot: std::cell::Cell<Option<usize>>,
    /// Where `moved` is a snapshot, the epoch it is pinned at and its end,
    /// for its slot to stand at from the operation's end
    /// (`Reader::move_to`, `Reader::snapshot_ends`).
    pub(super) moved_pin: std::cell::Cell<Option<(u64, u64)>>,
    /// What this handle's reads are to see from here on, where its caller
    /// said so from inside one of its operations (`snapshot`, `release`,
    /// `set_isolation` in a read's callback or while a cursor stands):
    /// the isolation and the state, bounds and watermark taken at the
    /// call. The operation in progress goes on under what it took; an
    /// operation begun inside it reads under this (`enter_marked`), and the
    /// outermost operation's end makes it the handle's (`leave_marked`).
    /// `depth` carries `MOVED` while one is here.
    pub(super) moved: std::cell::Cell<Option<View>>,
    /// What each operation that began under `moved` put aside to read
    /// under it: the calls in progress where it began (`cursors`) and what
    /// the handle read under there, taken back at its end, whether that is
    /// a nested one's or the handle's last (`leave_marked`).
    pub(super) moved_under: std::cell::RefCell<Vec<(u32, View)>>,
    /// The cursors of this handle that stand (`Reader::cursor`), each one
    /// of the operations `depth` counts. A cursor holds its copies and
    /// nothing else between two calls, and ends when its caller lets it,
    /// in any order with the operations begun while it stood; the others
    /// are calls, which end in the order they began. So what an operation
    /// puts aside at its start for its end (`moved_under`) is kept by the
    /// calls in progress, `depth` less this, which no cursor's making or
    /// ending moves; and in a store under a cipher what the handle's slot
    /// says while cursors stand follows from them alone: it holds while a
    /// call is in progress or a cursor walks its next page, and nothing
    /// otherwise (`RESTED`).
    pub(super) cursors: std::cell::Cell<u32>,
    /// Whether the end the handle's pin has (`upto`) is of the cursors that
    /// stand (`Reader::cursor_ends`) and not of a snapshot or a call: the
    /// last of them to go takes it away, or leaves it to the call in progress
    /// (`Reader::cursor_gone`).
    pub(super) cursor_upto: std::cell::Cell<bool>,
    /// The state pinned by `snapshot`, or null: what `state` answers
    /// instead of the writer's latest while it is held. An atomic only
    /// so the handle is `Send`; one thread touches it.
    pub(super) held: AtomicPtr<State>,
    /// The watermark the operation in progress reads the live memtable
    /// under: the last commit's under `Latest`, the snapshot's under
    /// `Snapshot`, none under `Dirty` and for the writer's own handle.
    pub(super) wm: std::cell::Cell<u64>,
    pub(super) opts: Options,
    /// The commit -- generation and committed log length -- this handle
    /// last signalled a scan at, so it signals once per commit.
    pub(super) signalled: std::cell::Cell<(u64, usize)>,
    /// Whether this handle is counted in `Shared::scan_handles`.
    pub(super) scanned: std::cell::Cell<bool>,
    /// The blocks this handle's scans have walked and not yet added to the
    /// store's count (`Shared::blocks_walked`).
    pub(super) walked: std::cell::Cell<u64>,
    /// Under `Options::seal_idle`, the commits this handle last said a
    /// scan and a point read at, and the writer's own counts of each.
    pub(super) mode_note: ModeNote,
    /// How far into the write log this handle may look: the log's length
    /// at the commit whose watermark it reads under, taken before the
    /// watermark so it never runs ahead of it, or unbounded under `Dirty`
    /// and for the writer's own handle. A handle that read the log to
    /// its end settled a key's uncommitted write under the committed
    /// watermark, leaving the value out as it must, and when the commit
    /// landed the log had not moved, so the block kept the old run for
    /// as long as it was cached; the point read beside it, through the
    /// memtable, answered the new value. It bounds no read of a shared table,
    /// whose log is read to every entry claimed (`MemTable::log_end`).
    pub(super) log_bound: std::cell::Cell<usize>,
    /// How many of the live memtable's entries this handle's upkeep may
    /// take: unbounded, except on the upkeep thread, which brings the
    /// writer's upkeep to a commit named by the writer while the writer
    /// goes on appending past it; and nothing of a shared table for a
    /// snapshot that leaves it out, whose mark it is (`live_left_out`).
    pub(super) len_bound: std::cell::Cell<usize>,
    /// The upkeep thread's pass files everything whatever the commit's
    /// own rules say; see `Upkeep::Background`.
    pub(super) force_due: std::cell::Cell<bool>,
    /// Sharing on demand: the entries this handle's scans asked for over
    /// states a shared table stood in, which the writer adds to the rent
    /// of the shared form from its own handle (`Db::share_look`).
    pub(super) share_scanned: std::cell::Cell<u64>,
    /// Sharing on demand, with no handle writing: the shared live table
    /// this handle's scans pay rent toward closing, by its number, the
    /// count of times the handles that wrote went quiet when the rent
    /// started, and the entries asked since (`Reader::leave_idle`).
    pub(super) idle_rent: std::cell::Cell<[u64; 3]>,
    /// `share_scanned` as the scans' close took it (`Reader::leave_idle`),
    /// for the writer's rent beside what is left there (`Db::share_look`).
    pub(super) share_passed: std::cell::Cell<u64>,
    /// The commit is filing a burst's batch on the writer's own path
    /// (`Hand::File`); see `Options::forms_settle_builds_filed`.
    pub(super) filing: std::cell::Cell<bool>,
    /// The handle's strides of a shared live table, for its writes
    /// (`Options::shared_writers`, `Reader::put`).
    pub(super) shared_local: std::cell::RefCell<TableLocal>,
    /// Whether the handle has written a shared table, its slot among the
    /// writers a freeze waits out (`Shared::writer_slots`).
    pub(super) wrote_shared: std::cell::Cell<bool>,
    /// The upkeep this handle keeps for its range reads: the block
    /// tables, the scan snapshot, and the log position both are
    /// current to. See `FormsState`.
    pub(super) fs: FormsCell,
    /// Point reads of a partition this handle answered through the
    /// partition's ordered index, and those that left it for the hash
    /// because the record at the rank did not hold the key
    /// (`Options::point_via_ord`). Words of the handle's own, not shared
    /// ones: a count every reader thread bumped on one line is what the
    /// threaded cells it is meant to be read beside would price.
    pub(super) ord_served: std::cell::Cell<u64>,
    /// Point reads this handle answered by the two-source read and by the
    /// layered one (`Reader::read_lone`, `Reader::read_layers`), for a test that has to know which read its
    /// store took (`point_lean_reads`).
    pub(super) lone_reads: std::cell::Cell<u64>,
    /// The gets, puts and read-modify-writes the lean path answered.
    pub(super) lean_ops: std::cell::Cell<u64>,
    /// Conditional writes whose insert of a key the table lacked lost its
    /// slot to another writer and probed again (`Reader::put_if`), for the
    /// test that must know the path was taken.
    pub(super) cond_again: std::cell::Cell<u64>,
    /// The reads and read-modify-writes that took a key for one the live
    /// table lacks by its index's marks (`Index::may_hold`).
    pub(super) marked_out: std::cell::Cell<u64>,
    /// The read-modify-writes that read a key the live table lacks below
    /// it in their own pin.
    pub(super) rmw_below: std::cell::Cell<u64>,
    /// The live table's probes the placed read made (`Reader::read_placed`),
    /// which a read the lean probe found absent from it makes none of.
    pub(super) placed_live_probes: std::cell::Cell<u64>,
    /// The reads this handle has made over the table of a flush whose
    /// segments may be asked for (`Reader::ask_copy`).
    pub(super) copy_reads: std::cell::Cell<u32>,
    pub(super) layer_reads: std::cell::Cell<u64>,
    /// Of `layer_reads`, the ones `read_placed` answered.
    pub(super) placed_reads: std::cell::Cell<u64>,
    /// Of the lean reads, the ones the live table ended, by a tombstone in
    /// the key's chain or as a run of ordered ingest over the key: answered
    /// by the live table alone, whatever the store below it holds
    /// (`point_live_ended_reads`).
    pub(super) live_ended: std::cell::Cell<u64>,
    pub(super) ord_declined: std::cell::Cell<u64>,
    /// This handle's memo of decoded groups (`zfile::ZMemo`,
    /// `Options::zpages_memo`), which goes with the handle.
    pub(super) zmemo: zfile::ZMemo,
    /// The census's window in progress (`ZPages::Auto`): see `ZWindow`.
    pub(super) zwin: std::cell::Cell<ZWindow>,
    /// What an operation's start and end have to look at beyond the read
    /// itself, a bit each (`ATTN_OPEN`, `ATTN_COUNTING`, `ATTN_PAGED`):
    /// whether a census window is open on this handle, set where the window
    /// opens and cleared where it closes or is abandoned; whether the
    /// operation in progress has its wall stamped onto the window
    /// (`zcensus_begin_slow`), the one bit the end hook reads for the
    /// census, so that an operation the stride skips pays a byte's load and
    /// a branch at its end and never the window's copy out of its cell;
    /// and, for the handle's
    /// life, whether its store reads its files through a cache of its own
    /// (`Encryption::Cipher`). The one byte the inlined hooks read, beside
    /// the gate, so that an operation under the raw gate pays a byte's
    /// load and a branch and never the window's copy out of its cell
    /// (`zcensus_begin`). The cipher's bit is in the byte the census had,
    /// and not a test of its own: a test of its own was four instructions
    /// on every read of a store that has no cipher.
    pub(super) attn_open: std::cell::Cell<u8>,
    /// Whether this handle has anything to look at in `attn_open` at all,
    /// a bit each, decided once: `ATTN_CENSUS` for a counted handle of a
    /// store under `Auto` where the controller runs, `ATTN_PAGED` for a
    /// handle of a store under a cipher. Zero for a read under `Off` or
    /// `Always` in the clear, which pays one load and a branch for it, but
    /// for `ATTN_LISTS`, which no start looks at (`Reader::looks_at_start`).
    /// A cell, since `ATTN_LAZY` goes once every segment is
    /// returned to the plain mapping (`Reader::lazy_end`), where the handle's reads return to
    /// the code of a store that verified at its open.
    pub(super) attn: std::cell::Cell<u8>,
    /// The generation of a state at which an outermost operation of this
    /// handle ends with nothing to do behind the two bytes: under
    /// `ATTN_LISTS` alone, the one it last looked over its orders of the
    /// unsealed keys at. `LISTS_LOOK`, no state's, where there is anything
    /// else (`Reader::lists_looked`), so that the end asks this and no more.
    pub(super) lists_at: std::cell::Cell<u64>,
}

/// `Reader::attn`'s census bit, and `Reader::attn_open`'s open window.
pub(super) const ATTN_CENSUS: u8 = 1;
pub(super) const ATTN_OPEN: u8 = 1;
/// The cipher's bit in both.
///
/// No bit at all in a build without the cipher (`cipher`), where no store
/// is under one: every test of it reads a constant there, and the branch
/// behind it is removed.
pub(super) const ATTN_PAGED: u8 = 2;

/// What the end of an outermost operation has work for beside the lists
/// (`ATTN_LISTS`): a census window that counts it, and the cache's looks.
pub(super) const ATTN_ENDS: u8 = ATTN_COUNTING | ATTN_PAGED;

/// Whether `attn` holds `ATTN_PAGED`: never in a build without the cipher
/// (`cipher`), where no store is paged and the question folds away.
pub(super) fn attn_paged(attn: u8) -> bool {
    cfg!(feature = "cipher") && attn & ATTN_PAGED != 0
}
/// `Reader::attn_open`'s operation stamped onto the census's window: set
/// at the operation's start for the operations the window's stride
/// stamps, cleared at its end (`zcensus_end`).
pub(super) const ATTN_COUNTING: u8 = 4;
/// A store whose open left a segment on the checks of its key section
/// (`KeyCheck::AtFirstRead`), in both: its reads end through `end_slow`,
/// as a store under a cipher's do, which answers a piece that failed its
/// word as the damage it is (`Reader::lazy_end`). A store whose
/// open verified every section, or that was created, has neither bit, and
/// pays nothing for the check at first read.
pub(super) const ATTN_LAZY: u8 = 8;
/// The handle keeps an order of unsealed keys (`FormsState::scan_keys`,
/// `FormsState::nested_keys`), in both, from the scan that makes the first
/// (`Reader::keeps_list`), which every scan inside a scan is inside. Its
/// operations begin as they did, and the outermost ends with a compare of
/// two generations (`Reader::lists_stand`), which says whether the store has
/// moved on: then a list of the state it left goes (`Reader::lists_end`). A
/// handle's with a slot alone, since the writer's own is kept current by its
/// commits; one that keeps none has neither bit and pays nothing.
pub(super) const ATTN_LISTS: u8 = 16;
/// `Reader::lists_at` of no state: the end looks (`Reader::leave_slow`).
pub(super) const LISTS_LOOK: u64 = u64::MAX;

/// How long a turn of the segment work verifies pieces ahead of the reads
/// (`Maint::key_check_step`), a batch of `KEY_CHECK_BATCH` at a time: short
/// beside the landings the same thread serves, whose poll is a tenth of a
/// millisecond while one is in flight.
pub(super) const KEY_CHECK_STEP: std::time::Duration = std::time::Duration::from_millis(20);

/// The pieces of a batch of `Maint::key_check_step`'s: four mebibytes at
/// 16 KiB a piece, between two looks at the turn's clock.
pub(super) const KEY_CHECK_BATCH: usize = 256;

/// The pieces of one kernel ask of `Maint::key_check_step`'s, made just
/// before the verify touches them (`Blob::verify_key_pieces`): 32 KiB at
/// 16 KiB a piece, so that a read issued while the verify runs queues
/// behind one device read of the verify's at most: the largest run at
/// which a reader beside the verify was measured to read as one beside
/// none, the verify still reading the section faster than the faults of
/// a walk under the kernel's own readahead did.
pub(super) const KEY_CHECK_ASK: usize = 2;

/// `Reader::looks`: a handle whose fills look for no ask; the upkeep
/// thread's understudy; the writer's own handle in a store under a
/// cipher, whose looks are rests.
pub(super) const LOOKS_NONE: u8 = 0;
pub(super) const LOOKS_UNDERSTUDY: u8 = 1;
pub(super) const LOOKS_WRITER_RESTS: u8 = 2;
/// A handle that is not the writer's, in a store under a cipher: its
/// looks are rests too, where they fall ahead of its outermost read's
/// walk (`Reader::abandon_slow`).
pub(super) const LOOKS_READER_RESTS: u8 = 3;

/// `FormsState::abandoned` for "not asked" in a store under a cipher,
/// where it is `u64::MAX` in one in the clear: every look of a fill finds
/// it and is a rest (`Reader::abandon_slow`). Below it, the scan count an
/// ask was noted at.
pub(super) const REST_HERE: u64 = u64::MAX - 1;

/// `Shared::abandon_at` while the writer waits for an upkeep whose every
/// form it drops (`Reader::bring_fs_home_to_drop`), and
/// `FormsState::abandoned` where a step found it: an ask no scan makes
/// stale, and one that says nothing of the writes outrunning the upkeep.
pub(super) const DROP_ASKED: u64 = u64::MAX - 2;

/// The builder ahead's word (`Ahead::stop`): told to stop; and, in a store
/// under a cipher, to rest at each block until it is.
pub(super) const AHEAD_STOP: u8 = 1;
pub(super) const AHEAD_REST: u8 = 2;

/// The census's window on a handle (`zselect` S2, design 4.3). What the
/// engine cannot see is that a read blocked: the first touch of lent
/// bytes is a page fault inside `seg_read`, and it is inferred from
/// outside, from the thread's own counters, and not by timing lookups
/// against a threshold. A window brackets `n` operations, or as many as
/// three census ticks hold for a sparse handle, and holds what the
/// operations it stamped read at their own starts and ends: their
/// thread's major faults, its CPU and the wall. It is opened by the first
/// operation under a gate other than the raw one, closed by the first
/// operation past its end, and its sums go onto the slot's census words
/// if it counted: under one gate, and by class, since a scan of a hundred
/// touches three pages where a read touches one. The three are the
/// operations' own and not the handle's. A handle idle between its calls
/// would read its idleness as fault time otherwise, and one whose thread
/// works between them -- a store inside a server, a query's parse and its
/// answer around each read -- would read that work as the cost of a read
/// and take it out of the price of a fault. And the faults were the
/// thread's between a window's two ends, which held whatever else the
/// thread faulted on, and asked that one thread hold the handle from the
/// one end to the other: a server gives a table's handle to whichever
/// connection asks next, and at four connections three windows in four
/// closed on a thread that had not opened them and counted for nothing,
/// every one where the handle read by key and then by range (MySup's
/// `bench/runs/m2`). An operation begins and ends on one thread, so what
/// it reads at its two ends is of one counter whichever thread holds the
/// handle before and after it. A window with a
/// commit inside counts for the faults an operation and not for the price
/// of a fault, which is `(busy wall - CPU) / faults` and would carry the
/// commit's fsync. `n` is resized at each close so that a window lasts about
/// [`ZWINDOW_TARGET`] of wall. In FITS (the raw gate) no window is opened
/// and an operation pays a load and a branch.
#[derive(Clone, Copy)]
pub(super) struct ZWindow {
    /// Operations to go before the window closes.
    pub(super) down: u32,
    /// The window's length in operations, resized at each close.
    pub(super) n: u32,
    /// The window's operations by class, counted at their starts.
    pub(super) reads: u32,
    pub(super) scans: u32,
    /// The gate at the open.
    pub(super) gate: u8,
    /// The controller's tick count at the open; the store's commit
    /// position (the state's generation and the live table's committed
    /// log length, as `note_read` reads it) at the open.
    pub(super) tick: u64,
    pub(super) commit: (u64, usize),
    /// The class of the operation in progress, a scan's or a read's.
    pub(super) scan: bool,
    /// Whether a stamped operation's faults went unread, at either of its
    /// ends: the window counts for nothing.
    pub(super) lost: bool,
    /// The keys the window's stamped scans walked, the head's and the
    /// tail's, for the mean scan length.
    pub(super) skeys: [u64; 2],
    /// The wall at the open, and the stamped operations' sums, the
    /// head's first and the tail's second (`head`): their busy wall, ns,
    /// and, by class within each, a read's first and a scan's second,
    /// their thread's CPU, ns, and their thread's major faults.
    pub(super) opened: std::time::Instant,
    pub(super) busy: [u64; 2],
    pub(super) opcpu: [[u64; 2]; 2],
    pub(super) opflt: [[u64; 2]; 2],
    /// What the stamped point reads that faulted waited, their wall less
    /// their CPU, ns, the head's and the tail's. No scan's, whose wall is
    /// its callback's too, and no read's that took no fault.
    pub(super) rwait: [u64; 2],
    /// The operation in progress began at, by the wall, by its thread's
    /// CPU clock and by its thread's major faults (`u64::MAX`: unread),
    /// and whether it is one the window counted: the
    /// writer's operations end in the same hook as its reads, and a put's
    /// or a commit's wall is no read's.
    pub(super) t0: std::time::Instant,
    pub(super) c0: u64,
    pub(super) f0: u64,
    pub(super) counting: bool,
    /// The window's head and its tail. The head is the operations
    /// stamped every one, their wall, their CPU and their faults read at
    /// their two ends: all of a window under `ZBUSY_SAMPLED_FROM`
    /// operations and the first `ZBUSY_HEAD` of a longer one. `head` of
    /// them are still to come and `hops` have begun, by class. The tail
    /// is a longer window's operations after its head, stamped one in
    /// `ZBUSY_STRIDE`, each by a draw (`zdrawn`) from `draw`, the
    /// handle's from its making; `sampled` of them are stamped so far, by
    /// class, and `tail` says the operation in progress is one of them.
    pub(super) head: u32,
    pub(super) hops: [u32; 2],
    pub(super) tail: bool,
    pub(super) sampled: [u32; 2],
    pub(super) draw: u32,
}

/// A window's length in operations at first, and its bounds.
pub(super) const ZWINDOW_MIN: u32 = 64;
pub(super) const ZWINDOW_MAX: u32 = 1 << 20;
/// What a window's wall is resized toward.
pub(super) const ZWINDOW_TARGET: std::time::Duration = std::time::Duration::from_millis(100);
/// Census ticks (`zselect::CENSUS_INTERVAL` each) after which a window
/// closes at its next operation whatever its countdown says: two to
/// three hundred milliseconds, so a sparse handle's window closes too.
pub(super) const ZWINDOW_TICKS: u64 = 3;
/// One operation in this many is stamped in the tail of a window of
/// `ZBUSY_SAMPLED_FROM` operations or more, drawn and not counted off
/// (`zdrawn`); every operation of a shorter window is stamped, and the
/// first `ZBUSY_HEAD` of a longer one. A stamp is four calls into the
/// kernel, two of the thread's CPU clock and two of its faults (`zstamp`,
/// `Reader::zcensus_faults`): 191-200 ns a read of the clock and
/// 160-165 ns a read of the faults where MySup was measured, 0.72 µs a
/// stamp by their sum, which is under three quarters of a millisecond of
/// the hundred a window of 1023 lasts, and for a longer one 46 µs for its
/// head and 45 ns an operation after it.
pub(super) const ZBUSY_STRIDE: u32 = 16;
pub(super) const ZBUSY_SAMPLED_FROM: u32 = 1024;
/// The operations a long window stamps every one before it draws: the
/// least the controller takes for evidence (`zselect::MIN_EVIDENCE_OPS`),
/// so that what it takes is operations read. A window sized for a
/// thousand operations or more that the ticks close after a few, a
/// handle's that slowed, drew one stamp in sixteen of them: four of
/// sixty-five, and none of one such window in sixty-six, and a second of
/// sixty-four operations counted was four read. The head and the tail
/// are summed apart, the tail scaled by its own stamps, so the head's
/// operations stand for themselves and no more (`zdrawn`).
pub(super) const ZBUSY_HEAD: u32 = zselect::MIN_EVIDENCE_OPS as u32;
/// A handle's scans ask for the pages they will cross after their first
/// (`zfile::ZMemo::asks_ahead`) where the scans of its last window that
/// counted any took one fault in this many or more: the design's 3.5,
/// 0.05 a scan. Out of core a walk through the compact form faults on
/// each page it crosses in turn; asked for at once, the pages after the
/// first come in while the walk decodes the first. MySup's ranges of a
/// hundred rows under a gibibyte faulted 4.47 times a scan, and 0.75
/// with every walk asking (its `bench/runs/m2-first`). In core the scans
/// fault nothing and ask nothing, where the advice would be a call into
/// the kernel a scan for pages that are there.
pub(super) const ZSCAN_AHEAD_PER: u64 = 20;

/// Whether an operation of a long window's tail is stamped: one chance in
/// `stride`, drawn for each operation by itself. Counted off one in
/// sixteen, a handle
/// whose operations repeat with a period sixteen divides -- a read by key
/// and a range by turns, or three and one -- was stamped at one place of
/// its period for as long as it ran, and the operations of its other
/// class were never read at all. And a window's first operation, stamped
/// always and scaled with the rest, stood for sixteen of them: the first
/// operation of a handle that had sat idle, which faults where the ones
/// after it do not, read as sixteen faults. `draw` is the handle's word,
/// stepped at each draw (xorshift) and never zero.
#[inline]
pub(super) fn zdrawn(draw: &mut u32, stride: u32) -> bool {
    let mut x = *draw;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *draw = x;
    (u64::from(x) * u64::from(stride)) >> 32 == 0
}

/// The two clocks a stamped operation reads at its start and again at its
/// end: its thread's CPU, then the wall. One function for both ends, so
/// that the order is one. Each of the operation's two spans then holds
/// one read of the CPU clock, which is a call into the kernel, and the
/// price of a fault, which is drawn from their difference, none: read in
/// one order at the start and in the other at the end, an operation that
/// did nothing read the length of that call between its wall and its CPU,
/// either way round. The cost of a read carries the one call, a read
/// through either form alike. The operation's faults are read outside
/// both spans, before this at its start and after it at its end
/// (`Reader::zcensus_faults`), so the two calls that read them are in
/// neither.
#[inline]
pub(super) fn zstamp() -> (u64, std::time::Instant) {
    let cpu = thread_cpu_ns();
    (cpu, std::time::Instant::now())
}

impl ZWindow {
    pub(super) fn closed() -> ZWindow {
        let now = std::time::Instant::now();
        ZWindow {
            down: 0,
            n: ZWINDOW_MIN,
            reads: 0,
            scans: 0,
            gate: zselect::GATE_RAW,
            tick: 0,
            commit: (0, 0),
            scan: false,
            lost: false,
            skeys: [0; 2],
            opened: now,
            busy: [0; 2],
            opcpu: [[0; 2]; 2],
            opflt: [[0; 2]; 2],
            rwait: [0; 2],
            t0: now,
            c0: 0,
            f0: 0,
            counting: false,
            head: 0,
            hops: [0; 2],
            tail: false,
            sampled: [0; 2],
            draw: 0x9e37_79b9,
        }
    }
}

/// Whether a commit's fill may build forms for the blocks its settle filed
/// into (`Options::forms_settle_builds`): the forms it builds stay in the
/// process's memory from the write until a scan reads them, and under a
/// memory bound that memory is the page cache's, so the fill builds only
/// while the memory group's file refaults hold still -- none seen grow in
/// the last `SETTLE_ROOM_QUIET`, read at most every `SETTLE_ROOM_PERIOD`.
#[derive(Clone, Copy)]
pub(super) struct SettleRoom {
    pub(super) checked: Option<std::time::Instant>,
    pub(super) refaults: Option<u64>,
    pub(super) faulted: Option<std::time::Instant>,
    pub(super) room: bool,
}

/// How often the fill reads the group's refaults, and how long after one
/// grows it builds nothing: a read of the cgroup's files is tens of
/// microseconds, and a commit is a few hundred.
pub(super) const SETTLE_ROOM_PERIOD: std::time::Duration = std::time::Duration::from_millis(100);
pub(super) const SETTLE_ROOM_QUIET: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether a reading of the group's refaults says they moved, for the
/// fills' room: `grew` refaults since the reading `over` ago, the group
/// refaulting past the controller's pressure line over a period the quiet
/// covers. A reading older than the quiet is a baseline for the next and
/// says nothing of now, since the growth it shows cannot be placed. The
/// first shape closed the room at any growth over any period: a reading
/// twenty-six seconds old, or three pages in a hundred milliseconds, a
/// group at its limit's background.
pub(super) fn refaults_moved(grew: u64, over: std::time::Duration) -> bool {
    over <= SETTLE_ROOM_QUIET && grew as f64 > zselect::PRESSURE_REFAULTS_PER_S * over.as_secs_f64()
}

#[cfg(test)]
mod settle_room_tests {
    use super::{refaults_moved, zselect, SETTLE_ROOM_PERIOD, SETTLE_ROOM_QUIET};
    use std::time::Duration;

    /// The fills' room reads the group's refaults as moved where they grew
    /// past the controller's pressure line over a period the quiet covers:
    /// a few pages a reading are a group at its limit's background, and
    /// growth since a reading older than the quiet cannot be placed in it.
    #[test]
    fn the_fills_room_reads_the_groups_pressure_and_not_a_refault() {
        let line = zselect::PRESSURE_REFAULTS_PER_S;
        let period = SETTLE_ROOM_PERIOD;
        let at = (line * period.as_secs_f64()) as u64;
        // The row's own readings: three pages in a hundred milliseconds,
        // and the read pass's refaults seen across twenty-six seconds.
        assert!(!refaults_moved(3, period));
        assert!(!refaults_moved(24_481, Duration::from_millis(26_806)));
        // The line itself, either side, at the period and at the quiet.
        assert!(!refaults_moved(at, period), "at the line: {at}");
        assert!(refaults_moved(at + 1, period), "past it");
        let quiet = (line * SETTLE_ROOM_QUIET.as_secs_f64()) as u64;
        assert_eq!(quiet as f64, line * SETTLE_ROOM_QUIET.as_secs_f64());
        assert!(!refaults_moved(quiet, SETTLE_ROOM_QUIET), "at it");
        assert!(refaults_moved(quiet + 1, SETTLE_ROOM_QUIET));
        assert!(
            !refaults_moved(100 * quiet, SETTLE_ROOM_QUIET + Duration::from_millis(1)),
            "a reading older than the quiet is a baseline"
        );
        // Nothing grew: nothing moved.
        assert!(!refaults_moved(0, period));
    }
}

/// The least the list of the fills' forms holds before it is pruned
/// (`Reader::prune_settle_built`), for a store of a few blocks.
pub(super) const SETTLE_BUILT_LIST: usize = 64;

/// A handle's counts of one kind, a cell a count. As one cell of an array
/// each bump read the array, wrote one word of it on the stack and copied
/// the array back, and the copy's sixteen-byte load spans the eight-byte
/// store the bump just made, which the core does not forward: a stall a
/// bump, on every scan, and a profile of the scrambled E put it on the copy
/// (`walk_kinds`, `choices`). A bump here is one load and one store of its
/// own word.
pub(super) struct Counts<const N: usize>(pub(super) [std::cell::Cell<u64>; N]);

impl<const N: usize> Counts<N> {
    pub(super) fn new() -> Counts<N> {
        Counts(std::array::from_fn(|_| std::cell::Cell::new(0)))
    }
    pub(super) fn get(&self) -> [u64; N] {
        std::array::from_fn(|i| self.0[i].get())
    }
    pub(super) fn set(&self, v: [u64; N]) {
        for (c, v) in self.0.iter().zip(v) {
            c.set(v);
        }
    }
    #[inline]
    pub(super) fn add(&self, i: usize, d: u64) {
        let c = &self.0[i];
        c.set(c.get() + d);
    }
    #[inline]
    pub(super) fn sub_sat(&self, i: usize, d: u64) {
        let c = &self.0[i];
        c.set(c.get().saturating_sub(d));
    }
}

/// A handle's upkeep for its range reads: its block tables, its scan
/// snapshot, the writes it has read from the log and not yet filed,
/// and the positions all of them are current to. Apart from the
/// `Reader` that holds it because the writer's can be lent: see
/// `FormsCell`.
/// What a snapshot kept for the scans inside a scan's callback is of
/// (`FormsState::nested_keys`): the state's generation, its live table by
/// address, and how many of the table's entries the handle reads.
pub(super) type NestedOf = (u64, usize, usize);

pub(super) struct FormsState {
    /// The block cache's table for each segment, by position in `segs`, made
    /// on first use and dropped whenever the segments change. One load finds
    /// a block; nothing is hashed. This handle's own: a reader handle has
    /// tables of its own over the same segments.
    pub(super) tables: std::cell::RefCell<Vec<std::cell::RefCell<Option<BlockTable>>>>,
    /// Sorted keys of the unsealed sources (memtable + frozen), built lazily
    /// by `scan` and reused until a write or a seal changes what is
    /// unsealed. Without this, every scan walked the whole memtable: the
    /// ext-kv scan phase spent 15 minutes a rep in that walk, twice -- once
    /// through the live table and once through the frozen one.
    pub(super) scan_keys: std::cell::RefCell<Option<(u64, std::sync::Arc<Snapshot>)>>,
    /// Where a walk that stopped at its bytes goes on from
    /// (`Reader::scan_merged` under `STOPS`), until its caller takes it.
    pub(super) stopped: std::cell::Cell<Option<Vec<u8>>>,
    /// The unsealed keys for a scan made from inside a scan's callback
    /// (`Reader::scan_nested`), with the state's generation, its live
    /// table and the entries of it the snapshot covers: an order of the
    /// keys and nothing copied of their values, built at the first such
    /// scan of a state as far as the handle reads it and taken by every
    /// one after. Borrowed for a look and never across a callback.
    pub(super) nested_keys: std::cell::RefCell<Option<(NestedOf, std::sync::Arc<Snapshot>)>>,
    /// The refusal a snapshot's build met (`Reader::refresh_snapshot_to`),
    /// with `scan_keys` left empty for it: what the read that finds the
    /// cache empty answers.
    pub(super) snap_refused: std::cell::Cell<Option<std::io::Error>>,
    /// Whether any partition holds a cached block, so a write with nothing
    /// cached skips the lookup that would drop one.
    pub(super) cache_used: std::cell::Cell<bool>,
    /// Bytes the built blocks hold, kept exact at every build,
    /// eviction and drop, for the budget.
    pub(super) cache_bytes: std::cell::Cell<usize>,
    /// The bytes this cache was last granted to hold, zero for none past the
    /// store's own budget, and what a caller's handle's lacks of them, which
    /// is its part of `StoreBytes::handles_unfilled`.
    pub(super) granted_to: std::cell::Cell<usize>,
    pub(super) unfilled: std::cell::Cell<usize>,
    /// Bytes of forms this handle has freed since the segment work's
    /// thread was last asked to look at the allocator
    /// (`Options::forms_trim_bytes`).
    pub(super) freed: std::cell::Cell<usize>,
    /// Counts scans on the block path; a block records the count when walked,
    /// and the budget sheds the block with the oldest.
    pub(super) scan_tick: std::cell::Cell<u32>,
    /// The state of the sampler that picks blocks to shed.
    pub(super) shed_seed: std::cell::Cell<u64>,
    /// Keys written since the last scan on the block path, as (key offset,
    /// key length, created) in the live memtable's arena, with a run of
    /// writes to one key recorded once. The next scan drops the blocks they
    /// land in and files the distinct keys at once: a write that sought its
    /// key in its partition to drop the block itself would pay that seek in
    /// a mix that never scans.
    pub(super) pending: std::cell::RefCell<Vec<(u32, u32, bool, u32)>>,
    /// Writes read from a table's log, as `pending` holds them, that the
    /// table has been frozen since: each list with its table, whose arena
    /// the offsets are in. A freeze leaves the writer's tables to the next
    /// look at the log (`rebase_tables`), which moves `pending` here with
    /// the rest of the frozen table's log, to settle with no live entry.
    pub(super) pending_frozen: std::cell::RefCell<PendingFrozen>,
    /// A settled write's resolved run, built here and spliced into the
    /// block: one buffer for every write of a settle, where a `Vec` built
    /// from empty per write was a malloc, a realloc and a free apiece,
    /// two fifths of a settle's instructions.
    pub(super) settle_run: std::cell::RefCell<Vec<u8>>,
    /// The live offsets of one settled key's chain, for the same reason
    /// `settle_run` is one buffer.
    pub(super) settle_offs: std::cell::RefCell<Vec<usize>>,
    /// The one `Clean` form every clean block's slot shares: a block
    /// materialized clean was wrapped in an `Arc` of its own, a malloc a
    /// block, 75 of a pass of a hundred scans after a burst of a hundred
    /// writes, for a form that holds nothing.
    pub(super) clean: std::sync::Arc<Cached>,
    /// The chain-offset scratch a build or a walk's emissions use,
    /// `BuildCtx::take_offs`.
    pub(super) emit_offs: std::cell::RefCell<Vec<usize>>,
    /// Whether any table holds a block built or patched
    /// since the last publish; the writer's own handle alone sets it.
    pub(super) dirty_any: std::cell::Cell<bool>,
    /// The blocks marked so (`BlockTable::dirty`), by partition and block,
    /// each once while its mark stands: what a publish goes over. One whose
    /// table has gone since is passed over there.
    pub(super) dirty_blocks: std::cell::RefCell<Vec<(u32, u32)>>,
    /// Whether every block an unsealed key overlays has a
    /// form in this handle's tables, which the state's `forms_complete`
    /// takes at each publish.
    pub(super) tables_complete: std::cell::Cell<bool>,
    /// The partitions a check of complete tables could not make, their
    /// bounds unread (`Reader::check_empty_slots`).
    #[cfg(debug_assertions)]
    pub(super) unchecked: std::cell::Cell<u64>,
    /// The patches since a copy's dead bytes were last checked
    /// (`Reader::check_dead`).
    #[cfg(debug_assertions)]
    pub(super) dead_owed: std::cell::Cell<usize>,
    /// The value bytes this handle's scans asked for ahead of their walks
    /// (`Reader::prefetch_walk`).
    #[cfg(debug_assertions)]
    pub(super) asked: std::cell::Cell<u64>,
    /// The segments those asks looked in, and the asks.
    #[cfg(debug_assertions)]
    pub(super) asked_segs: std::cell::Cell<u64>,
    #[cfg(debug_assertions)]
    pub(super) asks: std::cell::Cell<u64>,
    /// The ask to give the forms up (`Shared::abandon_at`) as a step of
    /// the upkeep thread's pass found it, `u64::MAX` when none did: the
    /// step stops where it is, every caller up to the pass returns, and
    /// the forms are given up where nothing is borrowed
    /// (`Reader::abandon_forms`), the pass's end at the latest, so that
    /// tables a step left half-settled never go back to the writer. The
    /// writer's own word where its fill gives up (`Reader::writer_rest`).
    pub(super) abandoned: std::cell::Cell<u64>,
    /// What the writer's own looks have rested and worked at one end of its
    /// log (`Reader::writer_rest`).
    pub(super) rests: std::cell::Cell<WriterRests>,
    /// `Options::scan_forms_off_unreused`: the start blocks of recent
    /// scans, direct-mapped; the window's scans and the ones whose start
    /// a recent scan's was; and whether this handle keeps no forms.
    pub(super) reuse_ghost: std::cell::RefCell<Vec<u64>>,
    pub(super) reuse: std::cell::Cell<(u32, u32)>,
    pub(super) forms_off: std::cell::Cell<bool>,
    /// The automatic budget (`Options::scan_cache_auto`) has bound: the
    /// cache passed it with no room to grow into, and this handle keeps it
    /// as a budget it was given keeps it, until the memory leaves room for
    /// the `bound_at` bytes the cache held then (`Reader::unbind_for_room`).
    /// Where `bound_beside` says the forms beside the writer's cache bound
    /// it, whose own were within the budget, it is until none stand
    /// (`Reader::unbind_cache`).
    pub(super) cache_bound: std::cell::Cell<bool>,
    pub(super) bound_beside: std::cell::Cell<bool>,
    pub(super) bound_at: std::cell::Cell<usize>,
    /// The automatic budget as this handle has grown it into the room the
    /// partitions leave (`Options::scan_cache_auto_room`), zero until it
    /// has: a handle's own, since each handle's cache is its own and the
    /// room is read with every cache in it.
    pub(super) auto_grown: std::cell::Cell<usize>,
    /// Of what it has grown to and was granted, what the memory was read
    /// short by since (`Reader::hold_grown`): out of both until it is read
    /// with the room again.
    pub(super) auto_cut: std::cell::Cell<usize>,
    /// The store's own budget `auto_grown` was grown from: one under it is
    /// a memory limit come down (`grown_under`).
    pub(super) auto_own: std::cell::Cell<usize>,
    /// Whether `auto_grown` is a grant of the raw records' place
    /// (`Options::scan_cache_copies_fit`), and the budget from before the
    /// grant, which a point read come near returns it to
    /// (`Reader::cache_budget`).
    pub(super) auto_credit: std::cell::Cell<bool>,
    pub(super) auto_base: std::cell::Cell<usize>,
    /// The blocks walked for want of room since one was built
    /// (`Reader::no_room`).
    pub(super) short_turns: std::cell::Cell<u32>,
    /// When the budget was last held to the memory (`Reader::hold_budget_look`).
    pub(super) credit_looked: std::cell::Cell<Option<std::time::Instant>>,
    /// And when one that has bound was last looked at (`Reader::bound_look`).
    pub(super) bound_looked: std::cell::Cell<Option<std::time::Instant>>,
    /// `Shared::tables_landed` as the upkeep thread's pass in flight
    /// pinned its state, and what a table landed under the pin costs
    /// (`MemTable::kept_bytes` of the largest table the state stands on),
    /// zero until a landing makes it wanted: what the pass holds that
    /// would otherwise be freed (`Reader::abandon_asked`).
    pub(super) pass_landed: std::cell::Cell<u64>,
    pub(super) pass_unit: std::cell::Cell<u64>,
    /// The ask in `abandoned` was the pass's own pin's, not the writer's.
    pub(super) abandon_pinned: std::cell::Cell<bool>,
    /// The state's scan count at the last commit this handle
    /// maintained the canonical forms at; a commit with the count
    /// unmoved maintains nothing.
    pub(super) scans_seen: std::cell::Cell<u64>,
    /// The store's scan count
    /// as this handle last saw it at a commit, the writes it has counted
    /// over the store's life (the log's growth, summed across the live
    /// tables, from the table and length it last counted at), and the
    /// count at the last scan it saw.
    pub(super) scans_life_seen: std::cell::Cell<u64>,
    pub(super) writes_seen: std::cell::Cell<u64>,
    pub(super) writes_at_scan: std::cell::Cell<u64>,
    pub(super) log_counted: std::cell::Cell<(u64, usize)>,
    /// What the reads chose, for a run to report:
    /// promotions, drops by a write, walks over a copy, walks over the
    /// cheap form, and the copies' bytes.
    pub(super) choices: Counts<5>,
    /// The forms the writer's block walks met: copies, sparse forms,
    /// anything else -- what a pass after a burst is walking.
    pub(super) walk_kinds: Counts<3>,
    /// The blocks this handle built, by the form's kind -- copy, sparse,
    /// wide, clean -- the covered blocks it copied on their second touch,
    /// and the blocks the budget shed (`Db::build_kinds`).
    pub(super) built_kinds: Counts<4>,
    pub(super) recopies: std::cell::Cell<u64>,
    pub(super) sheds: std::cell::Cell<u64>,
    /// The wide walks this handle made (`Db::wide_walks`).
    pub(super) wide_walks: std::cell::Cell<u64>,
    /// Seeks whose stride window's directory lines were asked for ahead
    /// of the heads' read (`Reader::scan_seek`), the window
    /// empty or not: one a scan's start on the block path.
    pub(super) dir_prefetches: std::cell::Cell<u64>,
    /// Scans that started a copy walk at the seek's rank, and that
    /// searched the copy.
    pub(super) copy_starts: Counts<2>,
    /// The settle's patches of a copy by how each found its entry: at the
    /// key's rank, and by a search of the copy (`Db::copy_patches`).
    pub(super) copy_patches: Counts<2>,
    /// Copies packed at their build (`Options::copy_packed`), and packed
    /// copies a patch made the three buffers again.
    pub(super) copy_packs: Counts<2>,
    /// Writes a settle filed with their cut unresolved, and filed cuts a
    /// build resolved by a seek; a build over a covered partition resolves
    /// them where its walk stops and counts none.
    pub(super) lazy_cuts: Counts<2>,
    /// The writes over forms a settle may still resolve to their cuts, for a
    /// caller's handle out of core: past them the form is dropped
    /// (`Reader::lazy_block`, `HANDLE_EXACT_MOST`), counted from the settle's
    /// start (`Reader::settle_moved`), or from where its faults say that the
    /// records are not in memory (`Reader::resolves_fault`). `u32::MAX` is no
    /// bound.
    pub(super) exact_left: std::cell::Cell<u32>,
    /// Forms dropped for a write whose cut was left unresolved.
    pub(super) uncut_dropped: std::cell::Cell<u64>,
    /// Patches that took a key's run from its own chain as the one source
    /// that can hold it, and patches that appended a key past a copy's
    /// last entry on one compare.
    pub(super) settle_short: Counts<2>,
    /// The settle's resolves whose stride was planned ahead
    /// (`Options::settle_seek_ahead`).
    pub(super) seeks_planned: std::cell::Cell<u64>,
    /// The settle's patches whose lines were asked for by the cut
    /// (`Options::settle_patch_at_cut`).
    pub(super) patch_asks: std::cell::Cell<u64>,
    /// Keys whose block form's header a settle asked for ahead
    /// (`Options::settle_form_ahead`), and keys whose lines of the block
    /// table it asked for ahead (`Options::settle_table_ahead`).
    pub(super) settle_ahead: Counts<2>,
    /// The largest commit lent to the pass in flight on the upkeep thread
    /// since the thread was last caught up (`UpkeepTo::big`), for
    /// `settle_due` to tell a burst's batch from a mix's;
    /// zero off the thread.
    pub(super) pass_batch: std::cell::Cell<u64>,
    /// `UpkeepTo::lent` of the pass in flight on the upkeep thread, for the
    /// pass to say it is filed ahead of its fill; zero off the thread.
    pub(super) pass_lent: std::cell::Cell<u64>,
    /// A fill the upkeep thread left for a later pass because the writer
    /// had posted a newer commit (`Reader::fill_deferred`), and no fill
    /// has run since: the pass that finds nothing posted
    /// behind it is due for the fill whatever it has to file
    /// (`settle_due`). Without it the later pass was due only by its own
    /// backlog, and a commit that added nothing to the log -- an empty
    /// one, posted while the pass for the last writes was in flight --
    /// brought a pass with nothing to file: the fill was left by the one
    /// and not taken up by the other, and the store's forms waited for a
    /// scan to build them.
    pub(super) fill_owed: std::cell::Cell<bool>,
    /// Block walks that stopped at the last key of a window cut short of
    /// its sources and resumed the scan above it (`Overlay::cut`), for the
    /// test that must know the path was taken.
    pub(super) window_resumes: Counts<1>,
    /// The key a block scan resumes from where its walk stopped at a cut
    /// window (`walk_cut`), kept between resumes and not copied into a
    /// fresh `Vec` each.
    pub(super) resume_key: std::cell::RefCell<Vec<u8>>,
    /// The least keys the next window over a wide block takes from a source
    /// (`Reader::window_least_or`), where the walk is a scan's going on
    /// (`Reader::scan_blocks_resumed`); zero once taken.
    pub(super) window_least: std::cell::Cell<usize>,
    /// Whether the last block walk stopped at the last key of a window cut
    /// short of its sources (`Overlay::cut`) and not at its limit or the
    /// store's end: set where the cut is met, and read by the scan only
    /// where the walk came back short of the limit (`Reader::scan_in`).
    /// Bit 0 says the cut; bit 1 that the walk counted a hit on the
    /// canonical forms, which the walk made again takes back by this word
    /// and by no second reading of the forms' position
    /// (`Reader::uncount_scan`).
    pub(super) walk_cut: std::cell::Cell<u8>,
    /// What the settles met, for a measurement of the
    /// backlog's density: settles, keys, and blocks those keys fall in.
    pub(super) settle_density: Counts<3>,
    /// The commits whose maintenance filed nothing, by the clause of
    /// `settle_due` that said so: the forms given up, the store far from
    /// its scans, every commit's filing wanted and no room to build what
    /// it files into (`SettleRoom`), and nothing due under the rules left.
    pub(super) settle_refused: Counts<4>,
    /// The blocks the last settle filed a write into that held no form
    /// (`Options::forms_settle_builds`): built by the commit's fill after
    /// the snapshot has moved.
    pub(super) settle_blocks: std::cell::RefCell<Vec<(u32, u32)>>,
    /// Forms the fill built for those blocks, over the store's life.
    pub(super) settle_built: std::cell::Cell<u64>,
    /// Whether the fill may build them now (`SettleRoom`), and the blocks
    /// it built with the scan tick each was built at, for a shed of the
    /// ones no scan has walked since when the room goes; and the forms so
    /// shed, over the store's life. A place is a partition's in `tables`, and
    /// moves with its table (`Reader::rebase_tables`).
    pub(super) settle_room: std::cell::Cell<SettleRoom>,
    pub(super) settle_built_at: std::cell::RefCell<Vec<(u32, u32, u32)>>,
    pub(super) settle_shed: std::cell::Cell<u64>,
    /// Every built block holding bytes, as (partition index, block), so the
    /// sampler draws from blocks and never from empty slots. Sampling slots
    /// was tried: with a tenth of them built, a round of eight misses ended
    /// the shedding and one large block left the cache twice its budget.
    pub(super) built: std::cell::RefCell<Vec<(u32, u32)>>,
    /// The live memtable rehashed since the snapshot was built, so its slot
    /// indices are stale and the next scan rebuilds. Counts the snapshot's
    /// rebuilds, so a table can tell whether its bounds were walked over the
    /// snapshot that stands.
    pub(super) snap_gen: std::cell::Cell<u64>,
    /// Slots of the keys the live memtable gained since the scan snapshot was
    /// built, sorted by key, so a commit does not force a rebuild:
    /// materialization merges these with the snapshot's keys.
    pub(super) snap_added: std::cell::RefCell<Vec<u32>>,
    /// Live slots written since the scan snapshot's runs were copied, by the
    /// write log from the snapshot's `log_at`: a key here is read from its
    /// chain, not its run. See `Snapshot::vals`.
    pub(super) snap_stale: std::cell::RefCell<SlotSet>,
    /// How far into the memtable's write log this handle has looked, and
    /// the generation it looked in: a new generation is a new memtable
    /// or a new segment set, and the log is read from the start again.
    pub(super) log_seen: std::cell::Cell<usize>,
    pub(super) log_gen: std::cell::Cell<u64>,
    /// How many of the live memtable's entries the scan snapshot covers:
    /// a key the log says was created at a number below it is in the
    /// snapshot already, not a key to file.
    pub(super) snap_entries: std::cell::Cell<usize>,
    /// The builder ahead of the reader, while one is running or has forms
    /// still to install. The writer's handle alone has one.
    pub(super) ahead: std::cell::RefCell<Option<Ahead>>,
    /// The memtables of the state this handle's log position and
    /// snapshot are of (`log_gen`), by identity: what a state published
    /// by someone else is compared against when the writer's tables are
    /// carried to it (`rebase_tables`). Weak, so a table sealed and
    /// replaced is not kept alive by a writer that has not looked since.
    pub(super) over: std::cell::RefCell<Option<SyncedOver>>,
}

/// Writes awaiting their settle, per table they were read from; see
/// `FormsState::pending_frozen`.
pub(super) type PendingFrozen = Vec<(std::sync::Arc<MemTable>, Vec<(u32, u32, bool, u32)>)>;

/// The values a handle's put replaced (`Reader::rmw_spread`): the older ones,
/// oldest first, and the live table's where they lie, newest first.
pub(super) type LaidOver<'t> = (ChainCopy, Vec<&'t [u8]>);

/// The live and the frozen memtables a handle's upkeep was last current
/// over; see `FormsState::over`.
pub(super) struct SyncedOver {
    pub(super) mem: std::sync::Weak<MemTable>,
    pub(super) frozen: Vec<std::sync::Weak<MemTable>>,
    /// `State::lives` at the look.
    pub(super) lives: u64,
}

/// Whether `noted` names the tables of `now`, one for one in order, by
/// identity: a `Weak` keeps its allocation, so an address it names is
/// not another table's.
pub(super) fn same_tables(
    noted: &[std::sync::Weak<MemTable>],
    now: &[std::sync::Arc<MemTable>],
) -> bool {
    noted.len() == now.len()
        && noted
            .iter()
            .zip(now)
            .all(|(a, b)| std::ptr::eq(a.as_ptr(), std::sync::Arc::as_ptr(b)))
}

impl FormsState {
    pub(super) fn new() -> FormsState {
        FormsState {
            tables: std::cell::RefCell::new(Vec::new()),
            scan_keys: std::cell::RefCell::new(None),
            stopped: std::cell::Cell::new(None),
            nested_keys: std::cell::RefCell::new(None),
            snap_refused: std::cell::Cell::new(None),
            cache_used: std::cell::Cell::new(false),
            cache_bytes: std::cell::Cell::new(0),
            granted_to: std::cell::Cell::new(0),
            unfilled: std::cell::Cell::new(0),
            freed: std::cell::Cell::new(0),
            scan_tick: std::cell::Cell::new(0),
            shed_seed: std::cell::Cell::new(0x9E37_79B9_7F4A_7C15),
            pending: std::cell::RefCell::new(Vec::new()),
            pending_frozen: std::cell::RefCell::new(Vec::new()),
            settle_run: std::cell::RefCell::new(Vec::new()),
            settle_offs: std::cell::RefCell::new(Vec::new()),
            clean: std::sync::Arc::new(Cached::Clean),
            emit_offs: std::cell::RefCell::new(Vec::new()),
            dirty_any: std::cell::Cell::new(false),
            dirty_blocks: std::cell::RefCell::new(Vec::new()),
            tables_complete: std::cell::Cell::new(false),
            #[cfg(debug_assertions)]
            unchecked: std::cell::Cell::new(0),
            #[cfg(debug_assertions)]
            dead_owed: std::cell::Cell::new(0),
            #[cfg(debug_assertions)]
            asked: std::cell::Cell::new(0),
            #[cfg(debug_assertions)]
            asked_segs: std::cell::Cell::new(0),
            #[cfg(debug_assertions)]
            asks: std::cell::Cell::new(0),
            abandoned: std::cell::Cell::new(u64::MAX),
            rests: std::cell::Cell::new(WriterRests::NONE),
            reuse_ghost: std::cell::RefCell::new(Vec::new()),
            reuse: std::cell::Cell::new((0, 0)),
            forms_off: std::cell::Cell::new(false),
            cache_bound: std::cell::Cell::new(false),
            bound_beside: std::cell::Cell::new(false),
            bound_at: std::cell::Cell::new(0),
            auto_grown: std::cell::Cell::new(0),
            auto_cut: std::cell::Cell::new(0),
            auto_own: std::cell::Cell::new(0),
            auto_credit: std::cell::Cell::new(false),
            auto_base: std::cell::Cell::new(0),
            credit_looked: std::cell::Cell::new(None),
            bound_looked: std::cell::Cell::new(None),
            pass_landed: std::cell::Cell::new(0),
            pass_unit: std::cell::Cell::new(0),
            abandon_pinned: std::cell::Cell::new(false),
            scans_seen: std::cell::Cell::new(0),
            scans_life_seen: std::cell::Cell::new(0),
            writes_seen: std::cell::Cell::new(0),
            writes_at_scan: std::cell::Cell::new(0),
            log_counted: std::cell::Cell::new((0, 0)),
            choices: Counts::new(),
            walk_kinds: Counts::new(),
            built_kinds: Counts::new(),
            recopies: std::cell::Cell::new(0),
            wide_walks: std::cell::Cell::new(0),
            sheds: std::cell::Cell::new(0),
            dir_prefetches: std::cell::Cell::new(0),
            copy_starts: Counts::new(),
            copy_patches: Counts::new(),
            copy_packs: Counts::new(),
            lazy_cuts: Counts::new(),
            exact_left: std::cell::Cell::new(u32::MAX),
            uncut_dropped: std::cell::Cell::new(0),
            settle_short: Counts::new(),
            seeks_planned: std::cell::Cell::new(0),
            patch_asks: std::cell::Cell::new(0),
            settle_ahead: Counts::new(),
            pass_batch: std::cell::Cell::new(0),
            pass_lent: std::cell::Cell::new(0),
            fill_owed: std::cell::Cell::new(false),
            window_resumes: Counts::new(),
            resume_key: std::cell::RefCell::new(Vec::new()),
            window_least: std::cell::Cell::new(0),
            walk_cut: std::cell::Cell::new(0),
            settle_density: Counts::new(),
            settle_refused: Counts::new(),
            settle_blocks: std::cell::RefCell::new(Vec::new()),
            settle_built: std::cell::Cell::new(0),
            settle_room: std::cell::Cell::new(SettleRoom {
                checked: None,
                refaults: None,
                faulted: None,
                room: true,
            }),
            settle_built_at: std::cell::RefCell::new(Vec::new()),
            settle_shed: std::cell::Cell::new(0),
            built: std::cell::RefCell::new(Vec::new()),
            snap_gen: std::cell::Cell::new(0),
            snap_added: std::cell::RefCell::new(Vec::new()),
            snap_stale: std::cell::RefCell::new(SlotSet::default()),
            log_seen: std::cell::Cell::new(0),
            log_gen: std::cell::Cell::new(0),
            short_turns: std::cell::Cell::new(0),
            snap_entries: std::cell::Cell::new(0),
            ahead: std::cell::RefCell::new(None),
            over: std::cell::RefCell::new(None),
        }
    }
}

/// Where a `Reader` keeps its `FormsState`. A handle's is always here.
/// The writer's is away while it is lent to the upkeep thread, and the
/// first access that needs it takes it back (`Reader::fs`); the thread
/// works on it through a `Reader` of its own, so no two threads ever
/// touch it at once and no field of it needs to be `Sync`.
pub(super) struct FormsCell(pub(super) std::cell::UnsafeCell<Option<FormsState>>);

impl FormsCell {
    pub(super) fn new() -> FormsCell {
        FormsCell(std::cell::UnsafeCell::new(Some(FormsState::new())))
    }

    /// Nothing here yet: the upkeep thread's, between passes.
    pub(super) fn empty() -> FormsCell {
        FormsCell(std::cell::UnsafeCell::new(None))
    }

    /// With the block tables made for `tables`' segments already.
    pub(super) fn with_tables(tables: Vec<std::cell::RefCell<Option<BlockTable>>>) -> FormsCell {
        let fs = FormsState::new();
        *fs.tables.borrow_mut() = tables;
        FormsCell(std::cell::UnsafeCell::new(Some(fs)))
    }
}

/// A log file a size rotation closed with frames no sync has covered
/// (`Db::rotate_wal_as`), and the description it was written through, kept to
/// its sync (`Db::sync_wal`): a writeback error recorded on the file is told
/// once to the descriptions open then, and one opened after the last of them
/// closed may be told nothing.
pub(super) struct LooseWal {
    pub(super) path: PathBuf,
    pub(super) file: vault::File,
}

/// A store open for reading and writing, by one owner.
///
/// `Db::create` makes one and `Db::open` opens one. A write is staged until
/// `commit`, and `Options::sync` says when a commit is durable. A `Db`
/// dereferences to a `Reader` for its own reads, which see everything it has
/// written, what is staged included; `Db::reader` gives a handle for another
/// thread. One `Db` has a store open at a time. `close` makes every commit
/// durable; a `Db` dropped without it drops what was staged.
pub struct Db {
    pub(super) r: Reader,
    /// The store's writer as a value, lent to every write of its tables'
    /// writer-only state (`WriterKey`).
    pub(super) wkey: WriterKey,
    /// The store's segment work, driven from here or on its own thread;
    /// see `Maint`.
    pub(super) maint: MaintHome,
    /// The writer's own description of the store's directory, held from
    /// the open for every barrier it makes (`dir_barrier`): a failed fsync
    /// of the directory another party's description reported first is
    /// reported to this one, where a description opened for the barrier
    /// answered `Ok` over the names that fsync failed to make durable
    /// (`vault::HeldDir`).
    pub(super) dir_held: vault::HeldDir,
    pub(super) dir: PathBuf,
    pub(super) wal: Wal,
    pub(super) wal_id: u64,
    /// WAL files a size rotation closed (`Options::seal_rotates_wal` off),
    /// each synced whole before the next was started or listed in
    /// `loose_wals` as well, and handed to the next seal's job: every
    /// record in them is below that seal's end, so its durable landing's
    /// manifest covers them.
    pub(super) closed_wals: Vec<PathBuf>,
    /// The files size rotations closed with frames the policy had not
    /// synced (`rotate_wal`), which is all that ever puts one here: an open
    /// leaves none, having synced what it replayed. Synced by the first
    /// sync by policy after them, ahead of the live file, unless a landing
    /// retires them first.
    pub(super) loose_wals: Vec<LooseWal>,
    /// The runs of ordered ingest that closed with commits no sync had
    /// covered (`LooseRun`), oldest first: synced by the first sync by
    /// policy after them, as the loose files are.
    pub(super) loose_runs: Vec<LooseRun>,
    /// The run a drain in progress closed with a commit unsynced or its
    /// temp name unpromised: nothing's to sync if the drain succeeds, and
    /// a loose run if it fails (`flush`); none from where the drain's close
    /// has made both durable (`Db::drain_run_covered`).
    pub(super) drain_run: Option<LooseRun>,
    pub(super) mem_bytes: usize,
    /// The slots a full table's index had, while the commit that found it
    /// full seals it, for the table made in its place (`Db::fresh_table`);
    /// zero otherwise.
    pub(super) filled_slots: usize,
    /// What the open that made this handle replayed (`Stats::open_replayed_log_bytes`):
    /// the log's bytes it walked, the WAL's valid bytes and the runs'
    /// files, and the live table's bytes the replay rebuilt. Zero for a
    /// store `Db::create` made.
    pub(super) open_replayed: [u64; 2],
    /// The epoch past the live table a dropped batch had made again last
    /// (`Db::drop_staged`), zero for none: no other is made again while a
    /// pin from before it that reaches the live table stands, or a read in
    /// progress beside a writer that drops batches would keep a table for
    /// each.
    pub(super) remade_at: u64,
    /// A test's: the seed every run takes in place of a drawn one
    /// (`Db::fix_run_seed`).
    pub(super) run_seed: Option<u64>,
    /// The segment ordered ingest streams into, while one is open. The
    /// memtable is ordered exactly while a run is forming or open.
    pub(super) direct: Option<Direct>,
    /// The live memtable a `sync` handed to a seal without freezing it
    /// (`hand_tail`): readers go on reading it as the live table, the seal
    /// thread reads it, and the writer writes nothing into it from the
    /// hand-off on. It is replaced by whichever side publishes first --
    /// the landing, with an empty table, or the writer at its next write
    /// (`take_fresh_mem`), which freezes it under a fresh one -- and this
    /// is cleared once the writer has seen it replaced. Or the table of a run
    /// that is to be closed (`run_waits`), which a hand-off closes: cut at the
    /// run's last commit (`cut_run_stays`), or due for its seal with the device
    /// refusing it (`hold_run_writes`). Nothing is written into it either, and
    /// the next call that needs it closed closes the run (`close_cut_run`).
    pub(super) mem_handed: Option<std::sync::Arc<MemTable>>,
    /// When the writer last came out of its look for room before a freeze:
    /// what the time a seal's pieces take the merges is counted from
    /// (`PiecesOwed`). A handed tail's freeze (`take_fresh_mem`) leaves it, so
    /// the seal after one is counted from the look before and owes less time;
    /// the count of pieces it stops at is the same.
    pub(super) seal_handed: Option<std::time::Instant>,
    /// The reads the writer last counted, scans and point reads, and
    /// whether none came between that look and the one before: a stretch
    /// of writes nobody reads, where the idle seals run
    /// (`Options::seal_idle`). A store nothing has read starts in one.
    pub(super) read_mode: (u64, u64, bool),
    /// The store's greatest key, or empty for none: what a key has to be
    /// above to go direct. Raised by every write, a delete's included, and
    /// lowered only where a dropped batch or run had raised it
    /// (`recount_max_key`, `drop_staged_run`): at or above every key a
    /// source or a frame of the log names.
    pub(super) max_key: Vec<u8>,
    /// The longest run a write into a direct run may hold inline: the
    /// store's `inline_bytes`, held to what the run's table names a value's
    /// length in (`REF_LEN_BITS`, `ref_pack`), past which a value goes the
    /// general way whatever the option says. Made once where the store is:
    /// taken on every write as the lesser of the two (`goes_direct`), the
    /// bound cost a write an instruction.
    pub(super) direct_inline: usize,
    /// A test's (`Db::emulate_unraised_deletes`): a delete above the
    /// greatest key leaves it where it is, as a writer from before deletes
    /// raised it did. Read only where the delete's key is above it.
    pub(super) unraised_deletes: bool,
    /// The writer's own strides of a shared live table
    /// (`Options::shared_writers`), as a handle that writes keeps its own.
    pub(super) shared_local: TableLocal,
    /// Sharing on demand (`Atomicity::Write`): whether the next
    /// live table the writer makes is a shared one (`fresh_table`), chosen
    /// where a handle asked for one (`share`) and taken back where none
    /// writes (`unshare`, `seal`).
    pub(super) share_next: bool,
    /// The writer's own writes to a shared live table since its last look
    /// (`share_look`), and the rent of the shared form while no handle
    /// writes it: those writes and the entries the writer's own scans
    /// asked for since the last writing handle left, which come to the
    /// table's entries before the writer pays a seal to leave it.
    pub(super) share_own: u64,
    pub(super) share_rent: u64,
    /// The writes the handles had asked of a shared table at the writer's
    /// last look (`Shared::handle_writes`, `share_look`), and whether that
    /// look found a handle that had written since the one before: what a
    /// seal in the same commit chooses the next table by (`seal_live`).
    pub(super) share_seen: u64,
    pub(super) share_wrote: bool,
    /// Whether the writer has put since the last look, and whether it had by
    /// that look, where its own puts ask for the shared table as a handle's
    /// do (`Atomicity::Write`).
    pub(super) share_puts: [bool; 2],
    /// `max_key` is to be looked at before a run of ordered ingest is
    /// judged against it (`refresh_max_key`): it is short of the store's
    /// greatest key (`max_key_short`) or may be past it (`max_key_high`).
    pub(super) max_key_stale: bool,
    /// The key that is `max_key` was a dropped batch's, and may be in no
    /// source: counted again where a run could open next, since until then
    /// a greatest key too high costs a put its tombstone and nothing else.
    pub(super) max_key_high: bool,
    /// `max_key` as the open run of ordered ingest found it, every key of
    /// which raised it: what it is again where a run is dropped with
    /// nothing committed (`Db::drop_staged_run`).
    pub(super) max_key_below: Vec<u8>,
    /// A shared table has been frozen since `max_key` was last brought up
    /// to the store: a handle's write, and the
    /// writer's own into a shared table, moves no `max_key`, so the keys
    /// such a table took are counted into it before the next run of
    /// ordered ingest is judged against it.
    pub(super) max_key_short: bool,
    /// Whether the writer's last look found a shared table and no handle
    /// that writes, so that the work since it was done beside none
    /// (`share_look`): the rent is counted from the look that first finds
    /// so, which starts it at nothing.
    pub(super) share_quiet: bool,
    /// The next shared table made is the one the writer installs for its
    /// handles (`share`), which is made whole before it is published
    /// (`fresh_table`).
    pub(super) share_flip: std::cell::Cell<bool>,
    /// The next shared table made is for the writer's own puts, and its index
    /// is sized for this many bytes of values where the options size it for
    /// more (`share`, `TableFor::OwnPuts`); zero for the handles' table, and
    /// for the one made where a table filled.
    pub(super) share_puts_for: std::cell::Cell<usize>,
    /// An error from leaving order mid-batch, which `append` and `delete`
    /// cannot return: the next `commit` does. Also a rotation's, which
    /// comes after its commit's batch is written and must not be read as
    /// that batch failing.
    pub(super) pending_err: Option<std::io::Error>,
    /// What a write's refusal has to do with `pending_err` (`refuse_write`):
    /// a conditional write answers its own (`cond_answer`), and a plain one's
    /// goes with the batch it was part of where that batch is dropped
    /// (`rollback`). Any other error kept there is answered.
    pub(super) refused: Refused,
    /// The shared table, by its number (`SharedTable::uid`), whose refused
    /// block a batch of the writer's has been refused for
    /// (`Db::write_shared_own`); zero is no table's.
    pub(super) refusal_told: u64,
    /// The log is still to say that a run of ordered ingest closed
    /// unsynced before its next frame (`Db::say_loose_run`): the step was
    /// refused, its failure or one before it is in `pending_err`, and the
    /// call that answers that makes the step again.
    pub(super) run_unsaid: bool,
    /// The store's kept failure, as its answer (`kept_answer`): the first
    /// error after which the device may not hold what the store told it
    /// to. The writer's own -- a failed fdatasync or fsync of the log (the
    /// live file, a loose one, the directory a rotation owes its new
    /// file), a failed write of the log whose bytes could not be cut back
    /// off it (`Db::keep_lost`) -- or its segment work's, taken the first
    /// time the writer looks (`Db::keep_wedged`): a seal's step, a manifest
    /// slot's write or fdatasync, any other failed sync or barrier, which
    /// stop the seal queue (`Shared::wedge`). Linux reports a writeback
    /// error once per open file description and marks the pages clean, so
    /// a later sync of the same file answers `Ok` over bytes that never
    /// reached the device: nothing is retried, and every commit, `sync`,
    /// `flush` and `settle` after it answers this until the store is
    /// reopened, through `pending_err`, which is filled again each time it
    /// is taken while this stands, so the check every such call makes
    /// already is the only one. Reads go on.
    pub(super) lost: Option<std::io::Error>,
    /// A test's: the next sync of the live log (`FAIL_SYNC_LIVE`), of a
    /// loose file (`FAIL_SYNC_LOOSE`) or of the directory a rotation owes
    /// its new file (`FAIL_SYNC_DIR`) fails, as a failed fdatasync or fsync
    /// would; see `Db::fail_next_wal_sync`. And whether a test watches the
    /// live file's sync (`WATCH_SYNC_LIVE`), in the one byte the sync
    /// tests already.
    pub(super) fail_log_sync: u8,
    /// A test's: called before the live log file's fdatasync while
    /// `WATCH_SYNC_LIVE` is set (`Db::watch_log_sync`).
    #[cfg(feature = "testing")]
    pub(super) log_sync_watch: Option<LogSyncWatch>,
    /// A test's: which step of the next guarding of the names a failed
    /// barrier was for fails (`GUARD_FAIL_LINK`, `GUARD_FAIL_SYNC`), which
    /// the store keeps (`Db::lost`).
    pub(super) fail_guard: u8,
    /// A test's (`Db::trace_wal_syncs`): every fdatasync of a log file
    /// that returned `Ok`, with the file's length at its issue, and every
    /// rewrite of a header's kind as chained (`None`), in the order they
    /// were made. Nothing is recorded while it is `None`.
    pub(super) wal_trace: Option<Vec<(PathBuf, Option<u64>)>>,
    /// The fdatasync the open's cut of a torn tail made of the live log,
    /// with the length it covered, which a trace begins with
    /// (`Db::trace_wal_syncs`); `None` where the open cut nothing.
    #[cfg(feature = "testing")]
    pub(super) wal_opened: Vec<(PathBuf, u64)>,
    /// A test's failure (`RUN_FAULT_*`) for the next direct run to open,
    /// handed to its writer where it opens: `Db::fail_next_run_write`
    /// with no run open.
    pub(super) run_fault_open: u8,
    /// A rotated WAL whose directory entry has not been made durable: owed
    /// by a loose rotation, and by nothing an open found, to the first sync
    /// by policy, so nothing is
    /// acknowledged into a file a crash could lose the name of
    /// (`Db::wal_dir_barrier`); a barrier that failed is kept
    /// (`Db::lost`) and not retried.
    pub(super) wal_dir_unsynced: bool,
    /// Commits written since the last barrier, for `SyncPolicy::EveryN`,
    /// or since the open, which leaves none it replayed unsynced.
    pub(super) unsynced: u32,
    /// The sequence below which every commit was durable when a `flush` or
    /// a `sync` last returned, and before the first the caller's own word
    /// for it, the mark the open was held to (`StoreCipher::expect`).
    /// Beside the log's own (`Wal::durable`), which an open starts at what
    /// the files name and not at where its replay ended, what a mark says
    /// (`cipher_mark`).
    pub(super) flushed: u64,
    /// The sequence the last commit with no frames ended at
    /// (`SyncPolicy::Unlogged`): that commit and every one before it
    /// are in the memtable alone until a manifest on the device covers it
    /// (`Shared::log_covered`), and until then the log answers as one with
    /// frames no sync has covered (`Db::log_unsynced`).
    pub(super) unframed_to: u64,
    /// Nanoseconds spent in each phase of a load, accumulated so an
    /// experiment can attribute the durable-load cost instead of inferring
    /// it. `commit` is the WAL append and its fdatasync -- the only work on
    /// the commit path; `seal` is writing a memtable out as a segment;
    /// `merge` is compaction, counted where the caller waits for it.
    pub(super) phase_ns: [u64; 3],
    /// Set by `flush` while it waits for the last seal, so that wait is
    /// booked as the drain and not as backpressure.
    pub(super) draining: bool,
    /// The records' sync the close issued on this thread failed: the error the flush answers with,
    /// since the seal's own fsync cannot report it again -- the two
    /// descriptors are one open file description, and an fsync error
    /// is reported once per description.
    pub(super) presync_failed: Option<std::io::Error>,
    /// The store's registration under its cipher (`Encryption::Cipher`), which
    /// the engine's file operations find its memory files by: held to the
    /// store's end, past the last thread that names a file.
    pub(super) vault: Option<vault::Held>,
    /// The store's table of the files it keeps in its data file
    /// (`Options::one_file`), registered with the door for the store's
    /// life: held past the last thread that names a file, as the cipher's
    /// registration is.
    pub(super) one: Option<vault::OneHeld>,
    /// The seal `hand_seal` hands next is a drain's whose answer will be
    /// asked early (`SealJob::early_hint`), read and cleared by it.
    pub(super) hand_early: bool,
    /// The drain under way may be answered with its segments' sync owed
    /// (`Options::drain_answers_readable`): read while `draining` alone.
    pub(super) drain_early: bool,
    /// The drain's own seal of a hashed table was named the store's first
    /// partition (`seals_first_partition`), so that nothing stands beside
    /// it once it lands -- no piece, no merge -- and the drain can be
    /// answered early (`Options::drain_syncs_beside`).
    pub(super) drain_first: bool,
    /// The upkeep thread, once a commit has had something
    /// for it; see `Upkeep::Background`.
    pub(super) upkeeper: Option<Upkeeper>,
    /// The upkeep thread's regime, kept by the writer since the upkeep
    /// itself may be lent: the live table (`State::lives`) and its
    /// committed log length at the last hand-over, the store's scan count as last seen, and the
    /// writes committed since it last moved.
    pub(super) upkeep_log: (u64, usize),
    /// The live table and its committed log at the last look for point
    /// reads, and how long the store reads as near them
    /// (`Db::points_far_now`).
    pub(super) points_log: (u64, usize),
    pub(super) points_near: PointsNear,
    pub(super) upkeep_life: u64,
    pub(super) upkeep_since_scan: u64,
    pub(super) unscanned: Unscanned,
    /// The runs of commits between scans.
    pub(super) pace_runs: PaceRuns,
    /// What the pace may still hold the writer.
    pub(super) pace_left: PaceLeft,
    /// The pre-writes the log's closed files made and the writer's time on
    /// them (`Wal::ahead_writes`), for `Db::wal_ahead_counts`.
    pub(super) wal_ahead_done: (u64, u64),
    /// What the batches the log's closed files held came to: the bytes
    /// dropped unwritten, the bytes spilled, and the spills
    /// (`Wal::held_dropped`), for `Db::wal_held`.
    pub(super) wal_held_done: (u64, u64, u64, u64),
    /// `Options::scan_forms_off_stale_writes`: the writes made in small
    /// commits, with the forms given up, since the store's last scan or
    /// the last batch of a burst; and what the count is taken against, the
    /// live table (`State::lives`) with its log's length and the store's
    /// scans as the last commit with the forms off found them.
    pub(super) forms_off_quiet: u64,
    pub(super) forms_off_log: (u64, usize),
    pub(super) forms_off_life: u64,
    /// The seals' own view of the same regime, kept at each seal for
    /// `Options::seal_snapshot_far`: the store's scans on either path as
    /// the last seal saw them, and the writes of the tables sealed since
    /// the count moved.
    pub(super) seal_life: u64,
    pub(super) seal_since_scan: u64,
    /// Writes lent over the store's life, and the count below which all
    /// were filed when the thread was last seen caught up, for the pace's
    /// hold (`Db::hold_within`).
    pub(super) upkeep_lent: u64,
    pub(super) upkeep_floor: u64,
    /// The largest commit lent since then, for `UpkeepTo::big`.
    pub(super) upkeep_big: u64,
    /// What the commit in progress does with its batch, decided when it
    /// hands the upkeep over: see `Hand`.
    pub(super) upkeep_hand: Hand,
    /// The batch `Hand::File` files is the first after a scan, whose
    /// builds the scans after it are left (`Options::forms_settle_builds_filed`).
    pub(super) upkeep_file_first: bool,
    /// The store's lock, past every other field of the store's so that it is
    /// the last thing the close gives up: `Drop` joins every thread that
    /// writes the directory and the fields before this one drop after it,
    /// and a second open that took the lock while any of them still wrote
    /// would write beside them.
    pub(super) lock: StoreLock,
    /// Last, so that it goes when everything the store owned has gone, the
    /// lock included: a trim takes as long as the free memory is large, and
    /// a second open waits for none of it.
    pub(super) trim_at_close: TrimAtClose,
}

/// A store's lock: `LOCK` in its directory, held under an exclusive
/// `flock` for the `Db`'s life, so a second open of the store -- another
/// process's, or this one's while the first is alive -- fails at once
/// rather than writing beside it. The kernel gives the lock up when the
/// process holding it dies, so a crashed store opens as it always did, and
/// the file holds no bytes, so it costs the store nothing on disk. The name
/// is the same in every release: two releases must exclude each other as
/// two processes of one do.
///
/// A `flock` belongs to the open file description and not to the
/// descriptor, and a child this process forks holds a copy of the
/// descriptor until it execs, or for its whole life where it never does (a
/// `fork` without an exec, which is what Python's `multiprocessing` makes
/// of a process holding a store through a binding). Closing the descriptor
/// here gives the lock up only once every copy is closed, so the close
/// unlocks it instead (`Drop`), which gives it up for every copy at once:
/// a store closed and opened again while a child still held a copy was
/// refused as open elsewhere. The same reach is why the unlock is the
/// taking process's alone: a forked child that drops its copy of a `Db`
/// would otherwise give up its parent's lock with the parent's store
/// still open.
pub(super) struct StoreLock {
    pub(super) file: vault::File,
    /// The store's directory, under a `flock` of its own where its
    /// filesystem has one (`hold_dir`): it excludes a second open where the
    /// name `LOCK` was removed under the first and made again. Given up
    /// before `LOCK`, so whoever holds `LOCK` finds it free.
    pub(super) dir: Option<vault::File>,
    /// Whether that `flock` is still to be had, another program holding the
    /// directory locked shared when it was asked for (`ask_dir`).
    pub(super) dir_owed: bool,
    /// The process that took the lock.
    pub(super) pid: u32,
}

impl StoreLock {
    pub(super) const NAME: &'static str = "LOCK";

    /// The lock taken, or the refusal that names it. Taken before the
    /// constructors read or write anything else in the directory: an open
    /// sweeps the files its manifest does not name, which beside a live
    /// store are the seal and the merges it has in flight.
    ///
    /// A lock is the lock of the file its name names once it is held: a
    /// refused creation unlinks the `LOCK` it made while it holds it
    /// (`unlink`), and a taker that opened the file before the unlink
    /// and took its `flock` after holds a file no name reaches, beside a
    /// third taker's new `LOCK` -- two opens of one store at once. So the
    /// file held is held to the name's, and taken again where it is not.
    pub(super) fn take(dir: &Path) -> Result<StoreLock> {
        let path = dir.join(StoreLock::NAME);
        loop {
            let f = vault::open_lock(&path)?;
            #[cfg(test)]
            store_lock_tests::between_open_and_lock(dir);
            match f.try_lock() {
                Ok(()) if !vault::is_at(&f, &path)? => continue,
                Ok(()) => {
                    return Ok(StoreLock {
                        dir: None,
                        dir_owed: false,
                        file: f,
                        pid: std::process::id(),
                    })
                }
                Err(e) => return Err(StoreLock::refusal(dir, e)),
            }
        }
    }

    /// The directory held with its `LOCK`, for the life of a store in the
    /// clear. Not under a cipher, where a `flock` on the directory is what
    /// the writers of its marker take turns by (`vault::marker_excl`).
    pub(super) fn hold_dir(&mut self, dir: &Path) -> Result<()> {
        if let Some((f, held)) = vault::lock_dir(dir)? {
            self.dir_owed = !held;
            self.dir = Some(f);
        }
        Ok(())
    }

    /// The directory's lock asked for again where another program had it
    /// shared: at each log file and each run closed, and each flush.
    #[inline]
    pub(super) fn ask_dir(&mut self) {
        if self.dir_owed {
            self.ask_owed_dir();
        }
    }

    #[cold]
    #[inline(never)]
    fn ask_owed_dir(&mut self) {
        self.dir_owed = self.dir.as_ref().is_some_and(|d| d.try_lock().is_err());
    }

    pub(super) fn refusal(dir: &Path, e: std::fs::TryLockError) -> std::io::Error {
        match e {
            std::fs::TryLockError::WouldBlock => std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!(
                    "the store at {} is open elsewhere: its LOCK is held, by another \
                     process or by another open of it in this one",
                    dir.display()
                ),
            ),
            std::fs::TryLockError::Error(e) => {
                let e = vault::wanted(e, "a lock on its `LOCK` file (flock)");
                vault::said(e, "locking", &dir.join(StoreLock::NAME))
            }
        }
    }

    /// A second descriptor of this lock's description that gives nothing
    /// up when it drops (the pid no process has): what a refused creation
    /// leaves in the store it drops, keeping the lock itself to put back
    /// what it made.
    pub(super) fn stand_in(&self) -> Result<StoreLock> {
        Ok(StoreLock {
            file: self.file.try_clone()?,
            dir: None,
            dir_owed: false,
            pid: 0,
        })
    }

    /// The `LOCK` a refused creation made, unlinked while it is still held:
    /// a taker waiting to lock the unlinked file finds it is no longer the
    /// name's and takes the name's (`take`).
    pub(super) fn unlink(&self, dir: &Path) -> Result<()> {
        self.release_dir();
        vault::remove_file(dir.join(StoreLock::NAME))
    }

    /// The lock given up with its descriptor left open, as a process's
    /// death gives it up: what `Db::crash` leaves.
    pub(super) fn release(&self) {
        self.release_dir();
        let _ = self.file.unlock();
    }
}

impl StoreLock {
    fn release_dir(&self) {
        if let Some(d) = &self.dir {
            let _ = d.unlock();
        }
    }
}

impl Drop for StoreLock {
    /// The lock given up by an unlock, and not by the descriptor's close
    /// that follows: see the type.
    fn drop(&mut self) {
        if std::process::id() == self.pid {
            self.release();
        }
    }
}

#[cfg(test)]
mod store_lock_tests {
    use super::StoreLock;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    type Seam = (PathBuf, Arc<dyn Fn() + Send + Sync>);

    /// A test's hook between a take's open of `LOCK` and its `flock`, for
    /// one directory: the window a refused creation's unlink falls in.
    static SEAM: Mutex<Option<Seam>> = Mutex::new(None);

    pub(in crate::db) fn between_open_and_lock(dir: &Path) {
        let hook = SEAM
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(d, _)| d == dir)
            .map(|(_, f)| f.clone());
        if let Some(f) = hook {
            f();
        }
    }

    /// A taker that opened `LOCK` before a refused creation unlinked it
    /// (`unlink`) and took its `flock` after holds a file no name
    /// reaches: it takes the name's file instead, and a third taker is
    /// refused, as one open of a store refuses another.
    #[test]
    fn a_lock_taken_on_a_file_unlinked_before_its_flock_is_taken_again() {
        let dir = crate::scratch::path("lock-unlinked");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (opened, at_seam) = std::sync::mpsc::channel::<()>();
        let (go, gone) = std::sync::mpsc::channel::<()>();
        let gone = Mutex::new(gone);
        let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = passes.clone();
        *SEAM.lock().unwrap() = Some((
            dir.clone(),
            Arc::new(move || {
                if std::thread::current().name() != Some("taker-b") {
                    return;
                }
                // B's first pass parks here, open and not yet locked.
                if counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    opened.send(()).unwrap();
                    gone.lock().unwrap().recv().unwrap();
                }
            }),
        ));
        let at = dir.clone();
        let b = std::thread::Builder::new()
            .name("taker-b".into())
            .spawn(move || StoreLock::take(&at))
            .unwrap();
        at_seam.recv().unwrap();
        // A: the lock of a creation that is refused, given back.
        let a = StoreLock::take(&dir).unwrap();
        a.unlink(&dir).unwrap();
        drop(a);
        assert!(
            !dir.join(StoreLock::NAME).exists(),
            "the premise: the name unlinked"
        );
        go.send(()).unwrap();
        let b = b.join().unwrap().expect("B's take");
        *SEAM.lock().unwrap() = None;
        assert_eq!(
            passes.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "B took the lock again, once"
        );
        assert!(
            super::vault::is_at(&b.file, dir.join(StoreLock::NAME)).unwrap(),
            "B holds the file the name names"
        );
        let e = StoreLock::take(&dir)
            .err()
            .expect("a third take beside B's lock");
        assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "{e}");
        drop(b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A refused creation's put back leaves the directory it made where a
    /// name stands in it, which another creation has made since, and
    /// answers the refusal alone; an empty one it removes.
    #[test]
    fn a_put_back_leaves_a_directory_another_creation_is_in() {
        use crate::db::{put_back, Found};
        let dir = crate::scratch::path("lock-another");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let made = Found {
            dir: false,
            lock: false,
        };
        let another = StoreLock::take(&dir).unwrap();
        let e = put_back(&dir, made, None, std::io::Error::other("the refusal"));
        assert_eq!(e.to_string(), "the refusal");
        assert!(super::vault::is_at(&another.file, dir.join(StoreLock::NAME)).unwrap());
        another.unlink(&dir).unwrap();
        drop(another);
        let e = put_back(&dir, made, None, std::io::Error::other("the refusal"));
        assert_eq!(e.to_string(), "the refusal");
        assert!(!dir.exists(), "an empty directory the creation made");
    }

    /// A refused creation's put back takes what a creation makes and no
    /// more: a file another program put there after the creation read the
    /// directory as empty stands with its bytes, and the directory with it.
    #[test]
    fn a_put_back_leaves_a_file_another_program_made_meanwhile() {
        use crate::db::{put_back, Found};
        let dir = crate::scratch::path("lock-beside");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let made = Found {
            dir: false,
            lock: false,
        };
        let lock = StoreLock::take(&dir).unwrap();
        for n in ["manifest", "manifest.alt", "wal-00000000", "dir-lost"] {
            std::fs::write(dir.join(n), b"").unwrap();
        }
        std::fs::write(dir.join("notes.txt"), b"mine").unwrap();
        let e = put_back(&dir, made, Some(lock), std::io::Error::other("the refusal"));
        assert_eq!(e.to_string(), "the refusal");
        assert_eq!(super::vault::names(&dir).unwrap(), ["notes.txt"]);
        assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A put back that fails with a slot still under its name leaves the mark
    /// of a lost sync of the directory beside it: what stands may be opened as
    /// a store, over names the refused creation's syncs may have failed for.
    #[test]
    fn a_put_back_that_leaves_a_slot_marks_the_directory() {
        use crate::db::{put_back, Found};
        let dir = crate::scratch::path("lock-marked");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let made = Found {
            dir: false,
            lock: false,
        };
        let lock = StoreLock::take(&dir).unwrap();
        std::fs::write(dir.join("manifest"), b"").unwrap();
        // No file, so its removal is refused.
        std::fs::create_dir(dir.join("manifest.alt")).unwrap();
        let e = put_back(&dir, made, Some(lock), std::io::Error::other("the refusal"));
        assert!(e.to_string().contains("not all put back"), "{e}");
        assert!(dir.join("manifest").exists(), "premise: a slot stands");
        assert!(dir.join("dir-lost").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A forked child that drops its copy of the lock leaves it its
    /// parent's: the drop's unlock reaches every copy of the descriptor,
    /// the parent's with the store still open among them, so it is the
    /// taking process's alone. And the parent's own drop gives it up.
    #[cfg(unix)]
    #[test]
    fn a_forked_childs_drop_leaves_its_parents_lock() {
        let dir = crate::scratch::path("lock-child");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = StoreLock::take(&dir).unwrap();
        // SAFETY: the child makes three system calls and ends -- the
        // drop's `getpid` and `close`, and `_exit` -- with no allocation
        // and no lock of this process's taken between.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
        if pid == 0 {
            drop(lock);
            // SAFETY: the child's end, with no destructor of the test
            // harness's run.
            unsafe { libc::_exit(0) };
        }
        let mut status = 0;
        // SAFETY: a wait for the child forked above.
        while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
            let e = std::io::Error::last_os_error();
            assert_eq!(e.kind(), std::io::ErrorKind::Interrupted, "waitpid: {e}");
        }
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the child's end: {status:#x}"
        );
        let e = StoreLock::take(&dir)
            .err()
            .expect("the lock taken beside its holder, after a child dropped its copy");
        assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "{e}");
        drop(lock);
        StoreLock::take(&dir).expect("the lock, once its holder dropped it");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What a commit does with its batch under `Upkeep::Background`.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Hand {
    /// Lent to the thread, which files it when it gets to it.
    #[default]
    Lend,
    /// Lent, the thread woken, and the commit returns once the thread
    /// has filed it.
    Hold,
    /// The commit's own maintenance, as `Upkeep::Inline` runs it: at
    /// level 2, every commit it does not hold; or no thread to lend to.
    Inline,
    /// The commit's own maintenance, forced: the batch filed now whatever
    /// the settle bound says (`Options::upkeep_inline_bursts`).
    File,
    /// The batch settled here and its forms left to the scans that walk
    /// them.
    Settle,
    /// Lent, and the commit returns once the thread trails by at most
    /// the first of these many writes, a share of the store's keys: a
    /// burst's batches are filed on the thread's core behind the writer's
    /// commits. Or after `PACE_WAIT_MOST` by at most the second; and by any
    /// number, once the pace has held the writer for all it may (`PaceLeft`).
    Pace(u64, u64),
}

/// A scan held as a cursor (`Reader::cursor`): it holds the handle's pin
/// and the one state it took at its making until it is dropped or has
/// answered that it has nothing left, and walks that state a page of keys
/// at a time, each page by the scan's own walk, copied into the cursor. In a
/// store that takes each write by itself (`Atomicity::Write`) that state goes
/// on taking writes (`Reader::cursor`).
///
/// It is not an `Iterator`, since an item borrows the cursor: the key and
/// value `next_value` hands over are the cursor's copies, valid until the next
/// call of `next_value` or the cursor's drop, whichever comes first. A caller
/// who keeps one copies it.
///
/// Between pages, and at its last, the cursor holds nothing of the store's
/// files, only its copies. In a store under a cipher a handle with nothing
/// but cursors in progress says so (`Slot::page`), so a cursor left
/// standing keeps its state but none of the cache.
pub struct Cursor<'a> {
    pub(super) r: &'a Reader,
    /// What the handle read under at the cursor's making: the isolation,
    /// state, bounds and watermark every page is walked under, where the
    /// handle's caller has moved what its reads see since
    /// (`Reader::moved`).
    pub(super) view: View,
    /// The read the cursor is, ended at its last page or its drop.
    pub(super) entered: Option<Entered<'a>>,
    /// Where the next page starts, `None` once the walk has ended.
    pub(super) next: Option<Vec<u8>>,
    /// The keys the cursor may still hand over.
    pub(super) left: usize,
    /// The keys the pages before the next one walked, by which with its own
    /// that page's walk is advised, as a range's is (`Reader::scan_below`).
    pub(super) walked: usize,
    /// The most keys the next page takes (`fill`).
    pub(super) page: usize,
    /// The page's copies.
    pub(super) bufs: CursorBufs,
    /// The next item `next_value` hands over.
    pub(super) at: usize,
    /// Whether the census stamps the cursor's pages
    /// (`Reader::zcensus_lapse`).
    pub(super) stamped: bool,
}

/// A cursor's page: each value with its key, copied into `buf` one after
/// the other, and where each lies there. Handed from one cursor to the
/// next on a thread (`CURSOR_BUFS`), so a scan of a few keys grows no
/// buffer of its own.
#[derive(Default)]
pub(super) struct CursorBufs {
    pub(super) buf: Vec<u8>,
    pub(super) items: Vec<CursorItem>,
}

/// The last pages a cursor on this thread gave back, if they are not too
/// large to keep: a cursor is the thread's that made it.
pub(super) const CURSOR_BUFS_KEPT: usize = 1 << 20;

/// The keys a cursor's page takes where `keys` of them take `bytes`.
#[inline]
pub(super) fn page_of(bytes: usize, keys: usize) -> usize {
    let mean = bytes / keys.max(1);
    (CURSOR_BUFS_KEPT / mean.max(1)).clamp(1, SCAN_REST)
}

std::thread_local! {
    static CURSOR_BUFS: std::cell::Cell<Option<CursorBufs>> =
        const { std::cell::Cell::new(None) };
}

impl CursorBufs {
    /// The keys the page holds a value of.
    #[cold]
    fn keys(&self) -> usize {
        let key = |i: &CursorItem| &self.buf[i.at..i.at + i.key as usize];
        self.items.chunk_by(|a, b| key(a) == key(b)).count()
    }

    pub(super) fn take() -> CursorBufs {
        CURSOR_BUFS
            .try_with(std::cell::Cell::take)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub(super) fn give(mut b: CursorBufs) {
        if b.buf.capacity() > CURSOR_BUFS_KEPT
            || b.items.capacity() * std::mem::size_of::<CursorItem>() > CURSOR_BUFS_KEPT
        {
            return;
        }
        b.buf.clear();
        b.items.clear();
        let _ = CURSOR_BUFS.try_with(|c| c.set(Some(b)));
    }
}

/// One value of a cursor's page: where its key's bytes begin in
/// `CursorBufs::buf`, the key's length, and the value's, whose bytes follow
/// the key's.
#[derive(Clone, Copy)]
pub(super) struct CursorItem {
    pub(super) at: usize,
    pub(super) key: u32,
    pub(super) value: u32,
}

impl Cursor<'_> {
    /// The next value of the scan with its key, `None` once the scan has
    /// handed over all it will: see the type for how long they are lent.
    /// The call that answers `None` the first time ends the cursor's read,
    /// with the answer a scan's end gives (a failure a store under a cipher
    /// met while it was read). An error ends the cursor: every call after
    /// it answers `None`.
    pub fn next_value(&mut self) -> crate::Result<Option<(&[u8], &[u8])>> {
        if self.at == self.bufs.items.len() {
            self.fill()?;
            // A page with nothing in it: under a cipher one that passed
            // deleted keys alone, and otherwise the walk's end, found after
            // a whole page. The read is ended before `None` is answered.
            while self.bufs.items.is_empty() && self.entered.is_some() {
                self.fill()?;
            }
            if self.at == self.bufs.items.len() {
                return Ok(None);
            }
        }
        let it = self.bufs.items[self.at];
        self.at += 1;
        let (k, n) = (it.key as usize, it.value as usize);
        debug_assert!(
            it.at + k + n <= self.bufs.buf.len(),
            "an item inside its page"
        );
        // SAFETY: `fill` pushed the item after copying its key and value
        // into `buf` at `at`, and `buf` is cleared only with the items.
        Ok(Some(unsafe {
            (
                self.bufs.buf.get_unchecked(it.at..it.at + k),
                self.bufs.buf.get_unchecked(it.at + k..it.at + k + n),
            )
        }))
    }

    /// The next page (`fill_page`), and what it took told to the census
    /// where that stamps the cursor.
    pub(super) fn fill(&mut self) -> Result<()> {
        // A read that ended has nothing left to stamp.
        if !self.stamped || self.entered.is_none() {
            return self.fill_page();
        }
        self.r.zcensus_again();
        let before = self.walked;
        let filled = self.fill_page();
        if self.entered.is_some() {
            self.r.zcensus_walked((self.walked - before) as u64);
        }
        // The page that ends the read walked no key, the page before it
        // having found the scan's end, and has its end read the stamps,
        // where no other cursor stands (`Reader::end_slow`).
        if self.r.attn_open.get() & ATTN_COUNTING != 0 {
            self.r.zcensus_end();
        }
        filled
    }

    /// The next page, walked in the cursor's state: at most `SCAN_REST`
    /// keys, and under a cipher no more than a long scan walks between its
    /// rests (`Reader::scan_walk`), wherever the cursor was made; and no
    /// key more once those copied come to the buffer a thread keeps
    /// (`CURSOR_BUFS_KEPT`), so a page holds that and one key's values at
    /// the most, whatever they come to. The walk hands over what it was
    /// asked for, so it is asked for the keys that fill the buffer: by what
    /// a key takes in the store for the first page (`Reader::cursor_page`),
    /// and in the page before for each after it. The
    /// read ends at the call after the page that reached the scan's end or
    /// its limit, which finds nothing left, and at an error.
    fn fill_page(&mut self) -> Result<()> {
        self.bufs.buf.clear();
        self.bufs.items.clear();
        self.at = 0;
        let Some(from) = self.next.take() else {
            return self.end(Ok(()));
        };
        let r = self.r;
        // What the page is read from is held for the length of the walk, a
        // call in progress as a read is.
        let paged = cfg!(feature = "cipher") && attn_paged(r.attn.get());
        let held = paged.then(|| PageHold::of(r));
        // Under what the cursor took at its making, where the handle has
        // been moved since.
        let moved = (r.depth.get() & MOVED != 0).then(|| {
            let was = r.view();
            r.set_view(self.view);
            was
        });
        let want = self.left.min(self.page);
        let CursorBufs { buf, items } = &mut self.bufs;
        // A key's length is a 16-bit word (`MAX_KEY_LEN`) and a value's a
        // 32-bit one (`MAX_VALUE_LEN`).
        // A page holds at least a value a key: its items are made room for
        // once, and its bytes grow only past what the thread's last page
        // left (`CursorBufs`), so a value is one look at the room and its
        // two copies.
        items.reserve(want);
        // The first key past a full page, where the next one starts.
        let mut over: Option<Vec<u8>> = None;
        let span = self.walked.saturating_add(want);
        let see = |k: &[u8], v: &[u8]| {
            let (at, n) = (buf.len(), k.len() + v.len());
            if at >= CURSOR_BUFS_KEPT {
                if over.is_some() {
                    return;
                }
                let last: &CursorItem = items.last().expect("a full page's");
                if &buf[last.at..last.at + last.key as usize] != k {
                    over = Some(k.to_vec());
                    return;
                }
            }
            if buf.capacity() - at < n {
                buf.reserve(n);
            }
            // SAFETY: `n` bytes of room past `at`, made just above, which
            // the two copies fill whole before the length takes them in;
            // `k` and `v` are the walk's and never `buf`'s.
            unsafe {
                let p = buf.as_mut_ptr().add(at);
                std::ptr::copy_nonoverlapping(k.as_ptr(), p, k.len());
                std::ptr::copy_nonoverlapping(v.as_ptr(), p.add(k.len()), v.len());
                buf.set_len(at + n);
            }
            items.push(CursorItem {
                at,
                key: k.len() as u32,
                value: v.len() as u32,
            });
        };
        let walked = match paged {
            #[cfg(feature = "cipher")]
            true => r.scan_walk(&from, (want, self.left), span, see),
            _ => r
                .scan_body::<_, false>(&from, want, span, see)
                .map(|n| (n, None)),
        };
        if let Some(was) = moved {
            r.set_view(was);
        }
        // What the walk was lent is copied: the slot holds nothing again.
        drop(held);
        let (n, on) = match walked {
            Ok(walked) => walked,
            Err(e) => {
                self.bufs.items.clear();
                return self.end(Err(e));
            }
        };
        // A page read past damage holds values that are not the store's, and
        // one read after damage was met answers it as every read does.
        if paged || r.attn.get() & ATTN_LAZY != 0 {
            if let Err(e) = r.page_stands() {
                self.bufs.items.clear();
                return self.end(Err(e));
            }
        }
        self.walked = self.walked.saturating_add(n);
        // The keys copied: all the walk's, or those before the one that
        // found the page full.
        let kept = match over {
            None => n,
            Some(_) => self.bufs.keys(),
        };
        self.left -= kept;
        // A walk under a cipher may have passed keys that hold nothing and
        // no other, which say nothing of what a key takes.
        if kept > 0 && (over.is_some() || self.page < SCAN_REST) {
            self.page = page_of(self.bufs.buf.len(), kept);
        }
        let ended = if paged { on.is_none() } else { n < want };
        if ended && over.is_none() || self.left == 0 {
            return Ok(());
        }
        // The key the page had no room for; or where a walk under a cipher
        // says the next begins, since it may have passed keys that hold
        // nothing; or the least above the page's last: the last with a zero
        // after it.
        let next = match (over.or(on), self.bufs.items.last()) {
            (Some(next), _) => next,
            (None, Some(last)) => {
                let mut next = self.bufs.buf[last.at..last.at + last.key as usize].to_vec();
                next.push(0);
                next
            }
            (None, None) => return self.end(Err(page_of_no_values())),
        };
        self.next = Some(next);
        Ok(())
    }

    /// A test's: the bytes the cursor holds copied, the page its next
    /// value comes from.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn page_bytes(&self) -> usize {
        self.bufs.buf.len()
    }

    /// A test's: the keys the cursor's pages have walked, those a page had
    /// no room for among them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn walked(&self) -> usize {
        self.walked
    }

    /// The cursor's read ended with `r`, the walk's answer: the state and
    /// the pin given up, and the answer what a scan's end makes of it.
    pub(super) fn end(&mut self, r: Result<()>) -> Result<()> {
        self.next = None;
        match self.entered.take() {
            Some(e) => {
                // Counted out before its end, which then reads the calls
                // in progress as they are (`Reader::cursors`).
                self.r.cursor_gone();
                let r = e.finish_apart(r).inspect_err(|_| self.bufs.items.clear());
                self.r.long_read_gone();
                r
            }
            None => r,
        }
    }
}

/// A cursor's walk of a page in a store under a cipher: a call in progress
/// for its length, and no cursor that stands (`Reader::cursors`), so that a
/// look inside it rests where nothing else is in progress
/// (`Reader::outermost`) and not inside a read's callback. The slot holds
/// meanwhile, where it said it holds nothing (`Slot::page`), however the
/// walk ends; and there, where the cache is far past its budget, the page
/// waits a little for it first, as a scan does between two walks
/// (`Reader::paged_begin`).
pub(super) struct PageHold<'a> {
    r: &'a Reader,
    alone: bool,
}

impl<'a> PageHold<'a> {
    #[cold]
    #[inline(never)]
    pub(super) fn of(r: &'a Reader) -> PageHold<'a> {
        let alone = r.depth.get() & RESTED != 0 && r.only_cursors();
        if let Some(p) = r.shared.pager.as_ref().filter(|_| alone) {
            r.paged_begin(p, true);
        }
        r.cursors.set(r.cursors.get() - 1);
        PageHold { r, alone }
    }
}

impl Drop for PageHold<'_> {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        self.r.cursors.set(self.r.cursors.get() + 1);
        if self.alone {
            self.r.shared.readers.page_idle_at(self.r.own());
        }
    }
}

impl Drop for Cursor<'_> {
    fn drop(&mut self) {
        // A cursor dropped before its end: counted out before the guard's
        // drop ends its read (`Cursor::end`).
        if let Some(read) = self.entered.take() {
            self.r.cursor_gone();
            drop(read);
            self.r.long_read_gone();
        }
        CursorBufs::give(std::mem::take(&mut self.bufs));
    }
}

/// A read in progress on a handle; dropping it ends the read.
pub(super) struct Entered<'a> {
    pub(super) r: &'a Reader,
}

/// What a read answers its caller with, as the census counts it.
pub(super) trait Answer {
    /// The keys walked, where the answer is a scan's: their count.
    fn keys(&self) -> u64;
}

impl Answer for usize {
    #[inline]
    fn keys(&self) -> u64 {
        *self as u64
    }
}

/// A count's, of values, and a cursor's, which says its keys itself
/// (`Cursor::fill`).
impl Answer for u64 {
    #[inline]
    fn keys(&self) -> u64 {
        0
    }
}

impl Answer for () {
    #[inline]
    fn keys(&self) -> u64 {
        0
    }
}

impl<'a> Entered<'a> {
    /// The read's end with its answer in hand, for a scan or a count that
    /// ran to its end: the look `leave` makes at the handle's two bytes
    /// made here, inline, and the rest of `leave` after it. The look is
    /// the census's and, in a store under a cipher, the one that turns the
    /// answer into the failure a file of the store met while it was read
    /// (`Reader::end_slow`); made inside `leave`, it could not reach the
    /// answer, and a test of its own for the cipher was a test on every
    /// read of a store without one. A read that leaves early, by an
    /// error, is ended by the guard as it always was. A point read does not
    /// end here: its paths' answers met at this end, merged into one value
    /// and its variant tested again after it, four instructions a read of
    /// a store in the clear, so a store under a cipher is sent to a read of
    /// its own at the start (`Reader::read_all_paged`).
    #[inline(always)]
    pub(super) fn finish<T: Answer>(self, r: Result<T>) -> Result<T> {
        let (rd, r) = self.look(r);
        rd.leave_looked();
        r
    }

    /// `finish` for the end of a cursor, or of a scan that ends at a key,
    /// its leave made by `leave_by` itself:
    /// `leave_looked` keeps the scan and the count for its callers, which
    /// the compiler inlines or calls in each binary as it did before the
    /// cursor. A third caller made it a call on every scan of the suite's,
    /// and made inline always, its body cost a scan of the work probe's
    /// some three hundred instructions of moves.
    #[inline(always)]
    pub(super) fn finish_apart<T: Answer>(self, r: Result<T>) -> Result<T> {
        let (rd, r) = self.look(r);
        rd.leave_by(1, false, true);
        r
    }

    /// The end's look, made once for `finish` and `finish_apart`: the
    /// guard given up without its leave, and the answer as the look
    /// leaves it.
    #[inline(always)]
    pub(super) fn look<T: Answer>(self, r: Result<T>) -> (&'a Reader, Result<T>) {
        let rd = self.r;
        std::mem::forget(self);
        let r = if rd.attn.get() != 0
            && rd.attn_open.get() & (ATTN_COUNTING | ATTN_PAGED | ATTN_LAZY | ATTN_LISTS) != 0
        {
            rd.end_slow(r)
        } else {
            r
        };
        (rd, r)
    }
}

/// How much deeper than a read one of the writer's own operations stands
/// in `Reader::depth` (`Reader::enter_writer`): above any depth reads
/// nested in callbacks and cursors left standing reach (`CURSORS_MOST`),
/// and as far under the marks (`MARKS`) as fifteen of them nested, a
/// carry into a mark being read as one: a commit that seals is two deep.
pub(super) const WRITER_OP: u32 = 1 << 24;

/// What the writer's own fills have rested for the cache of a store under a
/// cipher and not yet worked off (`Reader::writer_rest`): over all its
/// commits, since a bound of each commit's own left a load of small ones to
/// rest as often as it committed.
#[derive(Clone, Copy)]
pub(super) struct WriterRests {
    /// The end of the last rest, or the last look.
    last: Option<std::time::Instant>,
    pub(super) owed: std::time::Duration,
}

/// A test's word for how long this thread's looks have worked and rested, in
/// place of the clock's, and the rests they made.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) struct SaidRests {
    /// The work ahead of the second look, and ahead of each after it.
    pub(super) work: [std::time::Duration; 2],
    pub(super) rest: std::time::Duration,
    pub(super) made: u32,
}

#[cfg(test)]
thread_local! {
    pub(super) static SAID_RESTS: std::cell::Cell<Option<SaidRests>> =
        const { std::cell::Cell::new(None) };
}

impl WriterRests {
    pub(super) const NONE: WriterRests = WriterRests {
        last: None,
        owed: std::time::Duration::ZERO,
    };

    /// The most that may be owed: one of the waits a look makes, whole
    /// (`pager::Pager::breathe_unless`), so that a cache that comes back at
    /// once, again and again, ends no fill.
    pub(super) const MOST: std::time::Duration = std::time::Duration::from_millis(20);

    /// The time that works off a rest, in rests: over any stretch the
    /// writer rests one wait and a fifth of the stretch at the most.
    pub(super) const SHARE: u32 = 4;

    /// A look: a share of the time since the last rest taken off.
    pub(super) fn look(self) -> WriterRests {
        let (last, worked) = self.stretch(false);
        WriterRests {
            last,
            owed: self.owed.saturating_sub(worked / Self::SHARE),
        }
    }

    /// The rest just made, owed.
    pub(super) fn rest(&mut self) {
        let (last, rested) = self.stretch(true);
        self.last = last;
        self.owed += rested;
    }

    /// Now, and the time since the last look or rest ended, which was a
    /// `rest` or work.
    #[cfg_attr(not(test), allow(unused_variables))] // read by a test's word
    fn stretch(&self, rest: bool) -> (Option<std::time::Instant>, std::time::Duration) {
        let now = std::time::Instant::now();
        #[cfg(test)]
        if let Some(mut said) = SAID_RESTS.get() {
            let long = match rest {
                true => said.rest,
                false => said.work[usize::from(said.made > 1)],
            };
            said.made += u32::from(rest);
            SAID_RESTS.set(Some(said));
            return (Some(now), long);
        }
        (
            Some(now),
            self.last.map_or_else(Default::default, |t| now - t),
        )
    }

    /// Whether no rest is left to take.
    pub(super) fn spent(&self) -> bool {
        self.owed >= Self::MOST
    }
}

/// The depth past which a handle is given no further cursor: cursors take
/// no stack, and one forgotten takes nothing at all, so their number has no
/// other bound under `WRITER_OP`. Under every mark, so that a cursor's
/// making asks for a mark and for this in one compare
/// (`Reader::cursor_made`).
pub(super) const CURSORS_MOST: u32 = 1 << 23;

/// The bit `Reader::depth` carries while the handle's caller has moved
/// what its reads see from inside one of its operations
/// (`Reader::moved`): above `WRITER_OP` and any depth beside it. With it
/// the outermost operation's end reads as a nested one's, which is the
/// test every end makes already, and finds the move there
/// (`Reader::leave_marked`): a move costs an operation that makes none
/// nothing.
pub(super) const MOVED: u32 = 1 << 30;

/// The bit `Reader::depth` carries while a cursor of the handle's stands,
/// in a store under a cipher: as `MOVED`, so that every operation's start
/// and end, however it is reached, finds what the slot is to say
/// (`Reader::enter_marked`, `Reader::leave_marked`).
pub(super) const RESTED: u32 = 1 << 29;

/// The bit `Reader::depth` carries while a long scan of a caller's handle is
/// in progress (`Reader::scan_ends`), whose pin has the end the scan gave it
/// but under `Isolation::Dirty`, where it has none, or a call the last cursor
/// left the pin's end to (`Reader::cursor_gone`): as `MOVED`, so that the
/// outermost operation's end, however it comes, finds the end to take away
/// and a closed store's lists to sweep (`Reader::leave_marked`), and a scan
/// of a few keys pays nothing for it. Below the other marks: a nested start
/// has nothing to look at under this one alone (`Reader::enter_by`).
pub(super) const ENDED: u32 = 1 << 28;

/// The bits `Reader::depth` carries beside the depth.
pub(super) const MARKS: u32 = MOVED | RESTED | ENDED;

/// What a handle's reads see: the isolation, and under it the state, the
/// bounds on the live table's log and entries, and the watermark, as
/// `Reader::enter_by` takes them at an operation's start and `snapshot`
/// holds them.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct View {
    pub(super) isolation: Isolation,
    pub(super) held: *mut State,
    pub(super) log: usize,
    pub(super) len: usize,
    pub(super) wm: u64,
}

// SAFETY: the pointer is the one `Reader::held` keeps in an atomic so that
// the handle is `Send`: a word of the handle's, read and followed only by
// the one thread that has the handle, under the pin that keeps its state.
unsafe impl Send for View {}

/// One of the writer's operations in progress: its slot pinned and the
/// state held from here until the guard drops. A pointer and not a
/// borrow, so the operation keeps `&mut` of the store; the store outlives
/// the guard, which is made and dropped inside one of its methods.
pub(super) struct Op(pub(super) *const Reader);

impl Drop for Op {
    fn drop(&mut self) {
        // SAFETY: see the type.
        unsafe { &*self.0 }.leave();
    }
}

/// `Op` for an operation of the writer's own (`Db::op`): a write, a
/// commit, a flush, a settle. No caller's callback runs under one, which
/// the handle knows by its depth for the operation's length (`WRITER_OP`): the fill a
/// commit makes itself rests between two blocks as the upkeep thread's
/// does, where the same fill inside a scan, which may be a scan inside
/// another scan's callback, does not.
pub(super) struct WriterOp(pub(super) *const Reader);

impl Drop for WriterOp {
    fn drop(&mut self) {
        // SAFETY: as `Op`.
        unsafe { &*self.0 }.leave_writer();
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.r.leave();
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // A snapshot held to the drop is released as `release` releases
        // it: unpinned, and what it held swept by its end, since the
        // segment work, gone quiet with only snapshots' pins holding what
        // waits, sleeps with no deadline on that sweep.
        self.release();
        // The blocks its scans walked and it had not said yet.
        if self.walked.get() > 0 {
            self.say_walked();
        }
        // A caller's handle's forms go with it, and leave the count of the
        // handles'. The engine's go with the store, and the upkeep thread's
        // own hold their tables only while the writer's upkeep is lent
        // (`FormsCell`).
        if self.counted {
            self.give_copies_back();
            self.leave_forms();
            self.grant_to(0);
        }
        if let Some(slot) = self.pin_slot {
            self.shared.readers.release(slot);
        }
        if let Some(slot) = self.slot {
            // In a forked child the list stays as it is: a thread of the
            // parent's may have held its lock at the fork, and no freeze or
            // count there reads it.
            if self.wrote_shared.get() && !self.shared.forked.here() {
                let mut w = self
                    .shared
                    .writer_slots
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let mine = self.shared.write_counts[slot]
                    .count
                    .load(AtomicOrdering::Relaxed);
                self.shared
                    .writes_departed
                    .fetch_add(mine, AtomicOrdering::Relaxed);
                w.retain(|&s| s != slot);
            }
            if self.scanned.get() {
                self.shared
                    .scan_handles
                    .fetch_sub(1, AtomicOrdering::Relaxed);
            }
            if self.counted {
                // One that kept tables: a handle's word for its forms is its
                // claim's for its life (`forms_off_scan`).
                if !self.forms_off_now.get() {
                    self.shared
                        .table_handles
                        .fetch_sub(1, AtomicOrdering::Release);
                }
            }
            // The pages this handle touched are no part of what the
            // handles left read (`Maint::z_footprint`).
            self.shared.readers.slots[slot]
                .zcpages
                .store(0, AtomicOrdering::Relaxed);
            // The slot's next handle holds no snapshot (`release` above
            // cleared it where one was held).
            self.shared.write_counts[slot]
                .snapshot
                .store(false, AtomicOrdering::SeqCst);
            self.shared.readers.release(slot);
        }
        if let Some(slot) = self.look_slot.get() {
            self.shared.readers.release(slot);
        }
        // A handle whose cursor was given to `std::mem::forget`, the store's
        // own (`Db::cursor`) or another, is in that cursor's operation to its
        // drop, where `release` leaves the sweep of what the snapshot held to
        // the operation's end: made here, behind the slot, as a release makes
        // it. So is that of what a handle held that outlived its store.
        if self.depth.get() > 0 || self.store_ended() {
            self.sweep_behind();
        }
        // Behind the slot, which the evictor may be waiting for.
        if let (true, Some(p)) = (self.counted, self.shared.pager.as_ref()) {
            p.leave();
        }
    }
}

impl Reader {
    /// `value` put to `key` from this handle's thread, beside the writer and
    /// every other handle that writes, with no lock but the key's own: for a
    /// store opened with [`Atomicity::Write`], and refused
    /// (`ErrorKind::Refused`) in any other, whose one writer is the `Db`.
    ///
    /// Every read takes the write as it lands, and nothing of it is promised
    /// until the store's `sync`, `flush` or close, each of which covers every
    /// write that returned before it was called.
    ///
    /// `Ok(false)`, with nothing written, where the live table takes no
    /// handle's write until the `Db`'s next `commit`, which makes room: the
    /// table is full; a snapshot has closed it, or scans that asked for as
    /// many entries as it holds while no handle wrote; or the writer has been
    /// the only one to write. The caller has the writer commit, on whichever
    /// thread holds it, and makes the write again. Where that commit answers
    /// `ErrorKind::Kept` none makes room again.
    ///
    /// `ErrorKind::Refused`, with nothing written, for a key longer than
    /// [`MAX_KEY_LEN`] or a value longer than [`MAX_VALUE_LEN`], through a
    /// handle that holds a snapshot, and once the store has closed or dropped;
    /// and `ErrorKind::Io`, with nothing written, where the table is full
    /// because the system refused it memory.
    ///
    /// Inside a read of this handle's -- its callback, or while a cursor of
    /// it stands -- the write goes to the store as it is and not as the
    /// read began on, and every read begun after it is of that store too;
    /// the read in progress goes on as it began, and keeps no commit of the
    /// writer's waiting.
    pub fn put(&self, key: &[u8], value: &[u8]) -> crate::Result<bool> {
        self.write_shared(key, SharedWrite::Put(value))
            .map_err(crate::Error::from)
    }

    /// `value` added to `key`'s values, as `put` writes: see there.
    pub fn append(&self, key: &[u8], value: &[u8]) -> crate::Result<bool> {
        self.write_shared(key, SharedWrite::Append(value))
            .map_err(crate::Error::from)
    }

    /// Every value of `key` ended, as `put` writes: see there.
    pub fn delete(&self, key: &[u8]) -> crate::Result<bool> {
        self.write_shared(key, SharedWrite::Delete)
            .map_err(crate::Error::from)
    }

    /// `put` on condition: `value` put over `key` only where the key's
    /// newest value is `expect` -- what this handle read of it, `None`
    /// where it read no value -- the check and the write made in one hold
    /// of the key, so that threads read-modify-writing a key through their
    /// handles lose no write between a read and a put. `Refused`, with
    /// nothing written, where the newest value is another; `Full` where
    /// `put` would answer `false`.
    pub fn put_if(
        &self,
        key: &[u8],
        expect: Option<&[u8]>,
        value: &[u8],
    ) -> crate::Result<CondWrite> {
        self.write_shared_if(key, expect, SharedWrite::Put(value))
            .map_err(crate::Error::from)
    }

    /// `delete` on condition, as `put_if` writes: see there.
    pub fn delete_if(&self, key: &[u8], expect: Option<&[u8]>) -> crate::Result<CondWrite> {
        self.write_shared_if(key, expect, SharedWrite::Delete)
            .map_err(crate::Error::from)
    }

    /// A handle's conditional write: in the live table where it holds the
    /// key, under the key's stripe; and where it does not, the key's newest
    /// value read below the table, in this pin, whose sources no write
    /// changes and whose table no freeze replaces before the write ends,
    /// then the write laid down in the slot the key would take, which
    /// another writer's insert of the key takes first, the probe made
    /// again.
    pub(super) fn write_shared_if(
        &self,
        key: &[u8],
        expect: Option<&[u8]>,
        w: SharedWrite<'_>,
    ) -> Result<CondWrite> {
        // Refused as `write_shared` refuses a key or a value past its
        // limit, before anything is read.
        write_fits(
            key,
            match w {
                SharedWrite::Put(v) | SharedWrite::Append(v) => v,
                SharedWrite::Delete => &[],
            },
        )?;
        let (_w, _e) = self.write_entered()?;
        let st = self.state();
        if st.mem.shared.is_none() {
            // As `write_shared` answers a put to the one writer's table.
            return self.no_table().map(|_| CondWrite::Full);
        }
        // The handle's table-local state taken out of its cell for the
        // write, since the read below the table reads through this handle.
        let mut l = std::mem::take(&mut *self.shared_local.borrow_mut());
        let r = self.cond_shared(&mut l, st, key, expect, w);
        *self.shared_local.borrow_mut() = l;
        if matches!(r, Ok(CondWrite::Full)) {
            self.asks_table();
        }
        r
    }

    /// The conditional write into `st`'s shared live table, its writer's
    /// table-local state `l`: a handle's (`write_shared_if`) or the
    /// writer's own (`Db::put_if`).
    pub(super) fn cond_shared(
        &self,
        l: &mut TableLocal,
        st: &State,
        key: &[u8],
        expect: Option<&[u8]>,
        w: SharedWrite<'_>,
    ) -> Result<CondWrite> {
        let mem = &st.mem;
        // As `write_shared` answers a put to a table a close has stopped,
        // a freeze's or a scan's (`Db::close_shared`,
        // `Reader::leave_idle`): read after the pin, for a handle and for
        // the writer alike.
        if write_reads_closed(&mem.closed) {
            return self.no_table().map(|_| CondWrite::Full);
        }
        let hash = mem.hash(key);
        let rd = Some(&self.shared.readers);
        let mut newest = Vec::new();
        loop {
            let i = match mem.write_shared_if(l, rd, hash, key, w, Expect::Newest(expect)) {
                // Full may be for a block refused.
                SharedIf::Done(done) => return mem.refused_or(done),
                SharedIf::Vacant(i) => i,
            };
            self.read_begin();
            let n = self.newest_in::<true>(st, key, &mut newest);
            if (self.end_below(n)? > 0).then_some(newest.as_slice()) != expect {
                return Ok(CondWrite::Refused);
            }
            if let Some(done) = self.cond_insert(l, mem, i, hash, key, w) {
                return mem.refused_or(done);
            }
        }
    }

    /// `key`'s values in `st`, read in this pin into `vals`, the end of
    /// each in `ends`, oldest first as `read_all` gives them: those below
    /// the live table, with the slot its partition's read takes asked for
    /// ahead where `pre` says (`read_below`). The read a put that answers
    /// what it replaced is made over (`rmw_spread`).
    ///
    /// Out of line: inlined there, it puts the read's frame in
    /// `Reader::rmw`, whose overwrite in place takes no read.
    #[inline(never)]
    pub(super) fn read_values(
        &self,
        st: &State,
        key: &[u8],
        pre: Option<Fell>,
        vals: &mut Vec<u8>,
        ends: &mut Vec<usize>,
    ) -> Result<()> {
        vals.clear();
        ends.clear();
        self.read_begin();
        let read = self.read_below::<_, true>(st, key, true, pre, |v| {
            vals.extend_from_slice(v);
            ends.push(vals.len());
        });
        self.end_below(read).map(|_| ())
    }

    /// The end of a read below the live table a conditional write is made
    /// over, its answer in hand and the write after it: in a store under a
    /// cipher the answer is the failure a file of the store met while it was
    /// read (`end_slow`), at any depth, and nothing is written, or refused,
    /// on the word of a key whose values did not read. Behind the handle's
    /// byte, which a store in the clear has zero in.
    fn end_below(&self, read: Result<u64>) -> Result<u64> {
        if self.attn.get() & (ATTN_PAGED | ATTN_LAZY) != 0 {
            self.end_slow(read)
        } else {
            read
        }
    }

    /// A conditional write's insert of a key the table lacked, at the slot
    /// `i` its probe found vacant, past the read below the table its
    /// condition was drawn from: `None` where another writer's insert took
    /// the slot first, which may be of this key, counted (`cond_again`) for
    /// the caller to probe again.
    pub(super) fn cond_insert(
        &self,
        l: &mut TableLocal,
        mem: &MemTable,
        i: usize,
        hash: u64,
        key: &[u8],
        w: SharedWrite<'_>,
    ) -> Option<CondWrite> {
        if self.shared.cond_hold.load(AtomicOrdering::Relaxed) & HOLD_COND_INSERT != 0 {
            self.hold_cond(HOLD_COND_INSERT);
        }
        match mem.insert_shared_if(l, Some(&self.shared.readers), i, hash, key, w) {
            SharedInsert::Done => Some(CondWrite::Applied),
            SharedInsert::Full => Some(CondWrite::Full),
            SharedInsert::Lost => {
                self.cond_again.set(self.cond_again.get() + 1);
                None
            }
        }
    }

    /// `Reader::rmw` where the live table does not hold the key's whole
    /// read: the key's older values read once, in this pin (`read_values`,
    /// `pre` as there), in which the sources below the table do not change;
    /// and then `value` laid over what the table holds of the key by then, in
    /// one hold of its lock (`Expect::Any`), or, where the table has no
    /// record of it, at the slot the key would take (`cond_insert`), which
    /// another writer's insert of the key may take first, the probe made
    /// again. So no write of the key made meanwhile has a value read twice, and
    /// however many come the call ends.
    ///
    /// The values the put replaced (`LaidOver`), for the caller to hand on
    /// once the write is in flight no longer. Where a tombstone ends what it
    /// was laid over, as every put and delete leaves one, no older value was
    /// the key's any more. None where the table is full.
    pub(super) fn rmw_spread<'t>(
        &self,
        st: &'t State,
        key: &[u8],
        value: &[u8],
        lacks: bool,
        pre: Option<Fell>,
    ) -> Result<Option<LaidOver<'t>>> {
        let mem = &*st.mem;
        let hash = mem.hash(key);
        let w = SharedWrite::Put(value);
        let rd = Some(&self.shared.readers);
        // A tombstone among what the table holds of the key is there to
        // stay: a later write is laid over it, or lays one of its own.
        let ended = !lacks
            && mem
                .probe_entry(hash, key)
                .is_some_and(|(_, e)| mem.has_tomb(e, SEE_ALL));
        let mut below = ChainCopy::default();
        if !ended {
            self.read_values(st, key, pre, &mut below.bytes, &mut below.ends)?;
        }
        if self.shared.cond_hold.load(AtomicOrdering::Relaxed) & HOLD_RMW_READ != 0 {
            self.hold_cond(HOLD_RMW_READ);
        }
        let over = std::cell::Cell::new(NO_CHUNK);
        let mut l = self.shared_local.borrow_mut();
        loop {
            let done = match mem.write_shared_if(&mut l, rd, hash, key, w, Expect::Any(&over)) {
                SharedIf::Done(done) => done,
                SharedIf::Vacant(i) => match self.cond_insert(&mut l, mem, i, hash, key, w) {
                    Some(done) => done,
                    None => continue,
                },
            };
            if mem.refused_or(done)? == CondWrite::Full {
                return Ok(None);
            }
            break;
        }
        drop(l);
        let mut live = Vec::new();
        let tomb = mem.laid_over(over.get(), &mut live);
        debug_assert!(tomb || !ended, "a tombstone gone from under the key");
        if tomb {
            below = ChainCopy::default();
        }
        Ok(Some((below, live)))
    }

    /// A test's: the wait of `Reader::hold_cond_inserts` and
    /// `Reader::hold_rmw_reads`, at the hold point `at` names, for the
    /// first write to reach one; a write that finds one waiting goes on.
    #[cold]
    pub(super) fn hold_cond(&self, at: u8) {
        let h = &self.shared.cond_hold;
        if h.fetch_or(COND_HELD, AtomicOrdering::AcqRel) & COND_HELD != 0 {
            return;
        }
        cond_hold_wait(h, at);
        h.fetch_and(!COND_HELD, AtomicOrdering::AcqRel);
    }

    /// A test's: while `on`, the first conditional write of a key the live
    /// table lacks to reach its insert waits between its probe and the
    /// insert, past its read below the table (`Reader::put_if`,
    /// `Reader::rmw`), so that another writer's write of the key can be
    /// made in between.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_cond_inserts(&self, on: bool) {
        Db::set_hold_bit(&self.shared.cond_hold, HOLD_COND_INSERT, on);
    }

    /// A test's: while `on`, the first read-modify-write whose read the
    /// live table does not hold whole to finish its read waits between the
    /// read and the put on its condition (`Reader::rmw`), so that another
    /// writer's write of the key can be made in between.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_rmw_reads(&self, on: bool) {
        Db::set_hold_bit(&self.shared.cond_hold, HOLD_RMW_READ, on);
    }

    /// A test's: whether a conditional write waits in a hold of
    /// `Reader::hold_cond_inserts` or `Reader::hold_rmw_reads`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn cond_insert_held(&self) -> bool {
        self.shared.cond_hold.load(AtomicOrdering::Acquire) & COND_HELD != 0
    }

    /// A test's: while `on`, the writer's own write into a shared live
    /// table that finds it full (`Db::put`, `Db::put_if` and the rest,
    /// under `Options::shared_writers`) waits past each seal it makes for
    /// room and before it asks the fresh table, until `release_own_seal`,
    /// so that the handles' writes can fill the fresh table first. Through
    /// a handle, since the writer is inside its write.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_own_seals(&self, on: bool) {
        Db::set_hold_bit(&self.shared.cond_hold, HOLD_OWN_SEAL, on);
    }

    /// A test's: while `on`, a flush waits between handing its seal to the
    /// segment work and asking for the drain, until `release_drain_ask`:
    /// the window in which the seal may land, readable and then whole,
    /// before the ask is taken. Through a handle, since the writer is
    /// inside its flush.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_drain_ask(&self, on: bool) {
        Db::set_hold_bit(&self.shared.cond_hold, HOLD_DRAIN_ASK, on);
    }

    /// A test's: whether a flush waits in a hold of `hold_drain_ask`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn drain_ask_held(&self) -> bool {
        self.shared.cond_hold.load(AtomicOrdering::Acquire) & DRAIN_ASK_HELD != 0
    }

    /// A test's: the flush that waits in a hold of `hold_drain_ask` let go,
    /// to ask for its drain.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_drain_ask(&self) {
        self.shared
            .cond_hold
            .fetch_and(!DRAIN_ASK_HELD, AtomicOrdering::AcqRel);
    }

    /// A test's: whether the writer's own write waits in a hold of
    /// `hold_own_seals`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn own_seal_held(&self) -> bool {
        self.shared.cond_hold.load(AtomicOrdering::Acquire) & OWN_SEAL_HELD != 0
    }

    /// A test's: the writer's own write that waits in a hold of
    /// `hold_own_seals` let go, to ask the fresh table.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_own_seal(&self) {
        self.shared
            .cond_hold
            .fetch_and(!OWN_SEAL_HELD, AtomicOrdering::AcqRel);
    }

    /// A test's: `Db::shared_writes_held`, through a handle, for a test
    /// whose writer is inside the commit the held write is to land in.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn shared_writes_held(&self) -> u64 {
        self.shared.shared_writes_held.load(AtomicOrdering::Acquire)
    }

    /// A test's: whether the state this handle reads holds a shared table
    /// that may still be written (`State::sharing`), as `Db::sharing` says
    /// through the writer, for a test whose writer is inside an operation.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn sharing_read(&self) -> bool {
        let _e = self.entered();
        self.sharing()
    }

    /// A test's: whether the writer waits at `Db::hold_unshare`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn unshare_holding(&self) -> bool {
        self.shared.shared_grace_hold.load(AtomicOrdering::Acquire) & 32 != 0
    }

    /// A test's: lets a writer held at `Db::hold_unshare` go on.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_unshare(&self) {
        self.shared
            .shared_grace_hold
            .fetch_and(!16, AtomicOrdering::AcqRel);
    }

    /// A test's: whether a freeze waits at `Db::hold_shared_closed`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn shared_closed_holding(&self) -> bool {
        self.shared.shared_grace_hold.load(AtomicOrdering::Acquire) & 8 != 0
    }

    /// A test's: lets a freeze held at `Db::hold_shared_closed` go on.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_shared_closed(&self) {
        self.shared
            .shared_grace_hold
            .fetch_and(!4, AtomicOrdering::AcqRel);
    }

    /// A test's: whether an overwrite waits at `Reader::hold_rewrites` in the
    /// live table this handle reads.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn rewrite_holding(&self) -> bool {
        let _e = self.entered();
        self.state().mem.rewrite_hold.load(AtomicOrdering::Acquire) & 2 != 0
    }

    /// A test's: while `on`, an overwrite in place of the live table this
    /// handle reads waits inside the record's lock
    /// (`MemTable::rewrite_in_place`); set through a handle, since the
    /// writer reads its state only inside its own operations.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_rewrites(&self, on: bool) {
        let _e = self.entered();
        Db::set_hold_bit(&self.state().mem.rewrite_hold, 1, on);
    }

    /// A test's: whether the live table this handle reads is settled, its
    /// overwrites in place stopped and waited out (`MemTable::settled`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn live_settled(&self) -> bool {
        let _e = self.entered();
        self.state().mem.settled.load(AtomicOrdering::Acquire)
    }

    /// A test's: the puts this handle has overwritten in place,
    /// over every table it has written.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn rewrites_made(&self) -> u64 {
        self.shared_local.borrow().rewrites
    }

    /// A test's: the wait of `Db::hold_shared_writes`, `most` long or until
    /// the hold is lifted.
    #[cold]
    #[inline(never)]
    pub(super) fn hold_write(&self, most: std::time::Duration) {
        self.shared
            .shared_writes_held
            .fetch_add(1, AtomicOrdering::AcqRel);
        let t = std::time::Instant::now();
        let held = &self.shared.shared_write_hold_us;
        hold_wait(|| t.elapsed() < most && held.load(AtomicOrdering::Acquire) != 0);
    }

    /// A test's: lifts `Db::hold_shared_writes` from the thread of a
    /// handle, since a freeze that waits for the held write holds the
    /// writer.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_shared_writes(&self) {
        self.shared
            .shared_write_hold_us
            .store(0, AtomicOrdering::Release);
    }

    /// A test's: whether a freeze's grace waits at `Db::hold_shared_grace`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn shared_grace_holding(&self) -> bool {
        self.shared.shared_grace_hold.load(AtomicOrdering::Acquire) & 2 != 0
    }

    /// A test's: whether a freeze waits for a handle's write in flight, the
    /// hold of `Db::hold_shared_grace` lifted since.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn shared_grace_waits(&self) -> bool {
        self.shared.shared_grace_hold.load(AtomicOrdering::Acquire) & 64 != 0
    }

    /// A test's: lets a grace held at `Db::hold_shared_grace` go on, from
    /// the thread of a handle, since the freeze holds the writer.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_shared_grace(&self) {
        self.shared
            .shared_grace_hold
            .fetch_and(!1, AtomicOrdering::AcqRel);
    }

    /// A handle's write to the shared live table: its slot among the
    /// writers a freeze waits out before its first write pins (so that a
    /// freeze that reads the list without it published its table first, and
    /// this write takes the fresh one), then pinned as its reads are.
    pub(super) fn write_shared(&self, key: &[u8], w: SharedWrite<'_>) -> Result<bool> {
        let value = match w {
            SharedWrite::Put(v) | SharedWrite::Append(v) => v,
            SharedWrite::Delete => &[],
        };
        write_fits(key, value)?;
        let (_w, _e) = self.write_entered()?;
        let mem = &self.state().mem;
        if mem.shared.is_none() {
            // The one writer's table, in a store that shares on demand
            // (`Atomicity::Write`): `false`, as a full shared table
            // answers, so the caller's remedy is the one it has for that
            // -- commit, and write again -- and the commit finds this
            // handle among the writers and installs a shared table
            // (`Db::share_look`).
            return self.no_table();
        }
        // A table its freeze has closed takes no write (`Db::close_shared`):
        // read after the write has said it is in flight, so that one that
        // reads it open is one the freeze waits for.
        if write_reads_closed(&mem.closed) {
            return self.no_table();
        }
        let hold = self
            .shared
            .shared_write_hold_us
            .load(AtomicOrdering::Relaxed);
        if hold > 0 {
            self.hold_write(std::time::Duration::from_micros(hold));
        }
        let mut l = self.shared_local.borrow_mut();
        let hash = mem.hash(key);
        if let SharedWrite::Put(value) = w {
            if mem.records && mem.lean_overwrite(&mut l, hash, key, value, None) == LeanWrite::Done
            {
                self.lean_ops.set(self.lean_ops.get() + 1);
                return Ok(true);
            }
        }
        let done = mem.write_shared(&mut l, Some(&self.shared.readers), hash, key, w)?;
        if !done {
            self.asks_table();
        }
        Ok(done)
    }

    /// `key`'s values given to `f`, oldest first, as `read_all` gives them,
    /// and `value` put over them, with no write of the key between the read
    /// and the put: for a store opened with [`Atomicity::Write`], and refused
    /// (`ErrorKind::Refused`) in any other, as `put` is. Where the
    /// live table holds the whole of what the key reads -- an entry whose
    /// chain a tombstone ends, which every put leaves -- the two are one
    /// probe and one hold of the key's stripe (`MemTable::rmw_shared`), as
    /// FASTER's `Rmw` is one operation. Otherwise the older values are read
    /// first, once, and the put then takes what the table holds of the key by
    /// then in one hold, so that the call ends however often other threads
    /// write the key. The values given to `f` are the ones the put replaced,
    /// all of them, and no two calls are given one value. `Ok(false)` where
    /// `put` answers it, nothing written and `f` not called.
    ///
    /// `f` is called once the put is made, with nothing locked, as a read's
    /// callback is: it may read and write the store, the key's own included,
    /// through this handle or any other, ask the writer for a commit, a
    /// flush or a close, and wait for a thread that does. A read it makes
    /// through this handle is of the one state its operation holds, this put
    /// in it, and what the store replaces is kept until it returns, as a
    /// read's callback has it kept (`read_all`). A panic out of `f` passes
    /// through, and the put stands.
    pub fn rmw(&self, key: &[u8], value: &[u8], mut f: impl FnMut(&[u8])) -> crate::Result<bool> {
        // As `put` refuses a key or a value past its limit.
        write_fits(key, value)?;
        let (w, _e) = self.write_entered()?;
        let st = self.state();
        let mem = &st.mem;
        if mem.shared.is_none() {
            // As a put to the one writer's table is answered
            // (`write_shared`).
            return self.no_table().map_err(crate::Error::from);
        }
        // And as a put to a table its freeze has closed is.
        if write_reads_closed(&mem.closed) {
            return self.no_table().map_err(crate::Error::from);
        }
        let hash = mem.hash(key);
        let mut l = self.shared_local.borrow_mut();
        // The read past the table's: the general one, unless the lean
        // probe found no record of the key.
        let (mut lacks, mut ask) = (false, None);
        let lean = mem.records;
        if lean {
            // A key the table lacks, by its index's marks or by the probe,
            // is read below it in this pin, from the state the table was
            // asked in.
            if mem.may_hold(hash) {
                let mut old = Replaced::new();
                match mem.lean_overwrite(&mut l, hash, key, value, Some(&mut old)) {
                    LeanWrite::Done => {
                        self.lean_ops.set(self.lean_ops.get() + 1);
                        drop((l, w));
                        f(old.bytes());
                        return Ok(true);
                    }
                    LeanWrite::Absent => lacks = true,
                    LeanWrite::Other => {}
                }
            } else {
                self.marked_out.set(self.marked_out.get() + 1);
                // The slot the insert takes, asked for under the read below.
                mem.prefetch_hashed(hash);
                lacks = true;
            }
            if lacks {
                self.rmw_below.set(self.rmw_below.get() + 1);
                ask = self.fell(st, key, hash);
            }
        }
        if !lacks {
            let rd = Some(&self.shared.readers);
            let mut old = OldValues::new();
            match mem.rmw_shared(&mut l, rd, hash, key, value, &mut old) {
                SharedRmw::Whole(true) => {
                    drop((l, w));
                    old.give(&mut f);
                    return Ok(true);
                }
                // Full, or full for a block refused.
                SharedRmw::Whole(false) => {
                    self.asks_table();
                    return mem.full_answer().map_err(crate::Error::from);
                }
                SharedRmw::Spread => {}
            }
            if lean {
                ask = self.fell(st, key, hash);
            }
        }
        drop(l);
        let Some((below, live)) = self.rmw_spread(st, key, value, lacks, ask)? else {
            self.asks_table();
            return Ok(false);
        };
        drop(w);
        below.values().chain(live.iter().rev().copied()).for_each(f);
        Ok(true)
    }

    /// A handle's write to the shared live table begun: in flight to a
    /// freeze (`write_begins`), and then pinned as its reads are.
    ///
    /// Inside an operation of the handle's -- a read's callback, or while a
    /// cursor stands -- the write is of the store as it is now, and not of
    /// the state that operation holds, whose table a freeze may have closed
    /// since: no commit of the writer's would open that one again.
    #[inline(always)]
    pub(super) fn write_entered(&self) -> Result<(WriteInFlight<'_>, Entered<'_>)> {
        let w = write_begins(&self.may_write_shared()?.writing);
        if self.depth.get() > 0 {
            self.write_inside();
        }
        Ok((w, self.entered()))
    }

    /// The answer to a write no live table is there to take: `false`, the
    /// caller's to commit and write again, or once the store has ended
    /// (`Db::end_writes`), where no commit will come, the refusal.
    #[cold]
    #[inline(never)]
    pub(super) fn no_table(&self) -> Result<bool> {
        if self.shared.ended.load(AtomicOrdering::SeqCst) {
            return Err(misuse(
                "the store this handle writes to is closed: nothing is left to keep the write",
            ));
        }
        self.asks_table();
        Ok(false)
    }

    /// This handle asks for a table to write: its write in progress found
    /// none to take it, or it is claimed to write (`Db::writer`). It is to
    /// come back once the writer's commit has installed one
    /// (`Shared::handle_waits`). Nothing of the writer's own write, which
    /// makes the table it lacks itself.
    #[cold]
    #[inline(never)]
    pub(super) fn asks_table(&self) {
        if let Some(slot) = self.slot {
            let c = &self.shared.write_counts[slot];
            c.refused.store(
                c.count.load(AtomicOrdering::Relaxed),
                AtomicOrdering::Release,
            );
        }
    }

    /// A write inside an operation of its handle's: the handle's reads
    /// moved to the store as it is, as an isolation set here moves them
    /// (`move_to`), so that the write and every read begun after it, inside
    /// the operation and past it, are of the store the write goes to.
    #[cold]
    #[inline(never)]
    pub(super) fn write_inside(&self) {
        write_nests();
        self.move_to(self.isolation_now());
    }

    /// This handle's slot, `slot`, listed among the writers' from its first
    /// write on.
    #[cold]
    #[inline(never)]
    pub(super) fn first_write(&self, slot: usize) {
        self.wrote_shared.set(true);
        let mut w = self
            .shared
            .writer_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // A slot another handle held keeps that handle's count, which
        // `writes_departed` took as well when it left: the sum counts
        // it twice from here, and still moves only by a write.
        w.push(slot);
    }

    /// Whether this handle may write the shared live table, its slot among
    /// the writers a freeze waits out before its first write begins; the
    /// slot's words, for the write to say it is in flight.
    pub(super) fn may_write_shared(&self) -> Result<&WriteCount> {
        if !self.opts.shared_writers && !self.shared.shares {
            return Err(misuse(
                "a handle writes only to a store opened with Atomicity::Write, which takes \
                 each write by itself; in this one the writer commits batches",
            ));
        }
        let Some(slot) = self.slot else {
            return Err(misuse("the engine's own handles do not write"));
        };
        // A handle holding a snapshot reads the store as it was, and would
        // read nothing of what it wrote.
        if self.isolation_now() == Isolation::Snapshot {
            return Err(misuse(
                "a handle holding a snapshot does not write: its reads would not see the \
                 write; release the snapshot first",
            ));
        }
        let words = &self.shared.write_counts[slot];
        let writes = &words.count;
        if !self.wrote_shared.get() {
            self.first_write(slot);
        }
        writes.store(
            writes.load(AtomicOrdering::Relaxed).wrapping_add(1),
            AtomicOrdering::Release,
        );
        Ok(words)
    }

    /// The clock for a scan phase, read only under `Options::scan_timers`.
    #[inline]
    pub(super) fn tick_start(&self) -> Option<std::time::Instant> {
        self.opts.scan_timers.then(std::time::Instant::now)
    }

    /// `t` since, added to scan phase `i`; see `scan_ns`.
    #[inline]
    pub(super) fn scan_tick(&self, i: usize, t: Option<std::time::Instant>) {
        let Some(t) = t else { return };
        let mut s = self.scan_ns.get();
        s[i] += t.elapsed().as_nanos() as u64;
        self.scan_ns.set(s);
    }

    /// This handle's upkeep, taken back from the upkeep thread first
    /// when it is lent.
    #[inline]
    pub(super) fn fs(&self) -> &FormsState {
        // SAFETY: the cell is emptied only through `&mut self`, so no
        // reference handed out here is alive when it changes, and it is
        // filled through `&self` only while empty, when there is none.
        match unsafe { &*self.fs.0.get() } {
            Some(f) => f,
            None => self.take_back_fs(),
        }
    }

    /// The upkeep home, where an operation of the writer's that is not
    /// inside another has read nothing yet or keeps nothing it read: its
    /// wait for the pass in flight holds nothing of the store's files
    /// (`Reader::unlent`), which the pass may be resting for. Inside
    /// another -- a handle made in a read's callback -- what that one was
    /// lent is held, and the pass goes on at its breath's end.
    #[inline]
    pub(super) fn fs_back(&self) {
        if !self.fs_home() {
            self.fs_back_waited();
        }
    }

    /// `entered` for a look at the upkeep itself, which is home behind it.
    /// The operation first: a look made in a read's callback is then inside
    /// that read, whose bytes the wait keeps (`fs_back`).
    pub(super) fn entered_home(&self) -> Entered<'_> {
        let e = self.entered();
        self.fs_back();
        e
    }

    #[cold]
    #[inline(never)]
    fn fs_back_waited(&self) {
        let _waits = self.inside_none().then(|| self.unlend());
        self.take_back_fs();
    }

    /// Whether at most one operation is in progress, the writer's or a
    /// call's, whatever cursors stand.
    fn inside_none(&self) -> bool {
        let calls = self.depth_plain() - self.cursors.get();
        calls <= 1 || calls == 1 + WRITER_OP
    }

    #[cold]
    pub(super) fn take_back_fs(&self) -> &FormsState {
        raise_pass(self.bring_fs_home());
        // SAFETY: as in `fs`: filled above.
        unsafe { (*self.fs.0.get()).as_ref().expect("just put back") }
    }

    /// `bring_fs_home` for a caller that drops every form the upkeep holds:
    /// the pass in flight is asked to give them up, which it does at its
    /// next look (`abandon_asked`) and not at its end. Nothing where the
    /// upkeep is home.
    #[cold]
    pub(super) fn bring_fs_home_to_drop(&self) -> Option<ThreadPanic> {
        if self.fs_home() {
            return None;
        }
        // As `fs_back`'s wait, which the pass may be resting for.
        let _waits = self.inside_none().then(|| self.unlend());
        // Over an ask that stood (`Db::ask_abandon`, `Db::unscanned_look`),
        // which is put back after: its forms go here with the rest, but
        // the mark a pass that hears it leaves (`Shared::outran_at`) is
        // still to be made.
        let ask = &self.shared.abandon_at;
        let stood = ask.swap(DROP_ASKED, AtomicOrdering::AcqRel);
        let unwound = self.bring_fs_home();
        // Withdrawn by the one that made it: a pass that found it leaves it
        // for a pass begun before the upkeep is home.
        let _ = ask.compare_exchange(
            DROP_ASKED,
            stood,
            AtomicOrdering::AcqRel,
            AtomicOrdering::Relaxed,
        );
        unwound
    }

    /// This handle's upkeep taken back from the upkeep thread, which has
    /// it, and the panic of a pass that unwound.
    pub(super) fn bring_fs_home(&self) -> Option<ThreadPanic> {
        if self.inside_none() {
            pager::holds_nothing("waits for the upkeep in flight");
        }
        let (fs, unwound) = self.shared.upkeep.take_back();
        if unwound.is_some() {
            self.upkeep_unwound(fs);
            return unwound;
        }
        // SAFETY: as in `fs`: the cell is empty, so nothing borrows it.
        unsafe { *self.fs.0.get() = Some(fs) };
        None
    }

    /// The upkeep a pass that panicked left, `half` done, given up for
    /// one with no forms and no keys, as an open's is: a write the pass
    /// had taken off the log and not filed is in none of what it holds.
    /// The forms it published are marked as every reader's own to build
    /// (`forms_drop_all`), and its builder ahead, whose list of the writes
    /// since it began may lack the same ones, is ended. Whether the forms
    /// are given up on the scans' reading stays as it was, since the state
    /// and the writer's own flag say it too.
    #[cold]
    #[inline(never)]
    fn upkeep_unwound(&self, half: FormsState) {
        let fs = FormsState::new();
        fs.forms_off.set(half.forms_off.get());
        // SAFETY: as in `fs`: the cell is empty, so nothing borrows it.
        unsafe { *self.fs.0.get() = Some(fs) };
        if let Some(a) = half.ahead.borrow_mut().take() {
            // Its own panic, if it had one, gives way to the pass's.
            let _ = self.end_builder(a);
        }
        // Its grant of the records' place goes with it.
        if half.auto_credit.get() {
            self.shared
                .copies_stand
                .fetch_sub(1, AtomicOrdering::Release);
        }
        // And what it said of the writer's cache, which is bound no longer.
        if half.cache_bound.get() {
            self.shared
                .cache_bound_any
                .store(false, AtomicOrdering::Release);
        }
        // Its forms go uncounted one by one: the store's count of them whole.
        let gone = half.cache_bytes.get();
        self.shared
            .own()
            .writers
            .fetch_sub(gone, AtomicOrdering::Relaxed);
        self.shared
            .own()
            .writer_grown
            .store(0, AtomicOrdering::Release);
        drop(half);
        let _e = self.entered();
        self.forms_drop_all(false);
    }

    /// Whether this handle holds its upkeep: false only for the writer's
    /// while it is lent.
    pub(super) fn fs_home(&self) -> bool {
        // SAFETY: a read of the discriminant, on the one thread that
        // writes the cell.
        unsafe { (*self.fs.0.get()).is_some() }
    }

    /// The upkeep out of the cell, for the upkeep thread; see `Lend`.
    pub(super) fn lend_fs(&mut self) -> Option<FormsState> {
        self.fs.0.get_mut().take()
    }

    /// The writer's own: with `bound`, its reads of the live table bound to
    /// the table's last commit -- the log's length, the entry count and
    /// the watermark a handle's read takes (`MemTable::committed_at`) -- so
    /// that it reads none of a batch the store could not drop
    /// (`Db::drop_staged`); without, unbound again, all it has staged
    /// read. The words every read of the live table compares already.
    pub(super) fn bind_to_commit(&self, bound: bool) {
        debug_assert!(self.slot.is_none(), "the writer's own handle");
        let (log, len, wm) = if bound {
            self.mem().committed_at()
        } else {
            (usize::MAX, usize::MAX, SEE_ALL)
        };
        self.log_bound.set(log);
        self.len_bound.set(len);
        self.wm.set(wm);
    }

    /// The live memtable's write log as far as this handle's upkeep may
    /// read it: all of it for the writer, to the named commit on the
    /// upkeep thread, and of a shared table every write that returned
    /// before the call.
    #[inline(always)]
    pub(super) fn log_end(&self) -> usize {
        self.mem()
            .log_end(self.log_bound.get(), || self.live_left_out())
    }

    /// The live memtable's entries as far as this handle's upkeep may
    /// take them; as `log_end`. Of a shared table, every entry claimed
    /// before the call: a scan holds the writes that returned before it
    /// began.
    pub(super) fn mem_len(&self) -> usize {
        // Its bound and not the length, which a cut may have brought below
        // it since (`MemTable::truncate_entries`).
        match self.len_bound.get() {
            MemTable::ALL => self.mem().len_written(),
            n => n,
        }
    }

    /// The commit this handle's upkeep is at -- log length, entries and
    /// watermark, all of one commit -- which on the upkeep thread is the
    /// one the writer named and otherwise the last. The writer's commits go on while the thread works,
    /// and a builder the thread starts at a later commit than the tables
    /// are filed to builds forms with writes the tables file again.
    #[inline(always)]
    pub(super) fn commit_at(&self) -> (usize, usize, u64) {
        if self.slot.is_none() && self.log_bound.get() != usize::MAX {
            return (self.log_bound.get(), self.len_bound.get(), self.wm.get());
        }
        self.mem().committed_at()
    }
}

impl std::ops::Deref for Db {
    type Target = Reader;
    fn deref(&self) -> &Reader {
        &self.r
    }
}
