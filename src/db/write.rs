//! Writes: appends, puts and deletes, the batches they commit in, and the runs
//! of ordered ingest.

use super::flush::NotFresh;
use super::*;

/// The magic a range's note begins with (`Db::write_cov`), the CRC of the
/// key behind it and the key following.
const COV_MAGIC: &[u8; 8] = b"SUPDBCOV";

/// What a write's refusal has to do with what waits for the next commit
/// (`Db::pending_err`), set together and taken together with it.
#[derive(Default)]
pub(super) enum Refused {
    /// Nothing: what waits, where anything does, is a failure.
    #[default]
    Nothing,
    /// A write's refusal is what waits. `close` where the close of the run it
    /// was behind has been refused since the last commit, for it or for a write
    /// after it (`Db::refuse_for_close`).
    Waits { close: bool },
    /// A write was refused behind the failure that waits, for this: the answer
    /// of a conditional write, which answers its own (`Db::cond_answer`). A
    /// plain one's is told to nobody, its batch dropped with the failure.
    Behind(std::io::Error),
}

/// A run the writer is taking from the live place (`MemTable::leaving`),
/// until the table in its place is published. Between are the cut, which
/// stores the lengths, and the state's copy and swap, where memory refused
/// ends the process: nothing answers an error or waits for a reader. But a
/// panic there, an assertion's, would leave the word on a table that stays
/// live, and every read under `Isolation::Dirty` waiting for a publish that
/// never comes: unwinding takes the word back, and those reads read the run
/// as it was cut.
struct Leaving(Option<std::sync::Arc<MemTable>>);

impl Leaving {
    /// The run left, what it holds past its first `n` entries cut from it
    /// (`cut_leaving`).
    fn cut(run: std::sync::Arc<MemTable>, w: Writing<'_>, n: usize) -> Leaving {
        // Made first, for a panic in the cut.
        let left = Leaving(Some(run.clone()));
        cut_leaving(&run.leaving, || run.truncate_entries(w, n));
        left
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        if let Some(run) = &self.0 {
            run.leaving.store(false, AtomicOrdering::Release);
        }
    }
}

/// The files of the log and the runs an open holds from before it gives
/// their pages back, at most (`Db::drop_pages`): more than a state's tables
/// leave, a file of each to a table, and few beside the least limit of
/// descriptors a process is given (256, macOS's), which an open met before
/// it held any.
const HEARD_MAX: usize = 16;

/// The most a manifest's slot holds, in a store of one file, for what a segment
/// is given once it stands, its ordered index and its form file: the name and the
/// place of each there, sixty bytes at the most.
pub(super) const SLOT_ROW: u64 = 128;

/// The pieces an open renamed to their runs' temp names (`Db::take_back`),
/// each with that name: named as they were found where the open refuses the
/// store, which drops this.
pub(super) struct TakenBack(Vec<(PathBuf, PathBuf)>);

impl TakenBack {
    /// The open has taken the store, and the runs keep their temp names.
    pub(super) fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for TakenBack {
    fn drop(&mut self) {
        for (piece, tmp) in self.0.drain(..) {
            let _ = vault::rename(&tmp, &piece);
        }
    }
}

impl Db {
    /// Staged until the next `commit`, and read by this `Db` at once, so the
    /// writer reads its own writes. Under [`Atomicity::Write`] nothing is
    /// staged, and every handle reads it from when this returns.
    ///
    /// A key longer than [`MAX_KEY_LEN`] bytes or a value longer than
    /// [`MAX_VALUE_LEN`] is refused: nothing of it is written, and the next
    /// `commit` answers `ErrorKind::Refused` and commits nothing of the batch
    /// the write was part of (`commit`).
    pub fn append(&mut self, key: &[u8], value: &[u8]) {
        let _op = self.op();
        if let Err(e) = write_fits(key, value) {
            return self.refuse_write(e);
        }
        self.append_pinned(key, value);
    }

    /// `append` for every record of `items`, pinned once for all of them, which
    /// spares each record a pin and its fence. A batch with a key or a value
    /// past the limits `append` names is refused whole: none of it is written,
    /// and the next `commit` answers `ErrorKind::Refused` and commits nothing,
    /// as it does for one write refused.
    pub fn append_batch(&mut self, items: &[(&[u8], &[u8])]) {
        let _op = self.op();
        if !batch_fits(items) {
            return self.refuse_batch(items);
        }
        for &(key, value) in items {
            self.append_pinned(key, value);
        }
    }

    /// A write refused before anything of it was taken (`write_fits`):
    /// the commit that would have carried it answers the refusal and
    /// commits nothing, as it answers every error a write cannot return
    /// (`pending_err`), so a batch with a write the store did not take is
    /// never committed short of it.
    ///
    /// Where each write stands by itself (`Atomicity::Write`) the commit
    /// says so of the first write refused, ahead of a failure that dropped
    /// none, which waits for the commit after (`Db::owe`).
    #[cold]
    #[inline(never)]
    pub(super) fn refuse_write(&mut self, e: std::io::Error) {
        let first = !matches!(self.refused, Refused::Waits { .. });
        if first && self.goes_past() {
            if let Some(waits) = self.pending_err.take() {
                self.owe(waits);
            }
        }
        if self.pending_err.is_none() {
            self.pending_err = Some(e);
            self.refused = Refused::Waits { close: false };
        } else if first {
            self.refused = Refused::Behind(e);
        }
    }

    /// A write refused for `e`, which the close of its run met: the close is
    /// asked for no more until the next commit (`close_was_refused`).
    #[cold]
    #[inline(never)]
    fn refuse_for_close(&mut self, e: &std::io::Error) {
        self.refuse_write(Db::not_taken(e));
        if let Refused::Waits { close } = &mut self.refused {
            *close = true;
        }
    }

    /// Whether a run's close was tried since the last commit for a write of this
    /// batch, and refused: its room on the device, or the memory its staged
    /// writes move to.
    #[inline]
    fn close_was_refused(&self) -> bool {
        self.lost.is_none() && matches!(self.refused, Refused::Waits { close: true })
    }

    /// Whether a write that a refused run is to be closed for is refused with no
    /// try at the close, which asks the device for its room each time: where one
    /// was made since the last commit (`close_was_refused`), and where the commit
    /// drops the batch for what waits. Not behind another refusal in a store that
    /// takes each write by itself (`Atomicity::Write`), a write too long for
    /// instance: that is answered once, and of the writes behind it alone by an
    /// answer of their own. Nor under a kept failure (`Db::lost`), which waits for
    /// every call: the close asks for nothing there (`run_close_asks`), and is
    /// made, but of a run whose writer could not be made again (`close_cut_run`).
    #[cold]
    #[inline(never)]
    fn close_refused(&self) -> bool {
        self.close_was_refused()
            || (self.lost.is_none() && self.pending_err.is_some() && !self.goes_past())
    }

    /// `e`, the device's refusal of what had to be on it ahead of a write, as
    /// that write's own (`refuse_write`). Where each write stands by itself
    /// (`Atomicity::Write`) a commit refused for want of the same room drops
    /// no write, so this one says that it is of a write not taken.
    #[cold]
    #[inline(never)]
    fn not_taken(e: &std::io::Error) -> std::io::Error {
        vault::reworded(e, format!("a write was not taken: {e}"))
    }

    /// A write refused for `e`, the failure of the seal, or of the table, that
    /// was to make its room. Where each write stands by itself a seal answers
    /// its own failures alone (`goes_past`), and this one is the write's
    /// (`refuse_write`). Elsewhere it may be one that waited, which the commit
    /// answers and drops the batch with.
    #[cold]
    #[inline(never)]
    fn refuse_for_room(&mut self, e: std::io::Error) {
        if self.goes_past() {
            return self.refuse_write(Db::not_taken(&e));
        }
        self.pending_err.get_or_insert(e);
    }

    /// A batch `batch_fits` refused, answered as `refuse_write` answers a
    /// write, naming its first record past a limit.
    #[cold]
    #[inline(never)]
    pub(super) fn refuse_batch(&mut self, items: &[(&[u8], &[u8])]) {
        if let Err(e) = items.iter().try_for_each(|&(k, v)| write_fits(k, v)) {
            self.refuse_write(e);
        }
    }

    /// An append that would begin a run of ordered ingest: the run opened
    /// at `key`, its first, where one may open there (`run_opens_at`), and
    /// the append made into it; where none may, the append made the hashed
    /// way, the table not ordered. Out of line and cold, as the open is:
    /// asked only where no run is open. The whole append and not an answer
    /// handed back, so that the append beside it keeps nothing for a
    /// return from here: an answer to branch on is a register kept in its
    /// frame, an instruction of every append of the hashed way
    /// (`scripts/cost.sh`, the `work` probe).
    #[cold]
    #[inline(never)]
    pub(super) fn append_opening(&mut self, key: &[u8], value: &[u8]) {
        if !self.run_opens_at(key) {
            return self.append_hashed(key, value);
        }
        self.open_direct_table();
        debug_assert!(self.mem().ordered, "the run's table is open");
        // Over the open run now, the key above the greatest as it was.
        self.append_pinned(key, value)
    }

    /// The live table that holds nothing replaced by an ordered one at a
    /// direct run's first key (`append_pinned`): an empty one with its
    /// forms carried here. Out of line and cold: the append runs
    /// for every key, and this once a run.
    #[cold]
    #[inline(never)]
    pub(super) fn open_direct_table(&mut self) {
        self.max_key_below.clone_from(&self.max_key);
        let old = self.mem().clone();
        // One dropped batches left entries in is a table that was replaced
        // and has landed, as nothing: the look at the log reads the rest of
        // it from `State::replaced` and carries the tables across
        // (`Reader::rebase_tables`).
        let bare = old.bare();
        let mut table = MemTable::new_ordered(
            self.opts.block_shape(&self.shared.table_pool),
            self.opts.segment.compact_records,
        );
        table.born = self.shared.readers.birth();
        table.above = fence_word(&self.max_key_below);
        table
            .recs_bound
            .store(recs_bound(&self.opts), AtomicOrdering::Relaxed);
        // Under a cipher the run's file is a memory file, and what makes a
        // commit of it durable is the log.
        let table = if self.vault.is_some() {
            table.logged()
        } else {
            table
        };
        self.set_mem_with(std::sync::Arc::new(table), !bare);
        if !bare {
            self.carry_switch(&old);
        }
        // What the dropped batches left goes with their table.
        self.mem_bytes = 0;
    }

    pub(super) fn append_pinned(&mut self, key: &[u8], value: &[u8]) {
        if !self.writes_go() {
            return;
        }
        if self.mem().shared.is_some() {
            return self.write_shared_own(key, SharedWrite::Append(value));
        }
        if self.mem().ordered || self.direct_can_open() {
            if self.max_key_stale {
                self.refresh_max_key();
            }
            if self.goes_direct(key, value) {
                // A run that is not open opens where it may, and a key it
                // may not open at goes the hashed way, the table not
                // ordered: asked and answered behind a call this one does
                // not come back from (`append_opening`).
                if !self.mem().ordered {
                    return self.append_opening(key, value);
                }
                // The run's file is the table's log: its room is made
                // before anything of the record is laid (`append_ordered`),
                // and a block refused refuses the batch.
                let mem = self.r.mem();
                if let Err(e) = mem.append_ordered(self.wkey.writing(), key, value) {
                    return self.refuse_write(e);
                }
                self.max_key.clear();
                self.max_key.extend_from_slice(key);
                self.mem_bytes += key.len() + value.len();
                return;
            }
            if self.mem().ordered && !self.leave_direct() {
                return;
            }
        }
        self.append_hashed(key, value);
    }

    /// An append into the hashed table and the log: `append_pinned`'s own
    /// end, and what an append that opens no run comes to
    /// (`append_opening`).
    #[inline(always)]
    pub(super) fn append_hashed(&mut self, key: &[u8], value: &[u8]) {
        let hash = self.mem().prefetch(key);
        // Room before the log's append: a block refused refuses the batch
        // with nothing of this write taken (`MemTable::room`).
        if let Err(e) = self.r.mem().room(
            self.wkey.writing(),
            key.len(),
            MemTable::append_bytes(value),
            &self.r.shared.readers,
        ) {
            return self.refuse_write(e);
        }
        if key > self.max_key.as_slice() {
            self.max_key.clear();
            self.max_key.extend_from_slice(key);
        }
        self.wal.append(key, value);
        self.r.mem().append(
            self.wkey.writing(),
            hash,
            key,
            value,
            &self.r.shared.readers,
        );
        self.mem_bytes += key.len() + value.len();
    }

    /// The empty live table replaced by an ordered one at a direct run's
    /// start: the writer's own act, carried at once as a freeze is -- the
    /// published forms by the publish (`set_mem_with`), the writer's own
    /// tables here. Both are current to an empty table's end, so to the
    /// new table's start, and only the state they are of moves.
    /// Left to the next look at the log, the rebase found a live table it
    /// did not know and dropped every form: a seal that emptied the
    /// table, then a run of keys above the store's greatest, cost the
    /// scans after the piece landed a build of every block.
    pub(super) fn carry_switch(&self, old: &std::sync::Arc<MemTable>) {
        debug_assert!(old.is_empty(), "a direct run opens over an empty table");
        if !(self.opts.commit_forms() && self.opts.scan_block_cache) {
            return;
        }
        let st = self.state();
        let noted = self
            .fs()
            .over
            .borrow()
            .as_ref()
            .is_some_and(|o| std::ptr::eq(o.mem.as_ptr(), std::sync::Arc::as_ptr(old)));
        if !noted {
            return;
        }
        // Carried as it stands only when the switch is the one publish
        // since the state the tables are current to, as the freeze
        // carries only over the state it settled: a publish counts one
        // generation. The segment work may have published between -- a
        // seal's landing that retired the frozen table the snapshot names
        // and made a piece the tables have no bounds for -- and carried
        // across that as well, every scan through the writer walked the
        // last block without the piece and lost each of its keys above the
        // last partition. The new table stands for the old in the note,
        // since both are empty and nothing the tables hold names either,
        // and the next look at the log carries the tables across the rest
        // (`rebase_tables`) from the new table's first log entry.
        if st.gen != self.fs().log_gen.get().wrapping_add(1) {
            if let Some(o) = self.fs().over.borrow_mut().as_mut() {
                o.mem = std::sync::Arc::downgrade(&st.mem);
                o.lives = st.lives;
            }
            self.fs().log_seen.set(0);
            return;
        }
        if let Some((g, _)) = self.fs().scan_keys.borrow_mut().as_mut() {
            *g = st.gen;
        }
        self.fs().log_gen.set(st.gen);
        self.fs().log_seen.set(0);
        self.note_over(st);
        #[cfg(debug_assertions)]
        {
            self.check_carried(st);
            // The check walks bounds, whose rests may give up the forms of a
            // store under a cipher (`writer_rest`).
            self.abandon_forms();
        }
    }

    /// The names of a store held to the numbers one counts to
    /// (`NUMBER_END`), those the slot taken gives (`names`) and those of the
    /// log files and runs in the directory (`listed`): the next of each
    /// takes the number after the greatest there is.
    pub(super) fn number_refusal(names: &[String], listed: &[String]) -> Result<()> {
        let past = |n: &&String| {
            let id = Db::name_id(n)
                .or_else(|| Db::run_id(n))
                .or_else(|| Db::log_id(n));
            let ends = [id, Db::name_end_seq(n), Db::cov_range(n).map(|r| r.1)];
            ends.into_iter().flatten().any(|i| i >= NUMBER_END)
        };
        let logs = listed
            .iter()
            .filter(|n| ["wal-", "direct-", "cov-"].iter().any(|p| n.starts_with(p)));
        match names.iter().chain(logs).find(past) {
            Some(n) => Err(err(&format!(
                "refused: {n} has a number no store counts to; nothing was removed"
            ))),
            None => Ok(()),
        }
    }

    /// The end each segment the slot taken names (`names`) gives in its name
    /// held to what the slot covers, `sealed`: every slot covers to the end
    /// of every segment it names (`manifest_image`), so the log an open
    /// replays from there holds nothing a segment does. One that covers less
    /// would have its log read again over its segments, and one that ends
    /// past it ranks above segments sealed after it.
    pub(super) fn ends_refusal(
        dir: &Path,
        slot: &str,
        sealed: u64,
        names: &[String],
    ) -> Result<()> {
        let past = |n: &&String| Db::name_end_seq(n).is_some_and(|end| end > sealed);
        match names.iter().find(past) {
            Some(n) => Err(err(&format!(
                "refused: the manifest slot {slot} covers the store up to sequence {sealed} and \
                 names {}, which ends past it; nothing was removed",
                vault::shown(dir, n)
            ))),
            None => Ok(()),
        }
    }

    /// The partitions the slot taken names held to tiling the key space, as
    /// every publish leaves them (`Maint::partitions_tile`): a read goes by
    /// their fences to the one that holds its key, so a set that leaves a
    /// key to none or to two answers wrong and raises nothing. Asked of the
    /// names, whose fences are the segments' (`Seg::open`), in hex, which
    /// orders as the bytes it stands for. In the clear a fence changed in the
    /// slot alone is a name the directory lacks, which `open_refusals` finds;
    /// under a cipher a slot is sealed under the store's key.
    #[inline(never)]
    pub(super) fn fences_refusal(slot: &str, names: &[String]) -> Result<()> {
        let mut parts: Vec<(&str, Option<&str>)> = names
            .iter()
            .filter_map(|n| fenced_fields(n))
            .filter(|f| f.0 == NAME_PAR)
            .map(|(_, _, _, lo, hi)| (lo, hi))
            .collect();
        if parts.is_empty() {
            return Ok(());
        }
        // As the slot has them, but for a slot made by hand.
        parts.sort_unstable();
        // Where the next begins: nowhere past the last.
        let mut next = Some("");
        let tiles = parts.iter().all(|&(lo, hi)| {
            std::mem::replace(&mut next, hi) == Some(lo) && hi.is_none_or(|h| h > lo)
        });
        if tiles && next.is_none() {
            return Ok(());
        }
        Err(err(&format!(
            "refused: the manifest slot {slot} names partitions that leave a key to none or to \
             two; nothing was removed"
        )))
    }

    /// The slot taken held to the log file it needs (`Manifest::needs_log`):
    /// a log file retires only behind a slot known durable that covers it,
    /// and that slot needs a later one, so where the file is gone a newer
    /// slot retired it and the open is falling back past that slot's
    /// writes, which no log holds now. Refused with every file as found.
    ///
    /// Zero, where it says that none had retired (`told`), needs the
    /// store's first log file once there is a second: the first is named
    /// durably before a second is made, by the creation or by the
    /// rotation (`Db::rotate_wal_as`), so a later one listed (`listed`)
    /// with the first gone says a newer slot retired the first. And where
    /// the slot needs no file by its id but says a log stands (`has_log`,
    /// `MANIFEST_HAS_LOG`), a directory with no log file at all.
    ///
    /// Under a cipher, where the slot says a `place`, the same of the file
    /// that is in and every file after it: with none of them there the log
    /// from the place on is gone. And where that file is the last, with
    /// its header lost, and the slot says a sync had covered it, no power
    /// cut took the header, and with it went the key of whatever the file
    /// holds past the place, which nothing else can say.
    pub(super) fn log_refusal(
        dir: &Path,
        slot: &str,
        (told, has_log): (bool, bool),
        needs_log: u64,
        place: Option<vault::Place>,
        listed: &[String],
    ) -> Result<()> {
        let last = Db::log_ids(listed).last().copied();
        let needs_log = match place {
            Some(p) if last < Some(p.id) => p.id,
            _ => needs_log,
        };
        if let Some(p) = place.filter(|p| p.synced && last == Some(p.id)) {
            if Wal::head_lost_at(&Db::wal_path(dir, p.id))? {
                return Err(Wal::header_gone(slot, p.id));
            }
        }
        let first_gone = told && last > Some(0);
        if needs_log == 0 && place.is_none() && !first_gone {
            if has_log && last.is_none() {
                return Err(err(&format!(
                    "refused: the manifest slot {slot} says the store keeps a log, and the \
                     directory holds no log file: the commits it held past what the slot \
                     covers are lost with it, and the file is to be restored from a copy; \
                     nothing was removed"
                )));
            }
            return Ok(());
        }
        let name = format!("wal-{needs_log:08}");
        if vault::exists(dir.join(&name)) {
            return Ok(());
        }
        Err(err(&format!(
            "refused: the manifest slot {slot} needs the log file {name}, which is missing \
             from the directory: a newer slot that retired it was passed over, and the \
             writes it covered are in no log; nothing was removed"
        )))
    }

    /// The refusal of a store with no slot to read, made before anything
    /// is synced, removed or written. Every store a creation made has a
    /// slot from its birth, since a creation writes one before it returns
    /// and before any segment is renamed into place: a `par-` or `pcs-`
    /// file -- names only a store with a manifest writes -- a data file
    /// that holds segments, or under a cipher a segment's envelope, which
    /// only a slot names, or a log file laid in pages (`Wal::of_slots`), is
    /// a store whose manifest is gone; anything else is a store from before
    /// manifests, of format version 1, which this release does not read
    /// (`STORE_FORMAT_OLDEST`), refused by `named`, the directory the caller
    /// named.
    pub(super) fn no_slot_refusal(
        dir: &Path,
        named: &Path,
        sealed: bool,
    ) -> Result<std::io::Error> {
        let on_disk = vault::names(dir)?;
        let listed = {
            let mut l = on_disk.clone();
            l.sort_unstable();
            l
        };
        if let Some(n) = on_disk
            .iter()
            .find(|n| n.starts_with("par-") || n.starts_with("pcs-"))
        {
            return Ok(err(&format!(
                "refused: no manifest slot can be read, beside {}, which only a \
                     store with a manifest writes; nothing was removed",
                vault::shown(dir, n)
            )));
        }
        // A data file with anything in it is a store's whose manifest
        // listed where; one of its head alone is a creation's that
        // never wrote a manifest. Asked only where the listing has one.
        if listed
            .binary_search_by(|n| n.as_str().cmp(onefile::NAME))
            .is_ok()
            && vault::len(dir.join(onefile::NAME)).is_ok_and(|n| n > onefile::HEAD)
        {
            return Ok(err(&format!(
                "refused: no manifest slot can be read, beside {}, a data file that \
                     holds a store's segments where only a slot lists them; nothing was \
                     removed",
                onefile::NAME
            )));
        }
        if sealed && vault::holds_envelopes(dir)? {
            return Ok(err(
                "refused: no manifest slot can be read, beside the envelopes of \
                     segments only a slot names; nothing was removed",
            ));
        }
        for n in listed.iter().filter(|n| Db::log_id(n).is_some()) {
            if Wal::of_slots(&dir.join(n))? {
                return Ok(err(&format!(
                    "refused: no manifest slot can be read, beside the log file {n}, of a \
                     store that had one from its creation; nothing was removed"
                )));
            }
        }
        Ok(check_store_format(named, 1).expect_err("version 1 is refused"))
    }

    /// The open's refusals of the slot it takes, made before it removes
    /// or writes anything, so that a store it cannot read as the slot says
    /// is left as it was found. Every segment the slot names is in the
    /// directory, since a slot names only what is durable and a landing
    /// removes nothing until the slot that stops naming it is: in the clear
    /// by the open's listing (`listed`, sorted), under a cipher by each
    /// envelope looked for, since the listing there is of the names a slot
    /// gave the store.
    pub(super) fn open_refusals(
        dir: &Path,
        slot: &str,
        live: &[String],
        listed: &[String],
        cipher: bool,
        one: Option<&onefile::One>,
        fell_back: bool,
    ) -> Result<()> {
        // In the clear the open's listing says which names the directory
        // holds. Under a cipher the listing is of the store's own names,
        // the ones a slot read gave it, and each envelope is looked for.
        // In one file a name the slot lists a place for is there by the
        // table made of the slot, and what is asked is whether the place
        // still holds it: the checksum of its first page, which a file
        // written there since does not have. A slot an open falls back to
        // past a damaged one may list room given away since, where a
        // store of files finds a name gone. Files of two jobs differ in
        // their first pages by the seed each job draws (`Db::segment_opts`),
        // and two files of one job, which may have one first page, by their
        // fences, so there the keys are asked too; and since a file written
        // there since may have taken a part of the place alone, behind the
        // first page, the whole of it is read: under a cipher through the
        // tag of every chunk, which no other file's bytes have, and beside
        // the cache, since this open's hold on it rests nowhere.
        for n in live {
            let shown = vault::shown(dir, n);
            let refused = |why: &str| {
                Err(err(&format!(
                    "refused: the manifest slot {slot} names {shown}, {why}; nothing was removed"
                )))
            };
            let part_gone = |e: std::io::Error| {
                refused(&format!(
                    "past a damaged slot, and {} does not hold it whole ({e})",
                    onefile::NAME
                ))
            };
            let here = one.and_then(|o| o.on_device(n));
            if cipher {
                if !vault::on_device(dir.join(n)) {
                    return refused("which is missing from the directory");
                }
                if fell_back {
                    if let Err(e) = vault::place_reads_whole(dir.join(n)) {
                        return part_gone(e);
                    }
                }
            } else if let Some(there) = here {
                let there = there.map_err(|e| {
                    let words = format!(
                        "the first page of {shown} could not be read from {}: {e}",
                        onefile::NAME
                    );
                    vault::reworded(&e, words)
                })?;
                if !there || fell_back && !Db::holds_its_range(dir, n)? {
                    return refused(&format!("which {} does not hold there", onefile::NAME));
                }
                if fell_back {
                    if let Some(Err(e)) = Db::reads_whole(dir, n)? {
                        return part_gone(e);
                    }
                }
            } else if listed.binary_search(n).is_err() {
                return refused("which is missing from the directory");
            }
        }
        Ok(())
    }

