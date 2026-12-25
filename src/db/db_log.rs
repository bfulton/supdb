//! The writer's side of the log: rotating it, syncing it, and the failures it
//! keeps.

use super::*;

impl Db {
    /// A test's: the next sync of a store in one file's data file fails,
    /// as a writeback error fails it (`Options::one_file`): with `own`, a
    /// sync through a file's own handle -- a seal's or a merge's segment,
    /// which is that file's durability -- and otherwise the table's, which
    /// covers the files that ride (`vault::File::ride`). Nothing for a
    /// store of files.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_one_sync(&self, own: bool) {
        if let Some(o) = self.one_table() {
            o.fail_next_sync(own);
        }
    }

    /// A test's: whether the failed sync `fail_next_one_sync` asked for is
    /// still to be taken.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn one_sync_fault_pending(&self) -> bool {
        self.one_table().is_some_and(|o| o.sync_fault_pending())
    }

    /// A store in one file's table: the store's own, or under a cipher its
    /// vault's.
    #[cfg(feature = "testing")]
    pub(super) fn one_table(&self) -> Option<std::sync::Arc<onefile::One>> {
        match &self.one {
            Some(o) => Some(o.one().clone()),
            None => vault::one_of(&self.dir),
        }
    }

    /// A test's: while `on`, a store in one file's data file is made
    /// longer by nothing, as a device with no room refuses it: a file that
    /// outgrows its room, or a new one that finds none free, is refused.
    /// Nothing for a store of files.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn refuse_one_growth(&self, on: bool) {
        if let Some(o) = self.one_table() {
            o.refuse_growth(on, false);
        }
    }

    /// A test's: while `on`, a store in one file gives no file room at
    /// all, from what is free in its data file or by growing it, so the
    /// first of its writers to ask for room is refused, as on a full
    /// device. Nothing for a store of files.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn refuse_one_room(&self, on: bool) {
        if let Some(o) = self.one_table() {
            o.refuse_growth(on, true);
        }
    }

    /// Where the file the store open at `dir` keeps in its data file
    /// under `name` lies there, its offset and its length: a test's, which
    /// reads what the kernel holds of one file's pages or damages them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn one_place(dir: &Path, name: &str) -> Option<(u64, u64)> {
        vault::one_of(dir)?.place(name)
    }

    /// The names of the files the store open at `dir` keeps in its data
    /// file, as a listing of the directory would have them were it a
    /// store of files; nothing where no store in one file is open there.
    /// A test's, which finds a store's segments by their names.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn one_names(dir: &Path) -> Vec<String> {
        vault::one_of(dir).map(|o| o.names()).unwrap_or_default()
    }

    /// The bytes of the file the store open at `dir` keeps in its data
    /// file under `name`, or nothing where no store in one file is open
    /// there or it keeps no such file. A test's, which reads a store's
    /// files by their names.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn one_read(dir: &Path, name: &str) -> Option<Vec<u8>> {
        vault::one_of(dir)?.bytes(name)
    }

    /// Where the store stands, for the caller to hold outside it
    /// (`CipherMark`, `StoreCipher::expect`): the store's id, and the
    /// sequence below which every commit was durable when the last call
    /// that promises durability returned -- a `sync`, a `flush`, a commit
    /// the policy synced -- and nothing past that, so a crash takes nothing
    /// it names. Read after such a call returned: straight after an open it
    /// is what the store's files say, or the mark the open was held to
    /// where that is later, and a `sync` brings it to every commit the open
    /// found. Nothing for a store not under a cipher.
    pub fn cipher_mark(&self) -> Option<vault::CipherMark> {
        let v = self.vault.as_ref()?;
        Some(vault::CipherMark::new(
            v.vault().store_id(),
            self.wal.durable.max(self.flushed),
        ))
    }

    /// What the store has done with its cipher since it was opened, or
    /// nothing for a store that has none (`Encryption::Cipher`).
    pub fn cipher_counts(&self) -> Option<vault::CipherCounts> {
        self.vault.as_ref().map(|h| h.vault().counts())
    }

    /// The cache's peak (`CipherCounts::cache`'s `peak`) started again
    /// from what it holds now, for a test that holds one phase to a line:
    /// a caller's read waits only at the cache's second line, the store's
    /// own work at its first, so a test of the second kind of reader
    /// cannot read its peak over a life that had the first in it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn restart_cipher_peak(&self) {
        if let Some(h) = self.vault.as_ref() {
            h.vault().pager().restart_peak();
        }
    }

    /// A test's: the thread that gives the plaintext cache's units back
    /// held between two passes, or let go. Nothing where the store is in
    /// the clear.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_cipher_evictor(&self, hold: bool) {
        if let Some(h) = self.vault.as_ref() {
            h.vault().pager().hold_evictor(hold);
        }
    }

    /// A test's: whether the kernel holds the pages of every ask the
    /// hot-raw policy's last look left in flight, by the count the look
    /// itself reads (`mincore`, against `HOT_RAW_RESIDENT`): a partition's
    /// raw records ahead of its release, and a released one's form file
    /// ahead of its way back. True with no ask in flight.
    ///
    /// The policy gives an ask `HOT_RAW_ASK_WAIT` on the store's clock and
    /// drops a release whose pages are under half there when it is out. A
    /// test's clock is injected and runs through that wait in the time its
    /// looks take, tens of milliseconds, while the kernel reads the pages
    /// in in its own: on a hosted runner the read lost once, the ask was
    /// dropped, and a test of the release failed with the engine right. A
    /// test waits here before each look, so the wait it moves its clock
    /// through is one the pages have already met.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_hot_asks_in(&self) -> bool {
        let _entered = self.entered();
        self.segs().iter().filter(|s| s.level > 0).all(|seg| {
            match seg.z_hot_asked.load(AtomicOrdering::Relaxed) {
                HOT_ASKED_RAW => seg.records_resident() >= HOT_RAW_RESIDENT,
                HOT_ASKED_FILE => {
                    let name = (Db::name_id(&seg.name), Db::name_end_seq(&seg.name));
                    let (Some(id), Some(end)) = name else {
                        return true;
                    };
                    vault::map(self.dir.join(zfile::zpg_name(id, end)))
                        .map_or(true, |map| map_resident_share(&map) >= HOT_RAW_RESIDENT)
                }
                _ => true,
            }
        })
    }

    /// A test's seam: every live segment's pages dropped from this
    /// process's mapping and then from the file's cache, as the drop of a
    /// served raw form does (`Options::zpages_drop_raw`), so that a merge
    /// over the segments reads cold. The record bytes dropped. A landing
    /// reads the partitions again -- a flush's piece is bounded against
    /// their records -- so a test drops after the landing and before the
    /// commit that publishes the merge the flush scheduled.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn drop_record_pages(&self) -> u64 {
        let _entered = self.entered();
        let mut dropped = 0u64;
        for seg in self.segs() {
            let Some((_, len)) = seg.blob.0.record_region_place() else {
                continue;
            };
            seg.blob.advise_dontneed();
            if let Ok(f) = vault::open(self.dir.join(&seg.name)) {
                f.drop_range(0, 0);
            }
            dropped += len as u64;
        }
        dropped
    }

    /// WAL files are numbered and rotate at each seal: the sealing thread
    /// owns the old file and deletes it once its segment is renamed into
    /// place, while commits continue into the next file. Replay walks them
    /// in id order; sequence numbers are continuous across the boundary.
    /// The id a log file's name carries (`wal_path`), or none for a path
    /// that is not a log file's.
    pub(super) fn wal_id_of(p: &Path) -> Option<u64> {
        Db::log_id(p.file_name()?.to_str()?)
    }

    /// The id in `name` where it is the name the store gives a file of that
    /// id: `prefix`, the id in eight digits or as many as it takes, and
    /// `suffix`. Any other spelling of an id, and any other end, is no file
    /// of the store's: it is passed over as a stranger's file is, since
    /// what is done to the id is done to the store's own file.
    fn id_named(name: &str, prefix: &str, suffix: &str) -> Option<u64> {
        let digits = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
        let id: u64 = digits.parse().ok()?;
        (format!("{id:08}") == digits).then_some(id)
    }

    /// The id of the log file `name` is (`wal_path`).
    pub(super) fn log_id(name: &str) -> Option<u64> {
        Db::id_named(name, "wal-", "")
    }

    /// The ids of the log files among `listed`, in order.
    pub(super) fn log_ids(listed: &[String]) -> Vec<u64> {
        let mut ids: Vec<u64> = listed.iter().filter_map(|n| Db::log_id(n)).collect();
        ids.sort_unstable();
        ids
    }

    /// The id of the spare log file `name` is (`spare_path`).
    pub(super) fn spare_id(name: &str) -> Option<u64> {
        Db::id_named(name, "spare-", "")
    }

    /// The id of the run of ordered ingest whose temp name `name` is
    /// (`direct_tmp`).
    pub(super) fn run_id(name: &str) -> Option<u64> {
        Db::id_named(name, "direct-", ".tmp")
    }

    pub(super) fn wal_path(dir: &Path, id: u64) -> PathBuf {
        dir.join(format!("wal-{id:08}"))
    }

    pub(super) fn spare_path(dir: &Path, id: u64) -> PathBuf {
        dir.join(format!("spare-{id:08}"))
    }

    /// The batch being staged closed and given to the log (`Wal::write`):
    /// what a commit does with its frames under every policy. Where the
    /// log holds its commits (`SyncPolicy::Explicit`), the batches a
    /// manifest on the device has come to cover are dropped first, so the
    /// cap is met by frames nothing covers yet.
    pub(super) fn log_commit(&mut self) -> Result<()> {
        if self.wal.frameless {
            let staged = self.wal.staged();
            self.wal.mark_commit();
            if staged {
                self.unframed_to = self.wal.seq;
            }
            return Ok(());
        }
        debug_assert!(
            !self.run_unsaid || !self.wal.staged(),
            "a frame past a run the log does not say closed unsynced"
        );
        self.wal.mark_commit();
        self.log_trim();
        if let Err(e) = self.wal.write() {
            return Err(self.wal_write_failed(e));
        }
        Ok(())
    }

    /// Whether the log is behind a sync: frames no sync has covered, or
    /// commits a log with no frames took that no manifest on the device
    /// covers yet (`Options::held_frames`), which nothing but a drain makes
    /// durable.
    pub(super) fn log_unsynced(&self) -> bool {
        self.wal.frames_unsynced()
            || self.unframed_to > self.shared.log_covered.load(AtomicOrdering::Acquire)
    }

    /// What the open read of the log in doubt let go where a segment holds it
    /// by now, and the pages it was kept on with it (`Doubted`). Its file, which
    /// the segment work is about to remove, asks for no sync any more: a page the
    /// device refuses of it is no commit's.
    pub(super) fn doubt_trim(&mut self) {
        let covered = self.shared.log_covered.load(AtomicOrdering::Acquire);
        let Some(d) = self.doubted.as_mut() else {
            return;
        };
        self.loose_wals
            .retain(|p| d.of(p).is_none_or(|f| f.end > covered));
        if !d.trim(covered) {
            self.doubted = None;
        }
    }

    /// The slot the open took of a store in doubt, where no page of the log
    /// speaks for what it covers, waited for until the segment work's thread
    /// has held the device to it (`Maint::slots_owed_synced`): the commits
    /// it covers may be on the device by that slot alone, and every
    /// word of this life's that a commit is durable says it of them too. The
    /// failure kept where that thread found the slot is not to be had.
    #[cold]
    #[inline(never)]
    pub(super) fn slot_awaited(&mut self) -> Result<()> {
        let Some((slot, seq)) = self.slot_unasked else {
            return Ok(());
        };
        let shared = self.shared.clone();
        let waiting = shared.room_wakers.enter();
        loop {
            waiting.arm();
            if shared.slot_synced[slot].load(AtomicOrdering::Acquire) >= seq {
                break;
            }
            if shared.seal_wedged.load(AtomicOrdering::Acquire) {
                return Err(self.keep_wedged());
            }
            // With nothing lent across it (`Reader`): a store in doubt is in
            // the clear.
            waiting.park();
        }
        self.slot_unasked = None;
        Ok(())
    }

    /// `f`, the log file at `p` that was left loose, synced: one the open `found`
    /// as a life before may have written it last (`vault::sync_found`). And where
    /// the open read commits of it in doubt, which no segment has come to hold
    /// since, the device held to what it read (`DoubtedFile::synced`).
    fn loose_synced(&mut self, f: &vault::File, p: &Path, found: bool) -> Result<()> {
        let read = self.doubted.as_deref().and_then(|d| d.of(p));
        let anew = match read {
            Some(read) => {
                let anew = read.synced(f)?;
                SealCounts::add(&self.shared.seal_counts.doubt_asked, 1);
                SealCounts::add(&self.shared.seal_counts.doubt_anew, u64::from(anew));
                anew
            }
            None if found => vault::sync_found(f, p)?,
            None => return f.sync_data_at(p),
        };
        // Made anew under the name of a file that a landing had retired just
        // before, which nothing would come to remove.
        if anew && self.shared.covered_retired(p) {
            let _ = vault::remove_file(p);
        }
        Ok(())
    }

    /// The log's held batches that a manifest on the device covers,
    /// dropped unwritten (`Wal::drop_covered`, `Shared::log_covered`).
    pub(super) fn log_trim(&mut self) {
        if self.wal.batch_at > self.wal.held_from {
            let covered = self.shared.log_covered.load(AtomicOrdering::Acquire);
            self.wal.drop_covered(covered);
        }
    }

    /// The live WAL rotated once it passes `seal_bytes`, where seals no
    /// longer rotate it (`Options::seal_rotates_wal` off): the next file
    /// and its directory entry, as a seal's rotation made them, with what
    /// the policy left unsynced left so and the new header saying so
    /// (`rotate_wal`). The closed file waits in `closed_wals` for the next
    /// seal to retire. The commit's batch is written before this, so an
    /// error here is the next call's.
    #[inline(never)]
    pub(super) fn rotate_wal_by_size(&mut self) {
        if self.opts.seal_rotates_wal() || self.wal.written < self.opts.seal_bytes as u64 {
            return;
        }
        if let Err(e) = self.rotate_wal() {
            self.pending_err.get_or_insert(e);
        }
        // A put that overwrites where the value lay adds nothing to the
        // table, whose bytes ask for a seal, while the log keeps every one:
        // the log's files ask here, by the flag a full table is sealed by.
        if self.opts.put_in_place && self.closed_wals.len() >= Db::IN_PLACE_LOGS {
            self.mem().full.store(true, AtomicOrdering::Relaxed);
        }
    }

    /// The log files a table written over in place may close behind it
    /// (`Options::put_in_place`) before it is sealed: what a dropped batch
    /// replays (`Db::rollback`), as an open does.
    const IN_PLACE_LOGS: usize = 4;

    /// The live WAL swapped for the next file. Every piece of the writer's
    /// state moves before anything that can fail after the swap: the id,
    /// the sequence, and the closed file's place in `closed_wals`. Done
    /// after the barrier, a failed directory fsync left the writer on a
    /// file at sequence zero under the old id, whose commits replay
    /// skipped as covered, and the next rotation created the same name
    /// over the live file and retired it. A failed barrier is kept
    /// (`Db::lost`): a directory's writeback error is reported once, as a
    /// file's is, so a retry that succeeded promised a name it had not
    /// made durable.
    ///
    /// The frames the policy has left unsynced stay so. The rotation
    /// synced them once, so that replay would never meet a gap: an
    /// fdatasync of the whole file, 32 MiB of a buffered store's frames,
    /// 43-70 ms here, on a writer whose commits never sync, inside
    /// whichever burst crossed the boundary -- two thirds of the lag
    /// sweep's one-percent burst at a million keys, in every rep, since
    /// the shuffled load leaves the live file within a few commits of the
    /// boundary at that rung and at three million. A sync is the
    /// policy's to issue. The new file's header says a file before it
    /// was left loose, and the first sync by policy after it syncs that
    /// file and chains the header (`sync_wal`).
    pub(super) fn rotate_wal(&mut self) -> Result<()> {
        self.rotate_wal_as(false)
    }

    /// `rotate_wal`, `after_run` where a run of ordered ingest has just
    /// closed with commits no sync had covered and the live file holds
    /// frames: the frames to come stand past the run, in a file whose
    /// header says so (`WAL_LOOSE_RUN`), so that a replay which finds the
    /// run short ends the log at that file's start and nowhere inside one.
    pub(super) fn rotate_wal_as(&mut self, after_run: bool) -> Result<()> {
        // The store's first log file is named durably before there is a
        // second: a slot that names none needed reads the second with the
        // first gone as the first retired (`Db::log_refusal`). A creation
        // has named it, and an open leaves a name it found or made owed.
        if self.wal_id == 0 {
            self.wal_dir_barrier()?;
        }
        // What the log holds goes to the file it committed under, less
        // what a durable segment has covered: the next file's seed would
        // refuse a batch of this one's, and its header is to say what
        // this file was left with (`SyncPolicy::Explicit`).
        self.log_trim();
        self.doubt_trim();
        if let Err(e) = self.wal.spill() {
            return Err(self.wal_write_failed(e));
        }
        let unsynced = self.log_unsynced();
        // Pruned of the files the landings have retired, so a store
        // whose policy never syncs keeps a name per closed file still
        // standing and not one per rotation of its life.
        self.loose_wals.retain(|p| vault::exists(p));
        self.loose_wal_files.retain(|(p, _)| vault::exists(p));
        // An older file still loose is before the new one too, whatever
        // the one closed here holds.
        let loose = unsynced || after_run || !self.loose_wals.is_empty();
        // The description the frames were written through, kept to the
        // file's sync: a dup of it, the same description, outliving the
        // `Wal` it belongs to. Asked for before anything moves, so that one
        // the system refuses refuses the rotation: the file opened again
        // for its sync can answer `Ok` over a writeback error reported to
        // nobody.
        let kept = if unsynced {
            if self.fail_log_sync & FAIL_KEEP_LOOSE != 0 {
                self.fail_log_sync &= !FAIL_KEEP_LOOSE;
                return Err(err(
                    "injected: a loose log file's handle was not duplicated",
                ));
            }
            Some(self.wal.file.try_clone()?)
        } else {
            None
        };
        let kind = if after_run {
            WAL_LOOSE_RUN
        } else if loose {
            WAL_LOOSE
        } else {
            WAL_CHAINED
        };
        let mut new_wal = self.next_wal(self.wal_id + 1, kind)?;
        new_wal.seq = self.wal.seq;
        // A run the old file was still to name is the new one's to: the
        // first sync chains the live file alone.
        new_wal.run_end = if after_run {
            self.wal.seq
        } else {
            self.wal.run_end
        };
        // What the old file was handed is the first sync's to make durable,
        // which syncs the old file before this one (`sync_wal`).
        new_wal.handed = self.wal.handed;
        // A test's failure armed for the live log's next write
        // (`Db::fail_next_wal_write`) is the next write's, in whichever
        // file: left on the file closed here, to which nothing more is
        // written, it read as taken (`Db::fail_no_wal_write`) where no
        // write had failed, at a commit that wrote nothing and rotated.
        new_wal.fail_next = self.wal.fail_next;
        let old_wal = std::mem::replace(&mut self.wal, new_wal);
        self.wal.note_begun();
        self.wal_id += 1;
        self.wal_ahead_done.0 += old_wal.ahead_writes;
        self.wal_ahead_done.1 += old_wal.ahead_wait_ns;
        self.wal_held_done.0 += old_wal.held_dropped;
        self.wal_held_done.1 += old_wal.held_spilled;
        self.wal_held_done.2 += old_wal.spills;
        self.wal_held_done.3 += old_wal.pages;
        SealCounts::add(
            &self.shared.seal_counts.rotated_unsynced,
            old_wal.written - old_wal.synced.min(old_wal.written),
        );
        SealCounts::add(&self.shared.seal_counts.wal_rotations, 1);
        self.closed_wals.push(old_wal.path.clone());
        self.prune_retired();
        if let Some(f) = kept {
            self.loose_wals.push(old_wal.path.clone());
            self.loose_wal_files.push((old_wal.path.clone(), f));
        }
        // The directory barrier the new name needs before anything is
        // acknowledged into it: now, where the policy has acknowledged
        // everything in the file just closed, and otherwise with the
        // first sync by policy, which is the first acknowledgement
        // (`sync_wal`). A store whose commits never sync owes it to
        // nothing, and the landings' own directory fsyncs carry the name.
        self.wal_dir_unsynced = true;
        if loose {
            Ok(())
        } else {
            self.wal_dir_barrier()
        }
    }

    /// The barrier a sync by policy is: the wait for the slot the open left
    /// to the segment work (`slot_awaited`), the directory a rotation owes its
    /// new file, then the runs of ordered ingest that closed loose, each
    /// file synced and the directory once for the temp names no barrier
    /// has promised, then the files loose rotations closed, each synced
    /// and forgotten, and those the open read in doubt of the device among them
    /// held to what it read (`loose_synced`), then the live file's header
    /// chained, since nothing before it is loose any more, and the live file
    /// itself; `unsynced` starts over. A loose file a landing has retired
    /// meanwhile is covered by a durable segment, and its absence is no
    /// error; a loose run whose segment has landed is synced again for
    /// nothing, and its temp name, gone, asks for no barrier. The runs are
    /// forgotten together and only once the barrier is through. A sync of any
    /// of them that fails is kept (`Db::lost`), never retried but for the first
    /// of a file read in doubt (`DoubtedFile::synced`): every call
    /// after it answers the kept error.
    pub(super) fn sync_wal(&mut self) -> Result<()> {
        // A wait on the device, in an operation that is pinned through it
        // and reads nothing of the store's files here: said so, for a
        // store under a cipher (`Reader::unlend`). A durable store syncs
        // at every commit, and with the commit's pin read as a reader's
        // the cache gave nothing back for the length of each: the
        // builders and the merges beside a burst waited out the cache
        // behind every fdatasync of the log.
        let _io = self.r.unlend();
        if self.slot_unasked.is_some() {
            self.slot_awaited()?;
        }
        self.doubt_trim();
        self.wal_dir_barrier()?;
        // A run that closed loose is older than the live log, and its sync
        // is kept as the log's is where it fails (`Db::lost`): a sync of a
        // file whose writeback failed returns success the second time.
        for i in 0..self.loose_runs.len() {
            if let Err(e) = self.loose_runs[i].sync() {
                return Err(self.keep_lost(e));
            }
        }
        if self
            .loose_runs
            .iter()
            .any(|r| !r.named && vault::exists(&r.tmp))
        {
            self.dir_barrier()?;
            SealCounts::add(&self.shared.seal_counts.run_names, 1);
        }
        SealCounts::add(
            &self.shared.seal_counts.loose_synced,
            self.loose_runs.len() as u64,
        );
        self.loose_runs.clear();
        while let Some(p) = self.loose_wals.first().cloned() {
            let kept = self
                .loose_wal_files
                .iter()
                .position(|(q, _)| *q == p)
                .map(|i| self.loose_wal_files.remove(i).1);
            let found = kept.is_none();
            match kept.map_or_else(|| vault::open_rw(&p), Ok) {
                Ok(f) => {
                    let r = if self.fail_log_sync & FAIL_SYNC_LOOSE != 0 {
                        self.fail_log_sync &= !FAIL_SYNC_LOOSE;
                        Err(std::io::Error::other(
                            "injected: a loose log file's fdatasync failed",
                        ))
                    } else {
                        self.loose_synced(&f, &p, found)
                    };
                    if let Err(e) = r {
                        return Err(self.keep_lost(e));
                    }
                    if let Some(t) = &mut self.wal_trace {
                        t.push((vault::real(&p), vault::len(&p).ok()));
                    }
                    SealCounts::add(&self.shared.seal_counts.loose_synced, 1);
                }
                // Retired by a landing: covered by a durable manifest.
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && self.shared.covered_retired(&p) => {}
                // Gone and covered by nothing: the log lost frames it held.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(self.keep_lost(e)),
                Err(e) => return Err(e),
            }
            self.loose_wals.remove(0);
        }
        self.doubted = None;
        self.wal.chain(&mut self.wal_trace)?;
        // What the log holds written first (`SyncPolicy::Explicit`), less
        // what a durable segment covers, which the commit every caller has
        // just made dropped (`log_commit`): a write that fails is put back,
        // every batch held as it was, and is this call's answer and the
        // next sync's to make again, as a failed write of the log is under
        // the other policies; only one that cannot be put back is kept.
        if let Err(e) = self.wal.spill() {
            return Err(self.wal_write_failed(e));
        }
        // One test for either of a test's words on this sync: its watch,
        // told first, and its failure.
        let r = if self.fail_log_sync & (FAIL_SYNC_LIVE | WATCH_SYNC_LIVE) != 0 {
            self.log_sync_watched();
            if self.fail_log_sync & FAIL_SYNC_LIVE != 0 {
                self.fail_log_sync &= !FAIL_SYNC_LIVE;
                // What a failed fdatasync leaves: the frames written, the
                // held ones just now among them, and not on the device.
                self.wal.lose_unsynced()?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::StorageFull,
                    "injected: the log's fdatasync failed",
                ))
            } else {
                self.wal.sync()
            }
        } else {
            self.wal.sync()
        };
        if let Err(e) = r {
            return Err(self.keep_lost(e));
        }
        if let Some(t) = &mut self.wal_trace {
            t.push((vault::real(&self.wal.path), Some(self.wal.synced)));
        }
        self.wal.drop_synced(|| self.r.log_crowds());
        // Every commit is covered but those of an open run whose file is
        // their log, and watched, which its own sync counts (`sync_run`).
        let run = self
            .direct
            .as_ref()
            .is_some_and(|d| d.unsynced && d.watch.is_some());
        if !run {
            self.unsynced = 0;
        }
        Ok(())
    }

    /// A test's watch of the live log file's sync told, where one is set:
    /// on the writer's thread, between everything a sync by policy writes
    /// and syncs before the live file -- the files rotations closed loose,
    /// the header chained, the batches a log that holds its commits kept
    /// (`Wal::spill`) -- and the live file's fdatasync, with the store as
    /// the writer has it there.
    #[cfg(feature = "testing")]
    #[cold]
    #[inline(never)]
    pub(super) fn log_sync_watched(&self) {
        if let Some(w) = self.log_sync_watch.clone() {
            w(self);
        }
    }

    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn log_sync_watched(&self) {}

    /// Whether anything written before the run in progress is behind no
    /// sync: frames of the live log file, a name owed its barrier, a file
    /// of the log or a run that closed loose, or the slot an open took in doubt
    /// (`slot_awaited`). Not the live header's word
    /// that a file before it was left loose by itself: every file and run
    /// it can be the word of is on a list here until a sync has covered
    /// it, and one an open found covered by its slot owes nothing; the
    /// header is chained by the next sync that has something to cover
    /// (`Wal::chain`). What a sync that acknowledges syncs first
    /// (`sync_wal`), and what a run asks as it begins: one that begins
    /// with none of it says so in its note (`RUN_NOTE_CHAINED`), and the
    /// open refuses a gap before it. One definition for both, since a run
    /// that said "synced" over something a sync would still have to do is
    /// a store that refuses to open after a crash it should have survived.
    #[inline(never)]
    pub(super) fn owes_sync(&self) -> bool {
        self.log_unsynced()
            || self.wal_dir_unsynced
            || !self.loose_wals.is_empty()
            || !self.loose_runs.is_empty()
            || self.slot_unasked.is_some()
    }

    /// The directory fsync a rotation owes its new file, paid once: a
    /// failure is never retried, and is made by guards where it can be
    /// (`dir_barrier`); see `wal_dir_unsynced`.
    pub(super) fn wal_dir_barrier(&mut self) -> Result<()> {
        if self.wal_dir_unsynced {
            self.dir_barrier()?;
        }
        Ok(())
    }

    /// The store's directory fsynced, and every name of the writer's that
    /// waited for a barrier behind one: a rotation's new log file, the
    /// temp name of the run of ordered ingest in progress, and the temp
    /// names of the runs that closed loose. The barrier is of the
    /// directory and not of a name, so one promises them all, and a run
    /// whose name a rotation's barrier carried asks for none of its own.
    /// A failure is never retried, since Linux may drop what a failed sync
    /// was to write and answer the next one `Ok`: every name the barrier
    /// was for is given a second entry instead, a guard (`vault::guard`),
    /// and the directory synced again through a descriptor of its own,
    /// which covers the guards as it covers any operation made after the
    /// failure (`guard_names`). Where that fails too the failure is kept
    /// (`Db::lost`): nothing is marked, reads go on, and every commit,
    /// `sync` and `flush` after answers it until the store is reopened.
    pub(super) fn dir_barrier(&mut self) -> Result<()> {
        // An injected failure leaves on the directory what a real one
        // leaves, for every other party's description to hear
        // (`vault::HeldDir::failed_here`).
        let r = if self.fail_log_sync & FAIL_SYNC_DIR != 0 {
            self.fail_log_sync &= !FAIL_SYNC_DIR;
            self.dir_held.failed_here();
            Err(std::io::Error::other(
                "injected: the log directory's fsync failed",
            ))
        } else if self
            .shared
            .fail_dir_barrier
            .swap(false, AtomicOrdering::AcqRel)
        {
            self.dir_held.failed_here();
            Err(std::io::Error::other(
                "the directory's sync failed (injected)",
            ))
        } else {
            self.dir_held.sync()
        };
        if let Err(e) = r {
            self.guard_names(e)?;
        }
        self.wal_dir_unsynced = false;
        if let Some(d) = self.direct.as_mut() {
            d.named = true;
        }
        for r in &mut self.loose_runs {
            r.named = true;
        }
        Ok(())
    }

    /// The segment work's notes of what it retired (`Shared::note_retired`)
    /// cut to the names the writer tracks, the loose log files and loose
    /// runs': a note of any other name answers no look of the writer's.
    pub(super) fn prune_retired(&self) {
        let mut r = self
            .shared
            .retired_names
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if r.is_empty() {
            return;
        }
        r.retain(|n| {
            self.loose_wals.iter().any(|p| p.file_name() == Some(n))
                || self.loose_runs.iter().any(|l| l.tmp.file_name() == Some(n))
        });
    }

    /// The names a failed directory barrier was for, each given a guard,
    /// and the directory synced again: where a rotation owes its barrier,
    /// the live log file and the files rotations closed loose, any of
    /// which may be a name no barrier has promised; the run in progress's
    /// temp name where it is owed one; and the temp names of the runs that
    /// closed loose owing one. Guarded, every one is as durable as a
    /// barrier would have made it, so the barrier is made and the call goes
    /// on. Where a link or that sync fails as well, the barrier's failure
    /// and the guard's are kept together (`Db::lost`): a directory that
    /// cannot make a new entry durable either can make no name the store
    /// would write next durable, so every write is refused from there and
    /// the reads go on; and the open after a crash gives a guarded file
    /// whose own name was lost its name back.
    #[cold]
    #[inline(never)]
    pub(super) fn guard_names(&mut self, failed: std::io::Error) -> Result<()> {
        let mut names: Vec<PathBuf> = Vec::new();
        if self.wal_dir_unsynced {
            names.push(self.wal.path.clone());
            names.extend(self.loose_wals.iter().cloned());
        }
        if let Some(d) = self.direct.as_ref().filter(|d| !d.named) {
            names.push(d.tmp.clone());
        }
        names.extend(
            self.loose_runs
                .iter()
                .filter(|r| !r.named)
                .map(|r| r.tmp.clone()),
        );
        let fail = std::mem::take(&mut self.fail_guard);
        let mut made = 0u64;
        let r = (|| -> Result<()> {
            for n in &names {
                if fail == GUARD_FAIL_LINK {
                    return Err(err("injected: a guard's link failed"));
                }
                // A test's: the file taken away between the list and the
                // link, by a landing or by someone else.
                if (fail == GUARD_RETIRED || fail == GUARD_REMOVED)
                    && (self.loose_wals.contains(n) || self.loose_runs.iter().any(|r| r.tmp == *n))
                {
                    if fail == GUARD_RETIRED {
                        self.shared.note_retired(n);
                    }
                    let _ = vault::remove_file(n);
                }
                // A loose file or run a landing retired, before the link or
                // while it was made, is covered by a durable manifest and
                // needs no name; one the segment work's mark does not cover
                // is a name lost, whoever took it, and kept.
                match vault::guard(n) {
                    Err(e)
                        if e.kind() == std::io::ErrorKind::NotFound
                            && self.shared.covered_retired(n) =>
                    {
                        continue;
                    }
                    // With no links the names stand as the failure left
                    // them until the next open, which makes each a new
                    // entry with nothing beside it (`vault::renew_entry`).
                    r => {
                        if let vault::Linked::NoLinks(e) = r? {
                            return Err(e);
                        }
                    }
                }
                made += 1;
            }
            if fail == GUARD_FAIL_SYNC {
                self.dir_held.failed_here();
                return Err(err("injected: the guards' directory fsync failed"));
            }
            self.dir_held.sync()
        })();
        self.shared
            .dir_guards
            .fetch_add(made, AtomicOrdering::Relaxed);
        if let Err(e) = r {
            let kept = vault::reworded(
                &failed,
                format!("{failed}, and the names it was for could not be guarded: {e}"),
            );
            if vault::mark_lost(&self.dir) {
                let _ = self.dir_held.sync();
            }
            return Err(self.keep_lost(kept));
        }
        Ok(())
    }

    /// `e`, a failure of the log, kept as the store's lost durability
    /// (`Db::lost`), unless a failure is kept already: what every call
    /// answers from here on, this one, and through `pending_err` the next.
    #[cold]
    #[inline(never)]
    pub(super) fn keep_lost(&mut self, e: std::io::Error) -> std::io::Error {
        self.keep(kept_answer(KEPT_LOG, &e))
    }

    /// The segment work's kept failure (`Shared::wedge`) kept as the
    /// store's (`Db::lost`), unless one is kept already, and answered.
    #[cold]
    #[inline(never)]
    pub(super) fn keep_wedged(&mut self) -> std::io::Error {
        let answer = self.shared.kept_err();
        self.keep(answer)
    }

    /// The answer of a wait that met a failure the store keeps
    /// (`land_seal`, `take_fresh_mem`, which keep a stopped queue's as they
    /// answer it, `Db::heard`), dropped out of line: the caller's branch one
    /// call, as the one it replaced was.
    #[cold]
    #[inline(never)]
    pub(super) fn drop_kept(e: std::io::Error) {
        drop(e);
    }

    /// The kept failure's answer (`Db::lost`), where one is kept.
    pub(super) fn answer_kept(&self) -> std::io::Error {
        self.lost
            .as_ref()
            .map_or_else(|| err("no failure is kept"), kept_copy)
    }

    /// `answer` kept (`Db::lost`) where nothing is, and the kept answer
    /// given: to this call, and through `pending_err` to the next.
    pub(super) fn keep(&mut self, answer: std::io::Error) -> std::io::Error {
        let first = self.lost.get_or_insert(answer);
        let out = kept_copy(first);
        if self.pending_err.is_none() {
            self.pending_err = Some(kept_copy(first));
        }
        out
    }

    /// An error the writer met on its way to the segment work's answer, or
    /// in it: once the queue has stopped, the kept failure
    /// (`Db::keep_wedged`), whatever the error. A failed sync or barrier
    /// the work met stopped the queue where it was met, before the work
    /// answered (`Maint::post`, `Db::with_maint`).
    #[cold]
    #[inline(never)]
    pub(super) fn heard(&mut self, e: std::io::Error) -> std::io::Error {
        if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            return self.keep_wedged();
        }
        e
    }

    /// `pending_err`'s error, taken as the answer of the call that found
    /// it, and the kept error put back for the next call while one stands
    /// (`Db::lost`).
    #[cold]
    #[inline(never)]
    pub(super) fn answer_pending(&mut self, e: std::io::Error) -> std::io::Error {
        if let Some(l) = &self.lost {
            self.pending_err = Some(kept_copy(l));
        }
        e
    }

    /// A failed write of the log: put back by `Wal::write`, for the commit
    /// to drop its batch or, of batches the log held, for the next write
    /// to make again; unless its bytes could not be cut back off the file,
    /// which is kept (`Db::lost`).
    /// Whether the live table's blocks reached the top the room gave it as
    /// it was made (`Options::room_top`), with `SEAL_CAP_FLOOR` or more of
    /// records in it: a table's first blocks take more than a small room's
    /// top before a record is in them, and a seal a commit over a table
    /// that holds nothing is a pile of pieces nothing gains by.
    ///
    /// A shared table counts nothing toward the writer's bytes
    /// (`write_shared_own`): its floor is read off what its writers have
    /// claimed of its values, asked only of a table at its top.
    ///
    /// A commit's part is the load and the test of the one word a block
    /// or a reading sets (`blocks::Charge::full`), read of the table whose
    /// own flag it has just read; this is the rest, asked out of line of a
    /// table at its top.
    #[cold]
    #[inline(never)]
    pub(super) fn room_floor(&self) -> bool {
        if self.mem_bytes >= SEAL_CAP_FLOOR {
            return true;
        }
        let mem = self.mem();
        mem.shared.is_some() && mem.value_bytes() >= SEAL_CAP_FLOOR
    }

    #[cold]
    #[inline(never)]
    pub(super) fn wal_write_failed(&mut self, e: std::io::Error) -> std::io::Error {
        if self.wal.stray {
            return self.keep_lost(e);
        }
        e
    }

    /// Whether a commit under the seal threshold seals because the sealer
    /// is idle (`Options::seal_idle`): no table frozen but the found log's
    /// whose seal is not handed (`Db::found`), none handed, the
    /// segment work on its own thread, and the live table hashed and past
    /// `SEAL_CAP_FLOOR`. The state held from the commit's start may still
    /// show a table a landing has since retired; a stale one only waits
    /// for the next commit.
    pub(super) fn seal_while_idle(&self) -> bool {
        if !self.opts.seal_idle
            || self.mem_bytes < SEAL_CAP_FLOOR
            || self.mem_handed.is_some()
            || !matches!(self.maint, MaintHome::Away(_))
        {
            return false;
        }
        if !self.read_mode.2 {
            return false;
        }
        self.rehold();
        let st = self.state();
        st.frozen.len() == usize::from(self.found.is_some()) && !st.mem.ordered
    }

    /// Whether the commit is in a write-only stretch, counted at its look
    /// (`Db::read_mode`).
    #[inline(never)]
    pub(super) fn note_read_mode(&mut self) {
        let own = &self.mode_note;
        let scans = self.shared.mode_scans.load(AtomicOrdering::Relaxed) + own.scans.get();
        let points = self.shared.mode_points.load(AtomicOrdering::Relaxed) + own.points.get();
        let far = self.points_far_now(points);
        let (s0, p0, _) = self.read_mode;
        let quiet = scans == s0 && points == p0;
        self.read_mode = (scans, points, quiet);
        let note = &self.mode_note;
        note.near_out.set(!far);
        // Published for the segment work's room (`Shared::write_quiet`),
        // on a change of the flag itself: a handle's read clears it behind
        // the writer's back, and the next quiet commit sets it again.
        if self.opts.merge_parallel_quiet > 0 {
            note.quiet_out.set(quiet);
            if self.shared.write_quiet.load(AtomicOrdering::Relaxed) != quiet {
                self.shared
                    .write_quiet
                    .store(quiet, AtomicOrdering::Release);
            }
        }
    }

    /// Whether the store reads as far from point reads at this commit,
    /// published where it has changed (`Shared::points_far`): no point read
    /// in the store's life, or more than two stores' worth of writes since
    /// the count of them last moved, as the seals and the hand-over read
    /// scans (`reads_around`). `points` is the count, the handles' and the
    /// writer's own; the commit's writes are the live table's log since the
    /// last look, by the table (`State::lives`), since a landing moves the
    /// generation over the same table.
    pub(super) fn points_far_now(&mut self, points: u64) -> bool {
        let (lives, log, keys) = {
            let st = self.state();
            let keys: usize = st
                .segs
                .iter()
                .filter(|s| s.level > 0)
                .map(|s| s.blob.keys())
                .sum();
            (st.lives, st.mem.committed_at().0, keys)
        };
        let batch = if self.points_log.0 == lives {
            log.saturating_sub(self.points_log.1)
        } else {
            log
        };
        self.points_log = (lives, log);
        if points != self.points_seen {
            self.points_seen = points;
            self.since_point = 0;
        } else {
            self.since_point = self.since_point.saturating_add(batch as u64);
        }
        let far = !reads_around(points, self.since_point, keys);
        if self.shared.points_far.load(AtomicOrdering::Relaxed) != far {
            self.shared.points_far.store(far, AtomicOrdering::Release);
        }
        far
    }
}
