//! Creating and opening a store.

use super::*;

/// What a creation asks of its directory first, as a refusal names it.
const ATTRIBUTES: &str = "the attributes of its directory (statx)";

/// What a refusal says beside what an open read of a segment, where files it
/// was to remove stand by it.
const KEPT_BESIDE: &str =
    "the files a crash left beside it, which may hold the same records, were not removed";

impl Db {
    /// The new live WAL for a rotation: a recycled retiree when the pool
    /// has one, else a fresh file -- never over the live file's own name,
    /// which a create would truncate and a retirement would delete.
    pub(super) fn next_wal(&mut self, id: u64, kind: u8) -> Result<Wal> {
        let mut wal = self.next_wal_file(id, kind)?;
        if let Some((cap, frames)) = wal_hold(&self.opts) {
            wal.set_hold(cap, frames);
        }
        Ok(wal)
    }

    pub(super) fn next_wal_file(&mut self, id: u64, kind: u8) -> Result<Wal> {
        let path = Db::wal_path(&self.dir, id);
        if path == self.wal.path {
            return Err(internal("a rotation named the live WAL"));
        }
        if self.opts.recycle_wal() {
            let ahead = wal_ahead(&self.opts);
            if let Some(spare) = self.shared.take_spare() {
                let mut wal = Wal::recycle(
                    &spare,
                    &path,
                    id,
                    kind,
                    self.wal.durable,
                    self.wal.next_link(),
                )
                // Taken from its slot, a spare is nobody's: the rotation
                // made again makes a file of its own, and this one stood
                // in the directory until the next open.
                .inspect_err(|_| drop(vault::remove_file(&spare)))?;
                if let Some((ahead, cap)) = ahead {
                    wal.set_ahead(ahead, cap);
                }
                return Ok(wal);
            }
            let mut wal = Wal::create(&path, id, kind, self.wal.durable, self.wal.next_link())?;
            match ahead {
                Some((ahead, cap)) => {
                    wal.set_ahead(ahead, cap);
                    // A run of small commits goes on across the rotation.
                    wal.ahead_run = self.wal.ahead_run;
                }
                None if self.opts.wal_ahead_bytes == 0 => {
                    // Zeroes written and synced, inside a commit's operation.
                    let _io = self.r.unlend();
                    wal.prefill(self.opts.seal_bytes as u64)?;
                    if let Some(t) = &mut self.wal_trace {
                        t.push((vault::real(&path), vault::len(&path).ok()));
                    }
                }
                None => {}
            }
            return Ok(wal);
        }
        Wal::create(&path, id, kind, self.wal.durable, self.wal.next_link())
    }

    /// The temp name a run of ordered ingest keeps its records under until
    /// the manifest names its segment.
    pub(super) fn direct_tmp(dir: &Path, id: u64) -> PathBuf {
        dir.join(format!("direct-{id:08}.tmp"))
    }

    /// The sequence a segment covers the log to rides its file's name, so the
    /// manifest slot that names the segment says that of it too. A crash after
    /// the slot and before the log files it covers are retired leaves records
    /// that replay skips by sequence rather than takes twice.
    pub(super) fn seg_name(n: u64, end_seq: u64) -> String {
        format!("seg-{n:08}-{end_seq:016}.sup")
    }

    /// The name a full-range piece takes as the store's first partition:
    /// what `apply_promotion` would link it under, with the empty fences.
    pub(super) fn first_partition_name(n: u64, end_seq: u64) -> String {
        format!("par-{n:08}-{end_seq:016}--.sup")
    }

    /// Whether a seal that drains may write the store's first partition
    /// directly: the store holds no segment, so a full-range piece that
    /// carries no tombstone and fits a partition is what the flush's
    /// promotion would link it as, under a second publish. Naming it so
    /// in the seal saves that publish: at ten thousand keys the drain was
    /// a third of the load, and the promotion's link, second open,
    /// directory sync, manifest sync and directory sync a quarter of the
    /// drain.
    ///
    /// Under `Options::adaptive_shape` every seal over an empty store may:
    /// the promotion it saves is the one the segment work would make at
    /// the landing, and until it landed every read took the merge path.
    ///
    /// No segment, and no seal in flight: a seal in flight over an empty
    /// store is the one naming the first partition, and a table a `sync`
    /// hands beside it (`hand_tail`) would have named a second one over
    /// the same range -- the landing's tiling assertion found it. The
    /// count is read before the state, as in `take_fresh_mem`, so a seal
    /// counted out is one whose landing the state shows.
    pub(super) fn seals_first_partition(&self) -> bool {
        // A drain that does not partition promotes a lone piece by link
        // under a manifest of its own (`drain`, `promote_unpartitioned`):
        // the same partition one publish later, so the close names it
        // (`Options::drain_names_partition`).
        let drain_promotes = self.draining
            && (self.opts.partition_on_flush
                || (self.opts.drain_names_partition() && self.opts.flush_schedules));
        if !((drain_promotes || self.opts.adaptive_shape)
            && self.opts.compact()
            && self.opts.promote())
        {
            return false;
        }
        let seals = self.shared.in_seal.load(AtomicOrdering::Acquire);
        self.rehold();
        seals == 0 && self.segs().is_empty()
    }

    /// The largest file a partition may be, in bytes, a kibibyte at the
    /// least (`Options::partition_bytes`).
    pub(super) fn partition_limit(&self) -> u64 {
        self.opts.partition_limit() as u64
    }

    /// Both `seg-` and `par-` names carry id then covered end-sequence in
    /// their first two fields, so one parser serves the manifest, the
    /// orphan sweep and the replay bound.
    pub(super) fn name_field(name: &str, i: usize) -> Option<u64> {
        let rest = name
            .strip_prefix("seg-")
            .or_else(|| name.strip_prefix("par-"))
            .or_else(|| name.strip_prefix("pcs-"))?;
        rest.strip_suffix(".sup")?.split('-').nth(i)?.parse().ok()
    }

    /// A segment's ordered index is named by the two fields a promotion
    /// keeps -- the id and the covered end-sequence -- and not by the
    /// segment's file name, which a promotion rewrites. So a promotion has
    /// nothing to do here at all.
    pub(super) fn ord_name(id: u64, end_seq: u64) -> String {
        format!("ord-{id:08}-{end_seq:016}.oidx")
    }

    pub(super) fn ord_name_for(seg: &str) -> Option<String> {
        Some(Db::ord_name(Db::name_id(seg)?, Db::name_end_seq(seg)?))
    }

    /// Each segment named with its ordered index's name: what a store
    /// under a cipher writes the envelopes of together (`vault::persist`).
    pub(super) fn with_ords(names: &[String]) -> Vec<(String, Option<String>)> {
        names
            .iter()
            .map(|n| (n.clone(), Db::ord_name_for(n)))
            .collect()
    }

    pub(super) fn name_id(name: &str) -> Option<u64> {
        Db::name_field(name, 0)
    }

    /// Whether a segment's name takes `key` in: a `par-` name's fences,
    /// `[lo, hi)` with an empty high fence unbounded, which are the
    /// segment's (`Seg::open`), and a `pcs-` name's high fence, since a
    /// piece may hold keys below the low fence its name gives
    /// (`Seg::below_fence`); a name with none -- a `seg-` name -- or one
    /// that does not read as two fences takes in every key.
    pub(super) fn name_takes(name: &str, key: &[u8]) -> bool {
        let piece = name.starts_with("pcs-");
        let Some(rest) = name
            .strip_prefix("par-")
            .or_else(|| name.strip_prefix("pcs-"))
            .and_then(|r| r.strip_suffix(".sup"))
        else {
            return true;
        };
        let mut f = rest.split('-').skip(2);
        let (Some(lo), Some(hi), None) = (f.next(), f.next(), f.next()) else {
            return true;
        };
        let Some(low) = cmp_hex(key, lo) else {
            return true;
        };
        if !piece && low.is_lt() {
            return false;
        }
        hi.is_empty() || cmp_hex(key, hi).is_none_or(|h| h.is_lt())
    }

    /// Whether segment `name` may hold records of the segment `old`, by their
    /// names. It was written after it or is it: a merge's output, a join's
    /// among them, takes its id from the store's one counter as it is made
    /// (`Emitter::take_id`), when its inputs have theirs, and a promotion
    /// gives a segment another name with the id it had. And their ranges
    /// meet: a key a partition holds is within its name's fences, and a name
    /// that gives a segment no fence on a side has it open there.
    pub(super) fn may_hold(name: &str, old: &str) -> bool {
        let range = |n: &str| {
            let piece = n.starts_with("pcs-");
            let rest = n.strip_prefix("par-").or_else(|| n.strip_prefix("pcs-"));
            let mut f = rest.and_then(|r| r.strip_suffix(".sup")).unwrap_or("");
            f = f.splitn(3, '-').nth(2).unwrap_or("");
            let (lo, hi) = f.split_once('-').unwrap_or(("", ""));
            let lo = if piece { None } else { unhex(lo) };
            (lo.unwrap_or_default(), unhex(hi).filter(|_| !hi.is_empty()))
        };
        let ((lo, hi), (old_lo, old_hi)) = (range(name), range(old));
        Db::name_id(name) >= Db::name_id(old) && fences_overlap(&lo, &hi, &old_lo, &old_hi)
    }

    /// Whether a segment whose first and last keys are these may be the one
    /// `name` names: neither past a fence of the name, but that a piece may
    /// begin below its low one, and one over the last range, a run's, may lie
    /// below it whole (`Seg::below_fence`).
    pub(super) fn name_fits(name: &str, first: &[u8], last: &[u8]) -> bool {
        Db::name_takes(name, first)
            && Db::name_takes(name, last)
            && (name.ends_with("-.sup") || Db::name_reached(name, last))
    }

    /// Whether `last` reaches the low fence a partition's or a piece's name
    /// gives: one with none is reached by every key.
    pub(super) fn name_reached(name: &str, last: &[u8]) -> bool {
        name.strip_prefix("par-")
            .or_else(|| name.strip_prefix("pcs-"))
            .and_then(|rest| cmp_hex(last, rest.split('-').nth(2)?))
            .is_none_or(|o| o.is_ge())
    }

    pub(super) fn name_end_seq(name: &str) -> Option<u64> {
        Db::name_field(name, 1)
    }

    pub(super) fn segment_opts(opts: &Options) -> SegmentOptions {
        let mut s = opts.segment.clone();
        // A store's jobs map their large arrays whatever its memory.
        s.job_buffers.mapped = true;
        // A seed of the writer's own, drawn as its keys are about to be
        // fixed: a seal's, a merge's and a run's alike. A one-file store's
        // rows rest on it: a row holds a file by its length and its first
        // page's CRC-32C, and of what tells one job's file from another's of
        // that length the page holds this seed. A job that drew an earlier
        // one's could have its file taken for that job's. The sequence in
        // the page's note does not tell them apart: it stands beside its own
        // CRC-32C, and a CRC-32C over both is the same whatever it is.
        s.seed = Some(opts.draw_seed());
        s
    }

    /// Creates a store in `dir`, which is absent, empty, or holds a
    /// creation a crash ended before it finished. Any other directory -- a
    /// store, whole or damaged, or files of another -- is refused with
    /// `ErrorKind::Exists` and left as found. Options out of their bounds, or
    /// that do not stand beside each other, are refused with
    /// `ErrorKind::Unsupported` before anything is made.
    ///
    /// Every file of the store is reached by `dir` for the store's life, so
    /// a relative one is resolved here, against the process's working
    /// directory at the call, which may change after. The empty path is
    /// refused.
    pub fn create(dir: impl AsRef<Path>, opts: Options) -> crate::Result<Db> {
        Db::create_in(dir.as_ref(), opts)
    }