    /// Whether the segment named `name` holds keys of the range its name
    /// gives, as one of another range does not: its first key where the name
    /// takes it, and its last at or above the low fence, which the first of
    /// a piece may lie below (`Seg::below_fence`). A run's piece, all of
    /// whose keys may, is never in the data file. Each key is read through
    /// its pieces' checksums and no other piece is read. A segment that does
    /// not open, or a key whose piece fails, is damage, which the store's own
    /// open or its reads answer as such; one with no key has none out of its
    /// range. A file that cannot be mapped is the error.
    fn holds_its_range(dir: &Path, name: &str) -> Result<bool> {
        Db::holds_keys_of(dir, name, |name, first, last| {
            Db::name_takes(name, first) && Db::name_reached(name, last)
        })
    }

    /// Whether the first and last keys of the segment named `name` are ones
    /// `fits` takes, each read through its pieces' checksums. True where the
    /// file is no segment, its keys do not read or it has none; a file that
    /// cannot be mapped is the error.
    pub(super) fn holds_keys_of(
        dir: &Path,
        name: &str,
        fits: impl Fn(&str, &[u8], &[u8]) -> bool,
    ) -> Result<bool> {
        let unchecked = crate::blob::BlobOptions {
            verify_index: false,
            ..Default::default()
        };
        let Ok(mut b) = Blob::open_with(vault::map(dir.join(name))?, unchecked) else {
            return Ok(true);
        };
        if b.check_as_read(Default::default(), None).is_err() {
            return Ok(true);
        }
        let last = b.keys().checked_sub(1).and_then(|r| b.key_at(r));
        let (Some(first), Some(last)) = (b.key_at(0), last) else {
            return Ok(true);
        };
        Ok(fits(name, first, last))
    }

    /// The open's refusal of a segment the slot it takes does not name,
    /// before it sweeps it. A crash leaves such a segment from a job whose
    /// publish never became durable -- a seal's, a run's, a merge's -- so
    /// nothing was retired behind it and the slot, the log and the runs'
    /// temp names hold every write the store acknowledged; damage that
    /// makes the open pass over a newer slot whose publish was durable
    /// leaves one whose log files and temp names may be gone. A segment
    /// newer than every segment the slot names and whose writes are all
    /// within what it covers -- a merge's output -- or that is a run's
    /// segment, wherever its sequence falls, or a merge's output past what
    /// the slot covers, which says so in its first page
    /// (`MERGE_NOTE_MAGIC`) and which no crash leaves there, wherever its
    /// id falls, is held by its last key, and by that alone,
    /// to what holds its records: a segment the slot names, as a merge's
    /// inputs hold its outputs, or a run's segment beside its temp name, a
    /// run's own among them; a run's whose temp name was retired holds it
    /// alone. A run's keys sit above every key before it, so its last key
    /// is where a run's records show, in a run's segment or in a merge's
    /// output that folded one in. The key is looked up only in the
    /// segments whose names' fences take it in, as a read routes it
    /// (`Seg::may_hold`), each mapped once for every key asked of it. The
    /// log holds none of them: a run's commits never go to it in the
    /// clear, and a merge's keys are its inputs'. Made before the log is
    /// replayed, from the open's one listing (`listed`, sorted). Any other
    /// with writes past what the slot covers is a seal's, and is swept as
    /// the crash window's: under a buffered
    /// policy a torn publish of its landing leaves it synced beside a log
    /// a power cut cut short, the same files as damage past a log that
    /// retired. One older than a segment the slot names is a job's input
    /// or a promotion's old name, and one that does not open is a file
    /// nothing reads. Not under a cipher, where an envelope no slot names
    /// has its key in no slot that can be read.
    ///
    /// Answers the pieces that are all a power cut left of the names of their
    /// runs, for the open to take the runs by (`take_back`): with no slot
    /// passed over (`fell_back`), nothing retired the temp name.
    pub(super) fn unnamed_refusals(
        dir: &Path,
        slot: &str,
        fell_back: bool,
        sealed: u64,
        live: &[String],
        on_disk: &[String],
        listed: &[String],
    ) -> Result<Vec<String>> {
        let mut lost = Vec::new();
        let named = Among::of(live);
        let unnamed: Vec<&String> = on_disk.iter().filter(|n| !named.has(n)).collect();
        if unnamed.is_empty() {
            return Ok(lost);
        }
        let next_id = live
            .iter()
            .filter_map(|n| Db::name_id(n))
            .map(|i| i + 1)
            .max()
            .unwrap_or(0);
        let mut runs: std::collections::HashSet<u64> =
            listed.iter().filter_map(|n| Db::run_id(n)).collect();
        let covs: Vec<(u64, u64)> = listed.iter().filter_map(|n| Db::cov_range(n)).collect();
        // One whose bytes are no segment's holds nothing a read could take. A
        // file that cannot be mapped now is not known to be one: the error is
        // the open's answer, since what is passed over here is swept.
        let whole = |n: &str| -> Result<Option<Blob<MmapBytes>>> {
            Ok(Blob::open(vault::map(dir.join(n))?).ok())
        };
        let refused = |what: String| {
            err(&format!(
                "refused: the manifest slot {slot} is not the store: {what}; nothing was \
                 removed"
            ))
        };
        // What may hold a key besides the log: a segment the slot names,
        // or a run's beside its temp name.
        let candidates: Vec<&str> = live
            .iter()
            .map(|n| n.as_str())
            .chain(
                unnamed
                    .iter()
                    .filter(|n| Db::name_id(n).is_some_and(|i| runs.contains(&i)))
                    .map(|n| n.as_str()),
            )
            .collect();
        // Each opened at the first key asked of it, and kept for the next.
        let mut opened: std::collections::HashMap<&str, Option<Blob<MmapBytes>>> =
            std::collections::HashMap::new();
        for u in &unnamed {
            let (Some(id), Some(end)) = (Db::name_id(u), Db::name_end_seq(u)) else {
                continue;
            };
            // What a segment that may hold writes past what the slot covers
            // says it is, in its first page: a run's piece, a merge's
            // output, or neither -- a seal's. Read only there, where the
            // questions are asked; one too short for a note says nothing, and
            // one whose read fails is the open's answer, as in `whole`.
            let head = if end >= sealed {
                SegmentWriter::head_of(&dir.join(u))?
            } else {
                Vec::new()
            };
            let run_start = run_note_start(&head).map(|(start, _)| start);
            let run = run_start.is_some();
            let merge = merge_note_end(&head).is_some();
            // A run's piece past what the slot covers holds records no log
            // does, and its temp name is what holds them until a manifest
            // names the piece: the close links the piece and keeps the temp
            // name until then. With the temp name there it is the crash
            // window's, taken again from there; without it a newer slot
            // named the piece and retired the name, and the slot taken is
            // not the store. Asked whatever the id: a run's id is drawn
            // where it opens, or earlier for the spare it opens on
            // (`Options::run_spare`), so a merge or a seal the slot names
            // can stand above it.
            //
            // Nor is it refused where its run's range is noted (`write_cov`):
            // an open took the run into a piece of its own by then, and this
            // is a name from before it that the system would not remove.
            //
            // Nor where the open passed over no slot: the piece was named by
            // none then, and its temp name retired by nobody. A run closes
            // with that name behind no barrier where no sync by policy was
            // due, and a filesystem may keep the later of two names it was
            // told to sync neither of: the piece is the run.
            if end > sealed && run {
                let noted = |s: u64| covs.iter().any(|&(a, b)| a <= s && s < b);
                if runs.contains(&id) || run_start.is_some_and(noted) {
                    continue;
                }
                if !fell_back {
                    runs.insert(id);
                    lost.push(u.to_string());
                    continue;
                }
                return Err(refused(format!(
                    "{u} holds keys nothing the slot names holds: a run's piece past what \
                     the slot covers, whose records no log holds and whose temp name has \
                     retired"
                )));
            }
            // A merge's output past what the slot covers is held by its
            // last key whatever the id: no crash leaves one there, since a
            // merge starts only over inputs a slot on the device names
            // durable (`Maint::inputs_named_durable`), so the slot taken
            // fell back past the one that named it, and with that slot's
            // landing the output's inputs, the run's temp names among
            // them, may have retired. Its id may stand below the slot's
            // highest, as a run's may. And so is the piece an open made of
            // a run it took (`finish_run`): named by what the slot covered
            // and not by where the run ends, it starts there or past there,
            // and its temp name goes once the slot that names it is on the
            // device.
            let recovered = end == sealed && run_start.is_some_and(|s| s >= sealed);
            let past = end > sealed && merge || recovered;
            if id < next_id && !past {
                continue;
            }
            // Past what the slot covers otherwise: a seal's, swept as the
            // crash window's. A run's says so in its first page
            // (`run_note_start`) and is answered above.
            if end > sealed && !past {
                continue;
            }
            let Some(b) = whole(u)? else {
                continue;
            };
            if b.keys() == 0 {
                continue;
            }
            if let Some(k) = b.key_at(b.keys() - 1) {
                // Only a segment whose fences take the key in can hold it:
                // a read routes by the same fences (`Seg::may_hold`).
                let mut held = false;
                for &n in &candidates {
                    if !Db::name_takes(n, k) {
                        continue;
                    }
                    if !opened.contains_key(n) {
                        vault::note("open_holder", dir.join(n));
                        opened.insert(n, whole(n)?);
                    }
                    if opened[n].as_ref().is_some_and(|h| h.lookup(k).is_some()) {
                        held = true;
                        break;
                    }
                }
                if !held {
                    return Err(refused(format!(
                        "{u} holds keys nothing the slot names holds, and neither does \
                         a run's temp name"
                    )));
                }
            }
        }
        Ok(lost)
    }

    /// Each of `pieces`, which are all that is left of the names of their
    /// runs (`unnamed_refusals`), renamed to its run's temp name, in the
    /// directory and in the open's listings of it: from here the store is what
    /// a crash that kept that name leaves, and the walk of the history says
    /// what of the run stands.
    pub(super) fn take_back(
        dir: &Path,
        pieces: Vec<String>,
        on_disk: &mut Vec<String>,
        listed: &mut Vec<String>,
    ) -> Result<TakenBack> {
        let mut back = TakenBack(Vec::new());
        for piece in pieces {
            let id = Db::name_id(&piece).expect("a piece's name has its run's id");
            let (from, tmp) = (dir.join(&piece), Db::direct_tmp(dir, id));
            vault::rename(&from, &tmp)?;
            back.0.push((from, tmp));
            on_disk.retain(|n| *n != piece);
            listed.retain(|n| *n != piece);
            listed.push(format!("direct-{id:08}.tmp"));
        }
        listed.sort_unstable();
        Ok(back)
    }

    /// The files of `dir` whose bytes an open trusts because it reads them,
    /// and syncs or builds on, read from the device from here
    /// (`vault::drop_pages`): the log's files, the runs of ordered ingest and
    /// the ranges an open noted. A sync or a writeback of any may have failed in a life
    /// before this one. Those whose pages the kernel keeps are added to `kept`,
    /// for the open to copy once it has decided (`Db::copy_held`): a guard
    /// whose file is not there by the name it gives back.
    ///
    /// A segment a slot names is none of them: it was named once its fsync
    /// had returned. Nor is an ordered index or a form file, synced before it
    /// has its name, or any file of a store in one data file, which a slot
    /// lists once a sync has covered it.
    ///
    /// The slots go apart from the rest (`Db::drop_slots`).
    ///
    /// Of a run only what no returned sync covered goes, as its last marker
    /// says (`RunWalk::doubted`), with the first bytes, which are written
    /// again in place: a synced run's pages stand in the cache. A log's file
    /// goes whole, since what a sync covered of it is out of the cache
    /// already where a seal has read it, and its last commits are few.
    ///
    /// Each file of the log and each run is opened before its pages go and
    /// handed back in `heard`, for every sync this life makes of it: a
    /// writeback error is told once to each description open when the
    /// kernel recorded it, and one opened after another party was told
    /// answers `Ok` over what the open read and that failure lost. Past
    /// `HEARD_MAX` of them, which lives killed one after another each before
    /// a seal landed can leave, a file is synced behind its drop instead and
    /// let go: the open then reads of it what the device holds.
    ///
    /// `log` is shown each log file by its id before its pages go.
    pub(super) fn drop_pages(
        dir: &Path,
        kept: &mut Vec<String>,
        heard: &mut Vec<Heard>,
        mut log: impl FnMut(u64, &vault::File),
    ) -> Result<()> {
        let names = vault::names(dir)?;
        for on_disk in &names {
            let name = on_disk.trim_end_matches(vault::GUARD_SUFFIX);
            if name != on_disk && names.iter().any(|m| m == name) {
                continue;
            }
            let run = Db::run_id(name).is_some();
            let mut file = None;
            let (head, from) = if run || Db::log_id(name).is_some() {
                let p = dir.join(on_disk);
                let f = vault::open_rw(&p).map_err(|e| not_taken(on_disk, &e))?;
                let from = match run && name == on_disk {
                    true => RunWalk::doubted(&p)?,
                    false => 0,
                };
                if let Some(id) = Db::log_id(name) {
                    log(id, &f);
                }
                file = Some(f);
                (RunWalk::BASE as u64, from)
            } else if Db::cov_range(name).is_some() {
                (0, 0)
            } else {
                continue;
            };
            if vault::drop_pages_but(dir.join(on_disk), head, from)
                .map_err(|e| not_taken(on_disk, &e))?
            {
                kept.push(name.to_string());
            }
            match file {
                Some(f) if heard.len() >= HEARD_MAX => {
                    f.sync_data().map_err(|e| not_taken(on_disk, &e))?;
                }
                Some(f) => heard.push((name.to_string(), f.into())),
                None => {}
            }
        }
        Ok(())
    }

    /// `drop_pages` of the manifest's slots.
    pub(super) fn drop_slots(dir: &Path) -> Result<Vec<String>> {
        let mut kept = Vec::new();
        for on_disk in vault::names(dir)? {
            let name = on_disk.trim_end_matches(vault::GUARD_SUFFIX);
            if MANIFEST_SLOTS.contains(&name)
                && (name == on_disk || !vault::exists(dir.join(name)))
                && vault::drop_pages(dir.join(&on_disk)).map_err(|e| not_taken(&on_disk, &e))?
            {
                kept.push(name.to_string());
            }
        }
        Ok(kept)
    }

    /// The files `names`, whose pages the kernel keeps, made anew from what
    /// the open read of them (`vault::copy_held`), the manifest's slots before
    /// the files they are held to, each durable.
    ///
    /// Whether a copy was made, which may read otherwise than the open read:
    /// off Linux each is written again where it lies, and none is. `heard`'s
    /// description of a file copied is taken anew, of the copy.
    #[cold]
    #[inline(never)]
    pub(super) fn copy_held(dir: &Path, names: &[String], heard: &mut [Heard]) -> Result<bool> {
        let mut copied = false;
        let (slots, others): (Vec<&String>, Vec<&String>) = names
            .iter()
            .partition(|n| MANIFEST_SLOTS.contains(&n.as_str()));
        for name in slots.into_iter().chain(others) {
            let p = dir.join(name);
            let taken = vault::copy_held(&p).and_then(|copy| {
                copied |= copy;
                match heard.iter_mut().find(|(n, _)| copy && n == name) {
                    Some((_, f)) => vault::open_rw(&p).map(|new| *f = new.into()),
                    None => Ok(()),
                }
            });
            taken.map_err(|e| not_taken(name, &e))?;
        }
        Ok(copied)
    }

    /// Whether the segment `name` reads whole, everything its own checksums
    /// cover: opened with its key section's checksum row read, every key
    /// walked, the first and last held to the range its name gives, and every
    /// value read through its block's checksum; if not, what was wrong first.
    /// `None` for one whose blocks carry none, of which that cannot be said,
    /// where its keys read and its block table holds (`Blob::reads_whole`). A
    /// segment another release made is the error. Nothing is written: an open
    /// asks this before it has decided, so not through `Seg::open`, which makes
    /// a damaged ordered index again.
    pub(super) fn reads_whole(dir: &Path, name: &str) -> Result<Option<Result<()>>> {
        let opened = vault::map(dir.join(name))
            .and_then(|m| Blob::open_with(m, Default::default()).map_err(std::io::Error::from))
            .map_err(|e| Seg::refused(dir, name, e));
        let blob = match opened {
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return Err(e),
            Err(e) => return Ok(Some(Err(e))),
            Ok(blob) => blob,
        };
        let keys = key_row_crc(&blob).and_then(|_| blob.for_each_record_key(|_| {}));
        if keys.is_err() {
            return Ok(Some(keys.map(|_| ())));
        }
        // A place a power cut left with what it held before may be another
        // segment, whole.
        if !Db::holds_keys_of(dir, name, Db::name_fits)? {
            return Ok(Some(Err(Seg::refused(
                dir,
                name,
                err(segment_open::OUT_OF_RANGE),
            ))));
        }
        if !blob.block_checksums() {
            return Ok(blob.reads_whole(&|| ()).err().map(Err));
        }
        // The limit is a bound the walk never reaches, well under the
        // sum a rank is added to. By the piece under a cipher, whose
        // segments the whole walk refuses.
        let walk = blob.scan_either(0, u32::MAX as usize, &mut |_, _| {});
        Ok(Some(walk.map(|_| ())))
    }

    /// The name of the file that says a piece holds the sequence numbers
    /// `[a, b)` of a run an open took (`Db::open`), and the range out of
    /// such a name.
    pub(super) fn cov_name(a: u64, b: u64) -> String {
        format!("cov-{a:016}-{b:016}")
    }

    pub(super) fn cov_range(name: &str) -> Option<(u64, u64)> {
        let (a, b) = name.strip_prefix("cov-")?.split_once('-')?;
        let (a, b) = (a.parse::<u64>().ok()?, b.parse::<u64>().ok()?);
        (a < b && name == Db::cov_name(a, b)).then_some((a, b))
    }

    /// The range `[a, b)` a run this open took holds noted (`cov_name`),
    /// with the run's first key in the file: the next open reads the run's
    /// place from it where the temp name is gone, for the replay's order of
    /// a delete before the run (`Db::open`, `stale_deletes`). The key stands
    /// behind a magic and a CRC (`Db::cov_first`). The file is made under
    /// its own name: the run's temp name stands until this returns, and an
    /// open that finds the file cut short takes the run from there.
    pub(super) fn write_cov(dir: &Path, a: u64, b: u64, first: &[u8]) -> Result<()> {
        if a < b {
            let mut f = vault::create(dir.join(Db::cov_name(a, b)))?;
            if !first.is_empty() {
                let mut note = COV_MAGIC.to_vec();
                note.extend_from_slice(&crc32(first).to_le_bytes());
                note.extend_from_slice(first);
                f.write_all(&note)?;
                f.sync_data()?;
            }
            vault::sync_dir(dir)?;
        }
        Ok(())
    }

    /// The run's first key out of a range's note, `None` where its CRC does
    /// not hold. Bytes with no magic are a key alone, as the release v0.1.0
    /// wrote it, or a magic damaged, which is no key of the store
    /// (`Db::ranges_held` asks).
    fn cov_first(note: &[u8]) -> Option<&[u8]> {
        let Some(rest) = note.strip_prefix(COV_MAGIC) else {
            return Some(note);
        };
        let (crc, first) = rest.split_first_chunk()?;
        (!first.is_empty() && crc32(first) == u32::from_le_bytes(*crc)).then_some(first)
    }

    /// The ranges of runs an earlier open took (`cov_name`) that a segment
    /// the slot taken names (`live`) holds, each with the run's first key:
    /// the one answer to whether a run's numbers are held, for every step of
    /// the open that asks. The file alone does not say it: the slot that
    /// named the piece may be the one passed over, and the slot taken is
    /// from before it. Such a run is taken again from its temp name, which a
    /// crash may have kept or brought back, and whose range is then none
    /// here; and the open is refused, before it changes anything, where that
    /// name is gone or holds less than the range says.
    ///
    /// A run's keys stood above every key of the store as it was written,
    /// so its first is in no segment but its piece and what a merge made of
    /// that. A file that holds no key was cut short before the temp name
    /// went, where there is one.
    pub(super) fn ranges_held(
        dir: &Path,
        listed: &[String],
        sealed: u64,
        live: &[String],
    ) -> Result<Vec<(u64, u64, Vec<u8>)>> {
        let mut held = Vec::new();
        for name in listed {
            let Some((a, b)) = Db::cov_range(name).filter(|&(_, b)| b > sealed) else {
                continue;
            };
            let mut note = Vec::new();
            vault::open(dir.join(name))?.read_to_end(&mut note)?;
            let first = Db::cov_first(&note);
            let mut tmp = None;
            for n in listed {
                let p = dir.join(n);
                if Db::run_id(n).is_some()
                    && vault::len(&p)? > 0
                    && SegmentWriter::run_start_of(&p)?.is_some_and(|(start, _)| start == a)
                {
                    tmp = Some(p);
                }
            }
            let mut there = first.is_some_and(<[u8]>::is_empty) && tmp.is_none();
            let key = first.filter(|k| !k.is_empty());
            for n in live {
                let Some(key) = key.filter(|k| !there && Db::name_takes(n, k)) else {
                    continue;
                };
                there = Db::segment_holds(dir, n, key)?;
            }
            if there {
                held.push((a, b, key.unwrap_or_default().to_vec()));
                continue;
            }
            let again = match &tmp {
                Some(p) => SegmentWriter::walk_run(p)?.len() as u64,
                None => 0,
            };
            if again < b - a {
                return Err(err(&format!(
                    "refused: {name} says a run of ordered ingest was taken into a segment, \
                     which {}, and the run's temp name holds {again} of its {} records; \
                     nothing was removed",
                    match first {
                        Some(_) =>
                            "the manifest slot taken does not name: a newer slot was \
                             passed over, or the file is damaged",
                        None => "it does not say, being damaged",
                    },
                    b - a
                )));
            }
        }
        Ok(held)
    }

    /// Whether segment `name` holds `key`, by the pieces of its key section
    /// that the lookup reads, each checked: the store's own open of the
    /// segment checks the rest, or does not, as `Options::key_check` has it.
    fn segment_holds(dir: &Path, name: &str, key: &[u8]) -> Result<bool> {
        let refused = |e: crate::Error| Seg::refused(dir, name, e.into());
        let unchecked = crate::BlobOptions {
            verify_index: false,
            ..Default::default()
        };
        let mut blob = Blob::open_with(vault::map(dir.join(name))?, unchecked).map_err(refused)?;
        let checks = blob
            .check_as_read(crate::BlobOptions::default(), None)
            .map_err(refused)?;
        let found = blob.lookup(key).is_some();
        match checks.and_then(|c| c.failed()) {
            Some(p) => Err(Seg::refused(
                dir,
                name,
                err(&format!("key index checksum mismatch in piece {p}")),
            )),
            None => Ok(found),
        }
    }

    /// The run `id` an open recovered, made a piece where it lies and
    /// named live: over the last range, the whole range before the first
    /// partitioning, at the sequence the manifest covers, which it goes on
    /// covering. The run's own file, or a copy of it where the file has a name
    /// this store did not give it (`vault::unshared`), is finished as a clean
    /// close would have finished it (`SegmentWriter::resume_run`), synced, and linked
    /// under the piece's name, and the piece is named in a manifest of
    /// its own before this returns. The temp name is the caller's to
    /// remove, once the run's range is noted: until then an open that
    /// finds it finds the run, at its last good marker as this one did,
    /// whatever of the finish a crash left behind it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_run(
        dir: &Path,
        opts: &Options,
        id: u64,
        tmp: &Path,
        held: Option<vault::File>,
        run: &RunWalk,
        run_start: Option<(u64, bool)>,
        sealed: u64,
        live: &mut Vec<String>,
        mseq: &mut u64,
        facts: &mut Vec<(String, (BlockedBloom, Tombs))>,
        slots: &mut OpenSlots,
    ) -> Result<()> {
        let last_lo = live.iter().find_map(|n| match fenced_fields(n) {
            Some((NAME_PAR, _, _, lo, None)) => Some(lo.to_string()),
            _ => None,
        });
        let name = match &last_lo {
            Some(lo) => format!("pcs-{id:08}-{sealed:016}-{lo}-.sup"),
            None => Db::seg_name(id, sealed),
        };
        // The finish cuts and writes the file it is given. One with another
        // name is a segment's already, a checkpoint's perhaps, where the
        // unlink of the run's name never landed: a copy is finished, and
        // `held`, which is of the file that was copied, only says that
        // nothing of it was lost before the copy read it.
        let copied = vault::unshared(tmp, &dir.join(format!("seal-{id:08}.tmp")))?;
        let held = match held {
            Some(h) if copied => {
                h.sync_all()?;
                None
            }
            h => h,
        };
        let w = PieceWriter::resume_run(tmp, held, &Db::segment_opts(opts), run, run_start)?;
        // A piece, whose open takes the Bloom the finish composes.
        let (seg, ord, fact) = w.finish_unsynced_from(run, true)?;
        let fact = fact.expect("a Bloom asked for");
        // Synced through the handle the finish wrote by: an open made after
        // the writes is a description the kernel owes no error of theirs to.
        seg.sync_all()?;
        // The facts in the index as a seal's finish puts them.
        let ord = if opts.key_check == KeyCheck::AtFirstRead {
            ord_with_facts(ord, Some(&fact), &seg)?
        } else {
            ord
        };
        drop(seg);
        write_ord(dir, &name, &ord)?;
        // A link and not a rename: the temp name stays for the open after
        // a crash here. Nothing stands under the piece's name -- one an
        // earlier open linked and no manifest named was removed before any
        // run was taken, and a name the manifest has
        // is a run this open does not finish -- so a file found there is
        // the earlier open's still, whose removal the system refused: the
        // piece takes the name over, as a copy renamed.
        // Where links are refused the piece is a copy, synced before it
        // has its name.
        match Db::name_run(dir, id, tmp, &name, None) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && !live.contains(&name) => {
                Db::copy_run_over(dir, id, tmp, &name)?;
            }
            named => named?,
        }
        vault::sync_dir(dir)?;
        // What the finish's pass over the keys composed, for this open's
        // own open of the piece (`Seg::open_landed`): the walk held every
        // record to its marker and the finish read the section back for
        // its checksum row, so a second walk for the Bloom and a third
        // read for the row would find what this process just made of the
        // same bytes.
        facts.push((name.clone(), fact));
        live.push(name);
        *mseq += 1;
        // Through the open's choice of slot, which never writes the one
        // known durable (`SlotChoice`).
        let to = slots.slot.write_shape(
            dir,
            *mseq,
            sealed,
            (slots.needs_log, slots.says),
            live,
            std::mem::take(&mut slots.tear),
        )?;
        slots.synced[to] = *mseq;
        Ok(())
    }

    /// The run's finished file at `tmp` given the name `name` of the
    /// segment it became, beside its own: a link, so that the two are one
    /// file, and where links are refused a copy (`copy_run`). `no_links`
    /// is the store's memory of that refusal, so that a load on such a
    /// filesystem asks once and not at every run's close.
    pub(super) fn name_run(
        dir: &Path,
        id: u64,
        tmp: &Path,
        name: &str,
        no_links: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<()> {
        if !no_links.is_some_and(|n| n.load(AtomicOrdering::Relaxed)) {
            match vault::hard_link(tmp, dir.join(name))? {
                vault::Linked::Made => return Ok(()),
                vault::Linked::NoLinks(_) => {
                    if let Some(n) = no_links {
                        n.store(true, AtomicOrdering::Relaxed);
                    }
                }
            }
        }
        Db::copy_run(dir, id, tmp, name)
    }

    /// `name_run` with no links: the file copied under a seal's temp name,
    /// which an open sweeps, synced through the handle that wrote it, and
    /// renamed. The sync comes before the name, where a link's comes after
    /// it with the run's own: the run's file is synced by the caller, and
    /// says nothing of the copy's bytes. The run's file stands until a
    /// manifest names the segment, as beside a link, so a crash at any
    /// step finds the run. As a link does, it refuses a name that stands.
    #[cold]
    #[inline(never)]
    pub(super) fn copy_run(dir: &Path, id: u64, tmp: &Path, name: &str) -> Result<()> {
        let to = dir.join(name);
        if vault::exists(&to) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("a run's segment has its name already: {}", to.display()),
            ));
        }
        Db::copy_run_over(dir, id, tmp, name)
    }

    /// `copy_run` over whatever stands under the name.
    fn copy_run_over(dir: &Path, id: u64, tmp: &Path, name: &str) -> Result<()> {
        let to = dir.join(name);
        let at = dir.join(format!("seal-{id:08}.tmp"));
        (vault::copy_synced(tmp, &at).and_then(|_| vault::rename(&at, &to))).inspect_err(|_| {
            let _ = vault::remove_file(&at);
        })
    }

    /// The runs of ordered ingest an open will walk, each walked to its
    /// last good commit marker and kept for the steps that take it
    /// (`run_walked`), which walked each again where the log's page
    /// headers were held to the runs first (`log_named_past_runs`); and
    /// the refusal, before anything of the directory is changed, where a
    /// marker past a walk's end names bytes the walk did not reach
    /// (`DIRECT_MARK`). The files the open's own pass walks: a temp name
    /// that holds something, and stands neither under an id the slot
    /// names with no start said, nor below what the slot covers, nor
    /// inside a range a piece is noted to hold.
    pub(super) fn run_refusals(
        dir: &Path,
        listed: &[String],
        sealed: u64,
        live: &[String],
        covs: &[(u64, u64, Vec<u8>)],
    ) -> Result<RunWalks> {
        let mut walks = RunWalks::new();
        // The numbered runs by their starts.
        let mut names: std::collections::BTreeMap<u64, &String> = std::collections::BTreeMap::new();
        for name in listed {
            let Some(id) = Db::run_id(name) else {
                continue;
            };
            let tmp = dir.join(name);
            if vault::len(&tmp).is_ok_and(|n| n == 0) {
                continue;
            }
            let taken = live.iter().any(|n| Db::name_id(n) == Some(id));
            match SegmentWriter::run_start_of(&tmp)? {
                None if taken => continue,
                Some((start, _))
                    if start < sealed || covs.iter().any(|&(a, b, _)| a <= start && start < b) =>
                {
                    continue
                }
                _ => {}
            }
            let run = SegmentWriter::walk_run(&tmp)?;
            // A run whose markers name bytes the walk did not reach is
            // damage wherever it stands: the sync they name covered
            // everything before the run as well (`run_left`).
            run.whole(&tmp)?;
            // Taken by an open that wrote the slot naming its piece and
            // ended before it noted the range: the piece was synced ahead of
            // that slot and is of one commit at the least.
            if taken && run.is_empty() {
                return Err(err(&format!(
                    "refused: the manifest names the piece made of the run of ordered ingest in \
                     {}, and no commit of it reads: put the file back from a copy; nothing was \
                     removed",
                    tmp.display()
                )));
            }
            let placed = Db::run_placed(&tmp, listed, live, id, Some(&run))?;
            if let Some((start, _)) = placed {
                if let Some(other) = names.insert(start, name) {
                    return Err(err(&format!(
                        "refused: {other} and {name} are runs of ordered ingest that start at \
                         one sequence, {start}, and a store writes one: take the copy away; \
                         nothing was removed"
                    )));
                }
            }
            // In a store whose runs take numbers, a run with no note to
            // read had none written to the device: the note is the file's
            // first bytes, and any sync of the file that returned covered
            // it. One whose markers name a sync had its note on the
            // device, and has lost it since.
            if placed.is_none() && run.names_a_sync() {
                return Err(err(&format!(
                    "refused: the run of ordered ingest in {} has no note to read, and a \
                     marker in it names a sync that covered its first bytes",
                    tmp.display()
                )));
            }
            // Its word is written behind the sync of its first commit, and a
            // batch taken back out of a run with none before it takes the
            // file to no byte (`SegmentWriter::empty_run`): no writer leaves
            // the word over no commit.
            if run.is_empty() && run.said_synced() {
                return Err(err(&format!(
                    "refused: the run of ordered ingest in {} says a sync of it returned, and \
                     no commit of it reads: a durable commit is missing; nothing was removed",
                    RunWalk::shown(&tmp)
                )));
            }
            walks.insert(id, run);
        }
        Ok(walks)
    }

    /// Where a run with no note to read starts, said by a piece name its
    /// close linked to its file (`pcs-` or `seg-`, under its id), whose end
    /// sequence is past its last record: that sequence less the records the
    /// walk reads. None where no such name stands.
    pub(super) fn run_start_by_name(
        listed: &[String],
        id: u64,
        walk: Option<&RunWalk>,
    ) -> Option<u64> {
        let walk = walk?;
        // The walk read the record section whole: the section's header the
        // close wrote says where it ends, and the walk ended there. A walk
        // a tear cut short counts too few records to place the run by.
        if !walk.reads_whole_section() {
            return None;
        }
        let end = listed
            .iter()
            .filter(|n| !n.starts_with("par-"))
            .filter(|n| Db::name_id(n) == Some(id))
            .find_map(|n| Db::name_end_seq(n))?;
        end.checked_sub(walk.len() as u64)
    }

    /// The sequence the run of ordered ingest in `tmp` starts at, and
    /// whether everything before it was synced when it began: said by its
    /// note, and where that does not read by a piece name its close linked
    /// (`run_start_by_name`), unless the slot names the piece. The one
    /// answer of `run_refusals`, of the walk ahead and of the open.
    pub(super) fn run_placed(
        tmp: &Path,
        listed: &[String],
        live: &[String],
        id: u64,
        walk: Option<&RunWalk>,
    ) -> Result<Option<(u64, bool)>> {
        let note = SegmentWriter::run_start_of(tmp)?;
        if note.is_some() || live.iter().any(|n| Db::name_id(n) == Some(id)) {
            return Ok(note);
        }
        Ok(Db::run_start_by_name(listed, id, walk).map(|s| (s, false)))
    }

    /// What a run the history did not take says of where it ends, `at`: the
    /// run in `tmp`, by its start, whether its note says everything before it
    /// was synced when it began (`chained`), and its walk. A sync of the run
    /// that returned says as much of the time it was made, since what a
    /// policy acknowledges is every commit so far and `sync_run` is called
    /// behind the sync of everything before the run (`owes_sync`): the run's
    /// word and its markers name one (`RunWalk::names_a_sync`). One of either
    /// kind past the end says what is missing before it was promised, a record
    /// lost and not a tail a crash may take, as a gap at a chained file of the
    /// log is; one inside the log's frames is no state a writer leaves, but
    /// where it holds no commit and so claims no number: an open before this
    /// one removed it and a cut lost the removal. Asked by the walk ahead and
    /// by the open, of every run left before any is removed.
    pub(super) fn run_left(
        at: u64,
        tmp: &Path,
        start: u64,
        chained: bool,
        run: &RunWalk,
    ) -> Result<()> {
        if start < at {
            if run.is_empty() {
                return Ok(());
            }
            return Err(err(&format!(
                "a run of ordered ingest starts inside the sequence the log's frames hold: the \
                 one in {} at sequence {start}, and the frames reach {at}",
                RunWalk::shown(tmp)
            )));
        }
        if !chained && !run.names_a_sync() {
            return Ok(());
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "a record is lost: the history ends at sequence {at}, and the run of ordered \
                 ingest in {} that began at {start} says everything before it was synced: what \
                 held the sequences from {at} up to {start} is gone",
                RunWalk::shown(tmp)
            ),
        ))
    }

    /// Where a range that begins at `next` and stays short of `upto` ends:
    /// past `next`, or the walk that takes one after another would stand on
    /// it for ever.
    fn cov_at(covs: &[(u64, u64)], next: u64, upto: u64) -> Option<u64> {
        covs.iter()
            .find(|&&(a, b)| a == next && b > next && b <= upto)
            .map(|&(_, b)| b)
    }

    /// The refusal of a run that would reach past the frame after it.
    #[cold]
    fn run_too_long(tmp: &Path) -> std::io::Error {
        err(&format!(
            "the run of ordered ingest in {} holds more records than the log leaves it numbers",
            RunWalk::shown(tmp)
        ))
    }

    /// The walk of run `id` the open made before it changed anything
    /// (`run_refusals`), handed to the step that takes the run.
    pub(super) fn run_walked(walks: &mut RunWalks, id: u64, tmp: &Path) -> Result<RunWalk> {
        match walks.remove(&id) {
            Some(run) => Ok(run),
            None => SegmentWriter::walk_run(tmp),
        }
    }

    /// Whether the log holds what the slot `older` lacks of the slot taken,
    /// which covers up to `sealed`: the frames from where `older` covers to
    /// there. With each segment it names in place (`open_refusals`), that slot
    /// then still leads to the store, and an open that writes over it asks, to
    /// know whether the segments it does not name have another copy
    /// (`Seg::check`). Of a store closed in order it leads nowhere: the log
    /// file went, or the inputs of a merge.
    ///
    /// The log is walked with nothing applied, and that ends at the first
    /// frame of a log that begins past where `older` covers. A run, or a range
    /// held, that begins just where the frames leave a gap (`starts`) is taken
    /// to fill it, and one that begins before the gap is not, as in the open's
    /// own walk (`cov_at`). What cannot be told counts as reaching: a run
    /// whose start is not known (`starts` is `None`), a file that fails to be
    /// read. Damage does not, which refuses an open by that slot too. A
    /// sequence two files hold is passed over here.
    #[cold]
    #[inline(never)]
    pub(super) fn older_log_reaches(
        dir: &Path,
        older: &Manifest,
        listed: &[String],
        sealed: u64,
        starts: Option<&[u64]>,
    ) -> bool {
        if older.covered >= sealed {
            return true;
        }
        let Some(starts) = starts else {
            return true;
        };
        let walk = || -> Result<u64> {
            let chain = Db::log_ids(listed);
            let (mut at, mut link, mut first) = (older.covered, None, true);
            for (i, &id) in chain.iter().enumerate() {
                let prev = i.checked_sub(1).map(|b| chain[b]);
                let walk = Wal::walk_of(older.place, prev, id, &mut link)?;
                if matches!(walk, LogWalk::Covered) {
                    continue;
                }
                let ended;
                (at, _, ended) = Wal::replay(
                    &Db::wal_path(dir, id),
                    id,
                    at,
                    at,
                    std::mem::take(&mut first),
                    walk.place(),
                    None,
                    &mut link,
                    &Default::default(),
                    |_, _, _, _| {},
                    |next, upto| Ok(if starts.contains(&next) { upto } else { next }),
                )?;
                if ended || at >= sealed {
                    break;
                }
            }
            Ok(if starts.contains(&at) { sealed } else { at })
        };
        walk().map_or_else(
            |e| e.kind() != std::io::ErrorKind::InvalidData,
            |at| at >= sealed,
        )
    }

    /// Where runs of ordered ingest stand, or ranges a run's piece holds,
    /// the open takes them into pieces, writes their ranges and removes
    /// their files as it walks the log (`fill_runs`), before the replay
    /// that refuses what the log cannot follow. So the same walk is made
    /// first here touching nothing: the runs by their starts and lengths,
    /// read as they stand, the covered ones passed over, and the log's
    /// frames to the first that fails; and the open refuses here, the
    /// directory as found, what the replay would refuse: frames that say
    /// everything before them was synced and begin past where a damaged
    /// run ends, a page header that names a commit past where the walk
    /// does (`Wal::named_past`), or a run left that says as much
    /// (`run_left`). The same where the open has something
    /// else to remove or to write (`acts`). Nothing to do where neither is
    /// so; and a temp name that holds nothing is no run but the file made
    /// ahead of the next one (`Options::run_spare`), which the open leaves
    /// as found until it has taken the store. A store that never took a run
    /// has one from its first open, and a walk made for it read the whole
    /// log twice at every open after a crash. `replays` takes the files the
    /// walk finds the replay will apply frames of, which the open syncs
    /// before it acts (`Wal::sync_replayed`). Answers whether the walk was
    /// made (`SealWaits::log_dry_walks`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn log_named_past_runs(
        dir: &Path,
        listed: &[String],
        sealed: u64,
        live: &[String],
        covs: &[(u64, u64, Vec<u8>)],
        walks: &RunWalks,
        sealed_floor: bool,
        acts: bool,
        place: Option<vault::Place>,
        mark: Option<u64>,
        replays: &mut Vec<u64>,
    ) -> Result<bool> {
        let acted = acts
            || listed.iter().any(|n| {
                Db::cov_range(n).is_some()
                    || (Db::run_id(n).is_some() && !vault::len(dir.join(n)).is_ok_and(|l| l == 0))
            });
        if !acted {
            return Ok(false);
        }
        let chain = Db::log_ids(listed);
        // The furthest a header names, and the file it stands in.
        let mut named = (0u64, 0u64);
        // The files before the slot's place are none of the walk's, here as
        // there (`Wal::walk_of`).
        for &id in chain.iter().filter(|&&id| place.is_none_or(|p| id >= p.id)) {
            named = named.max((Wal::durable_named(&Db::wal_path(dir, id), id)?, id));
        }
        let mut covs: Vec<(u64, u64)> = covs.iter().map(|&(a, b, _)| (a, b)).collect();
        let mut runs: std::collections::BTreeMap<u64, (u64, bool, u64, PathBuf)> =
            std::collections::BTreeMap::new();
        for name in listed {
            let Some(id) = Db::run_id(name) else {
                continue;
            };
            let tmp = dir.join(name);
            if vault::len(&tmp).is_ok_and(|n| n == 0) {
                continue;
            }
            let walk = walks.get(&id);
            let Some((start, chained)) = Db::run_placed(&tmp, listed, live, id, walk)? else {
                continue;
            };
            if start < sealed || covs.iter().any(|&(a, b)| a <= start && start < b) {
                continue;
            }
            let len = match walk {
                Some(run) => run.len() as u64,
                None => SegmentWriter::walk_run(&tmp)?.len() as u64,
            };
            if live.iter().any(|n| Db::name_id(n) == Some(id)) {
                covs.push((start, start + len));
            } else {
                runs.insert(start, (len, chained, id, tmp));
            }
        }
        let mut fill = |mut next: u64, upto: u64| -> Result<u64> {
            loop {
                if let Some(b) = Db::cov_at(&covs, next, upto) {
                    next = b;
                    continue;
                }
                // As `fill_runs` takes it.
                match runs.remove(&next) {
                    Some((len, .., tmp)) if next + len > upto => {
                        return Err(Db::run_too_long(&tmp))
                    }
                    Some((len, ..)) if len > 0 => next += len,
                    _ => return Ok(next),
                }
            }
        };
        let mut at = sealed;
        let mut ended = false;
        // Each file's link held to the history walked before it, as the
        // replay holds it: a file of another history is refused here,
        // before anything is removed.
        let mut link = None;
        let mut walked = false;
        for (i, &id) in chain.iter().enumerate() {
            let walk = Wal::walk_of(place, i.checked_sub(1).map(|b| chain[b]), id, &mut link)?;
            if matches!(walk, LogWalk::Covered) {
                continue;
            }
            let first = !std::mem::replace(&mut walked, true);
            let (next, _, e) = Wal::replay(
                &Db::wal_path(dir, id),
                id,
                at,
                if sealed_floor { sealed } else { at },
                first,
                walk.place(),
                None,
                &mut link,
                &Default::default(),
                |_, _, _, _| {},
                &mut fill,
            )?;
            // As the replay answers it (`applied`).
            if next != at && !e {
                replays.push(id);
            }
            at = next;
            if e {
                ended = true;
                break;
            }
        }
        if !ended {
            at = fill(at, u64::MAX)?;
        }
        if named.0 > at {
            return Err(Wal::named_past(named, at));
        }
        Wal::behind_mark(at, mark)?;
        for (&start, (_, chained, id, tmp)) in &runs {
            match walks.get(id) {
                Some(run) => Db::run_left(at, tmp, start, *chained, run)?,
                None => Db::run_left(at, tmp, start, *chained, &SegmentWriter::walk_run(tmp)?)?,
            }
        }
        Ok(true)
    }

    /// What holds the sequence numbers from `next` on, short of `upto`,
    /// taken in order for the open's walk of the log (`Wal::replay`'s
    /// `fill`): a range a piece is already known to hold (`covs`), or the
    /// run that starts there (`runs`), recovered to its last commit
    /// marker, made a piece and noted by its range. A run recovered short
    /// of what was written after it leaves the gap open, and the walk
    /// ends there with the run's own prefix kept; one that would reach
    /// past the frame after it is no state a writer leaves.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_runs(
        dir: &Path,
        opts: &Options,
        sealed: u64,
        mut next: u64,
        upto: u64,
        runs: &mut std::collections::BTreeMap<u64, (u64, PathBuf, bool)>,
        heard: &mut Vec<Heard>,
        walks: &mut RunWalks,
        covs: &mut Vec<(u64, u64)>,
        live: &mut Vec<String>,
        mseq: &mut u64,
        facts: &mut Vec<(String, (BlockedBloom, Tombs))>,
        slots: &mut OpenSlots,
        firsts: &mut Vec<(u64, Vec<u8>)>,
    ) -> Result<u64> {
        loop {
            if let Some(b) = Db::cov_at(covs, next, upto) {
                next = b;
                continue;
            }
            let Some((id, tmp, chained)) = runs.remove(&next) else {
                break;
            };
            let run = Db::run_walked(walks, id, &tmp)?;
            let end = next + run.len() as u64;
            if end > upto {
                return Err(Db::run_too_long(&tmp));
            }
            // A run that holds no commit, removed durably before the store
            // takes a write: the log's frames take its numbers from here,
            // and a cut that lost the removal would bring the run back
            // inside them, as it would a log past the end of history.
            if run.is_empty() {
                vault::remove_emptied(&tmp)?;
                vault::sync_dir(dir)?;
                break;
            }
            Db::finish_run(
                dir,
                opts,
                id,
                &tmp,
                taken_heard(heard, &tmp),
                &run,
                Some((next, chained)),
                sealed,
                live,
                mseq,
                facts,
                slots,
            )?;
            let first = run.key(0).to_vec();
            drop(run);
            Db::write_cov(dir, next, end, &first)?;
            firsts.push((next, first));
            covs.push((next, end));
            let _ = vault::remove_file(&tmp);
            next = end;
        }
        Ok(next)
    }

    /// `max_key` brought up to the keys the shared tables frozen since it
    /// was last current took (`max_key_stale`): each is a segment's by
    /// now, whose last key is its greatest, or still on the frozen list,
    /// its writers waited out at its freeze, where every entry is read.
    /// A run of ordered ingest is of keys above the store's greatest, and
    /// one opened under a key a handle wrote made a piece open above over
    /// keys the shared table's pieces held beside it: partitions promoted
    /// from them did not tile, and a merge refused its own key.
    ///
    /// One a dropped batch raised (`max_key_high`) is counted again whole,
    /// and only over a live table that holds nothing, where a run could
    /// open.
    pub(super) fn refresh_max_key(&mut self) {
        if self.max_key_high && self.mem().shared.is_none() && self.mem().holds_nothing() {
            return self.recount_max_key();
        }
        self.max_key_stale = self.max_key_high;
        if !std::mem::take(&mut self.max_key_short) {
            return;
        }
        let st = self.state();
        let mut best = Db::max_seg_key(&st.segs);
        for t in st.frozen.iter().filter(|t| t.shared.is_some()) {
            for e in (0..t.len()).map(|i| t.entry(i)) {
                let k = t.key_of(e);
                if k > best.as_slice() {
                    best = k.to_vec();
                }
            }
        }
        if best > self.max_key {
            self.max_key = best;
        }
    }

    /// Whether a run of ordered ingest opens at `key`, a key above the
    /// store's greatest (`goes_direct`): only where `key` lies in the last
    /// partition, at or above its low fence, since the run's piece is laid
    /// over that partition (`close_run`). The store's greatest key can
    /// stand below that fence: a partition keeps its fence when every key
    /// it held is deleted and merged out, and the greatest key counted
    /// from what the store holds (the open, `recount_max_key`) or raised
    /// from a shared table's keys once they are frozen (`refresh_max_key`)
    /// does not see the keys that made it. A key between the two goes to
    /// the hashed table as any other write does.
    ///
    /// Asked once, where a run opens, and not for each of its writes:
    /// while a run is open only its keys are written -- a handle's write
    /// has the writer close the run before a shared table is installed
    /// (`share`) -- and a fence a merge makes is a key the store holds or a
    /// fence that stood, each at or below the run's first key, so the last
    /// partition's fence does not rise above it while the run is open.
    pub(super) fn run_opens_at(&self, key: &[u8]) -> bool {
        let segs = self.segs();
        let np = segs.partition_point(|s| s.level > 0);
        np == 0 || key >= segs[np - 1].lo.as_slice() || self.opts.run_opens_below_fence()
    }

    /// Whether the next key could start a direct run: ordered ingest on,
    /// the memtable empty or left with nothing but dropped batches
    /// (`MemTable::holds_nothing`), nothing of this batch staged before it.
    /// A seal in flight is no bar -- the run's keys lie above the frozen
    /// table's, and seals land in the order handed.
    ///
    /// Never asked over a shared live table, whose writes go to it before
    /// this is reached (`append_pinned`): a run's ordered table takes the
    /// live one's place, and a handle may be writing the shared one.
    pub(super) fn direct_can_open(&self) -> bool {
        self.opts.direct_ingest && self.mem().holds_nothing() && !self.wal.staged()
    }

    /// `direct_inline` under `opts`.
    pub(super) fn direct_inline_of(opts: &Options) -> usize {
        opts.inline_bytes.min(REF_LEN_MASK as usize)
    }

    /// Whether a write goes into the direct run: a key above the store's
    /// greatest -- not the empty key, which is below every other and is
    /// the shape a direct segment's marker takes -- with a value the
    /// record holds inline, by the writer's own encoder, since a run in a
    /// block is held until the segment closes and is not durable at a
    /// marker.
    pub(super) fn goes_direct(&mut self, key: &[u8], value: &[u8]) -> bool {
        if key.is_empty() || key.len() > u16::MAX as usize || key <= self.max_key.as_slice() {
            return false;
        }
        // One value's run is the value itself (`encode_run`'s fixed form),
        // or a one-byte length for an empty value: its size, without the
        // encoding the record's end makes again, against `inline_bytes`
        // held to what the run's table names a length in (`direct_inline`).
        inlines(self.direct_inline, value.len().max(1))
    }

    /// The batch has written something the run cannot take. The run's
    /// committed entries close as a segment; the batch's own -- appended
    /// since the last commit, so nothing on disk has them -- move to a
    /// fresh hashed memtable with the WAL frames they never had, in the
    /// order they came, and the write that ended the run follows them.
    ///
    /// `append`, `put` and `delete` cannot fail. A close the frozen list
    /// will never have room for -- the seal queue stopped behind a failed
    /// seal (`Shared::seal_wedged`) -- leaves the run open and its batch staged, and the write that ended
    /// it is dropped and the refusal kept (`Db::lost`), so no call answers
    /// `Ok` after a write the store did not take; returns false then, and
    /// the caller writes nothing. So it does where the store keeps what the
    /// close met once the run was taken, the batch moved all the same: a
    /// conditional write answers that failure, and an `Err` of one is of a write
    /// not made. The first version took the run, dropped
    /// its writer and went on with the ordered table live, and the write
    /// that ended the run panicked in the table's order check. Any other
    /// error the wait for room meets -- the segment work's, a merge's say,
    /// beside a queue that still lands -- waits for the next `commit`, and
    /// the wait for room goes on.
    pub(super) fn leave_direct(&mut self) -> bool {
        // The hashed table the batch moves to, made before anything of the
        // run is taken: a block refused refuses the write that ended the
        // run, the run open and its batch staged as they stand. The one
        // writer's, which the batch is written as: a look that asked for a
        // shared one and could not close the run (`share`) left the ask
        // standing, and a handle that still writes makes it again.
        self.share_next = false;
        // The run is the parent's in a child its process forked, where its
        // close would write the parent's file.
        if self.shared.forked.here() {
            self.refuse_write(forked::refusal());
            return false;
        }
        if self.close_was_refused() || (self.run_was_refused() && self.close_refused()) {
            return false;
        }
        let fresh = match self.fresh_table() {
            Ok(t) => std::sync::Arc::new(t),
            Err(e) => {
                self.refuse_write(e);
                return false;
            }
        };
        // And what the run's commits left in the table for a whole piece, by
        // the same rule.
        if let Err(e) = self.run_tail_out() {
            self.refuse_for_close(&e);
            return false;
        }
        let mut given = None;
        if self.run_was_refused() {
            match self.run_close_asks(true) {
                Ok(room) => given = Some(room),
                Err(e) => {
                    if self.lost.is_some() {
                        Db::drop_kept(e);
                    } else {
                        self.refuse_for_close(&e);
                    }
                    return false;
                }
            }
        } else if self.direct.is_some() {
            if let Err(e) = self.run_has_room() {
                Db::drop_kept(e);
                return false;
            }
        }
        let committed = self.direct.as_ref().map_or(0, |d| d.committed);
        let tail: Vec<(Vec<u8>, Vec<u8>)> = (committed..self.mem().len())
            .map(|i| self.mem().entry(i))
            .map(|e| {
                (
                    self.mem().key_of(e).to_vec(),
                    self.mem().value_at(MemTable::head(e) as usize).to_vec(),
                )
            })
            .collect();
        // The batch goes into the fresh table before that table is the live
        // one, so that a handle under `Isolation::Dirty` meets it there
        // from the publish on. Its frames follow the close, whose segment
        // is named by the log's position. A block refused refuses the
        // batch, which the commit drops whole, the run open as above.
        let mut moved = 0;
        for (k, v) in &tail {
            if let Err(e) = fresh.room(
                self.wkey.writing(),
                k.len(),
                MemTable::append_bytes(v),
                &self.r.shared.readers,
            ) {
                // Which copied every write staged in the run so far.
                self.refuse_for_close(&e);
                return false;
            }
            fresh.append(
                self.wkey.writing(),
                fresh.hash(k),
                k,
                v,
                &self.r.shared.readers,
            );
            moved += k.len() + v.len();
        }
        // The run is handed whatever the close answers, so a failure of it
        // is the store's lost durability, which every commit, sync and
        // flush answers from here (`Db::lost`).
        if let Err(e) = self.close_direct_under(fresh) {
            let _ = self.keep_lost(e);
        }
        #[cfg(test)]
        super::dirty::look(super::dirty::At::LeftRun);
        if let Some(_room) = given {
            // Ahead of anything else the store writes into the room asked for.
            // What stops the queue is every later call's answer.
            if let Err(e) = self.seals_land() {
                Db::drop_kept(e);
            }
        }
        for (k, v) in &tail {
            self.wal.append(k, v);
        }
        self.mem_bytes += moved;
        self.lost.is_none()
    }

    /// The greatest key any segment holds: the partitions' and pieces'
    /// last keys.
    pub(super) fn max_seg_key(segs: &[std::sync::Arc<Seg>]) -> Vec<u8> {
        let mut best: Vec<u8> = Vec::new();
        for s in segs {
            if *s.last > *best {
                best = s.last.to_vec();
            }
        }
        best
    }

    /// The greatest key any source holds: the partitions' and pieces' last
    /// keys and the memtable's, by a walk of every entry of the table. A
    /// tombstone counts as a key, the memtable's above all: those are the
    /// log's frames a recovery replays over any run that opens after them.
    /// The open keeps the greatest key its replay applies instead, a
    /// delete's among them, and holds it to this in a checked build.
    pub(super) fn max_key_of(segs: &[std::sync::Arc<Seg>], mem: &MemTable) -> Vec<u8> {
        let mut best = Db::max_seg_key(segs);
        for e in (0..mem.len()).map(|i| mem.entry(i)) {
            let k = mem.key_of(e);
            if k > best.as_slice() {
                best = k.to_vec();
            }
        }
        best
    }

    /// Replace a key's values with one new value: a delete and an append in
    /// the same batch, so a read after the commit sees the new value alone
    /// and a crash sees both or neither. This is an update as a single-value
    /// engine makes it; `append` adds a value beside those the key holds, and a
    /// read of the key walks them all. A put of a key above every key the store
    /// holds replaces nothing and is written as an append is, so puts in key
    /// order are ordered ingest too.
    ///
    /// A key or a value past the limits `append` names is refused as
    /// `append` refuses it.
    pub fn put(&mut self, key: &[u8], value: &[u8]) {
        let _op = self.op();
        if let Err(e) = write_fits(key, value) {
            return self.refuse_write(e);
        }
        self.put_pinned(key, value);
    }

    /// `put` for every record of `items`, pinned once for all of them, as
    /// `append_batch` is for a load's, which spares each record a pin and its
    /// fence. A batch with a key or a value past the limits is refused whole,
    /// as `append_batch` refuses one.
    pub fn put_batch(&mut self, items: &[(&[u8], &[u8])]) {
        let _op = self.op();
        if !batch_fits(items) {
            return self.refuse_batch(items);
        }
        for &(key, value) in items {
            self.put_pinned(key, value);
        }
    }

    /// Whether the store holds nothing at `key`, a key above `max_key`:
    /// so it is once `max_key` counts the keys the shared tables frozen
    /// since it was last current took (`refresh_max_key`), since it is then
    /// at or above every key any source holds, a tombstone's and a staged
    /// write's among them.
    pub(super) fn nothing_at(&mut self, key: &[u8]) -> bool {
        if self.max_key_stale {
            self.refresh_max_key();
        }
        key > self.max_key.as_slice()
    }

    /// A put above the store's greatest key: there is nothing to replace,
    /// so it is an append, with no tombstone to log, and goes into a run of
    /// ordered ingest where one is open or may open. Where the store takes
    /// no such puts, the greatest is raised to it and the put is made as any
    /// other. Behind a call `put_pinned` does not come back from: what it
    /// held across this one and read again after it was two to three
    /// instructions of every put that is not above.
    #[inline(never)]
    fn put_above(&mut self, key: &[u8], value: &[u8]) {
        // The caller's compare stands where the greatest it read was current.
        if !self.max_key_stale || self.nothing_at(key) {
            if self.opts.direct_puts {
                return self.append_pinned(key, value);
            }
            // Ahead of the write, which may yet be refused: the greatest
            // bounds the store's keys from above and need not be one.
            self.max_key.clear();
            self.max_key.extend_from_slice(key);
        }
        self.put_pinned(key, value)
    }

    /// A put of a key no greater than the store's greatest, into a table that
    /// has it ask where it goes (`MemTable::put_asks`) and is not shared:
    /// whether it is answered here. A run of ordered ingest, which takes no
    /// such key, is left first, and a run that cannot be refuses the put.
    ///
    /// In a store that takes each write by itself (`Atomicity::Write`) the
    /// writer's puts go to the shared table, which this one asks for. Over a
    /// table that holds nothing
    /// -- a store just opened, or drained -- the shared one is installed now
    /// and takes it, for there is nothing to seal; laid down first and sealed
    /// by the commit after it, the one put was a piece every read below the
    /// live table asked as well. Over a table with writes the commit after
    /// this one installs it (`Db::share_look`), and the put goes on as any.
    #[cold]
    #[inline(never)]
    fn put_asked(&mut self, key: &[u8], value: &[u8]) -> bool {
        if self.mem().ordered && !self.leave_direct() {
            return true;
        }
        if !self.shared.puts_share {
            return false;
        }
        if let Err(e) = self.put_asks_table() {
            self.refuse_for_room(e);
            return true;
        }
        if self.mem().shared.is_none() {
            return false;
        }
        self.write_shared_own(key, SharedWrite::Put(value));
        true
    }

    /// A put of the writer's own asks for the shared table, which is
    /// installed now over a table that holds nothing (`put_asked`).
    fn put_asks_table(&mut self) -> Result<()> {
        self.share_puts[0] = true;
        if self.mem().is_empty() {
            self.share_look()?;
        }
        Ok(())
    }

    /// The shared table asked for by a conditional put of `key`, as
    /// `put_asked` asks for a put's. A put above every key is an append and
    /// asks for none (`put_above`). `Err` where the run it is to leave cannot
    /// be left, or the table cannot be made.
    #[cold]
    #[inline(never)]
    fn cond_put_asks(&mut self, key: &[u8]) -> Result<()> {
        if self.opts.direct_puts && self.nothing_at(key) {
            return Ok(());
        }
        if self.mem().ordered && !self.leave_direct() {
            return self.cond_answer().map(|_| ());
        }
        self.put_asks_table()
    }

    pub(super) fn put_pinned(&mut self, key: &[u8], value: &[u8]) {
        if !self.writes_go() {
            return;
        }
        if self.mem().put_asks {
            if self.mem().shared.is_some() {
                return self.write_shared_own(key, SharedWrite::Put(value));
            }
            if key <= self.max_key.as_slice() && self.put_asked(key, value) {
                return;
            }
        }
        if key > self.max_key.as_slice() {
            return self.put_above(key, value);
        }
        let hash = self.mem().prefetch(key);
        // Room before the log's append, as `append_pinned` makes it.
        if let Err(e) = self.r.mem().room(
            self.wkey.writing(),
            key.len(),
            MemTable::put_bytes(value),
            &self.r.shared.readers,
        ) {
            return self.refuse_write(e);
        }
        debug_assert!(
            key <= self.max_key.as_slice(),
            "the greatest key fell inside a put"
        );
        debug_assert!(
            self.mem().shared.is_none() && !self.mem().ordered,
            "a put into a table that takes none this way, and did not ask"
        );
        self.wal.delete(key);
        self.wal.append(key, value);
        self.r.mem().put(
            self.wkey.writing(),
            hash,
            key,
            value,
            &self.r.shared.readers,
        );
        self.mem_bytes += key.len() + 16 + key.len() + value.len();
    }

    /// End every value of `key` written before this point; later appends
    /// start fresh. Staged until the next `commit`, as an `append` is, and
    /// reclaimed by the next merge that reaches the key: the store merges a
    /// range on its own once enough pieces lie over it or its deletes come to a
    /// quarter of its keys, and [`Db::flush`] merges every range that holds a
    /// piece. A deleted key counts toward the store's greatest, so ordered
    /// appends go through the log, not a direct run, until they pass it. A key
    /// longer than [`MAX_KEY_LEN`] is refused as `append` refuses it.
    pub fn delete(&mut self, key: &[u8]) {
        let _op = self.op();
        if let Err(e) = write_fits(key, &[]) {
            return self.refuse_write(e);
        }
        if !self.writes_go() {
            return;
        }
        if self.mem().shared.is_some() {
            return self.write_shared_own(key, SharedWrite::Delete);
        }
        if self.mem().ordered && !self.leave_direct() {
            return;
        }
        // A tombstone is a key the log names, as a put's is: a direct run
        // opens only above every such key, since a recovery replays the
        // log's frames as newer than the piece it rebuilds from the run's
        // file, and a run of a key deleted above the greatest came back
        // masked by the delete it followed.
        let hash = self.mem().prefetch(key);
        // Room before the log's append, as `append_pinned` makes it.
        if let Err(e) = self.r.mem().room(
            self.wkey.writing(),
            key.len(),
            MemTable::DELETE_BYTES,
            &self.r.shared.readers,
        ) {
            return self.refuse_write(e);
        }
        if key > self.max_key.as_slice() && !self.unraised_deletes {
            self.max_key.clear();
            self.max_key.extend_from_slice(key);
        }
        self.wal.delete(key);
        self.r
            .mem()
            .delete(self.wkey.writing(), hash, key, &self.r.shared.readers);
        self.mem_bytes += key.len() + 16;
    }

    /// `put` on condition: `value` put over `key` only where the key's newest
    /// value, as this writer reads it -- its staged writes with it -- is
    /// `expect` (`None` where it reads no value), and whether it was: staged
    /// as a `put` is, for the next `commit`. In a store that takes each write
    /// by itself ([`Atomicity::Write`]) it is made when this returns, and
    /// the check and the write are in one hold of the key wherever handles
    /// write beside the writer, as a handle's `put_if` makes them.
    ///
    /// `Ok(false)` and `Err` leave the store and the staged batch as they
    /// were. An `Err` is this write's own -- a key or a value past the limits
    /// `append` names, memory refused, or what had to be on the device ahead of
    /// it refused there -- and no later call answers it; the failure the store
    /// keeps, as its commits answer it; or a copy of one that waits for the
    /// next commit, which will drop the batch this write would be part of. Such
    /// a failure stops no write of a store that takes each by itself.
    ///
    /// A failure met on the way of a write that was made is the next commit's
    /// to answer, as one of a `put`'s is, and the answer here is `Ok(true)`.
    pub fn put_if(
        &mut self,
        key: &[u8],
        expect: Option<&[u8]>,
        value: &[u8],
    ) -> crate::Result<bool> {
        self.write_if(key, expect, SharedWrite::Put(value))
            .map_err(crate::Error::from)
    }

    /// `delete` on condition, as `put_if` writes: see there.
    pub fn delete_if(&mut self, key: &[u8], expect: Option<&[u8]>) -> crate::Result<bool> {
        self.write_if(key, expect, SharedWrite::Delete)
            .map_err(crate::Error::from)
    }

    pub(super) fn write_if(
        &mut self,
        key: &[u8],
        expect: Option<&[u8]>,
        w: SharedWrite<'_>,
    ) -> Result<bool> {
        // A key or a value past its limit is refused here, to the caller,
        // with nothing read or staged: the write below is the pinned one,
        // past the check `put` and `append` make at their door.
        write_fits(
            key,
            match w {
                SharedWrite::Put(v) | SharedWrite::Append(v) => v,
                SharedWrite::Delete => &[],
            },
        )?;
        if self.pending_err.is_some() || (self.shared.maint_err_waits() && !self.goes_past()) {
            return self.write_if_behind(key, expect, w);
        }
        let _op = self.op();
        if self.opts.shared_writers || self.shared.shares {
            return self.write_if_beside(key, expect, w);
        }
        if !self.holds_newest(key, expect)? {
            return Ok(false);
        }
        self.write_checked(key, w)
    }

    /// `write_if`'s write into the one writer's table, its check passed: no
    /// handle writes that table, and the write does not make it one they do,
    /// so nothing else wrote the store since the check, which read the staged
    /// writes.
    #[inline(always)]
    fn write_checked(&mut self, key: &[u8], w: SharedWrite<'_>) -> Result<bool> {
        match w {
            SharedWrite::Put(v) => self.put_pinned(key, v),
            SharedWrite::Delete => self.delete(key),
            SharedWrite::Append(v) => self.append_pinned(key, v),
        }
        if self.pending_err.is_some() {
            return self.cond_answer();
        }
        Ok(true)
    }

    /// `write_if` in a store whose handles may write (`Reader::put`). In a
    /// table they write the check and the write are in one hold of the key. A
    /// put into the writer's own, its check passed, asks for theirs as `put`
    /// does, and ahead of the write: a table installed within it would take
    /// a handle's write of the key that the check did not see, where in one
    /// installed here the key is checked again.
    #[inline(never)]
    fn write_if_beside(
        &mut self,
        key: &[u8],
        expect: Option<&[u8]>,
        w: SharedWrite<'_>,
    ) -> Result<bool> {
        if self.mem().shared.is_none() {
            if !self.holds_newest(key, expect)? {
                return Ok(false);
            }
            // Ahead of the write for the same reason: a run that waits to be
            // closed (`hold_run_writes`) may leave the handles' table behind it.
            if !self.writes_go() {
                return self.cond_answer();
            }
            if self.shared.puts_share && matches!(w, SharedWrite::Put(_)) {
                self.cond_put_asks(key)?;
            }
            if self.mem().shared.is_none() {
                return self.write_checked(key, w);
            }
        }
        self.write_shared_own_if(key, expect, w)
    }

    /// A conditional write's answer where its own write left something for a
    /// commit: a write refused, which the store did not take, answered here and
    /// by no commit (`refuse_write`), behind a failure met on its way too,
    /// which stays for the commit; a write dropped behind a failure the
    /// store keeps (`writes_go`, `leave_direct`), answered by every call; or a
    /// failure met on the way of a write that was taken, which is the
    /// commit's.
    #[cold]
    #[inline(never)]
    fn cond_answer(&mut self) -> Result<bool> {
        if self.lost.is_some() {
            return Err(self.waits_copy());
        }
        match std::mem::take(&mut self.refused) {
            Refused::Nothing => Ok(true),
            Refused::Waits { .. } => {
                let refusal = self.pending_err.take();
                Err(refusal.unwrap_or_else(|| internal("no refusal waits")))
            }
            Refused::Behind(refusal) => Err(refusal),
        }
    }

    /// `write_if` while something waits for the next commit. A copy of it is
    /// the answer, with nothing read or staged: a failure the store keeps,
    /// whose writes are in no store an open will find, or one behind which the
    /// commit drops the batch, this write with it. One of the segment work's is
    /// taken from where it waits, to be copied and for the commit to find all
    /// the same; and a stop of its queue that nobody has heard of
    /// (`Shared::wedge`) is kept here, and answered ahead of a refusal that
    /// waits, which stays for its commit. Where each write stands by itself
    /// (`Atomicity::Write`) the write is made whatever waits, and that is put
    /// back for the commit it is for.
    #[cold]
    #[inline(never)]
    fn write_if_behind(
        &mut self,
        key: &[u8],
        expect: Option<&[u8]>,
        w: SharedWrite<'_>,
    ) -> Result<bool> {
        if !self.goes_past() {
            if self.pending_err.is_none() {
                if let Some(e) = self.shared.take_maint_err() {
                    let e = self.heard(e);
                    self.pending_err.get_or_insert(e);
                }
            } else if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
                Db::drop_kept(self.keep_wedged());
            }
            return Err(self.waits_copy());
        }
        let waits = self.pending_err.take();
        let refused = std::mem::take(&mut self.refused);
        let done = self.write_if(key, expect, w);
        let left = std::mem::replace(&mut self.pending_err, waits);
        self.refused = refused;
        if let Some(e) = left {
            self.owe(e);
        }
        done
    }

    /// A copy of what waits for the next commit, which stays for it.
    #[cold]
    #[inline(never)]
    fn waits_copy(&self) -> std::io::Error {
        match (&self.lost, &self.pending_err) {
            (Some(l), _) => kept_copy(l),
            (None, Some(e)) => vault::copied(e),
            (None, None) => internal("nothing waits"),
        }
    }

    /// `write_if` into a shared live table, as `write_shared_own` writes:
    /// a table it finds full sealed on the spot and the write asked again
    /// of the fresh one, whose check reads the key afresh.
    pub(super) fn write_shared_own_if(
        &mut self,
        key: &[u8],
        expect: Option<&[u8]>,
        w: SharedWrite<'_>,
    ) -> Result<bool> {
        loop {
            if self.mem().shared.is_none() {
                return self.write_if(key, expect, w);
            }
            // In flight for the write alone, as in `write_shared_own`.
            let own = self.r.pin_slot.expect("the writer's pin");
            let word = &self.r.shared.write_counts[own].writing;
            let out = own_write_begins(word, &self.r.shared.readers);
            let done = self
                .r
                .cond_shared(&mut self.shared_local, self.r.state(), key, expect, w);
            drop(out);
            let failed = match done {
                Ok(CondWrite::Applied) => return Ok(true),
                Ok(CondWrite::Refused) => return Ok(false),
                Ok(CondWrite::Full) => None,
                Err(e) => Some(e),
            };
            // Asked again of a fresh table where `write_shared_own` asks: a
            // refusal already told is no answer of this write's.
            let told = self.table_told();
            if let (Some(e), false) = (failed, told) {
                return Err(e);
            }
            self.seal()?;
            self.own_seal_hold();
        }
    }

    /// Whether the refusal the live table keeps (`MemTable::shared_refusal`)
    /// has been told to a write of the writer's, and from here on it has.
    #[cold]
    #[inline(never)]
    pub(super) fn table_told(&mut self) -> bool {
        let mem = self.mem();
        let refused = mem
            .shared
            .as_deref()
            .filter(|_| mem.shared_refusal().is_some());
        let Some(table) = refused.map(|st| st.uid) else {
            return false;
        };
        std::mem::replace(&mut self.refusal_told, table) == table
    }

    /// The hold point of `Reader::hold_own_seals`, in the writer's own
    /// write into a shared live table past a seal it made for room: a
    /// test's, read only on that path.
    #[inline]
    pub(super) fn own_seal_hold(&self) {
        if self.shared.cond_hold.load(AtomicOrdering::Relaxed) & HOLD_OWN_SEAL != 0 {
            self.hold_own_seal();
        }
    }

    /// A test's: the flush waits until the test lets it go
    /// (`Reader::release_drain_ask`).
    #[cfg(feature = "testing")]
    #[cold]
    pub(super) fn hold_drain_ask(&self) {
        let h = &self.shared.cond_hold;
        h.fetch_or(DRAIN_ASK_HELD, AtomicOrdering::AcqRel);
        cond_hold_wait(h, DRAIN_ASK_HELD);
    }

    /// A test's: the writer's own write waits until the test lets it go
    /// (`Reader::release_own_seal`).
    #[cold]
    pub(super) fn hold_own_seal(&self) {
        let h = &self.shared.cond_hold;
        h.fetch_or(OWN_SEAL_HELD, AtomicOrdering::AcqRel);
        cond_hold_wait(h, OWN_SEAL_HELD);
    }

    /// The writer's own write to a shared live table, beside the handles'
    /// (`Options::shared_writers`): a table it finds full sealed on the spot
    /// and the write made into the fresh one. Nothing is logged -- the
    /// option holds the log with no frames -- and nothing counted toward
    /// the seal, which a shared table's cap decides.
    pub(super) fn write_shared_own(&mut self, key: &[u8], w: SharedWrite<'_>) {
        self.share_own += 1;
        if let (true, SharedWrite::Put(_)) = (self.shared.puts_share, &w) {
            self.share_puts[0] = true;
        }
        // A fresh table takes any write a full one refused, whatever its
        // length (`ByteArena::reserve_shared`), so a write is refused only by a
        // table other writes filled, and is asked again of the next as often
        // as the handles' writes fill it first.
        loop {
            let mem = self.r.mem();
            if mem.shared.is_none() {
                // The seal that made room made the next table the one
                // writer's, for want of a handle that writes
                // (`seal_live`): the write goes as the writer's own
                // goes, into that.
                return match w {
                    SharedWrite::Put(v) => self.put_pinned(key, v),
                    SharedWrite::Append(v) => self.append_pinned(key, v),
                    SharedWrite::Delete => self.delete(key),
                };
            }
            // A table a scan has closed takes none of the writer's
            // writes either (`Reader::leave_idle`): read after the
            // operation's pin, as a handle reads it, so that a write
            // that reads it open is one the close waits out.
            //
            // Said to be in flight for as long as the write is, and not for
            // the seal below, for a snapshot that closes the table
            // (`Reader::still`).
            let own = self.r.pin_slot.expect("the writer's pin");
            let word = &self.r.shared.write_counts[own].writing;
            let out = own_write_begins(word, &self.r.shared.readers);
            if !write_reads_closed(&mem.closed) {
                let l = &mut self.shared_local;
                let hash = mem.hash(key);
                // A put over a value of its length first, as a handle's
                // goes (`Reader::write_shared`).
                if let SharedWrite::Put(v) = w {
                    if mem.records && mem.lean_overwrite(l, hash, key, v, None) == LeanWrite::Done {
                        return;
                    }
                }
                if mem
                    .write_shared(l, Some(&self.r.shared.readers), hash, key, w)
                    .unwrap_or(false)
                {
                    return;
                }
            }
            drop(out);
            // Full for a block refused: the batch's refusal, not a seal and
            // a write again into a table that would meet it too. Once a
            // commit or a rollback has answered it for this table, a batch
            // after takes a table of its own, as past a full one.
            let told = self.table_told();
            // A batch refused already is left as it is: a seal would answer
            // for its commit, and the error put back would no longer say
            // that it goes with the batch (`refused`). Where each write
            // stands by itself the seal goes past what waits.
            if self.pending_err.is_some() && !self.goes_past() {
                return;
            }
            if let (Some(e), false) = (self.mem().shared_refusal(), told) {
                return self.refuse_write(e);
            }
            if let Err(e) = self.seal() {
                return self.refuse_for_room(e.into());
            }
            self.own_seal_hold();
        }
    }

    /// The start of every write: whether the live table takes it, which the
    /// one a `sync` handed to a seal and the one of a run that is to be closed
    /// first do not (`Db::mem_handed`, `table_makes_way`).
    #[inline(always)]
    pub(super) fn writes_go(&mut self) -> bool {
        self.mem_handed.is_none() || self.table_makes_way()
    }

    /// The live table no write goes into replaced ahead of one: the handed
    /// one's by a fresh one (`take_fresh_mem`), a run's by its close
    /// (`leave_cut_run`).
    /// A write cannot fail, so when the replacement cannot be made -- no
    /// room in the frozen list and none to come, the seal queue stopped --
    /// the write is dropped and the refusal kept
    /// (`Db::lost`), as `leave_direct` leaves a close that cannot be made.
    /// One whose memory is refused refuses the write with its batch
    /// (`refuse_write`), and the write after that batch asks for it again.
    /// Any other error, the segment work's, is the next commit's, and the
    /// replacement is tried again. So no commit answers `Ok` for a batch
    /// with a write the store has not taken.
    #[cold]
    #[inline(never)]
    fn table_makes_way(&mut self) -> bool {
        if self.run_waits() {
            return self.leave_cut_run();
        }
        // Put where it waits once the wait is over: before, the wait would
        // meet it again.
        let mut owed = None;
        loop {
            // A handed table not yet replaced has its seal in flight, or
            // the seal has stopped the queue before it was counted out
            // (`Maint::stop_seals`), so a refusal that will not change is
            // a stopped queue's.
            match self.take_fresh_mem() {
                Ok(()) => {
                    if let Some(e) = owed {
                        self.owe(e);
                    }
                    return true;
                }
                Err(NotFresh::Refused(e)) => {
                    self.refuse_write(e);
                    if let Some(e) = owed {
                        self.owe(e);
                    }
                    return false;
                }
                Err(NotFresh::Met(e)) => {
                    // Kept where the wait met the stopped queue
                    // (`Db::heard`); taken before the stop, it goes round.
                    if self.lost.is_some() {
                        Db::drop_kept(e);
                        return false;
                    }
                    if self.pending_err.is_none() {
                        self.pending_err = Some(e);
                    } else {
                        // Behind a refusal the same commit answers, for the
                        // one after it.
                        owed.get_or_insert(e);
                    }
                }
            }
        }
    }

    /// Start a transaction: appends, puts and deletes staged until `Txn::commit`
    /// applies them as one batch. It borrows the store mutably, so no other
    /// write can interleave with it. A read under `Isolation::Latest` or
    /// `Isolation::Snapshot` sees all of it or none. One under
    /// `Isolation::Dirty`, on another thread, sees what is staged when it
    /// begins, which may be some of the transaction's writes and not others.
    ///
    /// None of this holds in a store that takes each write by itself
    /// (`Atomicity::Write`): the transaction's writes land one by one, among
    /// the handles', and a crash may keep some of them.
    pub fn begin(&mut self) -> Txn<'_> {
        Txn {
            db: self,
            ops: Vec::new(),
            staged: std::cell::OnceCell::new(),
        }
    }

    /// The durability point, and the batch's one way into the store: WAL
    /// append + fdatasync -- or, under ordered ingest, the batch streamed
    /// to the direct segment and that synced -- with the fdatasync where
    /// the policy says (`SyncPolicy`). A run's commit that is not due for
    /// a sync still writes its batch to the run's file, so a process's
    /// death takes nothing acknowledged, but under `Explicit` and
    /// `Unlogged`, where it waits in the process as the frames a log holds
    /// do. If the memtable has crossed the
    /// seal threshold, seal after the commit -- after, so the batch's
    /// durability never waits on a segment write.
    ///
    /// `Ok` is the batch committed: every write staged since the last
    /// commit, whole, as durable as the policy makes it.
    ///
    /// `Err` is the batch not committed, none of it, and none of it left
    /// staged: what was staged is dropped as `rollback` drops it, so no
    /// later commit carries it and the caller that wants the batch stages
    /// it again. That holds whatever failed: a write the store refused
    /// for its size (`append`), which fails the commit that would have
    /// carried it; a write of the log the device refused; a failure the
    /// store kept for its next commit, below. The one exception is a
    /// failed sync -- the log's fdatasync, a closed file's, an ordered
    /// run's, the directory barrier a new name needs where no guard can
    /// be made: the batch
    /// is dropped from what this process reads, but its bytes may be on
    /// the device, so whether a reopened store holds it is not known
    /// until it is reopened, and the failure is kept: this commit and
    /// every commit, `sync` and `flush` after it answer with it until
    /// then (`SyncPolicy`).
    ///
    /// Under a policy that syncs at this commit -- `Always`, and `EveryN`
    /// at the commit that is due -- no other handle reads the batch until
    /// its sync has returned `Ok`: the table's mark follows the barrier.
    /// Between the syncs of `EveryN`, and under `Explicit` and `Unlogged`, a
    /// handle reads a batch from its commit, before any sync covers it, which
    /// is what those policies mean. A handle under `Isolation::Dirty` reads
    /// what is staged under every policy.
    ///
    /// What the store does after a commit -- the seal at the threshold, a
    /// finished seal's or merge's landing -- is no part of the commit, and
    /// a failure of it does not fail the commit that came before it. It is
    /// answered elsewhere:
    ///
    /// - By the next `commit`, once, which commits nothing: a seal refused
    ///   before its table was handed over, for a fresh table or a log file
    ///   that could not be made or a run's last commits that could not be
    ///   written to its file, or a merge that writes made due, or a
    ///   promotion of pieces to partitions, that failed for anything but want
    ///   of room. So a store with a damaged segment that is due to be merged,
    ///   and nothing else due, refuses one commit for each seal that lands.
    /// - By no commit, and only by the `settle`, `flush`, `checkpoint` or
    ///   `close` that waits for it: a merge, or a promotion of pieces to partitions,
    ///   that failed for want of room, which a `flush`, a `settle` or a later
    ///   plan makes again (`Stats::merges_put_off`); and any merge that opening
    ///   the store began, or that followed from it.
    ///
    /// The block cache is upkeep a commit does too, and a failure of that is
    /// no commit's: the read that needs the bytes answers it.
    ///
    /// A failed
    /// sync or barrier, a seal's step or a manifest slot's is the
    /// store's to keep (`SyncPolicy`,
    /// [`ErrorKind::Kept`](crate::ErrorKind::Kept)): every commit after it,
    /// until the store is reopened, is refused before anything of its batch
    /// reaches the log. A commit whose check came before the failure is one
    /// made before it.
    ///
    /// A store that takes each write by itself (`Atomicity::Write`) stages
    /// nothing, and a commit there is upkeep: it shows nothing that was not
    /// seen, and its `Err` drops no write. That is of the first write since the
    /// last commit that the store did not take, its size refused, its memory or
    /// its room on the device, and those after it may not have been taken
    /// either; or of a failure answered once, as above. Either way every write
    /// the store took stands, those made since the failure among them.
    pub fn commit(&mut self) -> crate::Result<()> {
        let _op = self.op();
        if let Some(e) = self.pending_err.take() {
            return Err(crate::Error::from(self.refuse_commit(e)));
        }
        if let Some(e) = self.shared.take_maint_err() {
            return Err(crate::Error::from(self.refuse_for_maint(e)));
        }
        // Nothing is staged after a hand-off -- the sync that handed the
        // table committed everything, and a write since would have taken
        // a fresh table -- and a commit's mark is a write into the table
        // the writer promised not to touch.
        if self.mem_handed.is_some() && !self.held_run_closed()? {
            return Ok(());
        }
        if let Err(e) = self.share_look() {
            if self.share_look_failed(e)? {
                return Ok(());
            }
        }
        let t = std::time::Instant::now();
        // Nothing lent while a shared table stands (`Reader::sharing`):
        // the thread's pass reads the live table's values beside its
        // writer, and a shared table has as many as write through handles.
        let background = matches!(self.opts.upkeep, Upkeep::Background(_)) && !self.r.sharing();
        self.forms_off_stale();
        if self.mem().ordered {
            self.commit_direct()?;
        } else {
            if let Err(e) = self.log_commit() {
                return Err(crate::Error::from(self.fail_staged(e)));
            }
            self.unsynced = self.unsynced.saturating_add(1);
            let due = match self.opts.sync {
                SyncPolicy::Always => true,
                SyncPolicy::EveryN(n) => self.unsynced >= n,
                SyncPolicy::Explicit | SyncPolicy::Unlogged => false,
            };
            // A commit that does not sync marks here, before the upkeep
            // is handed over: nothing stands between its write and its
            // mark, and a thread handed the batch ahead of the mark began
            // its pass over a table that read the batch as staged.
            if !due {
                self.r.mem().commit(self.wkey.writing());
            }
            // The upkeep handed over before the barrier, so the thread
            // works while the device syncs -- unless a seal's phase is to
            // be landed, whose publish would take it straight back. It is
            // named the batch's own position, which the mark takes
            // (`hand_over_upkeep`).
            let (readable, sealed) = self.seal_due();
            if background && !(readable || sealed) {
                self.hand_over_upkeep(due);
            }
            #[cfg(test)]
            super::dirty::look(super::dirty::At::BeforeSync);
            if due {
                if let Err(e) = self.sync_wal() {
                    return Err(crate::Error::from(self.sync_failed(e)));
                }
                // The mark, behind the sync where the commit syncs: what
                // a handle reads as committed is what the policy has made
                // durable. Before it, a failed sync left the batch read
                // by every handle and on no device.
                self.r.mem().commit(self.wkey.writing());
            }
            self.rotate_wal_by_size();
        }
        // The batch is committed, and nothing from here fails the commit:
        // a finished seal landed, the upkeep of the forms, and the seal at
        // the threshold, whose failure is the next commit's to answer
        // (`Db::owed`).
        macro_rules! tail {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => {
                        return self
                            .owed(std::io::Error::from(e))
                            .map_err(crate::Error::from)
                    }
                }
            };
        }
        {
            // A finished seal is joined before the maintenance, not after
            // it: its publish empties the writer's tables, and joined after
            // the maintenance it emptied what the maintenance had just
            // filled, so a pass that followed the burst's last commit met a
            // store with no forms and built every block it walked -- the
            // fully-unmerged lag point at ten thousand keys read 14 µs a
            // scan for it against 1.0 with the tables in place, and which
            // it read turned on whether the seal had landed by the eighth
            // commit's check or the ninth. The fill is the maintenance's
            // own, under its regime: a batch at the settle bound fills, and
            // a publish makes nothing due that a scan has not.
            let (readable, sealed) = self.seal_due();
            if readable || sealed {
                tail!(self.with_maint(|m| loop {
                    match m.collect_seal() {
                        Ok(true) => {}
                        r => break r.map(|_| ()),
                    }
                }));
            }
            // The merge a flush handed to the background, published at the
            // first commit after it finishes, and before the maintenance for
            // the seal's reason above.
            if self.flush_merge_finished() {
                tail!(self.with_maint(|m| m.and_join(Maint::join_finished)));
            }
            let lent = if background {
                self.finish_hand()
            } else {
                self.forms_back_for_handles();
                self.maintain_forms();
                false
            };
            // Taking the upkeep home drops the commit no pass has begun on:
            // handed back, or what the thread was given waits for the first
            // read.
            if lent && self.fs_home() {
                self.hand_over_upkeep(false);
            }
            // The thread frees what it replaced at its own passes: freed here
            // while it is lent, a form it had just replaced could go under a
            // read of its own.
            if self.fs_home() {
                self.sweep_retired_forms();
            }
            self.phase_ns[0] += t.elapsed().as_nanos() as u64;
            // A direct run closes when a seal would: it joins whole, as a
            // seal's piece does by promotion, so the two paths leave one shape.
            self.note_read_mode();
            let threshold = self.threshold_for(self.opts.seal_idle && self.read_mode.2);
            // A shared table counts nothing toward the threshold, which is its
            // cap: it seals where a write found it full.
            let due = self.seal_is_due(threshold);
            // For a store that shares on demand as for one that always does:
            // a shared table made after this commit takes the threshold this
            // commit found. No test tells the two apart where the threshold is
            // the option's, which is every store a test makes.
            if self.opts.shared_writers || self.shared.shares {
                self.shared
                    .shared_cap
                    .store(self.opts.shared_cap(threshold), AtomicOrdering::Relaxed);
            }
            if due || self.seal_while_idle() {
                if !due {
                    SealCounts::add(&self.shared.seal_counts.idle_seals, 1);
                } else if self.mem_bytes < threshold && !self.mem().full() {
                    SealCounts::add(&self.shared.seal_counts.room_seals, 1);
                }
                let ts = std::time::Instant::now();
                self.filled_slots = self.mem().own_slots();
                let sealed = self.seal();
                self.filled_slots = 0;
                tail!(sealed);
                SealCounts::add(
                    &self.shared.seal_counts.freeze_ns,
                    ts.elapsed().as_nanos() as u64,
                );
                // The freeze's publish took the upkeep back, and a burst's
                // last commit that seals would leave the new state's upkeep
                // to the first read after it. One that left it lent names the
                // new state's commit to the thread and wakes it, since the
                // carry across the freeze is the thread's to make. Nothing is
                // where the new state is one a shared table stands in, as
                // `background` said of the state before it.
                if background && !self.r.sharing() {
                    if !self.fs_home() {
                        self.hand_over_upkeep(false);
                        self.shared.upkeep.wake();
                    }
                    self.finish_hand();
                }
            }
        }
        Ok(())
    }

    /// Whether the live table is due for a seal: its writes come to
    /// `threshold`, or it is full by its records (`MemTable::note_records`),
    /// which the smallest outrun its count of bytes by, or by the room's top
    /// (`Db::room_floor`).
    // The room's question of the table the flag was just read from: its
    // charge's flag, one load on.
    #[inline(always)]
    fn seal_is_due(&self, threshold: usize) -> bool {
        self.mem_bytes >= threshold || {
            let mem = self.mem();
            mem.full() || (mem.charge.full() && self.room_floor())
        }
    }

    /// A commit refused by a failure kept for it (`pending_err`): the
    /// failure is the answer, and what was staged is dropped.
    #[cold]
    #[inline(never)]
    pub(super) fn refuse_commit(&mut self, e: std::io::Error) -> std::io::Error {
        // In a child the store's process forked what waits is the parent's to
        // hear, and the child's own refusal the answer.
        if self.shared.forked.here() {
            return self.keep_wedged();
        }
        let asked = self.close_was_refused();
        let e = self.answer_pending(e);
        self.refused = Refused::Nothing;
        let e = self.fail_staged(e);
        self.answer_unsaid();
        self.look_behind_answer(asked);
        e
    }

    /// What a commit that answers a failure does all the same in a store that
    /// takes each write by itself (`Atomicity::Write`), where it drops none: the
    /// look at the handles, one of which may wait for a table (`share_look`), and
    /// the live table held to the size a seal takes it at. A program with a write
    /// refused in every batch wrote one table without end. What either meets is
    /// the next commit's (`owe`). A run held for its size is closed first, as a
    /// commit with nothing to answer closes it (`held_run_closed`), but where the
    /// device has just refused that close (`asked`). One it refuses here is told
    /// to nobody: the next such commit makes the same try, and answers it.
    #[cold]
    #[inline(never)]
    fn look_behind_answer(&mut self, asked: bool) {
        if !self.goes_past() {
            return;
        }
        if self.mem_handed.is_some()
            && (asked || !self.run_waits() || self.close_cut_run(None).is_err())
        {
            return;
        }
        if let Err(e) = self.share_look() {
            self.owe(e);
        }
        self.hold_run_writes();
        let threshold = self.threshold_for(self.opts.seal_idle && self.read_mode.2);
        if !self.run_waits() && self.seal_is_due(threshold) {
            if let Err(e) = self.seal_live(false) {
                self.owe(e);
            }
        }
    }

    /// A commit refused by a failure of the store's segment work that no
    /// call has answered yet (`Shared::take_maint_err`), or of what a
    /// commit before this one did after its batch was committed
    /// (`Db::owe`): answered once, with what was staged dropped -- unless
    /// the segment work's queue has stopped, whose failure is kept
    /// (`Shared::wedge`): this commit and every call after it answer that
    /// until the store is reopened (`Db::lost`).
    #[inline(never)]
    pub(super) fn refuse_for_maint(&mut self, e: std::io::Error) -> std::io::Error {
        let e = self.heard(e);
        let e = self.fail_staged(e);
        self.look_behind_answer(false);
        e
    }

    /// A failure of what a commit did after its batch was committed
    /// (`Db::commit`), or of the look that came before it and dropped
    /// nothing (`share_look_failed`): kept for the next commit to
    /// answer, as a failure of the segment work's own is
    /// (`Shared::put_maint_err`), since the commit it followed is
    /// committed and answers `Ok`. A failure the store keeps for every
    /// call (`Db::lost`) is kept already.
    #[cold]
    #[inline(never)]
    pub(super) fn owe(&mut self, e: std::io::Error) {
        if self.lost.is_none() {
            self.shared.put_maint_err(e);
        }
    }

    /// `owe` for a commit's own tail: the failure kept, and the commit's
    /// answer, which is `Ok`.
    #[inline(never)]
    pub(super) fn owed(&mut self, e: std::io::Error) -> Result<()> {
        self.owe(e);
        Ok(())
    }

    /// The look at the handles failed (`share_look`), which seals where it
    /// changes the live table's kind, and a seal commits what is staged as
    /// a commit does. Nothing is dropped, since the store takes each write by
    /// itself (`Atomicity::Write`): the failure is the next commit's
    /// (`Db::owe`), and this one goes on. Under a failure the store keeps,
    /// writes the look left staged are this commit's to answer; ones it
    /// committed are committed, which
    /// is the answer, and the commit is over (`true`): the calls after it
    /// answer what is kept.
    #[inline(never)]
    pub(super) fn share_look_failed(&mut self, e: std::io::Error) -> Result<bool> {
        if self.lost.is_some() {
            let mem = self.mem();
            if mem.shared.is_none() && mem.log_len() > mem.committed_log() {
                return Err(e);
            }
            return Ok(true);
        }
        self.owe(e);
        Ok(false)
    }

    /// A staged batch dropped: counted.
    pub(super) fn note_dropped(&self) {
        SealCounts::add(&self.shared.seal_counts.batches_dropped, 1);
    }

    /// A commit's failure before its batch was committed: what was staged
    /// is dropped (`drop_staged`), and the failure is the answer. Where
    /// it cannot be dropped the store keeps that (`Db::lost`), and no
    /// commit after this one answers `Ok`.
    #[inline(never)]
    pub(super) fn fail_staged(&mut self, e: std::io::Error) -> std::io::Error {
        let _ = self.drop_staged();
        e
    }

    /// A failed sync of a commit's batch, or a failure on the way to it
    /// once the batch's frames were on the log's file: kept
    /// (`Db::lost`), since the frames may reach the device behind any
    /// later sync, and the batch dropped from what this process reads.
    /// What a reopened store holds of it is the device's to say.
    #[inline(never)]
    pub(super) fn sync_failed(&mut self, e: std::io::Error) -> std::io::Error {
        let e = self.keep_lost(e);
        self.fail_staged(e)
    }

    /// A failed commit of an ordered run's batch (`commit_direct`). With
    /// no run open the failure came before any file took a record -- the
    /// run could not be begun, and its file is gone (`run_not_begun`) --
    /// and the batch is dropped as any is. With one open, its writer has
    /// taken some of the batch, and the batch is taken back out of the run
    /// (`unwrite_run_batch`), or, where the store takes no write back, stays
    /// for the next call to write (`run_batch_stays`); where that cannot be
    /// done the failure is kept (`Db::lost`). Under a kept
    /// failure, that one or the one the commit met (the run's failed
    /// fdatasync, the log's under a cipher), the run's file and its writer
    /// are left as they stand, and the batch is cut out of the table
    /// (`cut_run_at_mark`): read by no read begun after, the writer's or a
    /// handle's, and written by no later call. A handle under
    /// `Isolation::Dirty` that scanned the batch while it was staged finds
    /// the table's log shorter than it read it, and drops its snapshot
    /// (`Reader::log_behind`). What a reopened store holds of it is the
    /// device's to say.
    #[cold]
    #[inline(never)]
    pub(super) fn run_commit_failed(&mut self, e: std::io::Error) -> std::io::Error {
        let Some(d) = self.direct.as_mut() else {
            let e = self.fail_staged(e);
            self.hold_run_writes();
            return e;
        };
        d.refused = true;
        let begun = d.committed > 0;
        if self.shared.puts_share && self.lost.is_none() {
            // Each write of this store was seen as it was made
            // (`Atomicity::Write`), and none is taken back: they are read on,
            // and the next call asks again.
            if self.run_batch_stays() {
                self.hold_run_writes();
                return e;
            }
            if !begun {
                // The next commit begins the run again over the same table.
                let d = self.direct.take().expect("open above");
                let tmp = d.tmp.clone();
                drop(d);
                self.r.mem().stream_unmarked(self.wkey.writing());
                let e = self.run_not_begun(&tmp, e);
                self.hold_run_writes();
                return e;
            }
        }
        let d = self.direct.as_mut().expect("open above");
        if d.whole || d.kept_to > 0 {
            // Of what the run holds, the commits before this one alone are to
            // be written, whoever writes them.
            d.w.0.out.let_go_past(d.kept_to);
        }
        if self.shared.puts_share {
            // What no call can make again is every later call's.
            let e = if self.lost.is_some() {
                e
            } else {
                self.keep(kept_answer(KEPT_RUN, &e))
            };
            self.run_takes_no_write();
            return e;
        }
        let e = if self.lost.is_some() {
            e
        } else {
            // Kept where the batch cannot be taken back, as the device's
            // own failure: that is the one a caller acts on.
            match self.unwrite_run_batch(&e) {
                Ok(()) => return e,
                Err(_) => self.keep(kept_answer(KEPT_RUN, &e)),
            }
        };
        self.cut_run_at_mark();
        e
    }

    /// The batch of a refused commit left to its run, in a store that takes no
    /// write back (`Atomicity::Write`): whether the run stands. One its writer
    /// has taken nothing of, refused its marker's place, is the next commit's.
    /// One the writer has all of, its marker behind it, lacks only what the
    /// device refused, which is in the table and is the run's tail from here on
    /// (`run_tail_out`): it is committed all the same.
    #[cold]
    #[inline(never)]
    fn run_batch_stays(&mut self) -> bool {
        let wk = &mut self.wkey;
        let mem: &MemTable = self.r.mem();
        let d = self.direct.as_mut().expect("a run is open");
        let to = mem.stream_tail(wk.writing());
        if d.stream_from < to && d.w.0.marked_to(d.stream_from) {
            return true;
        }
        if mem.after & RUN_LOGGED != 0 || !d.w.0.marked_to(to) {
            return false;
        }
        if d.committed < mem.len() {
            self.wal.seq += (mem.len() - d.committed) as u64;
            d.committed = mem.len();
            d.unsynced = true;
            self.unsynced = self.unsynced.saturating_add(1);
        }
        d.stream_from = to;
        mem.set_stream_committed(to);
        d.kept_to = to;
        mem.commit(wk.writing());
        true
    }

    /// Whether the live table is a run's that has yet to be closed: of one
    /// that is open, or of one the device let nobody begin, whose writes the
    /// next commit begins it again with (`run_commit_failed`). One a `sync`
    /// handed is a seal's (`hand_tail`).
    pub(super) fn run_waits(&self) -> bool {
        let mem = self.mem();
        self.direct.is_some() || (mem.ordered && mem.committed_len() < mem.len())
    }

    /// The table of a run the device refuses held to the size a seal holds
    /// every other to, in a store that takes each write by itself
    /// (`Atomicity::Write`). The writes of a refused commit stay in it there,
    /// and the commits after it, refused too, never come to their seal: so
    /// once the table is due for one it takes no write more (`mem_handed`).
    /// The next write closes the run first, and is refused for as long as the
    /// device refuses that (`leave_cut_run`), and a commit makes the same try
    /// (`held_run_closed`).
    #[cold]
    #[inline(never)]
    pub(super) fn hold_run_writes(&mut self) {
        if !self.shared.puts_share || self.lost.is_some() || !self.run_waits() {
            return;
        }
        let threshold = self.threshold_for(self.opts.seal_idle && self.read_mode.2);
        if self.seal_is_due(threshold) {
            self.mem_handed = Some(self.r.mem().clone());
        }
    }

    /// A commit over a live table no write goes into: whether it goes on. Not
    /// over one a seal has, in which nothing is staged. A run's that takes no
    /// more writes in a store that takes each by itself (`hold_run_writes`) is
    /// closed ahead of it, as its next write would: what it holds stands, a
    /// handle may be waiting for the table this commit makes it, and a program
    /// with nothing more to write has only its commits to ask by.
    #[cold]
    #[inline(never)]
    fn held_run_closed(&mut self) -> Result<bool> {
        if !self.shared.puts_share || !self.run_waits() {
            return Ok(false);
        }
        self.close_cut_run(None)?;
        Ok(true)
    }

    /// The open run's table cut at its mark, under a kept failure
    /// (`Db::lost`): every entry of a batch whose commit failed after the
    /// run had counted it (`commit_run_batch` counts a batch before its
    /// sync, and the mark follows the sync) goes, and the run's count
    /// goes back with it, so that whatever cuts or freezes the table
    /// after -- a refused commit (`drop_staged_run`), a write that leaves
    /// the run (`leave_direct`) -- keeps nothing of the batch: a frozen
    /// table is read to its end. The table is written no more
    /// (`run_takes_no_write`), since it stays live behind the cut. The
    /// file and its writer are left alone, which under a kept failure no
    /// seal finishes, and the sequence numbers the batch took stay taken,
    /// as the file holds them: a kept store writes no frame after, and a run
    /// closed after (`leave_direct`) says by its name that it covers them.
    #[cold]
    #[inline(never)]
    pub(super) fn cut_run_at_mark(&mut self) {
        debug_assert!(self.lost.is_some(), "a kept store's run alone");
        // Under a cipher the batch's frames, staged for the log.
        self.wal.unstage();
        let mem = self.r.mem().clone();
        let n = mem.committed_len();
        if let Some(d) = self.direct.as_mut() {
            d.committed = d.committed.min(n);
        }
        self.run_takes_no_write();
        // Not where the batch went with its run (`unwrite_run_batch`), and
        // a later step failed.
        if mem.len() > n {
            self.note_dropped();
        }
        mem.truncate_entries(self.wkey.writing(), n);
        self.forget_cut_entries();
    }

    /// The writer's own forms dropped behind a cut of the live table
    /// that leaves the table standing (`cut_run_at_mark`, `cut_run_stays`,
    /// `drop_staged_run`): its scans may have filed the entries cut into
    /// its snapshot and its blocks, and the table's log is no longer than
    /// they last read it, so nothing else takes them out. What
    /// `drop_staged` drops with the table it replaces.
    #[cold]
    #[inline(never)]
    pub(super) fn forget_cut_entries(&mut self) {
        self.take_back_upkeep();
        *self.fs().scan_keys.borrow_mut() = None;
        self.fs().snap_added.borrow_mut().clear();
        self.fs().snap_stale.borrow_mut().clear();
        self.drop_blocks_for(11);
    }

    /// The batch a run's commit failed on, for `e`, taken back out of the
    /// run, and the run closed at its last commit: what `drop_staged` is to
    /// a batch of the log once the run's writer has taken some of it.
    ///
    /// The table's entries are cut at its mark, which the commit that
    /// failed never wrote (its stream is left as it lies: nothing appends to
    /// it behind this), and the run closed over what is left
    /// (`close_cut_run`), so that the next write starts a run or goes to the
    /// log. The writer cannot give a batch back -- it has hashed the batch's
    /// bytes into its rows -- so the close makes it again
    /// (`Direct::remake`). A close the device refuses, for want of room
    /// above all, is owed: the run stays as it was cut, its commits read, and
    /// the next call that needs it closed asks again.
    ///
    /// A run with no commit is removed, file and table, its file cut to no
    /// byte behind a sync first (`SegmentWriter::empty_run`), since its
    /// unlink is behind no barrier and a power cut may leave the name.
    ///
    /// A failure that is no refusal is kept by the caller (`Db::lost`), as
    /// `e`: a sync of the old writer's or its helper's that failed; a file
    /// that lacks a record a commit made, which no path leaves; the cut and
    /// its sync; the writer over the file; a seal queue that stopped.
    #[cold]
    #[inline(never)]
    pub(super) fn unwrite_run_batch(&mut self, e: &std::io::Error) -> Result<()> {
        // Under a cipher the batch's frames, staged for the log.
        self.wal.unstage();
        let mem = self.r.mem().clone();
        let n = mem.committed_len();
        let d = self
            .direct
            .as_mut()
            .expect("a run's commit failed with it open");
        // The records' sequence numbers, where the commit had taken them:
        // in the clear, since under a cipher they are the frames' own,
        // given back above.
        let seqs = if mem.after & RUN_LOGGED == 0 {
            d.committed.saturating_sub(n) as u64
        } else {
            0
        };
        if n == 0 {
            // Emptied behind a sync before its name goes: the batch may
            // be on the file whole, and an unlink no barrier covers leaves
            // the name for a power cut to bring back, where the open
            // would walk it. To no byte, as a spare file stands: a head
            // with the run's note and no record is a run to the open,
            // beside the next one, which starts at the same sequence.
            SegmentWriter::empty_run(&d.tmp)?;
            let tmp = d.tmp.clone();
            self.direct = None;
            let _ = vault::remove_file(&tmp);
            self.wal.seq -= seqs;
            self.note_dropped();
            let greatest = self.run_greatest(0);
            self.close_direct_with_room()?;
            self.max_key = greatest;
            return Ok(());
        }
        d.committed = n;
        d.remake = true;
        self.wal.seq -= seqs;
        self.cut_run_stays(n);
        match self.close_cut_run(Some(e)) {
            Err(_) if self.lost.is_none() => Ok(()),
            closed => closed,
        }
    }

    /// The open run's table cut at its first `n` entries, its last commit,
    /// and left live to be read and not written: a batch dropped from a run
    /// that is not closed here. A write would go over entries the cut left to
    /// a handle under `Isolation::Dirty` (`Slab::truncate`), so the table is
    /// marked as one handed to a seal is (`Db::mem_handed`), and its run is
    /// closed before the next write (`leave_cut_run`).
    #[cold]
    #[inline(never)]
    fn cut_run_stays(&mut self, n: usize) {
        self.note_dropped();
        let greatest = self.run_greatest(n);
        let mem = self.r.mem().clone();
        mem.truncate_entries(self.wkey.writing(), n);
        self.forget_cut_entries();
        self.max_key = greatest;
        self.mem_handed = Some(mem);
    }

    /// The start of a write over a run that is to be closed first, its table
    /// cut at its last commit (`cut_run_stays`) or at the size a seal takes it
    /// at (`hold_run_writes`): the run closed. What refuses the close refuses
    /// the write, as a commit's answer (`refuse_for_close`), and those after it
    /// until that commit without asking again (`close_refused`).
    #[cold]
    #[inline(never)]
    fn leave_cut_run(&mut self) -> bool {
        if self.close_refused() {
            return false;
        }
        match self.close_cut_run(None) {
            Ok(()) => true,
            Err(e) => {
                if self.lost.is_some() {
                    Db::drop_kept(e);
                } else {
                    self.refuse_for_close(&e);
                }
                false
            }
        }
    }

    /// A run the device has refused something closed: the one whose table was
    /// cut at its last commit for it (`cut_run_stays`), and any other whose
    /// writer was refused (`run_was_refused`). What its commits left in the
    /// table is written, its writer made again where it has hashed a dropped
    /// batch, and the run handed to a seal as any is (`close_direct`).
    ///
    /// What a seal is refused is kept (`Db::lost`), so the device is asked for
    /// the whole of what the close writes first (`run_close_writes`). Where it
    /// is room that the device lacks, as where an earlier call was refused the
    /// close, nothing of the store's but a merge, or the build of a form file,
    /// writes into what it has meanwhile: the seals in flight land before
    /// (`seals_land`), and the run's own behind it is waited for.
    ///
    /// What is refused, of this or of the writes before it, is the answer, and
    /// leaves the run to be closed by the next call; a failed sync, or a writer
    /// that cannot be made again, is kept (`Db::lost`), as `why` where the
    /// caller has a failure to answer. That run is closed by no later call: the
    /// next sync of its file may answer `Ok` over what the failed one lost, and
    /// a manifest would name a segment the device refused. It stands as it was
    /// cut, read from its table, until the store is opened again.
    #[cold]
    #[inline(never)]
    pub(super) fn close_cut_run(&mut self, why: Option<&std::io::Error>) -> Result<()> {
        // A child the store's process forked writes nothing of the parent's
        // file.
        if self.shared.forked.here() {
            return Err(forked::refusal());
        }
        if self.lost.is_some() && self.direct.as_ref().is_some_and(|d| d.remake) {
            return Err(self.answer_kept());
        }
        // Writes of a refused commit that no file has, where they stand
        // (`hold_run_writes`).
        self.commit_direct()?;
        if let Err(e) = self.run_tail_out() {
            return Err(self.run_failed(e));
        }
        if self.direct.as_ref().is_some_and(|d| d.remake) {
            if let Err(e) = self.run_writer_again() {
                return Err(self.keep(kept_answer(KEPT_RUN, why.unwrap_or(&e))));
            }
        }
        let lacks_room = why.is_none_or(|e| no_room(e).is_some());
        let _room = self.run_close_asks(lacks_room)?;
        let closed = self.close_direct_with_room();
        if self.direct.is_some() {
            return closed;
        }
        self.mem_handed = None;
        closed?;
        if lacks_room {
            self.seals_land()?;
        }
        Ok(())
    }

    /// Whether the device has refused the open run a write, so that it may
    /// refuse the run's close too, whatever it has taken since
    /// (`Direct::refused`). A write of the helper's that it refused was told to
    /// nobody where the writer then made it: the helper writes nothing after
    /// (`AlignedWriter::take_in`).
    pub(super) fn run_was_refused(&self) -> bool {
        self.direct
            .as_ref()
            .is_some_and(|d| d.refused || (d.whole && d.w.0.out.behind == 0))
    }

    /// What the close of the open run needs asked for, before anything of the
    /// run is taken: its table a place in the frozen list, and the device the
    /// room for what the close writes (`run_close_writes`), which the seals in
    /// flight have landed out of first where they are to (`land`). Under a kept
    /// failure the place alone: the device is asked so that none has to be kept,
    /// and no seal finishes a run cut under one (`cut_run_at_mark`), whose writer
    /// holds more than its table.
    #[cold]
    #[inline(never)]
    fn run_close_asks(&mut self, land: bool) -> Result<vault::Given> {
        self.run_has_room()?;
        if self.lost.is_some() {
            return Ok(None);
        }
        if land {
            self.seals_land()?;
        }
        vault::room_for(&self.dir, self.run_close_writes()?)
    }

    /// Whether the close of the open run copies its file and does not link it
    /// as its segment, the filesystem having no links, which the store's first
    /// close finds out (`name_run`). Asked under a merge's temp name of the
    /// run's own id, which no merge has and every open sweeps.
    fn run_is_copied(&self) -> bool {
        let none = &self.shared.no_links;
        if !none.load(AtomicOrdering::Relaxed) {
            let d = self.direct.as_ref().expect("a run is open");
            let probe = self.dir.join(format!("compact-{:08}.tmp", d.id));
            if vault::takes_links(&d.tmp, &probe) {
                return false;
            }
            none.store(true, AtomicOrdering::Relaxed);
        }
        true
    }

    /// Room in the frozen list for the open run's table, waited for; behind a
    /// seal queue that stopped there is none to come, and the kept failure is
    /// the answer. The first other error the wait met, a merge's say, is owed
    /// once it is over (`owe`): put back before, it would be what the wait
    /// meets next, without a park.
    fn run_has_room(&mut self) -> Result<()> {
        let mut met = None;
        while let Err(e) = self.land_seal() {
            // Without room and with the queue going on, a seal in flight holds
            // a frozen table and its landing makes room: a seal is counted out
            // only once landed, or once it has stopped the queue
            // (`Maint::stop_seals`). The wait keeps the stopped queue's failure
            // where it meets it (`Db::heard`): an error it took before the stop
            // goes round again, and the next wait meets the stop.
            self.rehold();
            let room = self.state().frozen.len() < FROZEN_CAP;
            if !room && self.lost.is_some() {
                Db::drop_kept(e);
                return Err(self.answer_kept());
            }
            met.get_or_insert(e);
            if room {
                break;
            }
        }
        if let Some(e) = met {
            self.owe(e);
        }
        Ok(())
    }

    /// Every seal in flight landed, and the ordered indexes owed of what has
    /// landed written (`Options::ords_behind`), which would go into the room a
    /// run's close asks for. A failure the store keeps is the answer, and any
    /// other, a merge's say, is owed.
    ///
    /// Not waited for once the store keeps a failure: no room is asked for under
    /// one (`run_close_asks`), and no commit writes into any.
    fn seals_land(&mut self) -> Result<()> {
        if self.lost.is_some() {
            return Ok(());
        }
        if let Err(e) = self.maint_request(MaintAsk::Seals) {
            if self.lost.is_some() {
                Db::drop_kept(e);
                return Err(self.answer_kept());
            }
            self.owe(e);
        }
        Ok(())
    }

    /// The bytes the close of the open run writes past its records, at the
    /// most: the index behind them, and where the filesystem has no links a
    /// copy of the whole beside it (`copy_run`); under a cipher the envelope
    /// alone, the run's own file being one of memory; the ordered index, whose
    /// keys are eight bytes each and whose Bloom under two; and what the
    /// manifest's slot and the log's header take, the slot what it lacks of the
    /// one written last, neither being ever cut (`manifest_write_slot`). A store
    /// of one file lays each file it makes on a boundary, and its slot has a row
    /// for each a segment may have been given since (`SLOT_ROW`), and the run's
    /// own, whose name spells the low fence of the last partition in hex
    /// (`close_run`).
    ///
    /// Of the run's commits, whatever is staged in its table behind them. One
    /// whose first commit was refused (`run_batch_stays`) has no index to write.
    pub(super) fn run_close_writes(&self) -> Result<u64> {
        let d = self.direct.as_ref().expect("a run is open");
        let mem = self.r.mem();
        let on_file = d.w.file_written();
        let whole = match d.w.finished_len_bound(Some(&StreamKeys(mem))) {
            Some(whole) => whole,
            None if d.committed == 0 => on_file,
            None => return Err(internal("a run's writer cannot say what its close writes")),
        };
        let file = |len| match self.opts.one_file {
            true => onefile::laid(len),
            false => len,
        };
        let index = whole.saturating_sub(on_file);
        let segment = if mem.after & RUN_LOGGED != 0 {
            // Its tags are a byte to every 256.
            file(whole + whole / 128)
        } else if self.run_is_copied() {
            index + file(whole)
        } else {
            index
        };
        let slot = |name: &str| vault::len(self.dir.join(name)).unwrap_or(0);
        let slots = MANIFEST_SLOTS.map(slot);
        let rows = match self.opts.one_file {
            true => {
                let segs = self.segs();
                let parts = &segs[..segs.partition_point(|s| s.level > 0)];
                let fence = parts.last().map_or(0, |s| s.lo.len());
                SLOT_ROW * segs.len() as u64 + 2 * fence as u64
            }
            false => 0,
        };
        let landing = slots[0].abs_diff(slots[1]) + rows + (64 << 10);
        Ok(segment + file(16 * d.committed as u64) + landing)
    }

    /// The open run's writer made again over its file, whose records are then
    /// the run's commits and nothing else, as the open makes one over a run
    /// a crash left (`PieceWriter::resume_run`): the old writer retired, its
    /// helper joined and the file synced through its own open, since a
    /// writeback that failed may have lost commits and the open the run goes
    /// on through is told nothing of it; and the file cut to the records the
    /// commits made, behind a sync where anything was cut
    /// (`SegmentWriter::cut_run`).
    fn run_writer_again(&mut self) -> Result<()> {
        let mut opts = Db::segment_opts(&self.opts);
        self.shared.job_buffers(&mut opts);
        let d = self.direct.as_mut().expect("a run is open");
        let run_start = d.w.0.run_start;
        d.w.0.retire()?;
        let run = SegmentWriter::cut_run(&d.tmp, d.committed)?;
        d.w = PieceWriter::resume_run(&d.tmp, None, &opts, &run, run_start)?;
        d.remake = false;
        Ok(())
    }

    /// Drop what is staged: every write since the last commit, as if none
    /// had been made. The store reads as that commit left it, to this
    /// writer as to every handle, and the next commit carries nothing of
    /// the dropped batch. A write refused in the dropped batch, for its size
    /// (`append`) or for want of memory, is forgotten with it.
    ///
    /// `Err` is a failure the store had kept for its next call, which
    /// this call answers as a commit would have; the batch is dropped all
    /// the same. Two batches cannot be dropped, and the store keeps the
    /// failure and answers no commit after it (`SyncPolicy`): one of an
    /// ordered run that cannot close for want of room behind a seal queue
    /// that stopped; and one whose drop has to have memory, which few do,
    /// and is refused it. No commit makes such a batch durable, and no read
    /// but one under `Isolation::Dirty` sees it.
    ///
    /// A store that takes each write by itself (`Atomicity::Write`) stages
    /// nothing, and this drops nothing there. Its `Err` is a commit's: of a
    /// write the store did not take, which is told here and not forgotten, or
    /// of a failure the store had kept.
    pub fn rollback(&mut self) -> crate::Result<()> {
        let _op = self.op();
        let pending = self.pending_err.take();
        let refusal = matches!(std::mem::take(&mut self.refused), Refused::Waits { .. });
        let dropped = self.drop_staged();
        if pending.is_some() {
            self.answer_unsaid();
        }
        // What waited is told before a failure the store keeps, which the next
        // call answers, as a commit tells them (`refuse_commit`): this one has
        // taken it from where any other would find it.
        let told = pending.filter(|_| !refusal || self.opts.atomicity == Atomicity::Write);
        if let Some(l) = &self.lost {
            let e = told.unwrap_or_else(|| kept_copy(l));
            self.pending_err = Some(kept_copy(l));
            return Err(crate::Error::from(e));
        }
        told.map_or(dropped, Err).map_err(crate::Error::from)
    }

    /// What is staged, dropped: the log's staging emptied
    /// (`Wal::unstage`), and the live table holding what its last commit
    /// covered and nothing else.
    ///
    /// Nothing is cut back: a table is never written again below what a
    /// reader may hold of it (`Slab::truncate`), and a handle under
    /// `Isolation::Dirty` holds every staged entry and chunk, as a probe
    /// of the index under any isolation holds an entry before it is held
    /// to its commit's count (`MemTable::get_with`). So the batch is taken
    /// out of the chains and left where it lies, which costs what the batch
    /// holds (`MemTable::unlink_staged`), every form of the table standing:
    /// a pass of the upkeep's too that a commit whose sync then failed had
    /// named the batch's own position (`hand_over_upkeep`), since the keys
    /// put back are logged past it.
    ///
    /// Otherwise a hashed table's committed writes are made again in a
    /// fresh one (`MemTable::copy_committed`), which is published in its
    /// place, the writer's forms dropped with the table they were of: for a
    /// batch that wrote over committed values where they lay, and where
    /// what dropped batches have left outweighs what the table holds
    /// (`MemTable::outweighed`) by more than may stand over the store's
    /// partitions (`hole_stands`) and no reader keeps the table the last
    /// such copy replaced; there the batch is taken out where it lies after
    /// all where the copy is refused its blocks. And for a batch that a read
    /// in progress under `Isolation::Dirty` may hold, which is taken from
    /// under none (`drop_where_it_lies`). An ordered run's table is
    /// cut to its last commit and closed, as a write the run cannot take
    /// closes it (`leave_direct`), or cut and left to be closed by the next
    /// call, where the device refuses that (`cut_run_stays`). Nothing where
    /// nothing is staged in the table.
    ///
    /// `Err` where the batch cannot be dropped, with the failure kept
    /// (`Db::lost`): see `rollback`.
    ///
    /// Where the table still holds staged writes after it -- the batch
    /// could not be dropped and the failure is kept, or a store that kept
    /// one leaves a run as it stands -- the writer's own reads are bound
    /// to the table's last commit, as a handle's are (`Reader::bind_to_commit`):
    /// what the log and a reopen hold, and every handle reads, is what the
    /// writer reads. Bound through the three words every read of the live
    /// table already compares, so no read asks anything more.
    #[cold]
    #[inline(never)]
    pub(super) fn drop_staged(&mut self) -> Result<()> {
        // In a child the store's process forked nothing is dropped: the
        // upkeep the drop touches may be out with a thread that is not
        // here, and the batch goes with the store.
        if self.shared.forked.here() {
            return Ok(());
        }
        // A store that takes each write by itself (`Atomicity::Write`) has
        // no batch: what its writer's own table holds past the last commit
        // was seen as it was made, is read on, and is the next commit's.
        if self.opts.atomicity == Atomicity::Write {
            return Ok(());
        }
        let r = self.drop_staged_now();
        let mem = self.mem();
        let left = mem.shared.is_none() && mem.log_len() > mem.committed_log();
        self.r.bind_to_commit(left);
        r
    }

    /// `drop_staged`'s work, before the writer's reads are bound.
    pub(super) fn drop_staged_now(&mut self) -> Result<()> {
        self.wal.unstage();
        if self.mem_handed.is_some() {
            return Ok(());
        }
        let mem = self.mem().clone();
        if mem.ordered {
            return self.drop_staged_run();
        }
        if mem.log_len() == mem.committed_log() {
            return Ok(());
        }
        let again =
            mem.outweighed(self.wkey.writing()) && !self.hole_stands(&mem) && self.remade_is_gone();
        // A log that cannot be given room leaves the table as it was, for
        // the copy, whose refusal is the answer.
        if !again && self.drop_where_it_lies(&mem) {
            return Ok(());
        }
        // Every other batch leaves the greatest key what it was.
        let raised = (mem.committed_log()..mem.log_len())
            .any(|i| mem.key_of(mem.entry(mem.log_at(i).0)) == self.max_key.as_slice());
        // The fresh table and its copy need blocks. Where the kernel or the
        // allocator will not give one, the batch is taken out where it lies
        // where it can be, and kept otherwise as any batch that cannot be
        // dropped is (`rollback`).
        let mut fresh = match MemTable::new(self.opts.block_shape(&self.shared.table_pool)) {
            Ok(f) => f,
            Err(_) if self.drop_where_it_lies(&mem) => return Ok(()),
            Err(e) => return Err(self.keep_lost(e)),
        };
        // The batch's table holds what the old one held: the top it was
        // made with stands.
        fresh
            .charge
            .set_room(mem.charge.top(), mem.charge.reserve());
        fresh
            .recs_bound
            .store(recs_bound(&self.opts), AtomicOrdering::Relaxed);
        let bytes = mem.copy_committed(self.wkey.writing(), &fresh, &self.r.shared.readers);
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(_) if self.drop_where_it_lies(&mem) => return Ok(()),
            Err(e) => return Err(self.keep_lost(e)),
        };
        // The writer's own tables and snapshot name the table that goes,
        // and its scans may have filed the staged writes into them. A pass
        // of the upkeep thread's gives up what it makes of them.
        raise_pass(self.bring_fs_home_to_drop());
        *self.fs().scan_keys.borrow_mut() = None;
        self.fs().snap_added.borrow_mut().clear();
        self.fs().snap_stale.borrow_mut().clear();
        self.drop_blocks_for(10);
        // The upkeep's look is forgotten with the forms, so that no publish
        // keeps the tables this makes again for it (`State::replaced`).
        self.shared
            .upkeep_lives
            .store(u64::MAX, AtomicOrdering::Relaxed);
        fresh.born = self.shared.readers.birth();
        self.set_mem(std::sync::Arc::new(fresh));
        self.remade_at = self.shared.readers.bump();
        self.mem_bytes = bytes;
        if raised {
            self.recount_max_key();
        }
        SealCounts::add(&self.shared.seal_counts.tables_remade, 1);
        self.note_dropped();
        Ok(())
    }

    /// The staged batch taken out of `mem`, the live table, where it lies
    /// (`MemTable::unlink_staged`): false, and the batch as it was, where the
    /// table's log cannot be given the room, or where a read under
    /// `Isolation::Dirty` that began before may hold the batch, which it
    /// keeps to its end; every such read from here on is of the last commit
    /// (`drop_unread`). A run is not dropped so: its
    /// entries lie as they are behind its cut, and such a read is held to
    /// those of its position. Nor is a shared table, which has no batch.
    fn drop_where_it_lies(&mut self, mem: &MemTable) -> bool {
        let readers = &self.r.shared.readers;
        let w = self.wkey.writing();
        let dropped = drop_unread(
            &mem.dropping,
            || readers.reads_staged(mem.born),
            || mem.unlink_staged(w).ok(),
        );
        let Some(greatest) = dropped else {
            return false;
        };
        if greatest.is_some_and(|k| k == self.max_key.as_slice()) {
            self.max_key_stale = true;
            self.max_key_high = true;
        }
        self.note_dropped();
        true
    }

    /// Whether the holes of the dropped batches in `mem`, with what is
    /// staged as one more, may stand though they outweigh what the table
    /// holds: a table made again drops the forms of every block of every
    /// partition, which are built once more after it, whatever little the
    /// table holds. While the entries that hold nothing are no more than
    /// a hundredth of the partitions' keys, and the holes' bytes no more
    /// than a sixteenth of the seal's threshold. Counted over every hole of
    /// the table's, so that what stands is bounded however many batches are
    /// dropped. A scan that begins at a hole of keys that follow each other
    /// walks all of it, as it would the same keys deleted.
    fn hole_stands(&mut self, mem: &MemTable) -> bool {
        let (bytes, hollow) = mem.holes_with_staged(self.wkey.writing());
        let keys: usize = self
            .state()
            .segs
            .iter()
            .filter(|s| s.level > 0)
            .map(|s| s.blob.keys())
            .sum();
        keys > 0 && hollow <= keys / HOLLOW_SHARE && bytes <= self.opts.seal_bytes / HOLE_SHARE
    }

    /// Whether no reader keeps the live table the last dropped batch had
    /// made again (`remade_at`) and would keep the one that stands now,
    /// asked where another is due: a refusal is counted
    /// (`SealWaits::remakes_put_off`). A snapshot from before the table that
    /// stands was published reaches nothing of it, and puts nothing off.
    fn remade_is_gone(&self) -> bool {
        let at = self.remade_at;
        if at == 0 || self.shared.readers.oldest_reaching(self.mem().born) >= at {
            return true;
        }
        SealCounts::add(&self.shared.seal_counts.remakes_put_off, 1);
        false
    }

    /// `max_key` counted again from what the store holds, after a batch
    /// was dropped: the dropped writes raised it, and nothing of them is
    /// in any source or in the log, so the keys they named are no bar to
    /// a run of ordered ingest -- the batch staged again in order goes to
    /// a run as it would have. The greatest key of the segments, of every
    /// frozen table and of the live one, as the open counts it
    /// (`max_key_of`): a segment's as it was opened or published
    /// (`Seg::last`), since a last key damaged since would answer a lower
    /// one, and a put of a key the store holds would go to a run.
    #[cold]
    #[inline(never)]
    pub(super) fn recount_max_key(&mut self) {
        SealCounts::add(&self.shared.seal_counts.max_key_counts, 1);
        let st = self.state();
        let mut best = Db::max_seg_key(&st.segs);
        for t in st.frozen.iter().chain(std::iter::once(&st.mem)) {
            for e in (0..t.len()).map(|i| t.entry(i)) {
                let k = t.key_of(e);
                // A key only a dropped batch wrote is in no source.
                if k > best.as_slice() && MemTable::head(e) != NO_CHUNK {
                    best = k.to_vec();
                }
            }
        }
        self.max_key = best;
        self.max_key_stale = false;
        self.max_key_high = false;
        self.max_key_short = false;
    }

    /// The open run's table takes no write from here on: no value goes
    /// into a run under an inline bound of nothing (`goes_direct`, on the
    /// test every write of a run already makes), so the next write leaves
    /// the run as a write below its greatest does (`leave_direct`), which
    /// freezes the table where the frozen list has room, and drops the
    /// write. For a store that has kept a failure (`Db::lost`), which opens no
    /// run again: a store's bound is its options', read where it opens.
    #[cold]
    #[inline(never)]
    pub(super) fn run_takes_no_write(&mut self) {
        debug_assert!(self.lost.is_some(), "a kept store's run alone");
        self.direct_inline = 0;
    }

    /// `drop_staged` for an ordered run's table: its entries past the
    /// run's last commit cut off, and the run closed over the rest, the
    /// table frozen for its seal -- or, with nothing committed, replaced
    /// by an empty one. Room for the frozen table is waited for first, as
    /// `leave_direct` waits; behind a seal queue that stopped there is
    /// none to come, and the failure is kept with the run left as it is.
    ///
    /// What the earlier commits left for a whole piece is written before the
    /// cut, and the next live table made. Where the device refuses that
    /// write, or memory a block of that table, nothing of the run was taken:
    /// the batch is cut all the same, and the run stays for the next call
    /// that needs it closed (`cut_run_stays`). A failed sync of the run's
    /// file, its writer's or its helper's, is kept.
    ///
    /// A store that has kept a failure leaves an open run's writer alone:
    /// it may hold part of a batch (`run_commit_failed`), which no commit
    /// marker covers and no later call writes, and whose entries are gone
    /// from the table already (`cut_run_at_mark`). The table drops what is
    /// staged all the same, so that a commit the kept failure refuses
    /// leaves nothing of its batch read, by the writer's own reads either,
    /// and is written no more (`run_takes_no_write`): it stays live, and a
    /// push would go over an entry the cut left to a handle that reads
    /// what is staged (`Slab::truncate`).
    #[cold]
    #[inline(never)]
    pub(super) fn drop_staged_run(&mut self) -> Result<()> {
        let committed = self.direct.as_ref().map_or(0, |d| d.committed);
        if self.mem().len() == committed {
            return Ok(());
        }
        if self.direct.is_some() {
            if self.lost.is_some() {
                self.note_dropped();
                self.run_takes_no_write();
                self.r
                    .mem()
                    .truncate_entries(self.wkey.writing(), committed);
                self.forget_cut_entries();
                return Ok(());
            }
            self.run_has_room()?;
        }
        self.lock.ask_dir();
        let mut given = None;
        let fresh = self
            .run_tail_out()
            .and_then(|()| {
                if self.run_was_refused() {
                    given = Some(self.run_close_asks(true)?);
                }
                Ok(())
            })
            .and_then(|()| self.fresh_table());
        let fresh = match fresh {
            Ok(t) => std::sync::Arc::new(t),
            // A write or a block refused took nothing of an open run.
            Err(_) if self.direct.is_some() => {
                self.cut_run_stays(committed);
                return Ok(());
            }
            Err(e) => return Err(self.keep_lost(e)),
        };
        self.note_dropped();
        let greatest = self.run_greatest(committed);
        // Which cuts the batch from the table it freezes.
        if let Err(e) = self.close_direct_under(fresh) {
            return Err(self.keep_lost(e));
        }
        self.max_key = greatest;
        if let Some(_room) = given {
            self.seals_land()?;
        }
        Ok(())
    }

    /// The greatest key the store holds once the open run is cut to its
    /// first `n` keys: the last of them, since a run's keys rise, each
    /// above every key there was, and what stood before it where none is
    /// left (`max_key_below`).
    fn run_greatest(&self, n: usize) -> Vec<u8> {
        match n.checked_sub(1) {
            Some(i) => {
                let mem = self.mem();
                mem.key_of(mem.entry(i)).to_vec()
            }
            None => self.max_key_below.clone(),
        }
    }

    /// What is staged made durable where it is going: the batch's records
    /// to the direct segment under an ordered memtable, the WAL's pending
    /// frames otherwise. What `sync` and `flush` do before anything else.
    pub(super) fn commit_staged(&mut self) -> Result<()> {
        if let Some(e) = self.pending_err.take() {
            return Err(self.refuse_commit(e));
        }
        // A stop of the seal queue the writer has not yet looked at is the
        // kept failure (`Shared::wedge`), which this `sync` or `flush`
        // answers, as every call after it does (`Db::lost`).
        if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            let e = self.keep_wedged();
            return Err(self.refuse_commit(e));
        }
        // As in `commit`: nothing is staged after a hand-off.
        if self.mem_handed.is_some() {
            return Ok(());
        }
        if self.mem().ordered {
            self.commit_direct()
        } else {
            // Under the policy, as `commit` is: a sync `Wal::commit` made
            // whatever the policy was cost a buffered drain a fdatasync of
            // the whole log before its seal began. A sync owed and not yet paid
            // -- the staged frames under `Always`, or what an `EveryN`
            // left -- is paid here; one the log holds nothing for is
            // skipped. A failed one is never owed: it is kept
            // (`Db::lost`), and this call answered it above.
            // A failure drops the batch and marks nothing, as a commit's
            // does, and the mark follows the sync where one is due
            // (`commit`).
            let staged = self.wal.staged();
            if let Err(e) = self.log_commit() {
                return Err(self.fail_staged(e));
            }
            if staged {
                self.unsynced = self.unsynced.saturating_add(1);
            }
            let due = match self.opts.sync {
                SyncPolicy::Always => true,
                SyncPolicy::EveryN(n) => self.unsynced >= n,
                SyncPolicy::Explicit | SyncPolicy::Unlogged => false,
            };
            if due
                && (self.log_unsynced()
                    || !self.loose_wals.is_empty()
                    || !self.loose_runs.is_empty()
                    || self.wal_dir_unsynced)
            {
                if let Err(e) = self.sync_wal() {
                    return Err(self.sync_failed(e));
                }
            }
            self.r.mem().commit(self.wkey.writing());
            Ok(())
        }
    }

    /// The writer's watch on a run's file, opened as the file is made
    /// (`Direct::watch`): none for a memory file. Once a run, out of the
    /// commit's line.
    #[cold]
    #[inline(never)]
    pub(super) fn run_watch(tmp: &Path, memory_file: bool) -> Result<Option<vault::Watch>> {
        if memory_file {
            return Ok(None);
        }
        vault::watch(tmp).map(Some)
    }

    /// The batch -- the ordered memtable's entries since the last commit
    /// -- written to the direct segment, opened here on the first: each
    /// key and its one value, then a commit marker, then the sync the
    /// policy asks for. The segment is their log; the WAL never sees them.
    ///
    /// A failure with a batch to commit is the batch's
    /// (`run_commit_failed`): it is not committed, and the table is not
    /// marked. A failure with nothing new for the run is of batches
    /// already committed, owed by the run's file from a `sync` or a
    /// `flush` whose write failed, and they stay owed, for the next call
    /// with nothing new to write again.
    pub(super) fn commit_direct(&mut self) -> Result<()> {
        if self.direct.as_ref().map_or(0, |d| d.committed) != self.mem().len() {
            if let Err(e) = self.commit_run_batch() {
                return Err(self.run_commit_failed(e));
            }
            return Ok(());
        }
        self.commit_run_nothing()
    }

    /// `commit_direct` with nothing new for the run's file.
    pub(super) fn commit_run_nothing(&mut self) -> Result<()> {
        // Nothing staged for the log either: a run opens only over a log
        // with nothing staged (`direct_can_open`), every write that stages
        // a frame leaves the run first (`leave_direct`), and under a
        // cipher a run's frames are staged and written inside the commit
        // of their batch (`log_run`), whose failure takes the batch back
        // out of the run or is kept (`run_commit_failed`). What a log that
        // holds its commits keeps
        // (`SyncPolicy::Explicit`) is committed batches, which a run may
        // open over: no frame of the run's, and nothing to close.
        // What the run's commits left in its table for a whole piece is
        // written by the call that needs it on the file (`run_tail_out`).
        Ok(())
    }

    /// A run's writer over its file, made here or found made ahead, with
    /// where the run stands said in the head, and the watch of the file. The
    /// writer is dropped where a step of it fails (`run_not_begun`).
    #[inline(never)]
    fn begin_run(
        &mut self,
        tmp: &Path,
        opts: &SegmentOptions,
        memory_file: bool,
    ) -> Result<(PieceWriter, Option<vault::Watch>)> {
        let mut w = PieceWriter::create(tmp, opts, 0, self.opts.inline_bytes)?;
        // Where each commit syncs, its sync has covered every block.
        if self.opts.sync != SyncPolicy::Always {
            w.set_gives_up(self.shared.table_pool.0.clone());
        }
        let watch = Db::run_watch(tmp, memory_file)?;
        w.0.out.fault |= std::mem::take(&mut self.run_fault_open);
        // Where the run stands in the history: its records take the
        // sequence numbers from here, one each, as they commit. And
        // whether everything before it is behind a sync as it begins
        // -- nothing in the log unsynced, no file of the log or run
        // that closed loose, no name owed a barrier -- which is what
        // a sync by policy would find nothing to do for: the open
        // refuses a gap before a run that says so (`RUN_NOTE_CHAINED`).
        let chained = !self.owes_sync();
        w.set_run_start(self.wal.seq, chained, self.run_seed)?;
        // The table keeps the keys; the writer counts them and the
        // close reads them from there.
        w.set_deferred_keys()?;
        w.set_marks(true);
        Ok((w, watch))
    }

    /// `begin_run` failed: the file it made taken back, since no run is
    /// open to close over it, and the failure answered. A file that took
    /// bytes is emptied behind a sync before its name goes, as a run with
    /// nothing committed is (`unwrite_run_batch`): a head that says where
    /// the run starts is a run to the open, beside the next one, which
    /// starts at the same sequence. One that cannot be is kept.
    #[cold]
    #[inline(never)]
    pub(super) fn run_not_begun(&mut self, tmp: &Path, e: std::io::Error) -> std::io::Error {
        let bytes = match vault::len(tmp) {
            Ok(n) => n > 0,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        };
        if bytes {
            if let Err(e) = SegmentWriter::empty_run(tmp) {
                return self.keep_lost(e);
            }
        }
        let _ = vault::remove_file(tmp);
        e
    }

    /// `commit_direct` with a batch for the run's file.
    #[inline(always)]
    pub(super) fn commit_run_batch(&mut self) -> Result<()> {
        // A failure the run's helper met is kept from here, as one of the
        // log's is, before a byte of the batch is written.
        if self.direct.as_ref().is_some_and(|d| d.w.0.helper_told()) {
            return Err(self.run_helper_failed());
        }
        if self.direct.is_none() {
            // In the file made ahead where it is ready (`Options::run_spare`):
            // its name is behind a directory sync already, so the run asks
            // for no barrier of its own, and the writer below opens the
            // file it finds, empty, where it would have made one. The id
            // was reserved as the run before began, and the next run's is
            // reserved here, for the segment work to make the file of.
            let (id, tmp, named) = if self.opts.run_spare {
                let next = self.shared.next_seg.fetch_add(1, AtomicOrdering::Relaxed);
                let was = std::mem::replace(&mut *self.shared.run_spare(), RunSpare::Wanted(next));
                match was {
                    RunSpare::Ready(id) => {
                        SealCounts::add(&self.shared.seal_counts.run_spares, 1);
                        (id, Db::direct_tmp(&self.dir, id), true)
                    }
                    RunSpare::Wanted(id) | RunSpare::Made(id) | RunSpare::Failed(id) => {
                        let tmp = Db::direct_tmp(&self.dir, id);
                        let _ = vault::remove_file(&tmp);
                        (id, tmp, false)
                    }
                    // A store opened without the option holds no
                    // reservation; none is made for one.
                    RunSpare::Off => {
                        let tmp = Db::direct_tmp(&self.dir, next);
                        let _ = vault::remove_file(&tmp);
                        *self.shared.run_spare() = RunSpare::Off;
                        (next, tmp, false)
                    }
                }
            } else {
                let id = self.shared.next_seg.fetch_add(1, AtomicOrdering::Relaxed);
                let tmp = Db::direct_tmp(&self.dir, id);
                let _ = vault::remove_file(&tmp);
                (id, tmp, false)
            };
            let mut opts = Db::segment_opts(&self.opts);
            self.shared.job_buffers(&mut opts);
            // A run whose file is a memory file until its envelope has no
            // file to watch.
            let memory_file = self.r.mem().after & RUN_LOGGED != 0;
            // Whole pieces are the helper's to write, which on one processor
            // would write each in the way of a commit; one is written while
            // the next fills, so what is held is two of them at the least.
            let whole = self.opts.held_runs_whole
                && self.opts.sync.by_hand()
                && !memory_file
                && self.opts.wal_hold_bytes >= 2 * opts.write_piece.max(HELD_RUN_PIECE)
                && crate::bytes::processors() > 1;
            if whole && opts.write_piece >= SegmentOptions::default().write_piece {
                opts.write_piece = opts.write_piece.max(HELD_RUN_PIECE);
            }
            let (mut w, watch) = match self.begin_run(&tmp, &opts, memory_file) {
                Ok(made) => made,
                Err(e) => return Err(self.run_not_begun(&tmp, e)),
            };
            let whole = whole && w.set_behind(self.opts.wal_hold_bytes as u64);
            self.direct = Some(Direct {
                w,
                tmp,
                id,
                committed: 0,
                stream_from: 0,
                logged: 0,
                payload_from: 0,
                unsynced: false,
                // A logged run's file is a memory file until its envelope,
                // with no name in the directory to make durable.
                named: named || memory_file,
                watch,
                whole,
                kept_to: 0,
                remake: false,
                refused: false,
            });
        }
        // Borrowed, the table and the store's shared half: the commit
        // publishes nothing, so the state the operation is pinned in holds
        // both for its length, and a clone of each was two locked
        // increments and two decrements a commit for the borrow checker.
        let mem: &MemTable = self.r.mem();
        let map_bytes = match self.opts.direct_map_bytes() {
            0 => (self.opts.seal_bytes * 2).max(1 << 20),
            n => n,
        };
        let shared: &Shared = &self.r.shared;
        let wk = &mut self.wkey;
        let d = self.direct.as_mut().expect("opened above");
        let after = mem.after;
        if mem.recycle && d.committed == 0 {
            // The table reads its committed values in blocks given up
            // through the run's file from here on; the mapping starts at
            // twice the run's allowance and grows with the file. Of the
            // run's first batch, which may be a run begun again over the
            // table (`run_commit_failed`).
            mem.set_run(
                wk.writing(),
                RunMap::open(&d.tmp, map_bytes)?,
                &shared.readers,
            );
        }
        debug_assert!(mem.stream, "a direct run's table is its stream");
        // The file's bytes the table's mapping of it covers.
        let mut mapped = 0;
        {
            // The records are in the table's stream already, laid out as
            // the file takes them: the writer accounts for each and the
            // batch goes to the file from the arena, its marker behind it.
            if d.committed == 0 && d.stream_from == 0 {
                d.w.set_stream_source(self.r.mem().clone());
                d.payload_from = 0;
            }
            // The marker's place, behind the batch's records, before the
            // writer takes any of them: a block refused there refuses the
            // commit with the run as the last one left it
            // (`run_commit_failed`).
            let arena = mem.stream_arena();
            let to = match arena.reserve_contig(wk.writing(), DIRECT_MARK_LEN) {
                Ok(to) => to,
                Err(e) => arena.mark_past_end(wk.writing(), DIRECT_MARK_LEN, e)?,
            };
            if d.w.3 {
                // The batch at once: its records lie one after another in
                // the stream from where the last commit's marker ended,
                // each key above the last.
                let (a, b) = (d.committed, mem.len());
                let payload = mem.stream_payload() - d.payload_from;
                let first = mem.entry(a);
                let last = mem.entry(b - 1);
                #[cfg(debug_assertions)]
                {
                    let (mut bytes, mut pay) = (0usize, 0u64);
                    for i in a..b {
                        let e = mem.entry(i);
                        let (rec_len, _, vlen) = mem.stream_record_shape(e);
                        bytes += rec_len;
                        pay += (e.key_len() + vlen) as u64;
                        debug_assert!(
                            i == a || mem.key_of(mem.entry(i - 1)) < mem.key_of(e),
                            "a direct run's batch holds its keys in increasing order"
                        );
                    }
                    debug_assert_eq!(
                        (bytes, pay),
                        (to - d.stream_from, payload),
                        "a batch's records are the stream from the last marker, and their bytes"
                    );
                }
                d.w.put_encoded_run(
                    mem.key_of(first),
                    mem.key_of(last),
                    b - a,
                    to - d.stream_from,
                    payload,
                )?;
                d.payload_from = mem.stream_payload();
            } else {
                for i in d.committed..mem.len() {
                    let e = mem.entry(i);
                    let (rec_len, _, vlen) = mem.stream_record_shape(e);
                    d.w.put_encoded(mem.key_of(e), rec_len, vlen)?;
                }
            }
            d.w.stream_out(d.stream_from, to)?;
            #[cfg(debug_assertions)]
            mem.uncut();
            d.w.mark_stream(arena, to)?;
            d.stream_from = to + DIRECT_MARK_LEN;
            mem.set_stream_committed(d.stream_from);
            if mem.recycle {
                // The run's mapping grown over the file, whose records are
                // read through it once their blocks are given up.
                if let Some(base) = d.w.stream_base() {
                    mem.set_stream_base(base);
                    mapped = d.w.file_written();
                    grow_run_map(wk.writing(), mem, &d.tmp, mapped, shared)?;
                }
            }
        }
        // The batch's records take their sequence numbers: one a key, as
        // a WAL record takes one, so that what is written after the run
        // stands past it by exactly what the run holds, and a run a crash
        // left short of that is found short by arithmetic (`Db::open`).
        // Under a cipher the run's records are frames of the log as well
        // (`log_run`), which take their numbers as they are staged.
        let entries = mem.len();
        if after & RUN_LOGGED == 0 {
            self.wal.seq += (entries - d.committed) as u64;
        }
        d.committed = entries;
        d.unsynced = true;
        self.unsynced = self.unsynced.saturating_add(1);
        let due = match self.r.opts.sync {
            SyncPolicy::Always => true,
            SyncPolicy::EveryN(n) => self.unsynced >= n,
            SyncPolicy::Explicit | SyncPolicy::Unlogged => false,
        };
        if due {
            if after & RUN_LOGGED != 0 {
                // Under a cipher the run's file is a memory file, and the
                // batch's durability is its frames' in the log, written and
                // synced behind them below (`log_run`), where the count of
                // unsynced commits starts again too (`sync_wal`).
                if let Err(e) = d.w.sync() {
                    return Err(self.run_failed(e));
                }
            } else {
                // What the policy acknowledges here is every commit so far,
                // so whatever was written before this run and left unsynced
                // -- the log's frames, a run that closed loose -- is synced
                // first; nothing, under a policy that syncs every commit. A
                // log sync that fails is the commit's failure, with
                // nothing of the run synced and the batch not committed
                // (`run_commit_failed`).
                if self.owes_sync() {
                    self.sync_wal()?;
                }
                self.sync_run()?;
                self.unsynced = 0;
            }
        }
        // Borrowed again: the syncs above take the store whole.
        let d = self.direct.as_mut().expect("opened above");
        if d.whole {
            // Held, as the log holds the commits written through it under this
            // policy, until their write piece is whole; past every step of
            // the commit that can fail.
            d.kept_to = d.stream_from;
        } else if !due {
            // Written: a commit that returned is on its file, as a commit to
            // the WAL is on the log, and a process's death takes nothing
            // acknowledged. The records waited in the writer's buffer for a
            // whole write piece once, up to a megabyte of commits a kill took
            // with it, where the comparators' unsynced commits and this
            // engine's own through the WAL lost none.
            d.w.write_out()?;
        }
        // Under a cipher the batch's frames go to the log, synced where
        // the policy says, before the table's mark: one test for a run
        // with nothing after its commit, which is the run of a plain
        // store with its values copied.
        if after != 0 && after & RUN_LOGGED != 0 {
            let mem = self.r.mem().clone();
            self.log_run(&mem, due)?;
        }
        // The mark, behind every write and sync the commit makes: a
        // handle reads the batch once the commit has done what its policy
        // promises of it, and never a batch whose commit failed
        // (`Db::commit`). It stood before the sync, so a batch whose sync
        // failed was read by every handle.
        let mem: &MemTable = self.r.mem();
        mem.commit(self.wkey.writing());
        if mapped > 0 {
            // The blocks the device has taken whole given up, their records
            // read through the run's mapping from here on: its length
            // published first, so a reader that finds a block gone finds
            // the bytes. A reader is given bytes from memory, or from a
            // file whose sync, or whose waited-for writeback, has returned
            // `Ok`: a page the device refuses is clean and may leave the
            // cache, and a block given up above it was its records' other
            // copy. And only of a batch that is
            // committed: a failure cuts the file back to the commit before
            // (`unwrite_run_batch`), and a reader of the batch staged reads
            // it in its blocks.
            let shared: &Shared = &self.r.shared;
            let d = self.direct.as_ref().expect("opened above");
            let held = if due {
                // The sync above returned, over all the file held.
                debug_assert!(mapped <= d.w.file_taken());
                mapped
            } else {
                // Never back, where the helper's extent no longer counts.
                let gone = mem.run_flushed.load(AtomicOrdering::Relaxed);
                mapped.min(d.w.file_taken()).max(gone)
            };
            mem.set_run_flushed(held);
            let n = mem.recycle_stream(self.wkey.writing(), held, &shared.readers);
            shared
                .stream_recycled
                .fetch_add(n as u64, AtomicOrdering::Relaxed);
        }
        Ok(())
    }

    /// A commit of an ordered run under a cipher, made durable: the
    /// batch's records as frames in the log, sealed and written as any
    /// commit's are, and synced where the policy says (`due`). A failure
    /// is the commit's (`run_commit_failed`): of a write that was put back,
    /// answered once with the batch taken back out of the run, and of a
    /// sync, kept.
    ///
    /// A plain store's run is its own log: its file is in the directory
    /// from its first record, a commit is a marker and a sync of that
    /// file, and an open that finds it walks it to its last marker.
    /// Under a cipher the run's file is a memory file until the run
    /// closes and its segment has an envelope, so a commit synced there
    /// is synced nowhere. The run is kept all the same -- the ordered
    /// table, its records laid out once as the segment takes them, a
    /// close that composes a trailer where a seal sorts and writes a
    /// table -- and the log carries what the run's file cannot: its
    /// frames are covered by the sequence the run's segment is named at
    /// (`close_run`), and retire behind the manifest that names it, as a
    /// seal's do. A crash before that replays them.
    ///
    /// Before the table's mark: a reader sees the batch once the log
    /// holds it, synced where the policy syncs, as it sees a plain run's
    /// once its file does (`commit_direct`).
    #[cold]
    #[inline(never)]
    pub(super) fn log_run(&mut self, mem: &MemTable, due: bool) -> Result<()> {
        let from = match self.direct.as_mut() {
            Some(d) => std::mem::replace(&mut d.logged, mem.len()),
            None => return Ok(()),
        };
        for i in from..mem.len() {
            let e = mem.entry(i);
            self.wal
                .append(mem.key_of(e), mem.value_at(MemTable::head(e) as usize));
        }
        // As any commit's batch: under a log that holds its commits
        // (`SyncPolicy::Explicit`) held, and with no frames numbered only.
        self.log_commit()?;
        let runs = &self.shared.runs;
        if from == 0 {
            runs[0].fetch_add(1, AtomicOrdering::Relaxed);
        }
        runs[1].fetch_add(1, AtomicOrdering::Relaxed);
        if due {
            self.sync_wal()?;
        }
        self.rotate_wal_by_size();
        Ok(())
    }

    /// The open run's file synced, and the directory's entry for its temp
    /// name behind a barrier once: what a sync by policy is to the run in
    /// progress. A sync of a file promises the file and not the entry that
    /// names it, and a run whose name a machine's crash took is every
    /// commit of the run gone, acknowledged or not, so the first sync that
    /// acknowledges one makes the name durable as a rotation makes its new
    /// log file's (`rotate_wal_as`). The file first: its sync forces the
    /// journal commit that carries the entry on the filesystems the store
    /// is run on, and the directory's fsync after it is then a flush of
    /// the device with nothing to write -- a fifth of a millisecond on the
    /// disk this was priced on, once a run, a thirtieth of a durable
    /// ordered load of ten thousand keys in ten commits and nothing that
    /// resolves from a hundred thousand. It was added with the runs'
    /// sequence numbers, taken out for that thirtieth and put back: the
    /// price is the smallest rung's, and what it buys is a durable commit
    /// that rests on what POSIX says of a directory and not on what two
    /// filesystems happen to do. A store whose commits never sync owes
    /// the name to nothing, and its landings' directory fsyncs carry it.
    #[inline(never)]
    pub(super) fn sync_run(&mut self) -> Result<()> {
        // What the run's word and its markers say of this sync, an open holds
        // of everything before the run (`run_left`).
        debug_assert!(
            self.direct.is_none() || !self.owes_sync(),
            "a run is synced behind everything written before it"
        );
        let Some(d) = self.direct.as_mut() else {
            return Ok(());
        };
        // Under a cipher nothing here waits for the device: the file is one
        // of memory, whose name nothing is owed.
        if d.unsynced {
            if let Err(e) = d.w.sync() {
                return Err(self.run_failed(e));
            }
            d.unsynced = false;
            if !d.w.0.said_synced {
                if let Err(e) = d.w.0.say_synced() {
                    // The sync is owed still, and the next says it.
                    d.unsynced = true;
                    return Err(self.run_failed(e));
                }
            }
        }
        let Some(d) = self.direct.as_ref() else {
            return Ok(());
        };
        if !d.named {
            self.dir_barrier()?;
            SealCounts::add(&self.shared.seal_counts.run_names, 1);
        }
        Ok(())
    }

    /// The failure the open run's helper stored, kept (`run_failed`).
    #[cold]
    #[inline(never)]
    fn run_helper_failed(&mut self) -> std::io::Error {
        let d = self.direct.as_mut().expect("the caller found its helper");
        let e = d.w.0.helper_failed().expect("the caller found its failure");
        self.run_failed(e)
    }

    /// A failed sync of the run's file: a write's failure is the answer,
    /// the failure of the commit whose batch it was to write
    /// (`run_commit_failed`); an fdatasync's, the writer's
    /// or its helper's, is kept (`Db::lost`), since no later sync of the
    /// file is one the device's answer can be trusted for.
    #[cold]
    #[inline(never)]
    pub(super) fn run_failed(&mut self, e: std::io::Error) -> std::io::Error {
        if self.direct.as_ref().is_some_and(|d| d.w.0.sync_lost()) {
            return self.keep_lost(e);
        }
        if let Some(d) = self.direct.as_mut() {
            d.refused = true;
        }
        e
    }

    /// What the open run's commits left in the table, for a whole write piece
    /// (`Options::held_runs_whole`) or refused their own write
    /// (`run_batch_stays`), written to its file, unsynced: ahead of the run's
    /// close (`close_run`), and where the store is dropped. Nothing for a run
    /// whose commits have written themselves out, or for none. A write the
    /// device refuses leaves the run as it stood, its commits in the table
    /// and the bytes owed, for the next call to write again. Refused in a
    /// child the store's process forked, where the file is the parent's and a
    /// piece asked for is its helper's, which is not here to wait for
    /// (`db::forked`). In line, so that a run that holds nothing is asked by
    /// two compares and no call.
    #[inline(always)]
    pub(super) fn run_tail_out(&mut self) -> Result<()> {
        match self.direct.as_mut().filter(|d| d.kept_to > 0) {
            Some(_) if self.r.shared.forked.here() => Err(forked::refusal()),
            Some(d) => {
                let out = d.w.write_out();
                d.refused |= out.is_err();
                out
            }
            None => Ok(()),
        }
    }

    /// The direct run closed: its segment finished, indexed and linked
    /// under a piece's name on the seal thread, with the ordered memtable
    /// frozen for reads until the join publishes it, as a seal's is. It
    /// joins as a piece over the last range -- above every partition's
    /// last key by construction -- for promotion to take by rename when
    /// the range is due, as it takes a seal's piece: the seal's rule is
    /// the only one. The temp name stays linked until the manifest names
    /// the segment, since a name the manifest lacks is swept at open and
    /// the temp name is what recovery reads. Nothing rotates: the run has
    /// no WAL frames, and its name covers the sequence so far so that the
    /// frames of what follows replay.
    ///
    /// Room for the run's table is waited for first, before anything of the
    /// run is taken: refused -- the frozen list full behind a seal queue
    /// that stopped -- the run stays open and its table live, and the error
    /// is the answer. The first version took the run and then waited, and
    /// a refusal dropped the run's writer with its table still live.
    pub(super) fn close_direct(&mut self) -> Result<()> {
        if self.direct.is_some() {
            self.land_seal()?;
        }
        self.close_direct_with_room()
    }

    /// `close_direct` once the frozen list has room for the run's table.
    pub(super) fn close_direct_with_room(&mut self) -> Result<()> {
        self.lock.ask_dir();
        // The fresh live table made first, so a block refused leaves the
        // run and its table as they stand.
        let fresh = std::sync::Arc::new(self.fresh_table()?);
        self.close_direct_under(fresh)
    }

    /// `close_direct_with_room` under `fresh`, the live table the writer
    /// made for it. A run forming with nothing committed has no file and
    /// nothing to close: its table is replaced by the fresh one; a closed
    /// run's table is frozen under it, what the run has not committed cut
    /// from it at the freeze: the caller has it in `fresh`, drops it, or has
    /// none. Nothing past the run's tail, which is written first, can be
    /// refused before the table is frozen.
    pub(super) fn close_direct_under(&mut self, fresh: std::sync::Arc<MemTable>) -> Result<()> {
        self.run_tail_out()?;
        self.take_back_upkeep();
        *self.fs().scan_keys.borrow_mut() = None;
        self.fs().snap_added.borrow_mut().clear();
        self.drop_blocks_for(4);
        self.mem_bytes = 0;
        let Some(d) = self.direct.take() else {
            self.set_mem(fresh);
            return Ok(());
        };
        let mut left = Leaving::cut(self.r.mem().clone(), self.wkey.writing(), d.committed);
        #[cfg(test)]
        super::dirty::look(super::dirty::At::RunCut);
        let table = self.freeze_under(fresh);
        left.0 = None;
        self.close_run(d, table)
    }

    /// The direct run `d` -- `table`'s records, committed to its segment
    /// -- closed on the seal thread and handed to the segment work; the
    /// second half of `close_direct`, and of `hand_tail` for an ordered
    /// table handed without a freeze.
    ///
    /// The run's records are on its file before it is handed over: every
    /// commit writes its batch there (`commit_direct`), or the caller what
    /// the commits left for a whole piece (`run_tail_out`). They waited in the
    /// writer's buffer for a whole write piece once, and a run that closed
    /// was handed to its seal with its last commits still there, for the
    /// seal's thread to write with the trailer, while this thread went on
    /// into the next run and its first whole piece reached its own file
    /// first. A process that died between the two left the closed run's
    /// file short of its last commits beside a newer run holding later
    /// ones, and the open recovered both: acknowledged batches gone from
    /// the middle of the history, which no policy allows (`SyncPolicy`:
    /// an unsynced tail is lost whole and never served in part).
    ///
    /// A machine's crash can still take the end of a run no sync covered
    /// and keep what was written after it, so a run that closes so is
    /// noted loose (`LooseRun`) for the next sync by policy, and the
    /// frames that follow it start a file whose header says a run was
    /// left so (`wal_after_loose_run`): the open then ends the history at
    /// the run's lost end. Not at a drain, which answers only once the run
    /// is durable, by its segment or by its own file, and writes nothing
    /// meanwhile.
    pub(super) fn close_run(&mut self, d: Direct, table: std::sync::Arc<MemTable>) -> Result<()> {
        debug_assert_eq!(table.len(), d.committed, "a run closes between batches");
        // Behind a kept failure the writer may hold the batch that failed,
        // which is nobody's to write.
        debug_assert!(
            self.lost.is_some() || d.w.0.out.stream_held() == 0,
            "a run is handed over with its commits on its file"
        );
        // The landings' notes of the runs before this one: a store fed by
        // runs alone rotates no log, which is the other place they are taken,
        // and kept a name for each run of its life. This run is handed over
        // after, so no note of its own is taken here.
        self.forget_retired();
        // Loose where a commit of the run is unsynced, and where its temp
        // name is behind no barrier, which after a sync of the file is a
        // barrier that failed: either way a machine's crash may take the
        // run, and the next sync by policy owes it (`sync_wal`). A drain
        // owes it nothing while it succeeds, since it answers behind the
        // run's durable landing, or once its own sync and barrier have made
        // the run durable (`drain_run_covered`); the run is kept aside for
        // the one that fails (`drain_run`).
        // A logged run is never loose: its commits are frames of the log,
        // which the next sync by policy covers, and its file is a memory
        // file until its envelope (`log_run`).
        let logged = table.after & RUN_LOGGED != 0;
        let mut d = d;
        let mut watch = d.watch.take();
        let owed = if !logged && (d.unsynced || !d.named) {
            match watch.take() {
                Some(file) => Some(LooseRun {
                    tmp: d.tmp.clone(),
                    file,
                    named: d.named,
                    failed: None,
                    helper: d.w.0.helper_word(),
                }),
                None => {
                    debug_assert!(
                        false,
                        "a run in the clear is watched from its file's making"
                    );
                    // Watched late, it may answer `Ok` over a failure told
                    // before: the run's writer's, which the store keeps
                    // (`Db::lost`), or its helper's, which `helper` holds.
                    // Where even that open fails, the store's durability is
                    // lost too.
                    match vault::watch(&d.tmp) {
                        Ok(file) => Some(LooseRun {
                            tmp: d.tmp.clone(),
                            file,
                            named: d.named,
                            failed: None,
                            helper: d.w.0.helper_word(),
                        }),
                        Err(e) => {
                            let _ = self.keep_lost(e);
                            None
                        }
                    }
                }
            }
        } else {
            None
        };
        // Synced, for the close readable on the writer
        // (`Options::close_readable_inline`): never a logged run's, whose
        // envelope is the seal thread's to write.
        let synced = !logged && owed.is_none();
        let loose = if self.draining {
            self.drain_run = owed;
            None
        } else {
            owed
        };
        let end_seq = self.wal.seq;
        self.wal.note_place();
        // First, since it moves the held state to the latest, and the name
        // below is cut against the same state.
        let first_partition = self.seals_first_partition();
        let np = self.segs().partition_point(|s| s.level > 0);
        // The piece is laid over the last partition, which holds the run's
        // keys only from its low fence up (`run_opens_at`).
        debug_assert!(
            np == 0
                || table.is_empty()
                || table.key_of(table.entry(0)) >= self.segs()[np - 1].lo.as_slice()
                || self.opts.run_opens_below_fence(),
            "a run's piece laid over the last partition holds a key below its fence"
        );
        let name = if np == 0 {
            Db::seg_name(d.id, end_seq)
        } else {
            format!(
                "pcs-{:08}-{:016}-{}-.sup",
                d.id,
                end_seq,
                fence_hex(&self.segs()[np - 1].lo)
            )
        };
        let dir = self.dir.clone();
        let tmp = d.tmp;
        let w = d.w;
        let inline_readable = self.draining && self.opts.close_readable_inline() && synced && w.3;
        // The records' sync a drain makes on this thread (below), through
        // the run's own open of its file, taken at the file's making
        // (`Db::run_watch`): the run's watch, or where the run is owed a
        // sync the same watch kept for the drain (`drain_run`). Never
        // through the run writer's description, which the seal thread
        // syncs: a writeback error is told once to a description, and
        // either thread could take it from the other. A logged run's file
        // is a memory file, with no watch and nothing a sync makes
        // durable: it has no presync.
        let presync = (self.draining && !inline_readable && !logged).then(|| w.file_written());
        // Whether that sync, with the barrier the run's name may owe, is all
        // that keeps the drain from its early answer: the seal's phases are
        // then the ask's to take (`SealJob::early_hint`). What the log may
        // owe beside them is asked where the drain is answered
        // (`Db::flush_drain`). A drain that finds a seal in flight or a
        // segment in the store waits for its landings: it owes a merge or
        // a promotion past them, which an early answer would leave undone.
        let answers =
            presync.is_some() && self.drain_early && first_partition && self.pays_beside();
        let limit = self.partition_limit();
        // A seal the close can name the store's first partition before
        // its finish, by an upper bound on the finished file's length,
        // composes no Bloom: a partition's open takes none. Any other is
        // named after the finish as before, with its Bloom.
        // The bound is taken in every checked build as well, and the
        // finished file held to it.
        let partition_ahead = move |w: &PieceWriter, src: Option<&StreamKeys<'_>>, tombs: bool| {
            let wanted = first_partition && !tombs;
            let bound = (wanted || cfg!(debug_assertions))
                .then(|| w.finished_len_bound(src))
                .flatten();
            (wanted && bound.is_some_and(|b| b <= limit), bound)
        };
        let (id, seq) = (d.id, end_seq);
        let retiring = tmp.clone();
        let shared = self.shared.clone();
        let keys = table.clone();
        if inline_readable {
            // The seal registered and its thread spawned first, waiting
            // for the files to sync; the close up to the link on
            // this thread, which waits for the drain anyway
            // (`Options::close_readable_inline`). The run's commits are
            // synced, so it owes no records' sync, and the seal's fsync
            // covers the trailer. The holds a test sets are taken where
            // the seal thread took them: the landing's before the finish,
            // the durable one past the readable signal.
            let wals = std::mem::take(&mut self.closed_wals);
            type Fact = Option<(BlockedBloom, Tombs)>;
            type Synced = Result<(vault::File, Option<OrdAhead>, Vec<String>, Fact)>;
            let (tx, rx) = std::sync::mpsc::sync_channel::<Synced>(1);
            let job = {
                let shared = shared.clone();
                move |readable: &SealReadable| -> Result<Vec<String>> {
                    let (seg, ordf, names, fact) = rx.recv().map_err(|_| {
                        std::io::Error::other("the writer's close of the run went away")
                    })??;
                    seal_placed(&shared, readable, &names, vec![fact]);
                    if shared.fail_seal_sync.load(AtomicOrdering::Relaxed)
                        && shared.fail_seal_sync.swap(false, AtomicOrdering::AcqRel)
                    {
                        // The run's file, which the writer's watch on it
                        // hears of as it would a real failure's
                        // (`vault::mark_failed`).
                        vault::mark_failed(&seg);
                        return Err(err("a test failed this seal's fsync"));
                    }
                    sync_landing(vec![(seg, ordf)], || shared.drain_steps.stamp(7))?;
                    // To readers once synced, as a seal's job gives its
                    // pieces.
                    seal_readable(&shared, readable);
                    Ok(names)
                }
            };
            // The early answer the flush will ask for, as it asks it: the
            // run's own close owes nothing (`drain_run`, kept for a run
            // owed a sync, is clear for this one).
            self.hand_early = self.drain_early && !self.owes_sync();
            self.hand_seal(job, table, wals, Some(retiring), false)?;
            self.shared.drain_steps.stamp(1);
            let closed = (|| -> Synced {
                seal_hold_wait(&shared, SEAL_HOLD_LANDING);
                shared.drain_steps.stamp(2);
                let tombs = w.tombs();
                let src = StreamKeys(&keys);
                let (ahead, bound) = partition_ahead(&w, Some(&src), tombs);
                let (seg, ord, fact) = w
                    .finish_unsynced_from(&src, !ahead)
                    .map_err(|e| vault::context(e, "direct finish"))?;
                // The facts in the index as the seal's finish puts them.
                let ord = if shared.index_facts {
                    ord_with_facts(ord, fact.as_ref(), &seg)?
                } else {
                    ord
                };
                shared.drain_steps.stamp(3);
                debug_assert!(
                    bound.is_none_or(|b| vault::len(&tmp).is_ok_and(|n| n <= b)),
                    "a finished file within its bound"
                );
                if ahead {
                    SealCounts::add(&shared.seal_counts.blooms_left, 1);
                }
                let name = if ahead || (first_partition && !tombs && vault::len(&tmp)? <= limit) {
                    debug_assert!(
                        !ahead || vault::len(&tmp).is_ok_and(|n| n <= limit),
                        "a seal named ahead is within the partition's limit"
                    );
                    Db::first_partition_name(id, seq)
                } else {
                    name
                };
                let ordf = shared.home(&dir).land_ord(&name, &ord)?;
                shared.drain_steps.stamp(4);
                Db::name_run(&dir, id, &tmp, &name, Some(&shared.no_links))?;
                shared.drain_steps.stamp(5);
                shared.drain_steps.stamp(6);
                SealCounts::add(&shared.seal_counts.closes_inline, 1);
                Ok((seg, ordf, vec![name], fact))
            })();
            // The seal thread takes the error as its answer where the
            // close failed, as it took the finish's own.
            let _ = tx.send(closed);
            return Ok(());
        }
        // The finish: the trailer composed and written, the Bloom and the
        // ordered index with it, from the table where the writer kept no
        // key copies and from its own copies otherwise, on the seal thread.
        let finish = {
            let shared = shared.clone();
            move |w: PieceWriter, keys: &MemTable| {
                shared.drain_steps.stamp(2);
                let tombs = w.tombs();
                let src = StreamKeys(keys);
                let (ahead, bound) = partition_ahead(&w, w.3.then_some(&src), tombs);
                let (seg, ord, fact) = if w.3 {
                    w.finish_unsynced_from(&src, !ahead)
                        .map_err(|e| vault::context(e, "direct finish"))?
                } else {
                    let fact = if ahead { None } else { w.landing_facts() };
                    let (seg, ord) = w
                        .finish_unsynced()
                        .map_err(|e| vault::context(e, "direct finish"))?;
                    (seg, ord, fact)
                };
                let ord = if shared.index_facts {
                    ord_with_facts(ord, fact.as_ref(), &seg)?
                } else {
                    ord
                };
                shared.drain_steps.stamp(3);
                debug_assert!(
                    bound.is_none_or(|b| seg.len().is_ok_and(|n| n <= b)),
                    "a finished file within its bound"
                );
                if ahead {
                    SealCounts::add(&shared.seal_counts.blooms_left, 1);
                }
                Ok::<_, std::io::Error>((tombs, ahead, seg, ord, fact))
            }
        };
        // The rest, on the seal thread: the ordered index, the link, the
        // fsyncs and the readable signal.
        let after = {
            let shared = shared.clone();
            move |readable: &SealReadable, done: Result<DirectFinished>| -> Result<Vec<String>> {
                let (tombs, ahead, seg, ord, fact) = done?;
                let name = if ahead || (first_partition && !tombs && vault::len(&tmp)? <= limit) {
                    debug_assert!(
                        !ahead || vault::len(&tmp).is_ok_and(|n| n <= limit),
                        "a seal named ahead is within the partition's limit"
                    );
                    Db::first_partition_name(id, seq)
                } else {
                    name
                };
                let ordf = shared.home(&dir).land_ord(&name, &ord)?;
                shared.drain_steps.stamp(4);
                Db::name_run(&dir, id, &tmp, &name, Some(&shared.no_links))?;
                shared.drain_steps.stamp(5);
                let names = vec![name];
                shared.drain_steps.stamp(6);
                seal_placed(&shared, readable, &names, vec![fact]);
                // Under a cipher the run's file is a memory file and the
                // syncs below are of nothing: what makes the segment
                // durable is its envelope, written here, as a seal's is.
                // A copy in the link's place is synced already, and the run's
                // own file is synced below either way.
                if shared.fail_seal_sync.load(AtomicOrdering::Relaxed)
                    && shared.fail_seal_sync.swap(false, AtomicOrdering::AcqRel)
                {
                    // As the inline close's job marks the run's file.
                    vault::mark_failed(&seg);
                    return Err(err("a test failed this seal's fsync"));
                }
                vault::persist(&dir, || Db::with_ords(&names))?;
                sync_landing(vec![(seg, ordf)], || shared.drain_steps.stamp(7))?;
                // To readers once synced, as a seal's job gives its pieces.
                seal_readable(&shared, readable);
                // The directory's entry is made durable by the segment work
                // beside the syncs above, before the WAL retires; a sync
                // here as well was one more device round trip a drain
                // waited for.
                Ok(names)
            }
        };
        // Every WAL record below the run's end was in a table sealed
        // before the run opened -- a run opens only over a table that holds
        // nothing and writes nothing to the log -- so its landing covers the
        // files a size rotation closed as a seal's does.
        let wals = std::mem::take(&mut self.closed_wals);
        let handed = {
            let job = move |readable: &SealReadable| -> Result<Vec<String>> {
                seal_hold_wait(&shared, SEAL_HOLD_LANDING);
                let done = finish(w, &keys);
                after(readable, done)
            };
            self.hand_early = answers;
            self.hand_seal(job, table, wals, Some(retiring), presync.is_some())
        };
        if handed.is_ok() {
            // The records' sync, on this thread while the seal thread
            // composes the trailer: the writer waits for the drain anyway,
            // and the seal's fsync then flushes the trailer alone. Its
            // error is the flush's answer (`presync_failed`): the first
            // version discarded it on the reading that the seal's fsync
            // of the same file would report it again, and on Linux it
            // does not -- a writeback error is reported once per open
            // file description, and the clone shares the description. So
            // it stops the seal queue, before the writer's ask that lands
            // the job durable (`SealJob::awaits_writer`): the next flush
            // answered `Ok` over a segment the manifest named.
            // The store's shared half held apart from the borrow of the
            // drain's kept run below; a drain's path, not a commit's.
            let shared = std::sync::Arc::clone(&self.shared);
            let own = match (watch.as_mut(), self.drain_run.as_mut()) {
                (Some(w), _) => Some(w),
                (None, Some(run)) => Some(&mut run.file),
                (None, None) => None,
            };
            if let Some((f, upto)) = own.zip(presync) {
                // The seams' one byte, asked once: a presync no test
                // armed loads it and syncs.
                let r = if shared.presync_seam.load(AtomicOrdering::Acquire) != 0 {
                    Db::seamed_presync(&shared, f, upto)
                } else {
                    f.sync_data()
                };
                self.shared.drain_steps.stamp(14);
                let r = r.and_then(|()| match answers {
                    true => self.drain_run_covered(),
                    false => Ok(()),
                });
                if let Err(e) = r {
                    self.shared.wedge(KEPT_SEAL, &e);
                    self.presync_failed = Some(e);
                }
            }
        }
        if let Some(run) = loose {
            seal_hold_wait(&self.shared, SEAL_HOLD_LOOSE);
            let noted = self.note_loose_run(run);
            // The hand-over's failure is the answer, whatever this says.
            handed?;
            return noted;
        }
        handed.map(|_| ())
    }

    /// The drain's own run, whose records' sync has just returned `Ok`: its
    /// temp name put behind a directory barrier where none stands, and the
    /// run no longer kept aside (`drain_run`), since every commit of it is
    /// then as durable as a synced policy's run is at its close, and a seal
    /// that fails after the drain's answer leaves it for the open to
    /// recover. A failure the run's writer's helper stored is not asked for
    /// here: the finish on the seal's thread joins the helper before the
    /// segment is in place, which the early answer waits for. The run's head
    /// does not say that its sync returned, as a loose run's that a sync by
    /// policy covered does not: damage to its end before a slot names the
    /// segment reads as an unsynced tail.
    fn drain_run_covered(&mut self) -> Result<()> {
        let Some(run) = self.drain_run.take() else {
            return Ok(());
        };
        if run.named {
            return Ok(());
        }
        // Listed for the barrier alone, which guards the names of the list
        // where the directory's sync fails (`guard_names`).
        self.loose_runs.push(run);
        let barrier = self.dir_barrier();
        let run = self.loose_runs.pop();
        if barrier.is_err() {
            self.drain_run = run;
        } else {
            SealCounts::add(&self.shared.seal_counts.run_names, 1);
        }
        barrier
    }

    /// A run that closed with a commit no sync had covered, or with its
    /// temp name behind no barrier, taken into the list the next sync by
    /// policy syncs (`sync_wal`), and the log made to say that what
    /// follows stands past such a run (`wal_after_loose_run`).
    pub(super) fn note_loose_run(&mut self, run: LooseRun) -> Result<()> {
        let tmp = run.tmp.clone();
        self.loose_runs.push(run);
        self.forget_retired();
        if self.loose_runs.last().is_none_or(|r| r.tmp != tmp) {
            // Landed already: durable, and nothing's to sync.
            return Ok(());
        }
        if !vault::exists(&tmp) {
            self.loose_runs.pop();
            // A name the landing did not retire is one lost.
            if self.shared.covered_retired(&tmp) {
                return Ok(());
            }
            return Err(self.keep_lost(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "{}: a run's temp name gone that no landing retired",
                    tmp.display()
                ),
            )));
        }
        self.say_loose_run();
        Ok(())
    }

    /// `wal_after_loose_run`, a failure of it owed: no frame goes into the
    /// log before its header says what it stands past, since an open after
    /// a power cut that took the run's end would refuse a gap no header
    /// owns. So the next call that commits anything answers the failure,
    /// drops its batch, and makes the step again with nothing staged
    /// (`answer_unsaid`), whoever closed the run. A write of the log that
    /// could not be put back is kept already (`wal_write_failed`).
    #[cold]
    #[inline(never)]
    pub(super) fn say_loose_run(&mut self) {
        // The log is the parent's, and the step with it, in a child its
        // process forked.
        if self.shared.forked.here() {
            return;
        }
        self.run_unsaid = false;
        let Err(e) = self.wal_after_loose_run() else {
            return;
        };
        if self.lost.is_some() {
            return;
        }
        self.run_unsaid = true;
        self.pending_err.get_or_insert(e);
    }

    /// The step a call owes the log (`say_loose_run`), made again by the
    /// call that has answered its failure, behind the drop of what was
    /// staged. One that fails again is the next call's to answer.
    #[inline(never)]
    pub(super) fn answer_unsaid(&mut self) {
        if self.run_unsaid && self.lost.is_none() {
            self.say_loose_run();
        }
    }

    /// The log made to say that a run of ordered ingest closed before its
    /// next frame with commits no sync had covered: the live file's header
    /// rewritten where it holds no frame yet, and otherwise the next file
    /// begun under that header, since a frame after the run in a file that
    /// holds frames from before it would stand past a gap in the middle
    /// of a file, where a gap is a record lost and the open refuses.
    pub(super) fn wal_after_loose_run(&mut self) -> Result<()> {
        if self.wal.holds_no_frame() {
            self.wal.mark_loose_run()
        } else {
            self.rotate_wal_as(true)
        }
    }
}

/// `e`, the failure of a step that takes `name` from the device for an open.
fn not_taken(name: &str, e: &std::io::Error) -> std::io::Error {
    vault::reworded(
        e,
        format!("the open could not take {name} from the device: {e}"),
    )
}