    /// `create`, never inlined: once a store, and inlined into a caller that also
    /// runs a loop an operation, the store's making -- the door, the lock,
    /// the log, the reader table and the run's spare -- took registers from
    /// that caller's loop, two moves an operation of the merge probe's.
    #[inline(never)]
    fn create_in(dir: &Path, mut opts: Options) -> crate::Result<Db> {
        check_options(&mut opts)?;
        let dir = &std::path::absolute(dir)?;
        vault::takes_name(dir)?;
        hold_seal_under_recs(&mut opts);
        let starts_random = opts.read_advice.starts_random();
        // Whether something is at `p`; where the system does not say, that,
        // and never that nothing is there.
        let there = |p: &Path| vault::try_exists(p).map_err(|e| vault::wanted(e, ATTRIBUTES));
        // Whether the creation makes the directory itself, which a refusal
        // then takes back (`put_back`).
        let made_dir = std::cell::Cell::new(false);
        let make_dir = || -> Result<()> {
            made_dir.set(!there(dir)?);
            if !made_dir.get() && !vault::is_dir(dir) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "refused: {} is not a directory: a store is created only in an empty \
                         directory; nothing was removed",
                        dir.display()
                    ),
                ));
            }
            // Each missing directory from the top down, the name of the one
            // it is made in behind a barrier first, the lowest found
            // standing included: a creation killed at any step leaves one
            // directory whose name is not durable, the lowest it made,
            // which is what the next to come through it finds standing.
            let mut missing: Vec<&Path> = Vec::new();
            for p in dir.ancestors() {
                if there(p)? {
                    break;
                }
                missing.push(p);
            }
            for (i, p) in missing.iter().rev().enumerate() {
                if let Some(over) = p.parent().filter(|o| o.parent().is_some()) {
                    sync_name(over, i > 0)?;
                }
                // The door (tests/data/door.txt): the store's real directory, which holds the
                // marker before any vault exists, and those above it.
                #[allow(clippy::disallowed_methods)]
                match std::fs::create_dir(p) {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && vault::is_dir(p) => {
                    }
                    r => r.map_err(|e| vault::said(e, "making the directory", p))?,
                }
            }
            Ok(())
        };
        make_dir()?;
        // A step up to the store's lock, taken again from the directory's
        // making where another creation's put back removed the directory
        // under it: once the `LOCK` is made nobody else removes it.
        let standing = |step: &dyn Fn() -> Result<StoreLock>| loop {
            match step() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !there(dir)? => make_dir()?,
                r => return r,
            }
        };
        // A store is created in a directory that is absent, empty, or holds
        // exactly what a creation a crash ended before its first slot
        // landed left (`dir_verdict`). Anything else -- a store of any form,
        // a damaged one, files of another -- is refused and left as found,
        // by a first listing that takes no lock, so that a refusal makes no
        // `LOCK` in a directory of another's. The go-ahead is given only
        // under the store's lock, by a listing read under it, which also
        // names what a sweep removes: a directory that became a store
        // between the two listings is refused there. Under the kernel's key
        // the policy is set on the directory while it is empty, which a
        // `LOCK` beside it would refuse (`ENOTEMPTY`), so the lock follows
        // the policy there and its go-ahead is read under the lock after.
        let names = match vault::names(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            r => r?,
        };
        let first = dir_verdict_at(dir, &names);
        if matches!(first, DirVerdict::Store | DirVerdict::Other) {
            return Err(crate::Error::from(create_refused(dir, &names, &first)));
        }
        #[cfg(feature = "testing")]
        if let Some(seam) = &opts.create_seam {
            (seam.0)();
        }
        // The go-ahead under the lock, by a listing read under it, which
        // also names what a sweep of an unfinished creation removes.
        let go_ahead = |dir: &Path| -> Result<StoreLock> {
            let held = StoreLock::take(dir)?;
            let names = vault::names(dir)?;
            match dir_verdict_at(dir, &names) {
                DirVerdict::Empty => {}
                DirVerdict::Unfinished => {
                    unmake(dir, &names, |d| vault::sync_dir_alone(d))?;
                    vault::sync_dir_alone(dir)?;
                }
                v => return Err(create_refused(dir, &names, &v)),
            }
            Ok(held)
        };
        // Every step from the lock to the store returned is put back if it
        // fails (`put_back`): the directory is left as the creation found
        // it, the first slot included. Ok would claim a durable store whose
        // slot's or directory's sync failed.
        // What the store holds by owner, which a cipher's cache gives way to
        // under a stated budget (`StoreCipher::within`).
        let own: std::sync::Arc<StoreBytes> = Default::default();
        let mut lock = None;
        #[cfg(feature = "cipher")]
        let mut held = None;
        #[cfg(not(feature = "cipher"))]
        let held = None;
        let made = (|| -> Result<()> {
            // The key or the cipher is taken out of the options here and
            // is not kept in them. Under the kernel's key the directory is
            // encrypted before anything is written into it, or nothing is:
            // a store asked for a key writes no plaintext, and the key is
            // the kernel's from here. Under a cipher the marker is written
            // before anything else, and from here the engine names its
            // files in a directory only the vault's door finds (`vault`).
            match std::mem::take(&mut opts.encryption) {
                Encryption::None => {
                    lock = Some(standing(&|| go_ahead(dir))?);
                    vault::refuse_marked(dir)?;
                }
                Encryption::Kernel(key) => {
                    // An unfinished creation is swept under the lock first;
                    // an empty directory has its policy set while it is
                    // empty, and the lock is taken once its policy is set:
                    // a directory made again has it set again.
                    let protect = || {
                        vault::refuse_marked(dir)?;
                        dirkey::protect(dir, &key)
                    };
                    if first == DirVerdict::Unfinished {
                        lock = Some(standing(&|| go_ahead(dir))?);
                        protect()?;
                    } else {
                        lock = Some(standing(&|| protect().and_then(|()| go_ahead(dir)))?);
                    }
                }
                #[cfg(feature = "cipher")]
                Encryption::Cipher(cipher) => {
                    lock = Some(standing(&|| go_ahead(dir))?);
                    cipher_controller(&mut opts);
                    held = Some(vault::Vault::create(
                        dir,
                        &cipher.within(Db::stated_room(&opts, &own)),
                    )?);
                }
            }
            // The directory's own name behind a barrier, those above it
            // being so already (`make_dir`), before a slot can land in it:
            // a store that opens stands under a name a power cut keeps,
            // whatever killed its creation.
            sync_name(dir, made_dir.get())?;
            // The creation's temp name, behind a barrier before anything
            // else of the store is made: every state a crash leaves before
            // the first slot lands holds it, and is read as no store
            // (`Db::open`) and taken again (above).
            #[cfg(feature = "cipher")]
            let decoy = held.as_ref().map(|h| h.dir());
            #[cfg(not(feature = "cipher"))]
            let decoy: Option<PathBuf> = None;
            let at = decoy.as_deref().unwrap_or(dir);
            vault::create(at.join(CREATE_TEMP))?;
            vault::sync_dir_alone(at)
        })();
        let found = Found {
            dir: !made_dir.get(),
            lock: names.iter().any(|n| n == StoreLock::NAME),
        };
        if let Err(e) = made {
            // The vault let go first: its directory is the real one again.
            #[cfg(feature = "cipher")]
            drop(held);
            return Err(crate::Error::from(put_back(dir, found, lock, e)));
        }
        let mut lock = lock.expect("the creation's lock, taken above");
        if held.is_none() {
            if let Err(e) = lock.hold_dir(dir) {
                return Err(crate::Error::from(put_back(dir, found, Some(lock), e)));
            }
        }
        let mut lock = Some(lock);
        let real = dir.to_path_buf();
        // Every step from the barrier to the store returned, as one: one
        // that fails is put back as those before the barrier are, the
        // store dropped first where it was made (`put_back`).
        let made = (|| -> Result<Db> {
            let decoy = held.as_ref().map(vault::Held::dir);
            // A store kept in one file (`Options::one_file`): its data file
            // made, and its table the door's from here, before the first
            // manifest is written, which says how the store is kept, and whose
            // directory fsync below is the data file's name's too. Under a
            // cipher the table is the vault's, whose envelopes are its files.
            let one = match (&held, opts.one_file) {
                (_, false) => None,
                (None, true) => Some(vault::hold_one(onefile::One::create(dir)?)),
                (Some(h), true) => {
                    h.vault().keep_in(onefile::One::create(dir)?);
                    None
                }
            };
            let dir = decoy.as_deref().unwrap_or(dir);
            let mut wal = Wal::create(
                &Db::wal_path(dir, 0),
                0,
                WAL_CHAINED,
                0,
                [0; vault::TAG_LEN],
            )?;
            if let Some((cap, frames)) = wal_hold(&opts) {
                wal.set_hold(cap, frames);
            }
            let mut spare_wal: *mut PathBuf = std::ptr::null_mut();
            let mut next_seg = 0u64;
            // The first run's file, made ahead (`Options::run_spare`): before
            // the manifest below, whose writing ends in a sync of the
            // directory in either shape, so the name is behind one when the
            // store is returned. None under a cipher, whose runs are memory
            // files with no name in the directory until their envelopes.
            let mut spare_run = RunSpare::Off;
            let spare_run_first = false;
            if opts.run_spare && held.is_none() {
                vault::create(Db::direct_tmp(dir, next_seg))?;
                spare_run = RunSpare::Ready(next_seg);
                next_seg += 1;
            }
            if let Some((ahead, cap)) = wal_ahead(&opts) {
                // Pre-written as the commits reach it, and no spare until a
                // retired file is one.
                wal.set_ahead(ahead, cap);
            } else if opts.recycle_wal() && opts.wal_ahead_bytes == 0 {
                // The live file and one spare, both written through, so the
                // first rotation recycles too and no rotation ever pays the
                // pre-write on the commit path.
                wal.prefill(opts.seal_bytes as u64)?;
                let spare = Db::spare_path(dir, 0);
                Wal::create(&spare, 0, WAL_CHAINED, 0, [0; vault::TAG_LEN])?
                    .prefill(opts.seal_bytes as u64)?;
                spare_wal = Box::into_raw(Box::new(spare));
                vault::sync_dir_alone(dir)?;
            }
            // A manifest from birth, naming nothing. Without one, `open` takes
            // every `seg-` file in the directory as live and skips the WAL
            // behind each, which was safe for as long as a segment was fsynced
            // before it was renamed into place; a seal renames first now and
            // syncs after (`Db::seal`), so a crash between leaves a `seg-`
            // file that may be torn, and the manifest is what says it is not
            // the store's. An open refuses a store with no slot.
            //
            // Written under the creation's temp name, synced, and renamed into
            // place, so that the store exists only once its first slot is
            // whole; the directory's fsync after it, which the second slot's
            // making issues, covers the rename and every name made before it.
            {
                // The slot says a log stands (`MANIFEST_HAS_LOG`), whose name
                // was made before the rename that makes this a slot.
                let says = MANIFEST_CLEAN | MANIFEST_HAS_LOG;
                let out = manifest_image(dir, 0, 0, 0, says, &[])?;
                let tmp = dir.join(CREATE_TEMP);
                let f = vault::open_slot(&tmp)?;
                f.plain().write_all_at(&out, 0)?;
                f.sync_data().map_err(|e| vault::wanted(e, vault::SYNCS))?;
                drop(f);
                // Read back as every open of the store reads its files,
                // through a shared mapping, before the store exists: one
                // made where there is none to be had would take commits that
                // no open could answer. The calls an open needs beside it
                // the creation has made by here or makes below: the lock,
                // the writes, the syncs of a file and of the directory.
                crate::bytes::Bytes::read_at(&vault::map(&tmp)?, 0, &mut [0u8; 1])?;
                vault::rename(&tmp, dir.join(MANIFEST_SLOTS[0]))?;
            }
            manifest_make_slots(dir, false, false)?;
            let segs: Vec<std::sync::Arc<Seg>> = Vec::new();
            // The platform's one reading for the whole create (`Platform`).
            let reading = Platform::read(&opts);
            let platform = Platform::Read(&reading);
            let sized = Db::sized_by(&opts, reading.as_ref());
            let sized = Platform::Read(&sized);
            let block_pool: TablePool = (
                own.keeps(0, opts.block_pool(sized)),
                Some(own.tables.clone()),
                opts.room(vault::piece_standing_bytes(held.as_ref(), opts.one_file)),
                own.clone(),
            );
            let mean_key_bytes = 0;
            let data_bytes = 0;
            let part_totals = PartTotals::default();
            let l0_aligned = false;
            let segs_tombs = false;
            let segs_bare = false;
            let parts_scan = false;
            let (parts, piece_runs, placed, fence_words) = State::placing(&segs, l0_aligned);
            let layout = segs
                .iter()
                .take_while(|s| s.level > 0)
                .map(|s| s.blob.id())
                .collect();
            let state = State {
                forms: Reader::forms_for(&segs),
                snap: AtomicPtr::new(std::ptr::null_mut()),
                reader_scans: AtomicU64::new(0),
                forms_at: AtomicUsize::new(FORMS_AT_NONE),
                forms_complete: std::sync::atomic::AtomicBool::new(false),
                scans: AtomicU64::new(0),
                forms_bytes: AtomicUsize::new(0),
                forms_carried: AtomicUsize::new(0),
                segs,
                mem: {
                    // Bound by its records as every later table is
                    // (`MemTable::recs_bound`): the first table of a store is
                    // no exception to the key section's limit.
                    // A store made empty: no merge has keys to hold.
                    let mem = opts.live_table(
                        &block_pool,
                        opts.seal_bytes,
                        Standing::segs(&[]),
                        &AtomicU64::new(0),
                        platform,
                    )?;
                    mem.recs_bound
                        .store(recs_bound(&opts), AtomicOrdering::Relaxed);
                    std::sync::Arc::new(mem)
                },
                frozen: Vec::new(),
                gen: 1,
                forms_gen: 1,
                born: 0,
                lives: 0,
                replaced: std::sync::Mutex::new(Vec::new()),
                mean_key_bytes,
                data_bytes,
                part_totals,
                l0_aligned,
                parts,
                piece_runs,
                placed,
                fence_words,
                segs_tombs,
                segs_bare,
                parts_scan,
                layout,
            };
            let frozen_bytes = Db::resolve_frozen_bytes(&opts, sized);
            let trim_most = Db::trim_most_of(sized.budget(&opts).map(|b| b.limit));
            let memo_room = opts.memo_room(platform);
            let shared = std::sync::Arc::new(Shared {
                state: crate::sync::AtomicPtr::new(Box::into_raw(Box::new(state))),
                pager: held.as_ref().map(|h| h.vault().pager().clone()),
                readers: Readers::new(opts.asym_pins),
                retired: RetireList::of_states(),
                raw_ahead: std::sync::atomic::AtomicBool::new(raw_ahead_on(data_bytes)),
                advice: std::sync::atomic::AtomicU8::new(if starts_random {
                    ADVICE_FAR
                } else {
                    0
                }),
                near: Default::default(),
                retired_forms: RetireList::of_forms(&own),
                retired_snaps: RetireList::new(),
                snap_builds: AtomicU64::new(0),
                snap_stood: AtomicU64::new(0),
                same_blocks_asked: [AtomicU64::new(0), AtomicU64::new(0)],
                frozen_sorts: AtomicU64::new(0),
                unshaped_wake: std::sync::atomic::AtomicBool::new(false),
                maint_thread: std::sync::OnceLock::new(),
                idle_asleep: IdleFlag::default(),
                idle: IdleCounts::default(),
                maint_cpu_ns: AtomicU64::new(0),
                convert_build_ns: AtomicU64::new(0),
                convert_total_ns: AtomicU64::new(0),
                pass_ns: [const { AtomicU64::new(0) }; 4],
                fill_walked: AtomicU64::new(0),
                fill_passes: AtomicU64::new(0),
                fill_cuts: AtomicU64::new(0),
                forms_not_made: AtomicU64::new(0),
                fill_deferred: AtomicU64::new(0),
                fill_owed_due: AtomicU64::new(0),
                ahead_cold: AtomicU64::new(0),
                #[cfg(feature = "testing")]
                ord_rebuilt: AtomicU64::new(0),
                ord_rebuilt_at_install: AtomicU64::new(0),
                key_returns: Default::default(),
                store_checks: Default::default(),
                attn_bits: std::sync::atomic::AtomicU8::new(if held.is_some() {
                    ATTN_PAGED
                } else {
                    0
                }),
                #[cfg(feature = "testing")]
                bare_walks: [AtomicU64::new(0), AtomicU64::new(0)],
                #[cfg(feature = "testing")]
                pieces_widened: 0,
                as_older: std::sync::atomic::AtomicBool::new(false),
                cond_hold: std::sync::atomic::AtomicU8::new(0),
                z: zfile::ZEvents::default(),
                retired_z: RetireList::of_files(),
                retired_heads: RetireList::new(),
                heads_events: [
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                ],
                next_dead: AtomicU64::new(1),
                zbuild_hold: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(zhold_of(&opts))),
                zthread_hold: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)),
                zthread_leave: AtomicU64::new(0),
                life: Life::new(),
                z_finish_live: std::sync::atomic::AtomicUsize::new(0),
                z_finish_threads: std::sync::Mutex::new(Vec::new()),
                z_finish_wakers: Wakers::new(),
                seal_wakers: Wakers::new(),
                room_wakers: Wakers::new(),
                merge_wakers: Wakers::new(),
                z_job_wakers: Wakers::new(),
                given_wakers: Wakers::new(),
                #[cfg(test)]
                panic_zjob: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                panic_finish: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                fail_finish_spawn: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                refuse_threads: std::sync::atomic::AtomicU8::new(REFUSE_AT_MAKING.get()),
                #[cfg(test)]
                panics: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                finish_joining: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                form_joining: std::sync::atomic::AtomicBool::new(false),
                no_links: Default::default(),
                #[cfg(test)]
                refuse_links: Default::default(),
                #[cfg(test)]
                finish_end_pause: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                ahead_gate: Default::default(),
                #[cfg(test)]
                joins_begun: AtomicUsize::new(0),
                #[cfg(all(test, feature = "cipher"))]
                grace_hold: Default::default(),
                #[cfg(test)]
                trim_gate: Default::default(),
                z_finish_names: std::sync::Mutex::new(Vec::new()),
                z_finish_coded: std::sync::Mutex::new(Vec::new()),
                z_left_seals: std::sync::Mutex::new(std::collections::HashMap::new()),
                fail_zbuild: std::sync::atomic::AtomicBool::new(false),
                fail_return_rank: std::sync::atomic::AtomicBool::new(false),
                z_convert_ask: AtomicU64::new(0),
                z_redrop_owe: std::sync::atomic::AtomicBool::new(false),
                zgate: ZGate::new(opts.zpages),
                block_pool: block_pool.0.clone(),
                piece_pool: block_pool.3.keeps(1, opts.piece_pool(&block_pool)),
                table_pool: block_pool.clone(),
                asks: AskCounts::default(),
                run_remaps: AtomicU64::new(0),
                stream_recycled: AtomicU64::new(0),
                runs: Default::default(),
                manifest_seq: AtomicU64::new(0),
                log_covered: AtomicU64::new(0),
                forms_cloned: AtomicU64::new(0),
                settle_placed: AtomicU64::new(0),
                settle_converted: AtomicU64::new(0),
                settle_gathered: AtomicU64::new(0),
                form_takes: AtomicU64::new(0),
                forms_rebased: AtomicU64::new(0),
                forms_recut: AtomicU64::new(0),
                deltas_recut: AtomicU64::new(0),
                settle_sheds_declined: AtomicU64::new(0),
                canon_tried: AtomicU64::new(0),
                canon_hit: AtomicU64::new(0),
                rd_scans: AtomicU64::new(0),
                rd_blocks: AtomicU64::new(0),
                scans_life: AtomicU64::new(0),
                scans_merged: AtomicU64::new(0),
                merge_head_inputs: AtomicU64::new(0),
                merge_record_inputs: AtomicU64::new(0),
                merge_ahead_asks: AtomicU64::new(0),
                merge_ahead_bytes: AtomicU64::new(0),
                merge_syncs: AtomicU64::new(0),
                writer_held: AtomicU64::new(0),
                writer_turns: AtomicU64::new(0),
                merge_cap_cuts: AtomicU64::new(0),
                merge_cut_bytes: AtomicUsize::new(0),
                #[cfg(test)]
                join_parts: AtomicU64::new(0),
                #[cfg(test)]
                twin_next_merge: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                second: SECOND.get(),
                #[cfg(test)]
                last_merge_first: AtomicU64::new(0),
                merge_helpers: AtomicU64::new(0),
                reads_near: std::sync::atomic::AtomicBool::new(false),
                scans_far_at: AtomicU64::new(u64::MAX),
                mode_scans: AtomicU64::new(0),
                mode_points: AtomicU64::new(0),
                live_handles: AtomicUsize::new(0),
                scan_handles: AtomicUsize::new(0),
                table_handles: AtomicUsize::new(0),
                shared_cap: AtomicUsize::new(opts.shared_cap(opts.seal_bytes)),
                writer_slots: std::sync::Mutex::new(Vec::new()),
                write_counts: Grown::new(WriteCount::new),
                writes_departed: AtomicU64::new(0),
                writer_pin: AtomicUsize::new(usize::MAX),
                share_idle: Default::default(),
                shares: opts.shares(),
                ended: std::sync::atomic::AtomicBool::new(false),
                index_facts: opts.key_check == KeyCheck::AtFirstRead,
                read_asks: std::sync::atomic::AtomicU8::new(merge_asks_of(&opts)),
                share_counts: Default::default(),
                share_populated: AtomicU64::new(0),
                shared_write_hold_us: AtomicU64::new(0),
                shared_writes_held: AtomicU64::new(0),
                shared_grace_hold: std::sync::atomic::AtomicU8::new(0),
                writer_forms_off: std::sync::atomic::AtomicBool::new(false),
                write_quiet: std::sync::atomic::AtomicBool::new(false),
                commits_read: AtomicU64::new(0),
                blk_reader: AtomicU64::new(0),
                blk_engine: AtomicU64::new(0),
                blk_upkeep: AtomicU64::new(0),
                forms_events: Default::default(),
                snap_extends: AtomicU64::new(0),
                snap_lean_builds: AtomicU64::new(0),
                snap_refreshes: AtomicU64::new(0),
                next_seg: AtomicU64::new(next_seg),
                ords: std::sync::Arc::new(OrdsOwed::new(&opts, dir, &block_pool)),
                seal_counts: SealCounts::default(),
                drain_steps: DrainSteps::new(),
                in_seal: AtomicUsize::new(0),
                in_merge: AtomicUsize::new(0),
                in_merge_bytes: AtomicU64::new(0),
                merges_put_off: AtomicU64::new(0),
                merge_put_off_for: std::sync::atomic::AtomicI32::new(0),
                forms_short: std::sync::atomic::AtomicBool::new(false),
                seal_hold: std::sync::atomic::AtomicU16::new(0),
                #[cfg(feature = "testing")]
                seal_landing_bound: std::sync::Mutex::new((None, false)),
                #[cfg(feature = "testing")]
                seals_at_landing: AtomicUsize::new(0),
                #[cfg(test)]
                failing_stays: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "testing")]
                seal_joins_begun: AtomicU64::new(0),
                owed_slots_held: AtomicU64::new(0),
                merge_hold: std::sync::atomic::AtomicU8::new(0),
                plan_hold: std::sync::atomic::AtomicU8::new(0),
                forms_position_hold: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "testing")]
                ahead_hold: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                ahead_stands: std::sync::atomic::AtomicBool::new(false),
                seal_wedged: crate::sync::AtomicBool::new(false),
                landing_owed: std::sync::atomic::AtomicBool::new(false),
                owed_wakers: Wakers::new(),
                wedge_cause: std::sync::Mutex::new(None),
                fail_landing: std::sync::atomic::AtomicBool::new(false),
                presync_seam: std::sync::atomic::AtomicU8::new(0),
                #[cfg(feature = "testing")]
                open_synced: Vec::new(),
                failed_presync: std::sync::Mutex::new(None),
                #[cfg(feature = "testing")]
                slot_watch: std::sync::Mutex::new(None),
                slot_watching: std::sync::atomic::AtomicU8::new(0),
                tear_slot: std::sync::atomic::AtomicBool::new(false),
                fail_slot_sync: std::sync::atomic::AtomicBool::new(false),
                slot_synced: [AtomicU64::new(0), AtomicU64::new(0)],
                #[cfg(feature = "testing")]
                slot_fell_back: false,
                fail_seal_dir_sync: std::sync::atomic::AtomicBool::new(false),
                fail_seal_sync: std::sync::atomic::AtomicBool::new(false),
                fail_dir_barrier: std::sync::atomic::AtomicBool::new(false),
                dir_guards: AtomicU64::new(0),
                retired_names: std::sync::Mutex::new(Vec::new()),
                fail_spare_sync: std::sync::atomic::AtomicBool::new(false),
                maint_err: crate::sync::AtomicPtr::new(std::ptr::null_mut()),
                forked: forked::Forked::new(),
                maint_stop: std::sync::atomic::AtomicBool::new(false),
                spare_wal: AtomicPtr::new(spare_wal),
                spare_run: std::sync::Mutex::new(spare_run),
                spare_run_first: std::sync::atomic::AtomicBool::new(spare_run_first),
                spare_named_hold: std::sync::atomic::AtomicBool::new(false),
                spare_run_off: std::sync::atomic::AtomicBool::new(false),
                snap_sealed: AtomicU64::new(0),
                snap_on_table: AtomicU64::new(0),
                apply_abandons: AtomicU64::new(0),
                #[cfg(feature = "testing")]
                settle_run_bytes: AtomicU64::new(0),
                #[cfg(feature = "testing")]
                forms_refused: AtomicU64::new(0),
                resume_forms: std::sync::atomic::AtomicBool::new(false),
                upkeep: Lend::default(),
                upkeep_lives: crate::sync::AtomicU64::new(u64::MAX),
                mem_limit: AtomicU64::new(
                    Db::room_of(&opts, 0, reading.as_ref()).unwrap_or(u64::MAX),
                ),
                keep_bytes: AtomicU64::new(Db::resolve_keep_bytes(&opts, sized)),
                frozen_bytes: AtomicU64::new(frozen_bytes),
                seal_div: Db::seal_div_of(&opts),
                auto_cache_bytes: block_pool
                    .3
                    .floored(&opts, Db::resolve_auto_cache(&opts, sized)),
                trim_most: AtomicUsize::new(trim_most),
                memo_room: memo_room.clone(),
                tables_refusals: AtomicU64::new(0),
                cache_bindings: AtomicU64::new(0),
                cache_growths: AtomicU64::new(0),
                cache_cuts: Default::default(),
                cache_copies_grants: AtomicU64::new(0),
                cache_copies_revokes: AtomicU64::new(0),
                copies_stand: std::sync::atomic::AtomicUsize::new(0),
                copies_building: Default::default(),
                points_far: std::sync::atomic::AtomicBool::new(true),
                cache_bound_any: std::sync::atomic::AtomicBool::new(false),
                abandon_at: AtomicU64::new(u64::MAX),
                outran_at: AtomicU64::new(u64::MAX),
                abandons: AtomicU64::new(0),
                drop_reasons: Default::default(),
                rebase_refusals: Default::default(),
                forms_off_entries: AtomicU64::new(0),
                forms_off_exits: AtomicU64::new(0),
                forms_off_scans: AtomicU64::new(0),
                forms_off_stale: AtomicU64::new(0),
                abandons_pinned: AtomicU64::new(0),
                abandons_unscanned: AtomicU64::new(0),
                tables_landed: AtomicU64::new(0),
                upkeep_hold_at: std::sync::atomic::AtomicU8::new(0),
                upkeep_holding: std::sync::atomic::AtomicBool::new(false),
                kept_hold: std::sync::atomic::AtomicU8::new(0),
                kept_holding: std::sync::atomic::AtomicU8::new(0),
                trim_wanted: std::sync::atomic::AtomicBool::new(false),
                trim_owed: AtomicU64::new(0),
                trim_asked: AtomicU64::new(0),
                room_given: AtomicU64::new(0),
                fault_ns: AtomicU64::new(0),
                blocks_walked: AtomicU64::new(0),
                trim_refills: std::sync::atomic::AtomicBool::new(false),
                refill_due: std::sync::atomic::AtomicBool::new(false),
                trim: std::sync::Mutex::new(Trim {
                    least: trim_most / 4,
                    ..Trim::default()
                }),
                trims: AtomicU64::new(0),
                room_trim_asks: AtomicU64::new(0),
                trim_returned: AtomicU64::new(0),
                trim_for_room: std::sync::atomic::AtomicBool::new(false),
                trim_for_quiet: std::sync::atomic::AtomicBool::new(false),
                handles_freed: AtomicUsize::new(0),
                memos_freed: AtomicUsize::new(0),
                own_most: AtomicUsize::new(0),
                trim_looks: AtomicU64::new(0),
                trim_ns: AtomicU64::new(0),
                fit_swept: AtomicUsize::new(0),
                fit_skips: std::sync::atomic::AtomicU32::new(0),
                trim_thread: std::sync::OnceLock::new(),
                trimmer: std::sync::Mutex::new(TrimSlot::default()),
                trim_hold: std::sync::atomic::AtomicBool::new(false),
                trim_begun: AtomicU64::new(0),
                #[cfg(test)]
                free_hold: Default::default(),
            });
            shared.list()?;
            // The cache's evictor waits out this table's readers from here on
            // (`PagerGrace`), before any thread of the store exists to read
            // under a pin: set after them, a thread started in between read
            // under a pin nobody waited for.
            #[cfg(feature = "cipher")]
            if let Some(p) = &shared.pager {
                p.set_grace(Some(std::sync::Arc::new(PagerGrace(shared.clone()))));
            }
            let writer_pin = shared
                .readers
                .claim_engine()
                .ok_or_else(|| internal("reader table: the engine's slots are taken"))?;
            shared.writer_pin.store(writer_pin, AtomicOrdering::Release);
            let pin_slot = Some(writer_pin);
            let undo_on = opts.put_in_place && !opts.held_frames;
            let line = SlotLine::of(&shared.readers, None, pin_slot);
            let zmemo = opts.handle_memo(&memo_room, &shared.table_pool.3);
            let r = Reader {
                shared,
                counted: false,
                understudy: false,
                looks: LOOKS_NONE,
                scan_ns: std::cell::Cell::new([0; 6]),
                forms_off_now: std::cell::Cell::new(false),
                ord_served: std::cell::Cell::new(0),
                lone_reads: std::cell::Cell::new(0),
                lean_ops: std::cell::Cell::new(0),
                cond_again: std::cell::Cell::new(0),
                lean_fell: std::cell::Cell::new(false),
                fall_asks: std::cell::Cell::new(0),
                rmw_below: std::cell::Cell::new(0),
                placed_live_probes: std::cell::Cell::new(0),
                copy_reads: std::cell::Cell::new(0),
                layer_reads: std::cell::Cell::new(0),
                placed_reads: std::cell::Cell::new(0),
                live_ended: std::cell::Cell::new(0),
                ord_declined: std::cell::Cell::new(0),
                zmemo,
                zwin: std::cell::Cell::new(ZWindow::closed()),
                attn_open: std::cell::Cell::new(0),
                lists_at: std::cell::Cell::new(LISTS_LOOK),
                attn: std::cell::Cell::new(u8::from(
                    opts.zpages_writer_census
                        && opts.zpages == ZPages::Auto
                        && !z_auto_inert(&opts),
                )),
                slot: None,
                pin_slot,
                line,
                depth: std::cell::Cell::new(0),
                isolation: std::cell::Cell::new(Isolation::Dirty),
                asked: std::cell::Cell::new(Isolation::Dirty),
                page_snap: std::cell::Cell::new(false),
                snap_owed: std::cell::Cell::new(false),
                upto: std::cell::Cell::new(u64::MAX),
                reaching: std::cell::Cell::new(false),
                look_slot: std::cell::Cell::new(None),
                moved_pin: std::cell::Cell::new(None),
                moved: std::cell::Cell::new(None),
                moved_under: std::cell::RefCell::new(Vec::new()),
                cursors: std::cell::Cell::new(0),
                cursor_upto: std::cell::Cell::new(false),
                held: AtomicPtr::new(std::ptr::null_mut()),
                wm: std::cell::Cell::new(SEE_ALL),
                opts,
                fs: FormsCell::new(),
                signalled: std::cell::Cell::new((0, usize::MAX)),
                scanned: std::cell::Cell::new(false),
                walked: std::cell::Cell::new(0),
                mode_note: ModeNote::default(),
                log_bound: std::cell::Cell::new(usize::MAX),
                len_bound: std::cell::Cell::new(usize::MAX),
                force_due: std::cell::Cell::new(false),
                share_scanned: std::cell::Cell::new(0),
                idle_rent: std::cell::Cell::new([0; 3]),
                share_passed: std::cell::Cell::new(0),
                filing: std::cell::Cell::new(false),
                shared_local: std::cell::RefCell::new(TableLocal::default()),
                wrote_shared: std::cell::Cell::new(false),
            }
            .paged_bits()
            .writer_rests()
            .tallied();
            let maint = MaintHome::Here(Box::new(Maint::new(
                r.maint_reader()?,
                dir,
                0,
                Vec::new(),
                0,
                SlotChoice { durable: 0 },
                (0, true),
            )?));
            // SAFETY: the one key of the store this create makes, moved into
            // the `Db` it returns.
            let wkey = unsafe { WriterKey::new() };
            let direct_inline = Db::direct_inline_of(&r.opts);
            let trim_at_close = TrimAtClose::new(r.opts.forms_trim_bytes);
            let mut db = Db {
                dir_held: vault::hold_dir(dir)?,
                r,
                wkey,
                maint,
                dir: dir.to_path_buf(),
                wal,
                wal_id: 0,
                closed_wals: Vec::new(),
                loose_wals: Vec::new(),
                loose_runs: Vec::new(),
                drain_run: None,
                mem_bytes: 0,
                sealing_bytes: 0,
                open_replayed: [0; 2],
                puts_in_place: 0,
                in_place_at: (u64::MAX, u64::MAX),
                remade_at: 0,
                undo: Undo {
                    on: undo_on,
                    ..Undo::default()
                },
                run_seed: None,
                trim_at_close,
                direct: None,
                mem_handed: None,
                seal_handed: None,
                read_mode: (0, 0, true),
                max_key: Vec::new(),
                direct_inline,
                unraised_deletes: false,
                shared_local: TableLocal::default(),
                share_next: false,
                share_own: 0,
                share_rent: 0,
                share_seen: 0,
                share_wrote: false,
                look_dropped: false,
                max_key_stale: false,
                max_key_high: false,
                max_key_below: Vec::new(),
                max_key_short: false,
                share_quiet: false,
                share_flip: std::cell::Cell::new(false),
                pending_err: None,
                pending_refusal: false,
                refusal_told: 0,
                run_unsaid: false,
                lost: None,
                fail_log_sync: 0,
                #[cfg(feature = "testing")]
                log_sync_watch: None,
                fail_guard: 0,
                wal_trace: None,
                #[cfg(feature = "testing")]
                wal_opened: Vec::new(),
                run_fault_open: 0,
                wal_dir_unsynced: false,
                upkeeper: None,
                upkeep_log: (0, 0),
                points_log: (0, 0),
                points_seen: 0,
                since_point: 0,
                upkeep_life: 0,
                upkeep_since_scan: 0,
                unscanned: Unscanned::default(),
                pace_runs: PaceRuns::default(),
                pace_left: PaceLeft::default(),
                wal_ahead_done: (0, 0),
                wal_held_done: (0, 0, 0, 0),
                forms_off_quiet: 0,
                forms_off_log: (0, 0),
                forms_off_life: 0,
                seal_life: 0,
                seal_since_scan: 0,
                upkeep_lent: 0,
                upkeep_floor: 0,
                upkeep_big: 0,
                upkeep_hand: Hand::Lend,
                upkeep_file_first: false,
                unsynced: 0,
                flushed: 0,
                unframed_to: 0,
                phase_ns: [0; 3],
                draining: false,
                presync_failed: None,
                vault: held,
                one,
                hand_early: false,
                drain_early: false,
                drain_first: false,
                lock: lock.take().expect("the creation's lock, taken above"),
            };
            // What the making of the store read of its files, read: a
            // segment's open that met a chunk failing its tag has answered as
            // if the bytes were not there.
            let after = (|| -> Result<()> {
                if let Some(p) = &db.shared.pager {
                    p.check()?;
                }
                db.go_away()
            })();
            if let Err(e) = after {
                // The lock kept through the store's drop, for the put back
                // after it: a stand-in, a second descriptor of the lock's
                // description that gives nothing up, goes down with the store.
                return Err(match db.lock.stand_in() {
                    Ok(stand) => {
                        lock = Some(std::mem::replace(&mut db.lock, stand));
                        drop(db);
                        e
                    }
                    Err(s) => {
                        drop(db);
                        vault::reworded(
                            &e,
                            format!(
                                "{e}; and the creation's lock could not be kept to put back what \
                                 it made: {s}: {NOT_PUT_BACK}"
                            ),
                        )
                    }
                });
            }
            db.start_trimmer();
            if db.opts.malloc_mmap_threshold > 0 {
                heap::set_mmap_threshold(db.opts.malloc_mmap_threshold);
            }
            Ok(db)
        })();
        made.map_err(|e| put_back(&real, found, lock.take(), e))
            .map_err(crate::Error::from)
    }

    /// An open's verdict on `dir` before it reads a store there
    /// (`dir_verdict`): a store goes on to be opened; an empty directory,
    /// files of another and what a creation a crash ended left are no store,
    /// answered with nothing made. The last is decided under the store's
    /// lock, by a listing read under it: the `LOCK` stands in every
    /// unfinished creation's directory, so taking it makes no file, and a
    /// creation in flight in another process holds it, which is answered in
    /// the lock's own words; one that finished between the two listings is
    /// a store, opened with the lock held, which is handed back. A
    /// directory whose names cannot be read goes on to the open's own
    /// answer. Asked once the directory's names are the store's to read:
    /// after the refusal of a directory encrypted under a key the kernel
    /// does not hold, or under the kernel's key once it is held.
    pub(super) fn open_verdict(dir: &Path) -> Result<Option<StoreLock>> {
        let Ok(names) = vault::names(dir) else {
            return Ok(None);
        };
        match dir_verdict_at(dir, &names) {
            DirVerdict::Store => Ok(None),
            DirVerdict::Unfinished => {
                let lock = StoreLock::take(dir)?;
                let names = vault::names(dir)?;
                match dir_verdict_at(dir, &names) {
                    DirVerdict::Store => Ok(Some(lock)),
                    v => Err(no_store(dir, &names, &v)),
                }
            }
            v => Err(no_store(dir, &names, &v)),
        }
    }

    /// Opens the store in `dir`, and never makes one: a directory that
    /// holds no store, and a directory that is not there, are answered with
    /// `ErrorKind::NoStore`, and nothing is written (`Db::create` makes a
    /// store). A relative `dir` is resolved at the call, as `Db::create`'s
    /// is.
    ///
    /// Open from the directory alone. A segment the manifest names is
    /// complete: the manifest is written after the segment's fsync, and a
    /// segment under its final name that the manifest does not name may be
    /// one a seal renamed into place and never synced, swept here. The WAL
    /// replays whatever outlived the last seal, torn tail tolerated. A
    /// directory with no segments, a manifest slot and a WAL is a store
    /// killed before its first seal, and it opens. An open is also how
    /// a store that kept a failed sync of its log or of an ordered run's
    /// file answers commits again (`SyncPolicy`): it reads what the device
    /// holds, the run's file to its last commit marker. So is a store whose
    /// seal failed to make its segments durable: no manifest named them,
    /// and the open replays the log that holds their writes and recovers a
    /// run's from its temp name.
    ///
    /// The manifest's slots, the log's files, and of an ordered run what its
    /// file does not say the device holds, are read from the device, since the
    /// page cache keeps what a failed write to the device lost: the open gives
    /// those pages back before it reads them, which waits for those a killed
    /// process left to be written. That is the price of an open that answers
    /// with nothing the device lacks: at most every byte of the log and of the
    /// runs no manifest covers yet, written and read back, which
    /// `Options::seal_bytes` bounds where seals keep up with the writes, and
    /// next to nothing after a clean close. A file whose pages the
    /// kernel keeps all the same, another process having it mapped or the
    /// system giving no such advice, is read as it is and copied to a new
    /// file under its name once the open has decided, which takes its size in
    /// room; one on a filesystem that is memory is taken as it stands.
    ///
    /// What the open replays from the log is visible from the open on, and
    /// durable once the open has returned, under every `SyncPolicy`: a power
    /// cut can still take it out of the device's own cache, so the open syncs
    /// each log file it replayed a frame of, and fails where that sync does. A
    /// log file that begins with a sector of zeroes, the first page of a file
    /// no sync ever covered and a power cut lost, is a log with nothing in it;
    /// a header that is neither a log's nor zeroes over its first sector is
    /// refused.
    ///
    /// Both manifest slots are fdatasynced as the open found them before it
    /// removes any file the slot it takes does not name -- under a cipher,
    /// an envelope neither slot names included -- or writes over either slot:
    /// the slot it takes, and the other, which a process kill part way
    /// through a publish into it may have left torn. An fdatasync of each
    /// small file, through the descriptor it was read through; a slot file
    /// that is not there is not made.
    ///
    /// The open removes and writes nothing until the slot it takes is held
    /// to the directory -- but for a file's own name, given back from the
    /// second one a failed sync of the directory left it -- and refuses, with
    /// every file left as it found it, where that slot cannot be the store: a
    /// segment it names is not in the directory; no slot can be read beside
    /// any segment, log file or data file of a store's, or under a cipher
    /// beside segments' envelopes, since every store has a slot from its
    /// creation on; or, in the clear, a segment the slot does
    /// not name, newer than every segment it names and within what it
    /// covers, has a last key that no segment the slot names and no run's
    /// temp name holds -- which a crash never leaves, and damage that
    /// passes over a newer slot can. Only that one key of such a segment
    /// is read, and only in the segments whose fences take it in. In the
    /// clear the directory's one listing says which names are there; under
    /// a cipher each envelope a slot names is looked for. Under a cipher such
    /// a segment's envelope has its key in no slot the open can read: it is
    /// swept, and its writes are replayed from the log. An open that passes
    /// over a damaged slot is refused where the log the slot before it needs
    /// has gone.
    /// A store with one slot file, which the shape before the slots left,
    /// gets the other, the directory fsynced before it is made and after,
    /// before a segment is removed.
    ///
    /// Options are refused as `Db::create` refuses them, before the
    /// directory is read.
    pub fn open(dir: impl AsRef<Path>, opts: Options) -> crate::Result<Db> {
        Db::open_in(dir.as_ref(), opts)
    }

    fn open_in(dir: &Path, mut opts: Options) -> crate::Result<Db> {
        check_options(&mut opts)?;
        let dir = &std::path::absolute(dir)?;
        vault::takes_name(dir)?;
        // No directory: no store, said as an open says it of an empty one,
        // the system's answer under it, before anything asks the directory
        // anything else.
        if let Err(e) = vault::dir_exists(dir) {
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) {
                return Err(no_directory(dir, e).into());
            }
        } else if !vault::is_dir(dir) {
            let e = std::io::Error::from(std::io::ErrorKind::NotADirectory);
            return Err(no_directory(dir, e).into());
        }
        hold_seal_under_recs(&mut opts);
        // An open opens a store and never makes one: a directory with no
        // store in it -- empty, holding only files of another, or what a
        // creation a crash ended left, which is not read as a store's damage
        // (`Db::create` takes such a directory again) -- is answered so,
        // with nothing made (`Db::open_verdict`), first in each arm below:
        // under the kernel's key once the key is held, which makes the
        // names readable.
        let lock_taken;
        // Before anything is read, the store held to the way it is asked
        // to open. Under the kernel's key, the directory held to the key.
        // With none, an encrypted directory whose key the kernel does not
        // hold refused by name, since its files' names are encrypted too
        // and it would read as a store of nothing. Under a cipher, the
        // store held to it: a store under one opens under it alone, and a
        // cipher given to a store in the clear is refused, since the store
        // would go on in the clear. And a store under a cipher is refused
        // where it is given anything else.
        // The mark the caller holds of the store, which the walk of the log
        // holds where the history ends to (`StoreCipher::expect`).
        let expect_seq: Option<u64> = match &opts.encryption {
            #[cfg(feature = "cipher")]
            Encryption::Cipher(c) => c.expected().map(|mark| mark.seq()),
            _ => None,
        };
        // What the store holds by owner, which a cipher's cache gives way to
        // under a stated budget (`StoreCipher::within`).
        let own: std::sync::Arc<StoreBytes> = Default::default();
        // The store under a cipher and, beside it, what is left to do of
        // its opening once the lock is taken.
        type Owed = Box<dyn FnOnce() -> Result<()>>;
        let (held, owed): (_, Option<Owed>) = match std::mem::take(&mut opts.encryption) {
            Encryption::None => {
                dirkey::refuse_locked(dir)?;
                lock_taken = Db::open_verdict(dir)?;
                vault::refuse_marked(dir)?;
                (None, None)
            }
            Encryption::Kernel(key) => {
                dirkey::unlock(dir, &key)?;
                lock_taken = Db::open_verdict(dir)?;
                vault::refuse_marked(dir)?;
                (None, None)
            }
            #[cfg(feature = "cipher")]
            Encryption::Cipher(cipher) => {
                dirkey::refuse_locked(dir)?;
                lock_taken = Db::open_verdict(dir)?;
                cipher_controller(&mut opts);
                let given = cipher.within(Db::stated_room(&opts, &own));
                let held = vault::Vault::open(dir, &given)?;
                let owed = held.owed_under_lock(given);
                (Some(held), Some(Box::new(owed)))
            }
        };
        // The lock on the directory itself, once the encryption the store
        // is asked to open under has been held to it -- the kernel's key
        // is what makes its names readable -- and before anything else of
        // it is read or written: an open sweeps the files its manifest does
        // not name, which beside a live store are the seal and the merges
        // it has in flight. Taken already where the directory read as an
        // unfinished creation (above).
        let mut lock = match lock_taken {
            Some(l) => l,
            None => StoreLock::take(dir)?,
        };
        if held.is_none() {
            lock.hold_dir(dir)?;
        }
        if let Some(owed) = owed {
            owed()?;
        }
        let decoy = held.as_ref().map(vault::Held::dir);
        // The directory the caller named, which a refusal names.
        let named = dir;
        let dir = decoy.as_deref().unwrap_or(dir);
        // Under a cipher nothing of a segment is decrypted by an open but
        // what the open reads -- a header, a key or two, a level-0 piece's
        // keys for its Bloom -- and this thread, which pins no slot of a
        // reader table until the store exists, holds the store's cache
        // for those reads (`pager::Hold`), through its own syncs too, since
        // nothing else fills the cache of a store not yet open.
        let opening = held.as_ref().map(|h| h.vault().pager().hold().alone());
        // The manifest is the truth, and every store made by `create` has
        // one from birth; a store without one is refused
        // (`Db::no_slot_refusal`).
        // The newest valid slot, refused where it marks a name pending
        // (`MANIFEST_PENDING`), as an option of 0.1.0's had a slot name a
        // seal's segments before they were durable. The slot before it is
        // not taken in its place. A store from before the flags, any slot
        // of version 2 or 1, gets both slots rewritten in this version
        // below, since a reader of those versions skips a slot it cannot
        // parse for one it can, and would take the older state for the
        // store.
        //
        // The files whose pages the kernel keeps are read as they are, and
        // copied once the open has decided (`kept`, below).
        let mut kept = Db::drop_slots(dir)?;
        let (mut slots, mut slot_files) = manifest_read_all(dir)?;
        let read = |slots: &[Manifest]| -> Vec<(usize, u64)> {
            slots.iter().map(|m| (m.slot, m.seq)).collect()
        };
        let slots_read = read(&slots);
        // Every slot's version, the older one's too: a slot a newer release
        // wrote is refused whichever slot is the newest, before anything
        // below changes the directory.
        for m in &slots {
            check_store_format(dir, m.format)?;
        }
        // A slot of a store format before this one's is rewritten too: the
        // store is this version's from its first write on, and a release
        // from before must be refused by the manifest before it reads a
        // log it would take for a damaged one.
        let upgrade = slots
            .iter()
            .any(|m| !matches!(m.format, STORE_FORMAT | STORE_FORMAT_ONE));
        if slots.first().is_some_and(|m| m.pending) {
            return Err(unsupported(
                "refused: the newest manifest slot that can be read names a segment not yet \
                 durable, as a store of release 0.1.0 under its manifest_pending does, and \
                 this release takes no such slot; open and close the store once with 0.1.0 \
                 first, that option off; nothing was removed",
            )
            .into());
        }
        // A store with no slot to read is no store a creation made, each of
        // which has one from birth: refused before anything is synced,
        // removed or written (`Db::no_slot_refusal`).
        if slots.is_empty() {
            return Err(Db::no_slot_refusal(dir, named, held.is_some())?.into());
        }
        let manifest: Manifest = slots.remove(0);
        // The slot taken is the newest that checks: the other only where the
        // newest did not check -- the write a power cut tore, which is the
        // newer, since a publish writes the slot an open did not take and the
        // open syncs both before it writes anything. So the sequence the walk
        // of the log takes as covered, and the place it begins at, never fall
        // behind what an earlier open took but by damage to a synced slot. A
        // fall back past the other slot is counted (`Db::slot_fell_back`).
        debug_assert!(
            slots.first().is_none_or(|o| o.seq <= manifest.seq),
            "the slot taken is the newest that checks"
        );
        let slot_fell_back = slots.is_empty()
            && slot_files[1 - manifest.slot]
                .as_ref()
                .is_some_and(|f| f.len().is_ok_and(|n| n > 0));
        let mut heard: Vec<Heard> = Vec::new();
        let mut owed: Vec<(u64, Option<bool>)> = Vec::new();
        let sealed = held.is_some();
        Db::drop_pages(dir, &mut kept, &mut heard, |id, f| {
            owed.push((id, LogSyncs::owes(id, f, &manifest, sealed)));
        })?;
        // The log's syncs begun: not where a file is to be copied, whose
        // copy is the one replayed.
        let mut log_syncs = match kept.is_empty() {
            true => LogSyncs::begin(dir, &heard, &owed),
            false => LogSyncs::default(),
        };
        // Both slots made durable as the page cache holds them before
        // anything below unlinks a file the slot read does not name or
        // writes over the other slot: a process kill leaves the page cache
        // whole, so the slot read may be a publish whose fdatasync never
        // ran, and the other slot the only manifest on the device -- or a
        // publish into the other torn in the cache over a record the device
        // holds whole. An fdatasync each, of nothing where a slot is clean.
        // From here the slot read is the one a publish keeps off
        // (`Maint::slot`); with no manifest read, none is durable and the
        // first publish writes the first slot.
        let mut slot = SlotChoice::NONE;
        // Per slot file, the sequence an fdatasync here covered: a test's
        // record of what the open made durable (`Shared::slot_synced`).
        let mut synced = [0u64; 2];
        // A test's: every file this open fsyncs, once its fsync has
        // returned (`Shared::open_synced`).
        let mut open_synced: Vec<String> = Vec::new();
        // A test's: the first slot this open writes torn
        // (`Options::tear_open_slot_write`), whichever write is first.
        let mut tear = opts.tear_open_slot_write();
        let take = std::mem::take::<bool>;
        {
            let m = &manifest;
            // The slot taken, and the other whatever it read as -- torn or
            // older -- since a power cut would otherwise hand the next open
            // what the device holds of it, which may be a state this open
            // passed over, naming what it sweeps. Each through the descriptor
            // its read opened; a slot file that is not there is not made.
            for (s, fail, what) in [
                (m.slot, opts.fail_open_slot_sync(), "its manifest slot"),
                (
                    1 - m.slot,
                    opts.fail_open_other_slot_sync(),
                    "the manifest slot it did not take",
                ),
            ] {
                let path = dir.join(MANIFEST_SLOTS[s]);
                let Some(f) = slot_files[s].take() else {
                    continue;
                };
                // A test's failure stands in for the fdatasync's own, inside
                // the call that records the ones that return; the file it
                // was for named by its inode, so a test can tell the slot
                // taken from the other.
                let failed = if fail {
                    Some(err(&format!(
                        "a test failed the open's fdatasync of {what} (inode {})",
                        f.ino()?
                    )))
                } else {
                    None
                };
                vault::sync_slot(&f, &path, failed)?;
            }
            slot.landed(m.slot);
            synced[m.slot] = m.seq;
        }
        drop(slot_files);
        // A store kept in one file says so in the slot taken
        // (`STORE_FORMAT_ONE`), whatever the options say: its data file
        // opened and its table made what the slot lists, before the
        // directory is listed, which the table's names are part of.
        // Nothing is written by it: the room no row holds is free in
        // memory alone until the open has taken the store.
        let other = slots.first().map_or(&[][..], |o| &o.extents);
        let one = match &manifest {
            m if store_format_in_one(m.format) => {
                let words = |what: &str| {
                    let slot = MANIFEST_SLOTS[m.slot];
                    format!(
                        "refused: the manifest slot {slot} is of a store kept in one file, \
                         {what}; nothing was removed"
                    )
                };
                // Of its own kind: what the system answered of the data file
                // is no damage, but for a file that is not there.
                let refused = |e: std::io::Error| match e.kind() {
                    std::io::ErrorKind::NotFound => err(&words(&format!("and {e}"))),
                    _ => vault::reworded(&e, words(&format!("and {e}"))),
                };
                match &held {
                    None => {
                        let one = onefile::One::open(dir).map_err(refused)?;
                        one.adopt(m.seq, &m.extents, other).map_err(refused)?;
                        Some(vault::hold_one(one))
                    }
                    // Under a cipher the table is the vault's, and the
                    // files it lists places for are envelopes: the ordered
                    // indexes among them are made known to the store now
                    // that the table holds them, the slots having been
                    // read before it did.
                    Some(h) => {
                        let v = h.vault();
                        let one = onefile::One::open(v.real_dir()).map_err(refused)?;
                        one.adopt(m.seq, &m.extents, other).map_err(refused)?;
                        v.keep_in(one);
                        v.adopt_ords(&Db::with_ords(&m.names));
                        None
                    }
                }
            }
            _ => None,
        };
        // The directory listed once, for every name the checks and the
        // sweeps below ask about, sorted to be searched.
        let mut listed = vault::names(dir)?;
        listed.sort_unstable();
        // A guard (`vault::guard`) is a second entry for a file whose own
        // entry a failed directory fsync may have lost: one whose file is
        // not there gives it its name back, the directory synced before
        // anything reads the name, and one beside its file is kept, since
        // the file's own entry is no more durable for the store having
        // stopped. This is the one write an open makes before it has
        // checked its slot: the directory it checks against is the one the
        // store had, with the name the failure might have taken, and the
        // files are as they were.
        // The files whose guard stands beside them.
        let mut guarded: Vec<String> = Vec::new();
        if listed.iter().any(|n| n.ends_with(vault::GUARD_SUFFIX)) {
            let guards: Vec<String> = listed
                .iter()
                .filter(|n| n.ends_with(vault::GUARD_SUFFIX))
                .cloned()
                .collect();
            let mut restored = false;
            for g in &guards {
                // The suffix twice is its file's own entry being made anew
                // beside the guard.
                let name = g.trim_end_matches(vault::GUARD_SUFFIX);
                let file = dir.join(name);
                let place = listed.partition_point(|n| n.as_str() < name);
                if listed.get(place).is_none_or(|n| n != name) {
                    vault::rename(dir.join(g), &file)?;
                    listed.insert(place, name.to_string());
                    restored = true;
                } else {
                    let own = vault::guard_path(&file);
                    if dir.join(g) != own {
                        vault::rename(dir.join(g), own)?;
                        restored = true;
                    }
                    vault::adopt_guard(&file);
                    guarded.push(name.to_string());
                }
            }
            listed.retain(|n| !n.ends_with(vault::GUARD_SUFFIX));
            listed.sort_unstable();
            if restored {
                vault::sync_dir(dir)?;
            }
        }
        // A segment whose name is past what a directory takes stands
        // there under a shorter one (`vault::fitted`), and the slot holds
        // the whole: the listing is given the slot's name for each such
        // segment it finds, so that every check and sweep below reads the
        // names the store goes by. One the slot does not name keeps the
        // directory's, which says its kind, id and sequence, and is swept
        // or refused by those as any unnamed segment is.
        {
            let m = &manifest;
            let mut renamed = false;
            for n in &m.names {
                if let std::borrow::Cow::Owned(short) = vault::fitted(n) {
                    if let Ok(i) = listed.binary_search(&short) {
                        listed[i] = n.clone();
                        renamed = true;
                    }
                }
            }
            if renamed {
                listed.sort_unstable();
            }
        }
        let mut on_disk: Vec<String> = listed
            .iter()
            .filter(|name| matches!(name_kind(name), Some((Named::Segment, _))))
            .cloned()
            .collect();
        // The publish sequence the store is at, moved by every manifest
        // written here and handed to the segment work.
        let mut mseq = manifest.seq;
        let taken = MANIFEST_SLOTS[manifest.slot];
        // Under a cipher, where in the log what the slot taken covers ends:
        // the walk begins there, and a slot this open writes says it too.
        let place = manifest.place;
        if let (Some(v), Some(p)) = (vault::under(dir), place) {
            v.note_place(manifest.covered, p);
        }
        let mut needs_log = manifest.needs_log;
        // Whether zero there says that no log file had retired
        // (`Manifest::needs_log`).
        let told = matches!(manifest.format, STORE_FORMAT | STORE_FORMAT_ONE);
        // What the slot taken says of the store: that no partition it names
        // holds a record with no value (`MANIFEST_CLEAN`), and that a log
        // stands (`MANIFEST_HAS_LOG`). Every slot this open writes says what
        // that one did, since it is written before those partitions are
        // walked and the log is opened below.
        let says = manifest.says();
        let (sealed, mut live) = (manifest.covered, manifest.names);
        // What the slot taken names held to the directory before anything
        // is removed or written: an open that refuses leaves every file as
        // it found it, for the store to be put right.
        Db::open_refusals(
            dir,
            taken,
            &live,
            &listed,
            held.is_some(),
            one.as_ref().map(|o| &**o.one()),
            slot_fell_back,
        )?;
        Db::number_refusal(&live, &listed)?;
        Db::fences_refusal(taken, &live)?;
        Db::ends_refusal(dir, taken, sealed, &live)?;
        let said = (told, manifest.has_log);
        Db::log_refusal(dir, taken, said, needs_log, place, &listed)?;
        if !told && needs_log == 0 {
            // The slots this open writes in the taken one's place need the
            // oldest log file there is, which is removed only behind a slot
            // that covers it.
            needs_log = Db::log_ids(&listed).first().copied().unwrap_or(0);
        }
        // And what it does not name, before the log is replayed, which an
        // open that refuses here would have done for nothing.
        // The runs a power cut left by the names of their pieces alone have
        // their temp names again behind it, until the open refuses the store.
        let mut back = None;
        if held.is_none() {
            let lost =
                Db::unnamed_refusals(dir, taken, slot_fell_back, sealed, &live, &on_disk, &listed)?;
            if !lost.is_empty() {
                back = Some(Db::take_back(dir, lost, &mut on_disk, &mut listed)?);
            }
        }
        // What the replay below would refuse, decided here, before the
        // open removes or writes anything: the log walked dry wherever
        // something stands to go or to be written before the replay --
        // a run to take, an orphan or a temp name to sweep, a slot to
        // write -- so a refusal leaves the directory as found. Nothing in
        // the walk reads what the sweeps take: the log's files, the runs'
        // and the ranges' are none of theirs.
        let sweeps = held.as_ref().is_some_and(|h| h.vault().sweep_due());
        let named = Among::of(&live);
        // Under a cipher the listing has every name a slot holds, the older
        // one's among them: names of files the last landing retired, and the
        // names a promotion replaced, over files the slot taken names by
        // others. Such a name takes no file with it, and is no reason to
        // check the store or to walk its log ahead of a removal.
        let alone = |n: &str| {
            held.as_ref()
                .is_some_and(|h| h.vault().name_alone(n, &|n| named.has(n)))
        };
        let (on_disk, retired): (Vec<String>, Vec<String>) =
            on_disk.into_iter().partition(|n| named.has(n) || !alone(n));
        // The ordered indexes and the form files the slot's segments claim:
        // any other goes, as a temp name does (below).
        let claimed: std::collections::HashSet<String> = live
            .iter()
            .flat_map(|n| [Db::ord_name_for(n), zfile::zpg_name_for(n)])
            .flatten()
            .collect();
        let goes = |n: &str| match name_kind(n) {
            Some((Named::Temp, _)) => true,
            Some((Named::Index | Named::Form, _)) => !claimed.contains(n),
            _ => false,
        };
        let acts = upgrade
            || !kept.is_empty()
            || MANIFEST_SLOTS
                .iter()
                .any(|n| listed.binary_search_by(|l| l.as_str().cmp(n)).is_err())
            || listed.iter().any(|n| n == vault::DIR_LOST_MARK)
            || on_disk.iter().any(|n| !named.has(n))
            || listed.iter().any(|n| goes(n))
            || (one.is_none()
                && listed
                    .binary_search_by(|n| n.as_str().cmp(onefile::NAME))
                    .is_ok())
            || sweeps;
        // An open makes what it replays durable under every `SyncPolicy`:
        // under `Always` a handle reads as committed only what is durable,
        // and under the others the log's page headers name a commit an
        // earlier life synced only where this one can say so, or damage to
        // it reads as the log's end.
        let walk = |acts: bool| -> Result<_> {
            // Every run of ordered ingest the open will take, walked here
            // once for all that follows: one whose markers name a commit the
            // walk does not reach is refused with the others.
            let ranges = Db::ranges_held(dir, &listed, sealed, &live)?;
            let runs = Db::run_refusals(dir, &listed, sealed, &live, &ranges)?;
            // The log files the walk finds frames to apply in.
            let mut replays: Vec<u64> = Vec::new();
            let dry_walked = Db::log_named_past_runs(
                dir,
                &listed,
                sealed,
                &live,
                &ranges,
                &runs,
                held.is_some(),
                acts,
                place,
                expect_seq,
                &mut replays,
            )?;
            Ok((ranges, runs, replays, dry_walked))
        };
        let mut walked = walk(acts)?;
        // The temp names, nobody's whatever the slot says, which may hold the
        // last room of the disk: removed ahead of the first step that needs
        // room, the copies below among them. A seal's, a merge's, an ordered
        // index's and a form file's, each renamed into place once its file is
        // whole, and a form file put by to be removed. An envelope's, which no
        // listing of a store under a cipher has, goes with them.
        //
        // A retired log file and a stray data file go once the directory's
        // entries are durable (`manifest_make_slots`, below): what took their
        // place may stand in the page cache alone. The segments no slot names,
        // their indexes and their form files go once those the slot names
        // check out, and a run's file once its piece is durable.
        let nobodys: Vec<&String> = listed
            .iter()
            .filter(|n| match name_kind(n) {
                Some((Named::Temp, _)) => true,
                Some((Named::Index, _)) => n.ends_with(".tmp"),
                Some((Named::Form, id)) => id.is_none() || n.ends_with(".tmp"),
                _ => false,
            })
            .collect();
        if !kept.is_empty() {
            vault::remove_temps(dir, nobodys.iter().copied())?;
        }
        // The files whose pages the kernel keeps, copied now that nothing is
        // left to refuse. A copy takes the file's guard with it, a name of the
        // file it was. What the open decided on is read again from the
        // copies: the kernel may have let a page go since, and the copy then
        // holds what the device does, which a failed writeback made another.
        if !kept.is_empty() && Db::copy_held(dir, &kept, &mut heard)? {
            guarded.retain(|n| !kept.contains(n));
            if read(&manifest_read_all(dir)?.0) != slots_read {
                return Err(crate::Error::from(err(
                    "refused: the manifest's slots read otherwise once the files the kernel \
                     keeps in memory were copied; the copies stand in their places, \
                     and nothing of the store's was removed",
                )));
            }
            // A refusal from here on comes after the temp names went.
            walked = walk(acts).map_err(|e| {
                let words = e.to_string();
                let was = "nothing was removed";
                vault::reworded(&e, words.replace(was, "nothing of the store's was removed"))
            })?;
        }
        let (ranges, mut run_walks, replays, dry_walked) = walked;
        // What the walk found the replay will apply is made durable here,
        // before the open removes or writes anything: a sync that fails
        // leaves the directory as found.
        let mut log_synced: Vec<u64> = Vec::new();
        // Each sync of a log file this open makes, with the length it
        // covered, for a test's trace (`Db::trace_wal_syncs`): made before
        // any trace can be on.
        let mut wal_opened: Vec<(u64, u64)> = Vec::new();
        // Where no walk was made there is nothing to remove or to write
        // before the replay, and the syncs begun may take that long.
        let mut begun = |synced: &mut Vec<u64>, said: &mut Vec<String>, opened: &mut Vec<_>| {
            let made = log_syncs.answers()?;
            synced.extend(made.iter().map(|&(id, _)| id));
            said.extend(made.iter().map(|(id, _)| format!("wal-{id:08}")));
            said.extend(made.first().map(|_| ".".into()));
            opened.extend(made);
            std::io::Result::Ok(())
        };
        if dry_walked {
            begun(&mut log_synced, &mut open_synced, &mut wal_opened)?;
        }
        Wal::sync_replayed(
            dir,
            &replays,
            &heard,
            &mut log_synced,
            &mut open_synced,
            &mut wal_opened,
        )?;
        // The last refusal ahead of what the open removes and writes: the
        // segments the slot names held to what they are, before a slot of an
        // older version is written over, a temp name, a retired log file or a
        // segment goes, or a run is taken into a piece. So an open refused
        // for one of them leaves the store as it found it: the inputs of a
        // merge whose output is damaged are the one whole copy of its
        // records, and the older slot may be all that names them. An upgrade
        // writes over that slot, so it holds every key section, as the
        // indexes it composes again would behind it. What is verified here is
        // not verified again where it is opened.
        //
        // A run whose records a segment holds is removed below, and where the
        // system refuses hard links that segment is a copy of it: it counts
        // among what goes. One the open takes does not: its file stays until
        // its piece is durable, so the key sections this open does not verify
        // stay so here, left to their first read under `KeyCheck::AtFirstRead`
        // and to none under `Never`, and a refusal that the open comes to when
        // it opens the segment stands behind the run's taking: under the
        // first, of the pieces its first and last key lie in, and under both,
        // of an ordered index's making. The run's commits are in its piece by
        // then, and the segment put back, the next open reads them.
        //
        // An empty run file asks for none of it: no run began in it, and it
        // goes once the open has taken the store (`empty_tmps`, below).
        //
        // A segment no slot names under a name an earlier open linked to a run
        // goes with the run (`relinked`, below), and any other is an orphan.
        let linked = |name: &String| {
            Db::name_id(name).is_some_and(|id| {
                let tmp = format!("direct-{id:08}.tmp");
                listed.binary_search(&tmp).is_ok()
            })
        };
        let (relinked, unnamed): (Vec<&String>, Vec<&String>) = on_disk
            .iter()
            .filter(|n| !named.has(n))
            .partition(|n| linked(n));
        let unnamed: Vec<String> = unnamed.into_iter().cloned().collect();
        let mut run_files = Vec::new();
        for name in &listed {
            let Some(id) = Db::run_id(name) else {
                continue;
            };
            let tmp: PathBuf = dir.join(name);
            let len = vault::len(&tmp)?;
            let note = match len {
                0 => None,
                _ => Db::run_placed(&tmp, &listed, &live, id, run_walks.get(&id))?,
            };
            run_files.push((id, tmp, len, note));
        }
        run_files.sort_unstable();
        let run_named = |id: u64| live.iter().any(|n| Db::name_id(n) == Some(id));
        let run_goes = |id: u64, len: u64, note: Option<(u64, bool)>| {
            let held =
                |(s, _): (u64, bool)| s < sealed || ranges.iter().any(|&(a, b, _)| a <= s && s < b);
            len > 0 && (run_named(id) || note.is_some_and(held))
        };
        let run_held = run_files
            .iter()
            .any(|&(id, _, len, note)| run_goes(id, len, note));
        let mut checked: Vec<String> = Vec::new();
        let removes = sweeps || run_held || !unnamed.is_empty();
        // The files that go and may hold the one whole copy of a record: the
        // segments no slot names, and the runs a segment holds. An envelope
        // neither slot names is not among them: its key was in the slots.
        let going: Vec<&str> = unnamed.iter().map(String::as_str).collect();
        let runs_going: Vec<u64> = run_files
            .iter()
            .filter(|&&(id, _, len, note)| run_goes(id, len, note))
            .map(|&(id, ..)| id)
            .collect();
        // The segments an upgrade reads whole ahead of its slots: those the
        // older slot does not name, where that slot leads to their records
        // another way, its own segments in place: by the log they were sealed
        // from (`Db::older_log_reaches`), or by the files that go. One it
        // names has no other copy, and a slot that is gone or does not parse
        // is none. A promotion keeps a segment's id under its new name.
        let mut past_older: Vec<&String> = Vec::new();
        if let Some(o) = slots.first().filter(|_| upgrade) {
            let same = |a: &str, b: &str| Db::name_id(a) == Db::name_id(b);
            let named = |n: &String| o.names.iter().any(|m| same(m, n));
            past_older.extend(live.iter().filter(|n| !named(n)));
            let runs = run_files.iter().filter(|&&(_, _, len, _)| len > 0);
            let starts: Option<Vec<u64>> = runs.map(|r| r.3.map(|(start, _)| start)).collect();
            let covs = listed.iter().filter_map(|n| Db::cov_range(n));
            let starts = starts.map(|s| {
                s.into_iter()
                    .chain(covs.map(|(a, _)| a))
                    .collect::<Vec<_>>()
            });
            // In one file the table is of the slot taken, and the older one's
            // segments are asked for at the places that slot lists.
            let slot = MANIFEST_SLOTS[o.slot];
            let there = || match o.extents.is_empty() {
                true => {
                    Db::open_refusals(dir, slot, &o.names, &listed, held.is_some(), None, false)
                        .is_ok()
                }
                false => vault::rows_stand(dir, &o.names, &o.extents),
            };
            if past_older.is_empty()
                || !there()
                || !Db::older_log_reaches(dir, o, &listed, sealed, starts.as_deref())
            {
                past_older.clear();
            }
        }
        let mut read_whole = 0;
        let rest = || {
            if let Some(h) = &opening {
                h.rest();
            }
        };
        let runs_stand = run_files.iter().any(|&(_, _, len, _)| len > 0);
        if removes || runs_stand || upgrade {
            for name in &live {
                let whole = past_older.contains(&name)
                    || going.iter().any(|n| Db::may_hold(name, n))
                    || runs_going.iter().any(|&id| Db::name_id(name) >= Some(id));
                let (held, read) = Seg::check(dir, name, &opts, (removes, upgrade, whole), &rest)
                    .map_err(|e| match removes {
                    true => vault::reworded(&e, format!("{e}; {KEPT_BESIDE}")),
                    false => e,
                })?;
                read_whole += read;
                if held {
                    checked.push(name.clone());
                }
                rest();
            }
        }
        // From here the open removes and writes, and what is nobody's goes
        // first, but for what went ahead of the copies above.
        if let Some(back) = back {
            back.keep();
        }
        if kept.is_empty() {
            vault::remove_temps(dir, nobodys.iter().copied())?;
        }
        let form = |n: &&&String| matches!(name_kind(n), Some((Named::Form, _)));
        let forms_gone = nobodys.iter().filter(form);
        let forms_gone = forms_gone.filter(|n| !vault::exists(dir.join(n))).count() as u64;
        // The last life kept a directory failure it could not guard, or a sync
        // of the directory failed that no guard answers
        // (`vault::DIR_LOST_MARK`): the names, seen here in the kernel's
        // cache, may be ones the failed fsync dropped, which an fsync through
        // this open's descriptor says nothing of. Each log file, run temp name
        // and range's note gets its own entry anew, a guard beside it or none:
        // the name may lead past a power cut to the file it was copied from,
        // where a guard is of no use. So do the slots, read before the
        // guards are asked, by a copy in one step. The guards go once the
        // sync has answered, and then the mark.
        if listed.iter().any(|n| n == vault::DIR_LOST_MARK) {
            for n in &listed {
                let anew = Db::log_id(n).is_some()
                    || Db::run_id(n).is_some()
                    || Db::cov_range(n).is_some();
                if anew {
                    vault::renew_entry(&dir.join(n))?;
                }
            }
            let slots = MANIFEST_SLOTS.iter().map(|s| dir.join(s));
            for p in slots.filter(|p| vault::exists(p)) {
                vault::made_anew(&p)?;
            }
            vault::sync_dir(dir)?;
            for n in &guarded {
                vault::unguard(&dir.join(n))?;
            }
            vault::remove_file(dir.join(vault::DIR_LOST_MARK))?;
            listed.retain(|n| n != vault::DIR_LOST_MARK);
        }
        // The store is what the slot taken names: from here the open
        // removes the segments nothing names and writes what it owes.
        // A slot file made where a life under the shape before the slots
        // left one, the directory fsynced before it is made and after,
        // before a segment is removed: the first fsync is what makes that
        // life's renames durable before the file is there to say they are.
        manifest_make_slots(dir, opts.fail_open_dir_sync(), true)?;
        // The retired log files (`spare_extra`, below), where the log has been
        // walked: behind the check of the segments, whose refusal leaves the
        // store as found, and ahead of what needs room, the slots an upgrade
        // writes and the runs' finish.
        for n in listed.iter().filter(|_| dry_walked) {
            if Db::spare_id(n).is_some() {
                let _ = vault::remove_file(dir.join(n));
            }
        }
        // A data file beside a store of files is nobody's: a creation's
        // that never wrote its manifest, or what a store made over this
        // one left. One that holds anything beside no slot was refused
        // above. Its room is a full disk's for the slots an upgrade writes.
        if one.is_none()
            && listed
                .binary_search_by(|n| n.as_str().cmp(onefile::NAME))
                .is_ok()
        {
            let _ = vault::remove_file(dir.join(onefile::NAME));
        }
        if upgrade {
            // The store in both slots of this version, so neither reads as
            // the store to a reader of the version before -- the second
            // written once the first is durable, and the first stays the
            // newest.
            mseq += 1;
            let to =
                slot.write_shape(dir, mseq, sealed, (needs_log, says), &live, take(&mut tear))?;
            open_synced.push(MANIFEST_SLOTS[to].into());
            synced[to] = mseq;
            let older = slot.next();
            manifest_write_slot(
                dir,
                older,
                mseq - 1,
                sealed,
                needs_log,
                says,
                &live,
                take(&mut tear),
            )?;
        }
        // A name an earlier open linked to a run it finished and named in no
        // slot, before the run is taken again below: the run's temp name is
        // the same file. But one that is all that says where its run starts
        // (`Db::run_start_by_name`) stands until the finish has written the
        // run a note and a slot names its piece (`placing`). The other
        // segments no slot names go once those the slot names check out
        // (`unnamed`, below).
        let mut placing: Vec<&String> = Vec::new();
        // Each segment of these the system refuses to remove, for the segment
        // work to try again (`Maint::unlink_failed`).
        let mut stand: Vec<(PathBuf, std::io::Error)> = Vec::new();
        let mut unlinked = |name: &String| {
            let path = dir.join(name);
            if let Err(e) = vault::remove_file(&path) {
                stand.push((path, e));
            }
        };
        for name in relinked {
            let run = Db::name_id(name).expect("a linked name has its run's id");
            let tmp = dir.join(format!("direct-{run:08}.tmp"));
            if SegmentWriter::run_start_of(&tmp)?.is_none() {
                placing.push(name);
            } else {
                unlinked(name);
            }
        }
        // Orphans: files a crash left behind from a merge or a seal whose
        // manifest never landed, or a merge's inputs whose unlink a crash
        // came before. The manifest says what is live, so anything else is
        // removed rather than kept: behind the check of every segment the slot
        // names, and behind both slots where an upgrade wrote them, since the
        // older one may be what names these. Ahead of the runs' finish and of
        // an index made again, which take room a full disk has only in these.
        // Under a cipher the segments the directory holds are known by the
        // slots that name them, and an envelope neither slot names is
        // nobody's and goes here, with a temp name of the marker's that a
        // creation's crash or a rewrap left.
        //
        // An ordered index or a form file whose segment the slot does not
        // name goes here too: an index outlives its segment by a crash window
        // at either end, written before a seal's rename, and still there
        // after a merge unlinks its inputs. A promotion renames a segment but
        // keeps the id and end-sequence its index is named by, so the live
        // set still claims it. A form file a live segment claims stays under
        // any option, since a store that ran without them may run with them
        // again and finds the file whole; every other is a merge's input
        // whose unlink a crash came before, a build that never finished, or a
        // file left by a store that was `Always` and is not. Nothing else
        // removes them.
        let stray: Vec<String> = vault::names(dir)?
            .into_iter()
            .filter(|n| matches!(name_kind(n), Some((Named::Index, _))) && !claimed.contains(n))
            .collect();
        // Checked above, with every segment the slot names.
        for name in &unnamed {
            unlinked(name);
        }
        if removes || runs_stand {
            if let Some(h) = &held {
                h.vault().sweep()?;
            }
        }
        // The names alone, which the store's table would hold until it closes.
        for name in &retired {
            let _ = vault::remove_file(dir.join(name));
        }
        for name in stray {
            let _ = vault::remove_file(dir.join(name));
        }
        let zev = zfile::ZEvents::default();
        zfile::ZEvents::add(&zev.swept, forms_gone + Db::z_sweep_but(dir, &claimed)?);
        // The runs of ordered ingest a crash left under their temp names.
        // A run's records up to its last commit marker are the batches
        // that were acknowledged, rewritten as a piece over the last range
        // -- the whole range before the first partitioning -- and named
        // live for the merge to promote. But a run is taken only where the
        // history reaches it. Its records take sequence numbers, from the
        // one its file names (`run_note`), and what was written after it
        // stands past them; a machine's crash can keep a later run, or
        // later frames, and take the end of an earlier one no sync had
        // covered, and the open that took every run it found served the
        // later commits without the earlier. So the log is walked first,
        // from the sequence the manifest covers: frames in their files,
        // and at each gap in them, and at their end, the run that starts
        // there (`fill_runs`). The walk stops where neither continues, and
        // a run that starts past that point is one the history never
        // reached: removed, with the frames past the point, which the
        // replay below cuts as it cuts a loose file's.
        //
        // A run taken is in a piece from here on, and its numbers are a
        // gap in the log for as long as the manifest covers less: an
        // file named by the range (`cov_name`) says the gap is held,
        // made before the temp name goes and removed once the manifest
        // covers it.
        // The page headers held to where the history ends before anything
        // below takes a run into a piece, writes the range it holds or
        // removes a file: a refusal leaves the directory as found.
        let mut covs: Vec<(u64, u64)> = Vec::new();
        // Each run this open takes, by its start and its first key
        // (`Db::fill_runs`), for the replay's drop of deletes from before
        // deletes raised the greatest key; and how many it dropped.
        let mut run_firsts: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut stale_deletes = 0u64;
        for name in &listed {
            let name = name.clone();
            if Db::cov_range(&name).is_some_and(|(_, b)| b <= sealed) {
                let _ = vault::remove_file(dir.join(&name));
            }
        }
        for (a, b, first) in ranges {
            // The run's first key, where the open that took it wrote one; a
            // range noted before it did is empty.
            if !first.is_empty() {
                run_firsts.push((a, first));
            }
            covs.push((a, b));
        }
        let mut runs: std::collections::BTreeMap<u64, (u64, PathBuf, bool)> =
            std::collections::BTreeMap::new();
        // The pieces this open makes of the runs it takes, each with what
        // its finish composed (`finish_run`).
        let mut run_facts: Vec<(String, (BlockedBloom, Tombs))> = Vec::new();
        // The open's slot writes, taken for the runs' and given back after.
        let mut slots = OpenSlots {
            slot,
            synced,
            tear,
            needs_log,
            says,
        };
        // Empty temp names: the file a store makes ahead of its next run
        // (`Options::run_spare`), which no run began in. Removed once the
        // open has taken the store, so a refused open leaves them as it
        // found them, and the next run's id is reserved past theirs, so
        // the file the segment work makes for it is not one of them.
        let mut empty_tmps: Vec<(u64, PathBuf)> = Vec::new();
        let mut noteless: Vec<PathBuf> = Vec::new();
        // The log's bytes this open walks (`Stats::open_replayed_log_bytes`):
        // the WAL's valid frames, and each run's to its last good marker,
        // behind which a finish the crash cut short may have written.
        let mut replay_log_bytes: u64 = run_walks.values().map(|run| run.end).sum();
        for (id, tmp, len, note) in run_files {
            if len == 0 {
                empty_tmps.push((id, tmp));
                continue;
            }
            let named = run_named(id);
            // A run whose note does not read is placed by the piece name its
            // close linked to it where one stands and its walk, held to its
            // markers' CRCs, read its section whole -- never a seeded run's,
            // whose seed was in the note (`SegmentWriter::walk_run`) -- and
            // otherwise held nothing a returned sync covered
            // (`run_refusals`): it stands past where the history ends, and
            // goes with the runs that stand past it, once every run is
            // asked.
            if note.is_none() && !named {
                noteless.push(tmp);
                continue;
            }
            match note {
                // A temp file whose id the manifest names is a close that
                // published and never unlinked it: a run with no note to
                // read and no name is taken by its piece's name above, or
                // passed over.
                None => {
                    let _ = vault::remove_file(&tmp);
                }
                // Below what the manifest covers, or inside a range a
                // piece is known to hold: a close that published, or an
                // open that took the run, and never unlinked it. The
                // seals land in the order they were handed, so a manifest
                // that covers a run's start covers its end.
                Some((start, _)) if start < sealed => {
                    let _ = vault::remove_file(&tmp);
                }
                // The range's note is made durable before the name goes: it
                // may be what a killed open wrote and never synced, and a
                // note a cut tears with the name gone refuses the store.
                Some((start, _)) if covs.iter().any(|&(a, b)| a <= start && start < b) => {
                    for &(a, b) in covs.iter().filter(|&&(a, b)| a <= start && start < b) {
                        vault::sync_file(dir.join(Db::cov_name(a, b)))?;
                    }
                    vault::sync_dir(dir)?;
                    let _ = vault::remove_file(&tmp);
                }
                // Named above what the manifest covers: an open took the
                // run and a crash came before it said so by the range.
                Some((start, _)) if named => {
                    let run = Db::run_walked(&mut run_walks, id, &tmp)?;
                    let end = start + run.len() as u64;
                    let first = if run.is_empty() {
                        Vec::new()
                    } else {
                        run.key(0).to_vec()
                    };
                    drop(run);
                    Db::write_cov(dir, start, end, &first)?;
                    if !first.is_empty() {
                        run_firsts.push((start, first));
                    }
                    covs.push((start, end));
                    let _ = vault::remove_file(&tmp);
                }
                Some((start, chained)) => {
                    if runs.insert(start, (id, tmp, chained)).is_some() {
                        return Err(crate::Error::from(err(
                            "two runs of ordered ingest start at one sequence",
                        )));
                    }
                }
            }
        }
        if !runs.is_empty() {
            let chain = Db::log_ids(&listed);
            // What the log holds before a run is made durable before the
            // run's piece is: a piece is synced and named in the manifest,
            // and frames that a killed process left in the page cache
            // alone would otherwise stand behind it unsynced, for the
            // next crash to take from under it.
            Wal::sync_replayed(
                dir,
                &chain,
                &heard,
                &mut log_synced,
                &mut open_synced,
                &mut wal_opened,
            )?;
            let mut at = sealed;
            let mut ended = false;
            {
                let mut fill = |next: u64, upto: u64| {
                    Db::fill_runs(
                        dir,
                        &opts,
                        sealed,
                        next,
                        upto,
                        &mut runs,
                        &mut heard,
                        &mut run_walks,
                        &mut covs,
                        &mut live,
                        &mut mseq,
                        &mut run_facts,
                        &mut slots,
                        &mut run_firsts,
                    )
                };
                for (i, &id) in chain.iter().enumerate() {
                    let (next, _, e) = Wal::replay(
                        &Db::wal_path(dir, id),
                        id,
                        at,
                        at,
                        i == 0,
                        None,
                        None,
                        &mut None,
                        &Default::default(),
                        |_, _, _, _| {},
                        &mut fill,
                    )?;
                    at = next;
                    if e {
                        ended = true;
                        break;
                    }
                }
                if !ended {
                    at = fill(at, u64::MAX)?;
                }
            }
            // What is left starts past where the history ends: commits a
            // crash kept without the ones before them. Gone before the
            // store takes a write, and durably, since a write could bring
            // the log to such a run's start; unless one says a commit
            // before it was promised (`run_left`), which the walk ahead
            // asked before anything was removed or written.
            for (&start, (id, tmp, chained)) in &runs {
                let run = Db::run_walked(&mut run_walks, *id, tmp)?;
                Db::run_left(at, tmp, start, *chained, &run)?;
            }
            let cut = !runs.is_empty() || !noteless.is_empty();
            for (_, (_, tmp, _)) in std::mem::take(&mut runs) {
                vault::remove_emptied(&tmp)?;
            }
            for tmp in std::mem::take(&mut noteless) {
                vault::remove_emptied(&tmp)?;
            }
            if cut {
                vault::sync_dir(dir)?;
            }
        }
        if !noteless.is_empty() {
            for tmp in std::mem::take(&mut noteless) {
                vault::remove_emptied(&tmp)?;
            }
            vault::sync_dir(dir)?;
        }
        for name in placing {
            unlinked(name);
        }
        (slot, synced) = (slots.slot, slots.synced);
        let mut wal_ids = Db::log_ids(&listed);
        debug_assert!(
            wal_ids.windows(2).all(|w| w[0] < w[1]),
            "a log file listed twice: {wal_ids:?}"
        );
        // Every spare the open finds, and log files after the one the log
        // ended at: removed once the open has decided the store is what
        // it reads, with everything else it removes.
        let mut spare_extra: Vec<PathBuf> = Vec::new();
        let mut wal_later: Vec<u64> = Vec::new();
        for name in &listed {
            if Db::spare_id(name).is_some() {
                // A retired log kept for recycling, by a life before this
                // one: never this life's pool. Once an open has decided
                // where history ends, nothing on the device that can later
                // verify as history past that end may survive into this
                // life's writes, and a spare can: a life a power cut took
                // back may have rotated the log into it and written frames
                // there, the cut keeping its bytes and losing the rename,
                // and this life's rotation takes the same spare as the same
                // log id, whose frames verify under that id's seed once a
                // second cut loses the header the rotation wrote. So the
                // pool starts empty, and a spare is recycled only in the
                // life that retired it: a retired log of an id this life or
                // a durable earlier one wrote, whose frames verify under no
                // later id. A removal a cut loses leaves a spare the next
                // open removes again.
                spare_extra.push(dir.join(name));
            }
        }
        // The platform's one reading for the whole open (`Platform`).
        let reading = Platform::read(&opts);
        let platform = Platform::Read(&reading);
        let sized = Db::sized_by(&opts, reading.as_ref());
        let sized = Platform::Read(&sized);
        let block_pool: TablePool = (
            own.keeps(0, opts.block_pool(sized)),
            Some(own.tables.clone()),
            opts.room(vault::piece_standing_bytes(held.as_ref(), opts.one_file)),
            own.clone(),
        );
        // The one writer's table whatever the store shares: the replay
        // writes through the one writer's path (`MemTable::write`), which a
        // shared table's records do not hold. A store opened with every
        // table shared (`Options::shared_writers`) has it sealed once the
        // store is made, before any handle can write, and an empty one is
        // the shared table from the start (below).
        // Before the segments are opened: the open's first table reads no
        // merge's keys, and the tables after it read them.
        let replay_table = |from: u64| {
            let mem = opts.table_of(
                false,
                &block_pool,
                opts.seal_bytes,
                Standing::segs(&[]),
                &AtomicU64::new(0),
                platform,
            )?;
            mem.from.store(from, AtomicOrdering::Relaxed);
            mem.recs_bound
                .store(recs_bound(&opts), AtomicOrdering::Relaxed);
            std::io::Result::Ok(mem)
        };
        let mut mem = replay_table(sealed)?;
        // The tables the replay filled before the one it goes on in, each
        // with the sequence its records end below. The logs hold what every
        // table that stood at the crash held, the frozen ones beside the
        // live one, and that can be more than one table addresses: the
        // replay begins another at a batch the table might not hold, and
        // each is sealed as a freeze seals it once the store is made
        // (`Db::seal_replayed`).
        let mut filled: Vec<(MemTable, u64)> = Vec::new();
        let batch_bytes = std::cell::Cell::new(0usize);
        // Replay's own table, for the index resizes a replayed delete
        // frees through; nothing reads beside it.
        let readers = Readers::new(false);
        // The keys' and values' bytes: the table's the replay is in, and
        // the filled ones'.
        let (mut mem_bytes, mut filled_bytes) = (0usize, 0usize);
        // SAFETY: the one key of the store this open makes, moved into the
        // `Db` it returns; the replay writes the table with it first.
        let mut wkey = unsafe { WriterKey::new() };
        // The last record's sequence the replay was handed: a batch's records
        // share none, and one that does not follow it is a batch's first.
        let mut last_seq: Option<u64> = None;
        let mut from = sealed;
        let mut valid_len = 0u64;
        // The file the writer appends to: the last, unless the log ended
        // at a loose boundary before it (`Wal::replay`), where it is the
        // file that boundary begins, cut to its header below, with every
        // file after it removed: their records continue a tail a power
        // loss took, and would read as a gap at every open after this one.
        let mut live_wal = wal_ids.len().saturating_sub(1);
        // Which files replay applied frames of: frames the open read from the
        // device, whose own cache may still hold them, so none of them is
        // known durable.
        let mut applied: Vec<bool> = Vec::with_capacity(wal_ids.len());
        // The sequence each file's records end below, as the walk leaves
        // it: what a slot must cover before it says the file is not needed
        // (`Maint::retiring_wals`).
        let mut file_ends: Vec<u64> = Vec::with_capacity(wal_ids.len());
        // The numbers the pieces of runs taken at an open hold, here or
        // above: no frame has them, and none is missing.
        let mut run_held = |mut next: u64, upto: u64| -> Result<u64> {
            while let Some(&(_, b)) = covs.iter().find(|&&(a, b)| a == next && b <= upto) {
                next = b;
            }
            Ok(next)
        };
        let mut log_ended = false;
        // What the page headers of every log file listed say was on the
        // device, the files past where the log may end included: read as
        // each file is replayed, through the replay's own view of it
        // (`Wal::replay`), and held to where the history ends below,
        // before anything is removed. A file before the slot's place is not
        // read at all: what a header of it names the slot covers, or it is
        // of another history.
        let mut named = (0u64, 0u64);
        // The greatest key the replay applies, kept as it goes: every
        // record makes or finds its key's entry, so this is the greatest
        // key the table holds, without the walk of every entry that
        // finding it afterwards took (`max_key_of`), an eighth of the
        // instructions of a replay of three hundred thousand records.
        let mut replay_max: Vec<u8> = Vec::new();
        // A block the replay's table cannot be given: the open's error,
        // once the file's walk returns, with nothing applied past it.
        let mut refused: Option<std::io::Error> = None;
        // Each file's link held to the history walked before it, and where
        // the walk leaves the history after each file: the live file's,
        // where the writer goes on after it.
        let mut link = None;
        let mut walked = false;
        let mut links: Vec<Option<After>> = Vec::with_capacity(wal_ids.len());
        // The log files the tables the replay filled end in, each with the
        // sequence the first of them there ends below (`Wal::note_heads`).
        #[cfg(feature = "cipher")]
        let mut heads: Vec<(u64, u64)> = Vec::new();
        #[cfg(feature = "cipher")]
        let mut moved = None;
        for (i, &id) in wal_ids.iter().enumerate() {
            let walk = Wal::walk_of(place, i.checked_sub(1).map(|b| wal_ids[b]), id, &mut link)?;
            if matches!(walk, LogWalk::Covered) {
                links.push(None);
                applied.push(false);
                file_ends.push(from);
                continue;
            }
            let first = !std::mem::replace(&mut walked, true);
            let mut says = 0u64;
            #[cfg(feature = "cipher")]
            let had = filled.len();
            let (next, valid, ended) = Wal::replay(
                &Db::wal_path(dir, id),
                id,
                from,
                if held.is_some() { sealed } else { from },
                first,
                walk.place(),
                Some(&mut says),
                &mut link,
                &batch_bytes,
                |kind, seq, k, v| {
                    if last_seq.and_then(|s| s.checked_add(1)) != Some(seq) {
                        // At a batch's first record and nowhere else: a
                        // segment ends at a batch's end, where the next
                        // open's replay begins.
                        if !mem.takes(wkey.writing(), batch_bytes.get()) && !mem.is_empty() {
                            match replay_table(seq) {
                                Ok(next) => {
                                    mem.commit(wkey.writing());
                                    filled.push((std::mem::replace(&mut mem, next), seq));
                                    filled_bytes += std::mem::take(&mut mem_bytes);
                                }
                                Err(e) => {
                                    refused.get_or_insert(e);
                                }
                            }
                        }
                    }
                    last_seq = Some(seq);
                    // A delete older than a run taken at this open, of a key
                    // at or above the run's first: written by a writer from
                    // before deletes raised the greatest key, which opened
                    // the run above every key a put had written, so the
                    // delete masks nothing older than the run, and replayed
                    // above the run's piece it would mask the run. Dropped;
                    // a store written since holds none.
                    if kind == WAL_DEL
                        && run_firsts
                            .iter()
                            .any(|(start, first)| seq < *start && k >= first.as_slice())
                    {
                        stale_deletes += 1;
                        return;
                    }
                    if k > replay_max.as_slice() {
                        replay_max.clear();
                        replay_max.extend_from_slice(k);
                    }
                    let chunks = if kind == WAL_DEL {
                        MemTable::DELETE_BYTES
                    } else {
                        MemTable::append_bytes(v)
                    };
                    // The first refusal kept: the open answers it once the
                    // file's walk returns, and the table is dropped with it.
                    if let Err(e) = mem.room(wkey.writing(), k.len(), chunks, &readers) {
                        refused.get_or_insert(e);
                        return;
                    }
                    if kind == WAL_DEL {
                        mem.delete(wkey.writing(), mem.hash(k), k, &readers);
                        mem_bytes += k.len() + 16;
                    } else {
                        mem.append(wkey.writing(), mem.hash(k), k, v, &readers);
                        mem_bytes += k.len() + v.len();
                    }
                },
                &mut run_held,
            )?;
            links.push(link);
            named = named.max((says, id));
            if let Some(e) = refused.take() {
                return Err(crate::Error::from(e));
            }
            #[cfg(feature = "cipher")]
            if let Some(&(_, end)) = filled.get(had) {
                // In the file the slot's place is in that place stands, the
                // nearest below the table's end: what is before it is not
                // to be read.
                if !matches!(walk, LogWalk::From(_)) {
                    heads.push((id, end));
                }
            }
            // The slot's place moved past the records behind it that the slot
            // covers. The file after this one follows the last of them, so a
            // slot that lets this file go can say that file's head only where
            // the place is behind them (`vault::Places::of_slot`). It is as
            // little exact as it was, since a cut may have taken others.
            #[cfg(feature = "cipher")]
            if let (LogWalk::From(mut p), Some(after)) = (walk, link) {
                if let Some(at) = after.covered {
                    (p.at, p.tag) = (at, after.link);
                    moved = Some((from, p));
                }
            }
            // A file the log ended at answers no frame of its own applied
            // (`replay_frames`), and the sequence the fill reached.
            applied.push(next != from && !ended);
            file_ends.push(next);
            from = next;
            valid_len = valid;
            replay_log_bytes += valid;
            if ended {
                live_wal = i;
                wal_later.extend_from_slice(&wal_ids[i + 1..]);
                log_ended = true;
                // The files past where the log ended, which no replay
                // reads: their headers by a view of their own.
                for &later in &wal_ids[i + 1..] {
                    let says = Wal::durable_named(&Db::wal_path(dir, later), later)?;
                    named = named.max((says, later));
                }
                break;
            }
        }
        if !log_ended {
            // The runs taken after the log's last frame.
            from = run_held(from, u64::MAX)?;
        }
        if named.0 > from {
            return Err(crate::Error::from(Wal::named_past(named, from)));
        }
        // A store behind the mark the caller holds, where no walk ahead of
        // the replay was made to say so (`log_named_past_runs`).
        Wal::behind_mark(from, expect_seq)?;
        // What the replay applied it read from the device, whose own cache
        // may still hold it. It is durable from here, each file it applied
        // a frame of and the directory that names them, before the open
        // rests anything on it and before it returns: a reader of the
        // store this open returns reads those commits as committed, and the
        // life after a power cut must too.
        // The syncs begun ahead of the slots' have returned here
        // (`LogSyncs`), and those not begun are made. None where the walk
        // ahead of the replay synced them already, or where nothing was
        // applied; and none is made here of the file the log ends in where a
        // torn tail stands behind its last commit, which is cut off below
        // and synced there.
        let torn = wal_ids
            .get(live_wal)
            .copied()
            .filter(|&id| vault::len(Db::wal_path(dir, id)).is_ok_and(|len| len > valid_len));
        let replayed: Vec<u64> = wal_ids
            .iter()
            .zip(&applied)
            .filter(|&(&id, &a)| a && Some(id) != torn)
            .map(|(&id, _)| id)
            .collect();
        begun(&mut log_synced, &mut open_synced, &mut wal_opened)?;
        Wal::sync_replayed(
            dir,
            &replayed,
            &heard,
            &mut log_synced,
            &mut open_synced,
            &mut wal_opened,
        )?;
        #[cfg(feature = "cipher")]
        for (id, end) in heads {
            Wal::note_heads(dir, &[id], &log_synced, Some(end))?;
        }
        // The open has decided the store is what it reads: the retired log
        // files go, ahead of what needs room below, where no walk ahead of the
        // replay had them go before.
        for p in &spare_extra {
            let _ = vault::remove_file(p);
        }
        // And a marker of v0.1.0's layout is written anew as of this one's,
        // before a log file the replay read is cut, removed or written. A slot
        // of this layout may be written before it, which a build of that
        // release passes over or refuses.
        if let Some(v) = vault::under(dir) {
            #[cfg(feature = "cipher")]
            if let Some((seq, p)) = moved {
                v.note_place(seq, p);
            }
            v.finish_open()?;
        }
        // After the replay, whose refusals leave every file as found, and
        // before anything below cuts a file or removes one: every log file
        // listed, the ones past where the log ended included.
        let set_aside = wal_set_aside(dir, &wal_ids)?;
        wal_ids.truncate(live_wal + 1);
        // What replayed is what the WAL had committed: a reader under
        // `Latest` sees it from the open on, not from the first commit
        // after. The builder ahead of the reader found it missing, reading
        // a reopened store at its watermark.
        mem.commit(wkey.writing());
        // A table the replay laid nothing in begins where the walk ended:
        // numbers a run holds and no frame does are behind it.
        if mem.is_empty() {
            mem.from.store(from, AtomicOrdering::Relaxed);
        }
        // Where the table is to be made again from the log
        // (`Db::remake_live`) and the numbers of a run stand among what the
        // replay laid into it, it is sealed as well: the log alone does not
        // reach over a run's numbers, and a table begun after it asks
        // nothing of them.
        let seal_replayed =
            (opts.shared_writers || opts.put_in_place && !covs.is_empty()) && !mem.is_empty();
        let mem = if opts.shared_writers && mem.is_empty() {
            opts.live_table(
                &block_pool,
                opts.seal_bytes,
                Standing::segs(&[]),
                &AtomicU64::new(0),
                platform,
            )?
        } else {
            mem
        };
        for &later in wal_later.iter().rev() {
            vault::remove_emptied(&Db::wal_path(dir, later))?;
        }
        // And behind a barrier before any frame of this life: a log past
        // the end holds frames of a life a cut took back, at sequences this
        // life's frames take, and a removal a cut loses would bring it back
        // to be read after them once those frames are durable. A spare a
        // cut brings back is removed by the next open again.
        if !wal_later.is_empty() {
            vault::sync_dir(dir)?;
        }
        // Spares a publish under the shape before the slots left for an
        // idle sweep that never ran.
        sweep_manifest_spares(dir)?;
        // Where the store starts. `Random` starts advised and never moves;
        let starts_random = opts.read_advice.starts_random();
        // Where a failure of a piece a read meets is kept for the store
        // (`StoreChecks`), handed to every segment the open leaves checks to.
        let store_checks = std::sync::Arc::new(crate::flatindex::StoreChecks::default());
        let mut segs = Vec::with_capacity(live.len());
        let (mut bare_walked, mut bare_found) = (0u64, 0u64);
        let mut jobs = Vec::with_capacity(live.len());
        for name in &live {
            let made = run_facts
                .iter()
                .position(|(n, _)| n == name)
                .map(|i| run_facts.swap_remove(i).1);
            jobs.push(std::sync::Mutex::new((name.as_str(), made)));
        }
        let advise_ord = opts.read_advice != ReadAdvice::Normal;
        // An index the open composes again is written behind it, as a
        // landing's is.
        let ords = std::sync::Arc::new(OrdsOwed::new(&opts, dir, &block_pool));
        let home = Home {
            dir,
            ords: Some(&ords),
        };
        let open_one = |(name, made): (&str, Option<(BlockedBloom, Tombs)>)| -> Result<_> {
            let checks = opts.segment.checksums;
            let read = |made: Option<_>| match made {
                // A piece this open made of a run, a moment ago.
                Some(fact) => {
                    Seg::open_landed(home, name, starts_random, advise_ord, checks, Some(fact))
                }
                // A segment the open checked a moment ago, its key section
                // verified by that read: opened as one this process has
                // read, under every check (`Seg::open`'s `verify_index`), so
                // that nothing checks it again.
                None if checked.iter().any(|n| n == name) => Seg::open_full(
                    home,
                    name,
                    starts_random,
                    advise_ord,
                    checks,
                    KeyRow::Known,
                    None,
                ),
                None => Seg::open(
                    home,
                    name,
                    starts_random,
                    advise_ord,
                    checks,
                    opts.key_check,
                    &store_checks,
                ),
            };
            let read_back = made.is_none();
            let mut seg = read(made)?;
            // An index out of order, which only a file whose checksum was
            // written for it holds, begins a scan at another key than it is
            // asked for: taken away, and the segment opened as one without.
            if read_back && !seg.ord.in_order() {
                drop(seg);
                let ord = Db::ord_name_for(name).ok_or_else(|| err("segment name is malformed"))?;
                vault::remove_file(dir.join(ord))?;
                seg = read(None)?;
            }
            // The greatest key, which the store counts from: one that does
            // not read refuses the open, whatever checks it was opened on.
            // Learned here, where the chunk that holds it was just read.
            seg.learn_last()?;
            // A partition the slot says nothing of may be one an older
            // release promoted from a piece holding a delete with no value
            // after it (`MANIFEST_CLEAN`): its records walked once, here.
            let bare = if says & MANIFEST_CLEAN == 0 && seg.level > 0 {
                Some(seg.walk_bare(starts_random)?)
            } else {
                None
            };
            Ok((seg, bare))
        };
        let opened = match &opening {
            None => in_order(open_threads(dir, &live), &jobs, open_one),
            // Under a cipher this thread alone holds the store's cache for
            // the open's reads, and nothing lent by one segment's open is
            // read again after it.
            Some(h) => in_order_here(&jobs, |job| {
                let seg = open_one(job);
                h.rest();
                seg
            }),
        };
        for opened in opened {
            let (seg, bare) = opened?;
            segs.push(seg);
            bare_walked += u64::from(bare.is_some());
            bare_found += u64::from(bare == Some(true));
        }
        // The log is replayed and every segment open, so nothing of what the
        // store holds is refused from here: the free room of its data file
        // whose pages the last life left is zeroed. What the open itself
        // wrote before this went to other room.
        if let Some(one) = vault::one_of(dir) {
            one.zero_held();
        }
        // A walk that found every partition clean is said in a slot, once,
        // at the first open after a slot that said nothing of them, so that
        // the next open walks none (`MANIFEST_CLEAN`).
        if bare_walked > 0 && bare_found == 0 {
            mseq += 1;
            let to = slot.write_shape(
                dir,
                mseq,
                sealed,
                (needs_log, says | MANIFEST_CLEAN),
                &live,
                false,
            )?;
            synced[to] = mseq;
        }
        // A piece laid below the fence its name gives, by a writer before
        // the run's open checked it (`Seg::below_fence`): read and merged
        // from where its keys lie. Nothing is written for it here.
        let widened = if segs.iter().any(|s| s.below_fence) {
            Db::widen_below_fence(&mut segs)?
        } else {
            0
        };
        #[cfg(not(feature = "testing"))]
        let _ = widened;
        let mut segs: Vec<std::sync::Arc<Seg>> =
            segs.into_iter().map(std::sync::Arc::new).collect();
        // Whether a segment is read on its checks: its handles' reads then
        // end where a piece's failure is answered, and the segment work's
        // turns verify what is left and return it (`ATTN_LAZY`).
        let lazy_keys = segs.iter().any(|s| s.on_key_checks());
        let l0_aligned = sort_segs(&mut segs);
        let (parts, piece_runs, placed, fence_words) = State::placing(&segs, l0_aligned);
        // A store reopened under `Always` attaches the form files it finds
        // for its partitions. One that does not check out is counted and
        // the partition is read from the raw form until a settle builds it
        // again; a partition with no file is no rejection.
        if opts.zpages == ZPages::Always {
            let advise = Db::z_advise(&opts);
            for s in segs.iter().filter(|s| s.level > 0) {
                Db::z_attach(
                    dir,
                    s,
                    advise,
                    opts.zpages_memo,
                    opts.zpages_scan_prefetch,
                    ZAttachLines {
                        drop_raw: opts.zpages_drop_raw,
                        time_decodes: opts.z_times_decodes(),
                    },
                    &opts.z_stride_attach(),
                    &zev,
                );
                // Nothing lent by that attach is read again, as above.
                if let Some(h) = &opening {
                    h.rest();
                }
            }
        }
        #[cfg(feature = "testing")]
        let ord_rebuilt = segs.iter().filter(|s| s.ord_rebuilt).count() as u64;
        let seg_ids: Vec<(u64, u64)> = live
            .iter()
            .filter_map(|n| Some((Db::name_id(n)?, Db::name_end_seq(n)?)))
            .collect();
        // Older WALs are kept, not swept: their records are in the
        // memtable and the memtable is not durable. They retire at the
        // next seal, when a named segment covers them; each with the
        // sequence its records end below, which a slot covers before it
        // says the file is not needed, and the file listed after it, which
        // the slot says instead.
        let retiring: Vec<RetiringWal> = wal_ids
            .iter()
            .zip(&file_ends)
            .zip(wal_ids.iter().skip(1))
            .rev()
            .map(|((&id, &end), &next)| RetiringWal {
                path: Db::wal_path(dir, id),
                next,
                end,
                found: true,
            })
            .collect();
        let wal_id = wal_ids.last().copied().unwrap_or(0);
        let wal_path = Db::wal_path(dir, wal_id);
        let live_file = taken_heard(&mut heard, &wal_path);
        // A batch that never committed is cut off before anything is
        // appended behind it: left in place, its records would sit in front
        // of the next batch's commit frame and be adopted by it.
        let mut cut = false;
        // The cut's fdatasync, which makes what the live file keeps
        // durable, and with it the directory's where the replay applied
        // frames of the file and nothing has synced its name: a file a
        // killed process rotated into has its name behind no barrier
        // (`rotate_wal`), and the cut's sync says its frames are durable.
        // A test's liar: the open leaves the live log's tail past where its
        // walk ended, so that this life appends behind it (`KEEP_TAIL`).
        #[cfg(test)]
        let keep_tail = KEEP_TAIL.with(|k| k.get());
        #[cfg(not(test))]
        let keep_tail = 0u8;
        if log_len(&wal_path)? > valid_len && keep_tail == 0 {
            let f = match &live_file {
                Some(f) => f,
                None => &vault::open_write(&wal_path)?,
            };
            f.set_len(valid_len)?;
            wal_opened.push((wal_id, f.sync_data().map(|()| valid_len)?));
            cut = true;
            if applied.get(live_wal) == Some(&true) && !log_synced.contains(&wal_id) {
                vault::sync_dir(dir)?;
                open_synced.push(".".into());
            }
        }
        // The live file ends where its walk did, and a cut that put its end
        // there returned from its sync: this life appends from the walk's
        // end, behind every record the walk took: over none a cut took
        // back, and, in a file whose records say no link and whose slot
        // says no place, behind what the look past a hole took
        // (`vault::LogCipher::by_nonce`).
        debug_assert!(
            keep_tail > 1
                || vault::len(&wal_path).map_or(true, |n| n <= valid_len)
                    && (!cut || wal_opened.last() == Some(&(wal_id, valid_len))),
            "the live log appended from where its walk ended, its cut synced"
        );
        // Nothing the replay applied is left to a sync by policy: each file
        // is behind this open's own sync, or, the live one, its cut's.
        debug_assert!(
            wal_ids.iter().zip(&applied).all(|(id, &a)| !a
                || log_synced.contains(id)
                || keep_tail > 0
                || cut && *id == wal_id),
            "every log file the open replayed a frame of is synced"
        );
        // The live file goes on after the last record its walk kept; a file
        // with no header yet takes the link the history before it ends at.
        // So does the file the log ended at, which is cut to its header:
        // the walk kept none of its records and left in its place the
        // history it was walked after (`Wal::replay_view`), which is not
        // what its header's link says -- that is the tag of a record in
        // the tail a power loss took -- so it is begun again after that
        // history, as a bare file is (`Wal::open_append`). Gone on in
        // under the link it had, the commits this life synced in it were
        // refused at the open after as another history's.
        let after = links.get(live_wal).copied().flatten();
        // The life's first page header names every commit replayed, which a
        // sync of this open covers (`from`, twice). Left at what the
        // headers and the slot said already, a store of one commit a life
        // never named one, and a record lost before its last read as the
        // log's end.
        let mut wal = Wal::open_append(&wal_path, live_file, wal_id, from, from, after, valid_len)?;
        // Under a slot that says no place none is noted: a table the replay
        // fills then ends at the head of the file that holds the next
        // record (`Wal::note_heads`), which a slot of it leaves standing.
        #[cfg(feature = "cipher")]
        if let Some(p) = place {
            let past = wal_ids.partition_point(|&id| id <= p.id);
            let found = &wal_ids[past..live_wal.max(past)];
            Wal::note_heads(dir, found, &log_synced, None)?;
        }
        // On the device already where this open synced the frames it replayed
        // of it, and their file's name: above, or at its torn tail's cut.
        #[cfg(feature = "cipher")]
        wal.note_taken(log_synced.contains(&wal_id) || cut && applied.get(live_wal) == Some(&true));
        // The name of a live file that holds a header alone is owed: one just
        // made, as in a checkpoint, which holds no log, or one a killed
        // process had made and not yet named durably, which says nothing of
        // it. Of a file it replayed a frame of the open synced the directory.
        let live_name_owed = wal.written <= wal.head;
        if let Some((cap, frames)) = wal_hold(&opts) {
            wal.set_hold(cap, frames);
        }
        if let Some((ahead, cap)) = wal_ahead(&opts) {
            wal.set_ahead(ahead, cap);
        }
        // Past the id of every segment's file the directory held, a crash's
        // that no slot names among them: the system may have refused its
        // removal above, and a slot names a greater id than such a file's
        // for as long as it stands (`Db::unnamed_refusals`).
        let mut next_seg = seg_ids
            .iter()
            .map(|&(n, _)| n)
            .chain(empty_tmps.iter().map(|&(n, _)| n))
            .chain(listed.iter().filter_map(|n| segment_id(n)))
            .max()
            .map_or(0, |n| n + 1);
        // The next run's id reserved and its file left to the segment
        // work's first turn (`Maint::run_spare_look`): made here it would
        // put a sync of the directory on every open. None under a cipher,
        // whose runs are memory files with no name in the directory until
        // their envelopes.
        let mut spare_run = RunSpare::Off;
        let spare_run_first = opts.run_spare && held.is_none();
        if spare_run_first {
            spare_run = RunSpare::Wanted(next_seg);
            next_seg += 1;
        }
        // The pool starts empty (the spares, above).
        let spare_wal: *mut PathBuf = std::ptr::null_mut();
        let mean_key_bytes = Db::mean_key_bytes_of(&segs);
        let data_bytes = Db::data_bytes_of(&segs);
        let part_totals = PartTotals::of(&segs);
        let segs_tombs = segs.iter().any(|s| s.tombs);
        let segs_bare = segs.iter().any(|s| s.level > 0 && s.bare);
        let parts_scan = !segs_bare && segs.first().is_some_and(|s| s.level > 0);
        let max_key = Db::max_seg_key(&segs).max(replay_max);
        debug_assert_eq!(
            max_key,
            filled
                .iter()
                .map(|(t, _)| Db::max_key_of(&[], t))
                .fold(Db::max_key_of(&segs, &mem), Vec::max),
            "the greatest key the replay applied is not the table's greatest"
        );
        let ntables = segs.len();
        // The store begins over the first table the replay filled, and the
        // others go in one after another as the ones before them seal.
        let mut tables: std::collections::VecDeque<_> = filled
            .into_iter()
            .map(|(t, end)| (std::sync::Arc::new(t), end))
            .chain([(std::sync::Arc::new(mem), wal.seq)])
            .collect();
        let layout = segs
            .iter()
            .take_while(|s| s.level > 0)
            .map(|s| s.blob.id())
            .collect();
        let state = State {
            forms: Reader::forms_for(&segs),
            snap: AtomicPtr::new(std::ptr::null_mut()),
            reader_scans: AtomicU64::new(0),
            forms_at: AtomicUsize::new(FORMS_AT_NONE),
            forms_complete: std::sync::atomic::AtomicBool::new(false),
            scans: AtomicU64::new(0),
            forms_bytes: AtomicUsize::new(0),
            forms_carried: AtomicUsize::new(0),
            segs,
            mem: tables[0].0.clone(),
            frozen: Vec::new(),
            gen: 1,
            forms_gen: 1,
            born: 0,
            lives: 0,
            replaced: std::sync::Mutex::new(Vec::new()),
            mean_key_bytes,
            data_bytes,
            part_totals,
            l0_aligned,
            parts,
            piece_runs,
            placed,
            fence_words,
            segs_tombs,
            segs_bare,
            parts_scan,
            layout,
        };
        let frozen_bytes = Db::resolve_frozen_bytes(&opts, sized);
        let trim_most = Db::trim_most_of(sized.budget(&opts).map(|b| b.limit));
        let memo_room = opts.memo_room(platform);
        let shared = std::sync::Arc::new(Shared {
            state: crate::sync::AtomicPtr::new(Box::into_raw(Box::new(state))),
            pager: held.as_ref().map(|h| h.vault().pager().clone()),
            readers,
            retired: RetireList::of_states(),
            raw_ahead: std::sync::atomic::AtomicBool::new(raw_ahead_on(data_bytes)),
            advice: std::sync::atomic::AtomicU8::new(if starts_random { ADVICE_FAR } else { 0 }),
            near: Default::default(),
            retired_forms: RetireList::of_forms(&own),
            retired_snaps: RetireList::new(),
            snap_builds: AtomicU64::new(0),
            snap_stood: AtomicU64::new(0),
            same_blocks_asked: [AtomicU64::new(0), AtomicU64::new(0)],
            frozen_sorts: AtomicU64::new(0),
            unshaped_wake: std::sync::atomic::AtomicBool::new(false),
            maint_thread: std::sync::OnceLock::new(),
            idle_asleep: IdleFlag::default(),
            idle: IdleCounts::default(),
            maint_cpu_ns: AtomicU64::new(0),
            convert_build_ns: AtomicU64::new(0),
            convert_total_ns: AtomicU64::new(0),
            pass_ns: [const { AtomicU64::new(0) }; 4],
            fill_walked: AtomicU64::new(0),
            fill_passes: AtomicU64::new(0),
            fill_cuts: AtomicU64::new(0),
            forms_not_made: AtomicU64::new(0),
            fill_deferred: AtomicU64::new(0),
            fill_owed_due: AtomicU64::new(0),
            ahead_cold: AtomicU64::new(0),
            #[cfg(feature = "testing")]
            ord_rebuilt: AtomicU64::new(ord_rebuilt),
            ord_rebuilt_at_install: AtomicU64::new(0),
            key_returns: Default::default(),
            store_checks,
            attn_bits: std::sync::atomic::AtomicU8::new(
                if held.is_some() { ATTN_PAGED } else { 0 } | if lazy_keys { ATTN_LAZY } else { 0 },
            ),
            #[cfg(feature = "testing")]
            bare_walks: [AtomicU64::new(bare_walked), AtomicU64::new(bare_found)],
            #[cfg(feature = "testing")]
            pieces_widened: widened,
            as_older: std::sync::atomic::AtomicBool::new(false),
            cond_hold: std::sync::atomic::AtomicU8::new(0),
            z: zev,
            retired_z: RetireList::of_files(),
            retired_heads: RetireList::new(),
            heads_events: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
            next_dead: AtomicU64::new(1),
            zbuild_hold: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(zhold_of(&opts))),
            zthread_hold: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)),
            zthread_leave: AtomicU64::new(0),
            life: Life::new(),
            z_finish_live: std::sync::atomic::AtomicUsize::new(0),
            z_finish_threads: std::sync::Mutex::new(Vec::new()),
            z_finish_wakers: Wakers::new(),
            seal_wakers: Wakers::new(),
            room_wakers: Wakers::new(),
            merge_wakers: Wakers::new(),
            z_job_wakers: Wakers::new(),
            given_wakers: Wakers::new(),
            #[cfg(test)]
            panic_zjob: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            panic_finish: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_finish_spawn: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            refuse_threads: std::sync::atomic::AtomicU8::new(REFUSE_AT_MAKING.get()),
            #[cfg(test)]
            panics: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            finish_joining: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            form_joining: std::sync::atomic::AtomicBool::new(false),
            no_links: Default::default(),
            #[cfg(test)]
            refuse_links: Default::default(),
            #[cfg(test)]
            finish_end_pause: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            ahead_gate: Default::default(),
            #[cfg(test)]
            joins_begun: AtomicUsize::new(0),
            #[cfg(all(test, feature = "cipher"))]
            grace_hold: Default::default(),
            #[cfg(test)]
            trim_gate: Default::default(),
            z_finish_names: std::sync::Mutex::new(Vec::new()),
            z_finish_coded: std::sync::Mutex::new(Vec::new()),
            z_left_seals: std::sync::Mutex::new(std::collections::HashMap::new()),
            fail_zbuild: std::sync::atomic::AtomicBool::new(false),
            fail_return_rank: std::sync::atomic::AtomicBool::new(false),
            z_convert_ask: AtomicU64::new(0),
            z_redrop_owe: std::sync::atomic::AtomicBool::new(false),
            zgate: ZGate::new(opts.zpages),
            block_pool: block_pool.0.clone(),
            piece_pool: block_pool.3.keeps(1, opts.piece_pool(&block_pool)),
            table_pool: block_pool.clone(),
            asks: AskCounts::default(),
            run_remaps: AtomicU64::new(0),
            stream_recycled: AtomicU64::new(0),
            runs: Default::default(),
            manifest_seq: AtomicU64::new(0),
            // The slot taken is on the device by this open's own sync of it
            // (`vault::sync_slot`, above), and so is what it covers.
            log_covered: AtomicU64::new(sealed),
            forms_cloned: AtomicU64::new(0),
            settle_placed: AtomicU64::new(0),
            settle_converted: AtomicU64::new(0),
            settle_gathered: AtomicU64::new(0),
            form_takes: AtomicU64::new(0),
            forms_rebased: AtomicU64::new(0),
            forms_recut: AtomicU64::new(0),
            deltas_recut: AtomicU64::new(0),
            settle_sheds_declined: AtomicU64::new(0),
            canon_tried: AtomicU64::new(0),
            canon_hit: AtomicU64::new(0),
            rd_scans: AtomicU64::new(0),
            rd_blocks: AtomicU64::new(0),
            scans_life: AtomicU64::new(0),
            scans_merged: AtomicU64::new(0),
            merge_head_inputs: AtomicU64::new(0),
            merge_record_inputs: AtomicU64::new(0),
            merge_ahead_asks: AtomicU64::new(0),
            merge_ahead_bytes: AtomicU64::new(0),
            merge_syncs: AtomicU64::new(0),
            writer_held: AtomicU64::new(0),
            writer_turns: AtomicU64::new(0),
            merge_cap_cuts: AtomicU64::new(0),
            merge_cut_bytes: AtomicUsize::new(0),
            #[cfg(test)]
            join_parts: AtomicU64::new(0),
            #[cfg(test)]
            twin_next_merge: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            second: SECOND.get(),
            #[cfg(test)]
            last_merge_first: AtomicU64::new(0),
            merge_helpers: AtomicU64::new(0),
            reads_near: std::sync::atomic::AtomicBool::new(false),
            scans_far_at: AtomicU64::new(u64::MAX),
            mode_scans: AtomicU64::new(0),
            mode_points: AtomicU64::new(0),
            live_handles: AtomicUsize::new(0),
            scan_handles: AtomicUsize::new(0),
            table_handles: AtomicUsize::new(0),
            shared_cap: AtomicUsize::new(opts.shared_cap(opts.seal_bytes)),
            writer_slots: std::sync::Mutex::new(Vec::new()),
            write_counts: Grown::new(WriteCount::new),
            writes_departed: AtomicU64::new(0),
            writer_pin: AtomicUsize::new(usize::MAX),
            share_idle: Default::default(),
            shares: opts.shares(),
            ended: std::sync::atomic::AtomicBool::new(false),
            index_facts: opts.key_check == KeyCheck::AtFirstRead,
            read_asks: std::sync::atomic::AtomicU8::new(merge_asks_of(&opts)),
            share_counts: Default::default(),
            share_populated: AtomicU64::new(0),
            shared_write_hold_us: AtomicU64::new(0),
            shared_writes_held: AtomicU64::new(0),
            shared_grace_hold: std::sync::atomic::AtomicU8::new(0),
            writer_forms_off: std::sync::atomic::AtomicBool::new(false),
            write_quiet: std::sync::atomic::AtomicBool::new(false),
            commits_read: AtomicU64::new(0),
            blk_reader: AtomicU64::new(0),
            blk_engine: AtomicU64::new(0),
            blk_upkeep: AtomicU64::new(0),
            forms_events: Default::default(),
            snap_extends: AtomicU64::new(0),
            snap_lean_builds: AtomicU64::new(0),
            snap_refreshes: AtomicU64::new(0),
            next_seg: AtomicU64::new(next_seg),
            ords,
            seal_counts: SealCounts::default(),
            drain_steps: DrainSteps::new(),
            in_seal: AtomicUsize::new(0),
            in_merge: AtomicUsize::new(0),
            in_merge_bytes: AtomicU64::new(0),
            merges_put_off: AtomicU64::new(0),
            merge_put_off_for: std::sync::atomic::AtomicI32::new(0),
            forms_short: std::sync::atomic::AtomicBool::new(false),
            seal_hold: std::sync::atomic::AtomicU16::new(0),
            #[cfg(feature = "testing")]
            seal_landing_bound: std::sync::Mutex::new((None, false)),
            #[cfg(feature = "testing")]
            seals_at_landing: AtomicUsize::new(0),
            #[cfg(test)]
            failing_stays: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            seal_joins_begun: AtomicU64::new(0),
            owed_slots_held: AtomicU64::new(0),
            merge_hold: std::sync::atomic::AtomicU8::new(if opts.merge_hold_start() {
                MERGE_HOLD_START
            } else {
                0
            }),
            plan_hold: std::sync::atomic::AtomicU8::new(0),
            forms_position_hold: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            ahead_hold: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            ahead_stands: std::sync::atomic::AtomicBool::new(false),
            seal_wedged: crate::sync::AtomicBool::new(false),
            landing_owed: std::sync::atomic::AtomicBool::new(false),
            owed_wakers: Wakers::new(),
            wedge_cause: std::sync::Mutex::new(None),
            fail_landing: std::sync::atomic::AtomicBool::new(false),
            presync_seam: std::sync::atomic::AtomicU8::new(0),
            #[cfg(feature = "testing")]
            open_synced,
            failed_presync: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            slot_watch: std::sync::Mutex::new(None),
            slot_watching: std::sync::atomic::AtomicU8::new(0),
            tear_slot: std::sync::atomic::AtomicBool::new(false),
            fail_slot_sync: std::sync::atomic::AtomicBool::new(false),
            slot_synced: [AtomicU64::new(synced[0]), AtomicU64::new(synced[1])],
            #[cfg(feature = "testing")]
            slot_fell_back,
            fail_seal_dir_sync: std::sync::atomic::AtomicBool::new(false),
            fail_seal_sync: std::sync::atomic::AtomicBool::new(false),
            fail_dir_barrier: std::sync::atomic::AtomicBool::new(false),
            dir_guards: AtomicU64::new(0),
            retired_names: std::sync::Mutex::new(Vec::new()),
            fail_spare_sync: std::sync::atomic::AtomicBool::new(false),
            maint_err: crate::sync::AtomicPtr::new(std::ptr::null_mut()),
            forked: forked::Forked::new(),
            maint_stop: std::sync::atomic::AtomicBool::new(false),
            spare_wal: AtomicPtr::new(spare_wal),
            spare_run: std::sync::Mutex::new(spare_run),
            spare_run_first: std::sync::atomic::AtomicBool::new(spare_run_first),
            spare_named_hold: std::sync::atomic::AtomicBool::new(false),
            spare_run_off: std::sync::atomic::AtomicBool::new(false),
            snap_sealed: AtomicU64::new(0),
            snap_on_table: AtomicU64::new(0),
            apply_abandons: AtomicU64::new(0),
            #[cfg(feature = "testing")]
            settle_run_bytes: AtomicU64::new(0),
            #[cfg(feature = "testing")]
            forms_refused: AtomicU64::new(0),
            resume_forms: std::sync::atomic::AtomicBool::new(false),
            upkeep: Lend::default(),
            upkeep_lives: crate::sync::AtomicU64::new(u64::MAX),
            mem_limit: AtomicU64::new(Db::room_of(&opts, 0, reading.as_ref()).unwrap_or(u64::MAX)),
            keep_bytes: AtomicU64::new(Db::resolve_keep_bytes(&opts, sized)),
            frozen_bytes: AtomicU64::new(frozen_bytes),
            seal_div: Db::seal_div_of(&opts),
            auto_cache_bytes: block_pool
                .3
                .floored(&opts, Db::resolve_auto_cache(&opts, sized)),
            trim_most: AtomicUsize::new(trim_most),
            memo_room: memo_room.clone(),
            tables_refusals: AtomicU64::new(0),
            cache_bindings: AtomicU64::new(0),
            cache_growths: AtomicU64::new(0),
            cache_cuts: Default::default(),
            cache_copies_grants: AtomicU64::new(0),
            cache_copies_revokes: AtomicU64::new(0),
            copies_stand: std::sync::atomic::AtomicUsize::new(0),
            copies_building: Default::default(),
            points_far: std::sync::atomic::AtomicBool::new(true),
            cache_bound_any: std::sync::atomic::AtomicBool::new(false),
            abandon_at: AtomicU64::new(u64::MAX),
            outran_at: AtomicU64::new(u64::MAX),
            abandons: AtomicU64::new(0),
            drop_reasons: Default::default(),
            rebase_refusals: Default::default(),
            forms_off_entries: AtomicU64::new(0),
            forms_off_exits: AtomicU64::new(0),
            forms_off_scans: AtomicU64::new(0),
            forms_off_stale: AtomicU64::new(0),
            abandons_pinned: AtomicU64::new(0),
            abandons_unscanned: AtomicU64::new(0),
            tables_landed: AtomicU64::new(0),
            upkeep_hold_at: std::sync::atomic::AtomicU8::new(0),
            upkeep_holding: std::sync::atomic::AtomicBool::new(false),
            kept_hold: std::sync::atomic::AtomicU8::new(0),
            kept_holding: std::sync::atomic::AtomicU8::new(0),
            trim_wanted: std::sync::atomic::AtomicBool::new(false),
            trim_owed: AtomicU64::new(0),
            trim_asked: AtomicU64::new(0),
            room_given: AtomicU64::new(0),
            fault_ns: AtomicU64::new(0),
            blocks_walked: AtomicU64::new(0),
            trim_refills: std::sync::atomic::AtomicBool::new(false),
            refill_due: std::sync::atomic::AtomicBool::new(false),
            trim: std::sync::Mutex::new(Trim {
                least: trim_most / 4,
                ..Trim::default()
            }),
            trims: AtomicU64::new(0),
            room_trim_asks: AtomicU64::new(0),
            trim_returned: AtomicU64::new(0),
            trim_for_room: std::sync::atomic::AtomicBool::new(false),
            trim_for_quiet: std::sync::atomic::AtomicBool::new(false),
            handles_freed: AtomicUsize::new(0),
            memos_freed: AtomicUsize::new(0),
            own_most: AtomicUsize::new(0),
            trim_looks: AtomicU64::new(0),
            trim_ns: AtomicU64::new(0),
            fit_swept: AtomicUsize::new(0),
            fit_skips: std::sync::atomic::AtomicU32::new(0),
            trim_thread: std::sync::OnceLock::new(),
            trimmer: std::sync::Mutex::new(TrimSlot::default()),
            trim_hold: std::sync::atomic::AtomicBool::new(false),
            trim_begun: AtomicU64::new(0),
            #[cfg(test)]
            free_hold: Default::default(),
        });
        shared.list()?;
        // The cache's evictor waits out this table's readers from here on
        // (`PagerGrace`), before any thread of the store exists to read
        // under a pin: set after them, a thread started in between read
        // under a pin nobody waited for.
        #[cfg(feature = "cipher")]
        if let Some(p) = &shared.pager {
            p.set_grace(Some(std::sync::Arc::new(PagerGrace(shared.clone()))));
        }
        let writer_pin = shared
            .readers
            .claim_engine()
            .ok_or_else(|| internal("reader table: the engine's slots are taken"))?;
        shared.writer_pin.store(writer_pin, AtomicOrdering::Release);
        let pin_slot = Some(writer_pin);
        let line = SlotLine::of(&shared.readers, None, pin_slot);
        let undo_on = opts.put_in_place && !opts.held_frames;
        let zmemo = opts.handle_memo(&memo_room, &shared.table_pool.3);
        let r = Reader {
            shared,
            counted: false,
            understudy: false,
            looks: LOOKS_NONE,
            scan_ns: std::cell::Cell::new([0; 6]),
            forms_off_now: std::cell::Cell::new(false),
            ord_served: std::cell::Cell::new(0),
            lone_reads: std::cell::Cell::new(0),
            lean_ops: std::cell::Cell::new(0),
            cond_again: std::cell::Cell::new(0),
            lean_fell: std::cell::Cell::new(false),
            fall_asks: std::cell::Cell::new(0),
            rmw_below: std::cell::Cell::new(0),
            placed_live_probes: std::cell::Cell::new(0),
            copy_reads: std::cell::Cell::new(0),
            layer_reads: std::cell::Cell::new(0),
            placed_reads: std::cell::Cell::new(0),
            live_ended: std::cell::Cell::new(0),
            ord_declined: std::cell::Cell::new(0),
            zmemo,
            zwin: std::cell::Cell::new(ZWindow::closed()),
            attn_open: std::cell::Cell::new(0),
            lists_at: std::cell::Cell::new(LISTS_LOOK),
            attn: std::cell::Cell::new(u8::from(
                opts.zpages_writer_census && opts.zpages == ZPages::Auto && !z_auto_inert(&opts),
            )),
            slot: None,
            pin_slot,
            line,
            depth: std::cell::Cell::new(0),
            isolation: std::cell::Cell::new(Isolation::Dirty),
            asked: std::cell::Cell::new(Isolation::Dirty),
            page_snap: std::cell::Cell::new(false),
            snap_owed: std::cell::Cell::new(false),
            upto: std::cell::Cell::new(u64::MAX),
            reaching: std::cell::Cell::new(false),
            look_slot: std::cell::Cell::new(None),
            moved_pin: std::cell::Cell::new(None),
            moved: std::cell::Cell::new(None),
            moved_under: std::cell::RefCell::new(Vec::new()),
            cursors: std::cell::Cell::new(0),
            cursor_upto: std::cell::Cell::new(false),
            held: AtomicPtr::new(std::ptr::null_mut()),
            wm: std::cell::Cell::new(SEE_ALL),
            opts,
            fs: FormsCell::with_tables(Db::tables_for(ntables)),
            signalled: std::cell::Cell::new((0, usize::MAX)),
            scanned: std::cell::Cell::new(false),
            walked: std::cell::Cell::new(0),
            mode_note: ModeNote::default(),
            log_bound: std::cell::Cell::new(usize::MAX),
            len_bound: std::cell::Cell::new(usize::MAX),
            force_due: std::cell::Cell::new(false),
            share_scanned: std::cell::Cell::new(0),
            idle_rent: std::cell::Cell::new([0; 3]),
            share_passed: std::cell::Cell::new(0),
            filing: std::cell::Cell::new(false),
            shared_local: std::cell::RefCell::new(TableLocal::default()),
            wrote_shared: std::cell::Cell::new(false),
        }
        .paged_bits()
        .writer_rests()
        .tallied();
        let mut maint = Maint::new(
            r.maint_reader()?,
            dir,
            sealed,
            retiring,
            mseq,
            slot,
            (needs_log, manifest.has_log),
        )?;
        for (path, e) in stand {
            maint.unlink_failed(path, &e);
        }
        let maint = MaintHome::Here(Box::new(maint));
        let direct_inline = Db::direct_inline_of(&r.opts);
        let trim_at_close = TrimAtClose::new(r.opts.forms_trim_bytes);
        let mut db = Db {
            dir_held: vault::hold_dir(dir)?,
            r,
            wkey,
            maint,
            dir: dir.to_path_buf(),
            wal,
            wal_id,
            closed_wals: Vec::new(),
            loose_wals: Vec::new(),
            loose_runs: Vec::new(),
            drain_run: None,
            mem_bytes,
            sealing_bytes: 0,
            open_replayed: [replay_log_bytes, (filled_bytes + mem_bytes) as u64],
            puts_in_place: 0,
            in_place_at: (u64::MAX, u64::MAX),
            remade_at: 0,
            undo: Undo {
                on: undo_on,
                ..Undo::default()
            },
            run_seed: None,
            trim_at_close,
            direct: None,
            mem_handed: None,
            seal_handed: None,
            read_mode: (0, 0, true),
            max_key,
            direct_inline,
            unraised_deletes: false,
            shared_local: TableLocal::default(),
            share_next: false,
            share_own: 0,
            share_rent: 0,
            share_seen: 0,
            share_wrote: false,
            look_dropped: false,
            max_key_stale: false,
            max_key_high: false,
            max_key_below: Vec::new(),
            max_key_short: false,
            share_quiet: false,
            share_flip: std::cell::Cell::new(false),
            pending_err: None,
            pending_refusal: false,
            refusal_told: 0,
            run_unsaid: false,
            lost: None,
            fail_log_sync: 0,
            #[cfg(feature = "testing")]
            log_sync_watch: None,
            fail_guard: 0,
            wal_trace: None,
            #[cfg(feature = "testing")]
            wal_opened: wal_opened
                .into_iter()
                .map(|(id, len)| (vault::real(Db::wal_path(dir, id)), len))
                .collect(),
            run_fault_open: 0,
            wal_dir_unsynced: live_name_owed,
            upkeeper: None,
            upkeep_log: (0, 0),
            points_log: (0, 0),
            points_seen: 0,
            since_point: 0,
            upkeep_life: 0,
            upkeep_since_scan: 0,
            unscanned: Unscanned::default(),
            pace_runs: PaceRuns::default(),
            pace_left: PaceLeft::default(),
            wal_ahead_done: (0, 0),
            wal_held_done: (0, 0, 0, 0),
            forms_off_quiet: 0,
            forms_off_log: (0, 0),
            forms_off_life: 0,
            seal_life: 0,
            seal_since_scan: 0,
            upkeep_lent: 0,
            upkeep_floor: 0,
            upkeep_big: 0,
            upkeep_hand: Hand::Lend,
            upkeep_file_first: false,
            unsynced: 0,
            // The caller's own word for it, which the replay has been held to.
            flushed: expect_seq.unwrap_or(0),
            unframed_to: 0,
            phase_ns: [0; 3],
            draining: false,
            presync_failed: None,
            vault: held,
            one,
            hand_early: false,
            drain_early: false,
            drain_first: false,
            lock,
        };
        // What the making of the store read of its files, read: a
        // segment's open that met a chunk failing its tag has answered as
        // if the bytes were not there.
        if let Some(p) = &db.shared.pager {
            p.check()?;
        }
        SealCounts::add(&db.shared.seal_counts.wal_set_aside, set_aside);
        SealCounts::add(&db.shared.seal_counts.stale_deletes, stale_deletes);
        SealCounts::add(&db.shared.seal_counts.log_dry_walks, u64::from(dry_walked));
        SealCounts::add(&db.shared.seal_counts.open_read_whole, read_whole);
        db.go_away()?;
        db.start_trimmer();
        if db.opts.malloc_mmap_threshold > 0 {
            heap::set_mmap_threshold(db.opts.malloc_mmap_threshold);
        }
        // The files the last life made ahead of runs that never began.
        for (_, tmp) in empty_tmps {
            let _ = vault::remove_file(&tmp);
        }
        while tables.len() > 1 {
            let (table, end) = tables.pop_front().expect("more than one");
            db.seal_replayed(table, end, tables[0].0.clone())?;
        }
        // What the replay laid into the one writer's table, sealed before
        // the store is handed out. In a store whose tables are shared the
        // freeze makes the next one the shared one (`Db::fresh_table`), so
        // while a shared table stands, nothing stands in the live table
        // that a handle's write cannot reach.
        if seal_replayed {
            db.seal_live(false)?;
        }
        Ok(db)
    }
}
