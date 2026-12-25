//! Creating and opening a store.

use super::*;

/// The room a file system has left under which an open unlinks what nothing
/// names itself, before it returns, and does not leave it to the segment
/// work: a gibibyte, past what a seal and the merge behind it write.
const OPEN_ROOM: u64 = 1 << 30;

/// The log files an open leaves standing before it cuts a torn tail off the
/// last of them itself and begins no other behind it (`Db::open`): a store
/// killed again and again ahead of a sync adds one a life until here, and
/// every open walks each; from here on an open asks the device for them.
const OPEN_LOGS: usize = 8;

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
            return Err(err("a rotation named the live WAL"));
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

    /// The end-of-covered-sequence rides the file name so the rename that
    /// publishes a segment also publishes, atomically, which WAL records it
    /// covers. A crash between the rename and the WAL reset then leaves a
    /// WAL whose covered prefix is skipped by sequence on replay instead of
    /// replayed into duplicates.
    /// The temp name a run of ordered ingest keeps its records under until
    /// the manifest names its segment.
    pub(super) fn direct_tmp(dir: &Path, id: u64) -> PathBuf {
        dir.join(format!("direct-{id:08}.tmp"))
    }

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

    /// The id in the name of any file a segment of the store has or had:
    /// its own, its temp name's, its ordered index's or its form file's, and
    /// the run's it was. The digits after the kind, whatever follows them.
    pub(super) fn made_id(name: &str) -> Option<u64> {
        let (kind, rest) = name.split_once('-')?;
        if !matches!(
            kind,
            "seg" | "par" | "pcs" | "seal" | "compact" | "direct" | "ord" | "zpg"
        ) {
            return None;
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        rest[..digits].parse().ok()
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
        let Some(lo) = unhex(lo) else {
            return true;
        };
        if !piece && key < lo.as_slice() {
            return false;
        }
        hi.is_empty() || unhex(hi).is_none_or(|h| key < h.as_slice())
    }

    pub(super) fn name_end_seq(name: &str) -> Option<u64> {
        Db::name_field(name, 1)
    }

    pub(super) fn segment_opts(opts: &Options) -> SegmentOptions {
        let mut s = opts.segment.clone();
        // A store's jobs map their large arrays whatever its memory.
        s.job_buffers.mapped = true;
        // A seed of the writer's own, drawn as its keys are about to be
        // fixed: a seal's, a merge's and a run's alike.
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
    ///
    /// Never inlined: once a store, and inlined into a caller that also
    /// runs a loop an operation, the store's making -- the door, the lock,
    /// the log, the reader table and the run's spare -- took registers from
    /// that caller's loop, two moves an operation of the merge probe's.
    #[inline(never)]
    pub fn create(dir: &Path, mut opts: Options) -> crate::Result<Db> {
        check_options(&mut opts)?;
        let dir = &std::path::absolute(dir)?;
        hold_seal_under_recs(&mut opts);
        let starts_random = opts.read_advice.starts_random();
        // Whether something is at `p`; where the system does not say, that,
        // and never that nothing is there.
        let there = |p: &Path| {
            vault::try_exists(p)
                .map_err(|e| vault::wanted(e, "the attributes of its directory (statx)"))
        };
        // The directories whose names the creation makes durable below:
        // the store's, whoever made it, since a creation killed before its
        // barrier leaves one the next finds standing, and each missing one
        // above it, which this makes: at most the path's own, however the
        // system answers of them.
        let mut fresh: Vec<&Path> = vec![dir];
        for p in dir.ancestors().skip(1) {
            if there(p)? {
                break;
            }
            fresh.push(p);
        }
        // Whether the creation makes the directory itself, which a refusal
        // then takes back (`put_back`).
        let made_dir = std::cell::Cell::new(false);
        let make_dir = || -> Result<()> {
            made_dir.set(!there(dir)?);
            // The door (tests/data/door.txt): the store's real directory, which holds the marker
            // before any vault exists.
            #[allow(clippy::disallowed_methods)]
            std::fs::create_dir_all(dir)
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
        let first = dir_verdict(&names);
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
            match dir_verdict(&names) {
                DirVerdict::Empty => {}
                DirVerdict::Unfinished => {
                    for n in names.iter().filter(|n| *n != StoreLock::NAME) {
                        vault::remove_file(dir.join(n))?;
                    }
                    vault::sync_dir(dir)?;
                }
                v => return Err(create_refused(dir, &names, &v)),
            }
            Ok(held)
        };
        // Every step from the lock to the store returned is put back if it
        // fails (`put_back`): the directory is left as the creation found
        // it, the first slot included. Ok would claim a durable store whose
        // slot's or directory's sync failed.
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
                        &cipher.within(opts.stated_room()),
                    )?);
                }
            }
            // The directory's own name behind a barrier, and each made for
            // it, before a slot can land in it: a store that opens stands
            // under a name a power cut keeps, whatever killed its creation.
            // A directory found standing is its caller's to have made
            // durable, where the one it is in is not this process's to read
            // or is of a filesystem that syncs no directory. One made here
            // in a directory this process may not read is synced through
            // itself (`vault::sync_made`).
            for p in fresh.iter().rev() {
                let over = parent_of(p);
                match vault::sync_dir(over) {
                    Err(e)
                        if !made_dir.get()
                            && matches!(
                                e.kind(),
                                std::io::ErrorKind::PermissionDenied
                                    | std::io::ErrorKind::InvalidInput
                            ) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        vault::sync_made(p, e).map_err(|e| {
                            let what = format!(
                                "the name {} is in a directory that cannot be read, \
                                 and was not synced: {e}",
                                p.display()
                            );
                            vault::reworded(&e, what)
                        })?
                    }
                    r => r.map_err(|e| {
                        let what = format!("{} could not be synced: {e}", over.display());
                        vault::reworded(&e, format!("the name {} in {what}", p.display()))
                    })?,
                }
            }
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
            vault::sync_dir(at)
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
        let mut lock = Some(lock.expect("the creation's lock, taken above"));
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
                vault::sync_dir(dir)?;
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
                let out = manifest_image(dir, 0, 0, 0, says, &[], &[])?;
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
            let block_pool: TablePool = (
                opts.block_pool(platform),
                Some(Default::default()),
                opts.room(vault::piece_standing_bytes(held.as_ref(), opts.one_file)),
            );
            let mean_key_bytes = 0;
            let store_bytes = 0;
            let data_bytes = 0;
            let l0_aligned = false;
            let segs_tombs = false;
            let segs_bare = false;
            let parts_scan = false;
            let (parts, piece_runs, fence_words) = State::placing(&segs, l0_aligned);
            let layout = segs
                .iter()
                .take_while(|s| s.level > 0)
                .map(|s| s.blob.id())
                .collect();
            let state = State {
                forms: Reader::forms_for(&segs),
                forms_moved: std::sync::atomic::AtomicBool::new(false),
                snap: AtomicPtr::new(std::ptr::null_mut()),
                reader_scans: AtomicU64::new(0),
                forms_at: AtomicUsize::new(FORMS_AT_NONE),
                forms_complete: std::sync::atomic::AtomicBool::new(false),
                scans: AtomicU64::new(0),
                forms_bytes: AtomicUsize::new(0),
                segs,
                mem: {
                    // Bound by its records as every later table is
                    // (`MemTable::recs_bound`): the first table of a store is
                    // no exception to the key section's limit.
                    // A store made empty: no merge has keys to hold.
                    let mem = opts.live_table(
                        &block_pool,
                        opts.seal_bytes,
                        &[],
                        &AtomicU64::new(0),
                        platform,
                    )?;
                    mem.recs_bound
                        .store(recs_bound(&opts), AtomicOrdering::Relaxed);
                    std::sync::Arc::new(mem)
                },
                frozen: Vec::new(),
                gen: 1,
                lives: 0,
                replaced: std::sync::Mutex::new(Vec::new()),
                mean_key_bytes,
                store_bytes,
                data_bytes,
                l0_aligned,
                parts,
                piece_runs,
                fence_words,
                segs_tombs,
                segs_bare,
                parts_scan,
                layout,
            };
            let frozen_bytes = Db::resolve_frozen_bytes(&opts, platform);
            let log_room = Db::resolve_log_room(&opts, platform);
            let shared = std::sync::Arc::new(Shared {
                state: crate::sync::AtomicPtr::new(Box::into_raw(Box::new(state))),
                pager: held.as_ref().map(|h| h.vault().pager().clone()),
                readers: Readers::new(opts.asym_pins),
                retired: RetireList::new(),
                raw_ahead: std::sync::atomic::AtomicBool::new(raw_ahead_on(data_bytes)),
                advice_random: std::sync::atomic::AtomicBool::new(starts_random),
                retired_forms: RetireList::new(),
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
                pending_checks: [0, 0],
                #[cfg(feature = "testing")]
                pieces_widened: 0,
                as_older: std::sync::atomic::AtomicBool::new(false),
                cond_hold: std::sync::atomic::AtomicU8::new(0),
                z: zfile::ZEvents::default(),
                retired_z: RetireList::new(),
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
                piece_pool: opts.piece_pool(&block_pool),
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
                merge_cap_cuts: AtomicU64::new(0),
                merge_cut_bytes: AtomicUsize::new(0),
                #[cfg(test)]
                twin_next_merge: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                last_merge_first: AtomicU64::new(0),
                merge_helpers: AtomicU64::new(0),
                reads_near: std::sync::atomic::AtomicBool::new(false),
                scans_far_at: AtomicU64::new(u64::MAX),
                mode_scans: AtomicU64::new(0),
                mode_points: AtomicU64::new(0),
                live_handles: AtomicUsize::new(0),
                table_handles: AtomicUsize::new(0),
                shared_cap: AtomicUsize::new(opts.shared_cap(opts.seal_bytes)),
                writer_slots: std::sync::Mutex::new(Vec::new()),
                write_counts: Grown::new(WriteCount::new),
                slots_claimed: AtomicUsize::new(0),
                writes_departed: AtomicU64::new(0),
                writer_pin: AtomicUsize::new(usize::MAX),
                share_idle: Default::default(),
                shares: opts.shares(),
                ended: std::sync::atomic::AtomicBool::new(false),
                index_facts: opts.key_check == KeyCheck::AtFirstRead,
                merge_asks: merge_asks_of(&opts),
                share_counts: Default::default(),
                share_populated: AtomicU64::new(0),
                shared_write_hold_us: AtomicU64::new(0),
                shared_writes_held: AtomicU64::new(0),
                shared_grace_hold: std::sync::atomic::AtomicU8::new(0),
                writer_forms_off: std::sync::atomic::AtomicBool::new(false),
                write_quiet: std::sync::atomic::AtomicBool::new(false),
                blk_reader: AtomicU64::new(0),
                blk_engine: AtomicU64::new(0),
                blk_upkeep: AtomicU64::new(0),
                forms_events: Default::default(),
                snap_extends: AtomicU64::new(0),
                snap_lean_builds: AtomicU64::new(0),
                snap_refreshes: AtomicU64::new(0),
                next_seg: AtomicU64::new(next_seg),
                seal_counts: SealCounts::default(),
                drain_steps: DrainSteps::new(),
                in_seal: AtomicUsize::new(0),
                in_merge: AtomicUsize::new(0),
                in_merge_bytes: AtomicU64::new(0),
                forms_short: std::sync::atomic::AtomicBool::new(false),
                seal_hold: std::sync::atomic::AtomicU8::new(0),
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
                seal_wedged: crate::sync::AtomicBool::new(false),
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
                keep_bytes: Db::resolve_keep_bytes(&opts, platform),
                frozen_bytes,
                log_room,
                seal_div: Db::seal_div_of(&opts),
                auto_cache_bytes: Db::resolve_auto_cache(&opts, platform),
                tables_bytes: Default::default(),
                tables_refusals: AtomicU64::new(0),
                cache_bindings: AtomicU64::new(0),
                cache_growths: AtomicU64::new(0),
                cache_copies_grants: AtomicU64::new(0),
                cache_copies_revokes: AtomicU64::new(0),
                copies_stand: std::sync::atomic::AtomicBool::new(false),
                cache_seen: AtomicUsize::new(0),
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
                tables_landed: AtomicU64::new(0),
                upkeep_hold_at: std::sync::atomic::AtomicU8::new(0),
                upkeep_holding: std::sync::atomic::AtomicBool::new(false),
                kept_hold: std::sync::atomic::AtomicU8::new(0),
                kept_holding: std::sync::atomic::AtomicU8::new(0),
                trim_wanted: std::sync::atomic::AtomicBool::new(false),
                trim_floor: AtomicUsize::new(0),
                trims: AtomicU64::new(0),
                room_trim_asks: AtomicU64::new(0),
                trim_returned: AtomicU64::new(0),
                trim_for_room: std::sync::atomic::AtomicBool::new(false),
                trim_looks: AtomicU64::new(0),
                trim_ns: AtomicU64::new(0),
                fit_swept: AtomicUsize::new(0),
                fit_skips: std::sync::atomic::AtomicU32::new(0),
                trim_thread: std::sync::OnceLock::new(),
                trimmer: std::sync::Mutex::new(TrimSlot::default()),
                trim_hold: std::sync::atomic::AtomicBool::new(false),
                trim_begun: AtomicU64::new(0),
            });
            shared.list()?;
            // The cache's evictor waits out this table's readers from here on
            // (`PagerGrace`), before any thread of the store exists to read
            // under a pin: set after them, a thread started in between read
            // under a pin nobody waited for.
            #[cfg(feature = "cipher")]
            if let Some(p) = &shared.pager {
                p.set_grace(Some(std::sync::Arc::new(PagerGrace(
                    std::sync::Arc::downgrade(&shared),
                ))));
            }
            let writer_pin = shared
                .readers
                .claim_engine()
                .ok_or_else(|| err("reader table: the engine's slots are taken"))?;
            shared.writer_pin.store(writer_pin, AtomicOrdering::Release);
            let pin_slot = Some(writer_pin);
            let merge_asks = shared.merge_asks;
            let undo_on = opts.put_in_place && !opts.held_frames;
            let line = SlotLine::of(&shared.readers, None, pin_slot);
            let r = Reader {
                shared,
                counted: false,
                merge_asks,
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
                layer_reads: std::cell::Cell::new(0),
                placed_reads: std::cell::Cell::new(0),
                live_ended: std::cell::Cell::new(0),
                ord_declined: std::cell::Cell::new(0),
                zmemo: opts.handle_memo(),
                zwin: std::cell::Cell::new(ZWindow::closed()),
                attn_open: std::cell::Cell::new(0),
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
                moved: std::cell::Cell::new(None),
                moved_under: std::cell::RefCell::new(Vec::new()),
                cursors: std::cell::Cell::new(0),
                held: AtomicPtr::new(std::ptr::null_mut()),
                wm: std::cell::Cell::new(SEE_ALL),
                opts,
                fs: FormsCell::new(),
                signalled: std::cell::Cell::new((0, usize::MAX)),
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
            let mut db = Db {
                dir_held: vault::hold_dir(dir)?,
                r,
                wkey,
                maint,
                dir: dir.to_path_buf(),
                wal,
                wal_id: 0,
                closed_wals: Vec::new(),
                torn: None,
                loose_wals: Vec::new(),
                doubted: None,
                slot_unasked: None,
                loose_wal_files: Vec::new(),
                loose_runs: Vec::new(),
                drain_run: None,
                mem_bytes: 0,
                found: None,
                open_replayed: [0; 2],
                puts_in_place: 0,
                in_place_at: (u64::MAX, u64::MAX),
                undo: Undo {
                    on: undo_on,
                    ..Undo::default()
                },
                run_seed: None,
                direct: None,
                mem_handed: None,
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
                share_quiet: false,
                share_flip: std::cell::Cell::new(false),
                pending_err: None,
                pending_refusal: false,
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
                pace_runs: PaceRuns::default(),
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
        match dir_verdict(&names) {
            DirVerdict::Store => Ok(None),
            DirVerdict::Unfinished => {
                let lock = StoreLock::take(dir)?;
                let names = vault::names(dir)?;
                match dir_verdict(&names) {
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
    /// one a seal renamed into place and never synced, and is swept. The WAL
    /// replays whatever outlived the last seal, torn tail tolerated. A
    /// directory with no segments and only a WAL is a store killed before
    /// its first seal, and it opens -- the brief's P-E. An open is also how
    /// a store that kept a failed sync of its log or of an ordered run's
    /// file answers commits again (`SyncPolicy`): it reads what the log's
    /// files hold, and the run's to its last commit marker. So is a store whose
    /// seal failed to make its segments durable: no manifest named them,
    /// and the open replays the log that holds their writes and recovers a
    /// run's from its temp name.
    ///
    /// What the open replays from the log is visible from the open on, and
    /// is taken as durable only where a page of the log says that a sync
    /// covered it. After a process kill it is read out of the page cache,
    /// where a power cut can still take it, so the first `sync` or `flush`
    /// after an open that replayed frames makes them durable as it would
    /// frames committed since. The page cache may even hold what the device
    /// has refused, and a sync would answer `Ok` over it: so what no page of
    /// the log says a sync covered the open reads from memory of its own
    /// (`Options::open_in_doubt`), and that first `sync`, or the first commit
    /// that syncs, holds the device to it and makes the file anew where the
    /// two differ; a `flush` writes it to a segment. Under `SyncPolicy::Always`
    /// the open itself holds the device to it, before it returns. Under a
    /// cipher, beside a run, off Linux, of a log longer than a quarter of the
    /// memory the store may use or than what is left of it, and where the open
    /// has something to write
    /// before it returns, it has the device take the log's files and reads them
    /// back from there first.
    /// A log file that begins with a sector of zeroes, the first page of a
    /// file no sync ever covered and a power cut lost, is a log with nothing
    /// in it; a header that is neither a log's nor zeroes over its first
    /// sector is refused.
    ///
    /// The manifest slots are read out of the page cache too, and both
    /// are fdatasynced as the open found them before any file the slot it
    /// takes does not name is removed -- under a cipher, an envelope
    /// neither slot names included -- or either slot is written over: the
    /// slot it takes, and the other, which a process kill part way through
    /// a publish into it may have left torn in the cache over a record the
    /// device holds whole. An fdatasync of each small file, through the
    /// descriptor it was read through, and, where the open had not asked the
    /// device for it, a look at what the device holds, the slot written again
    /// where that is something else; a slot file that is not there is not
    /// made.
    ///
    /// No caller waits for either where the segment work has a thread
    /// (`Options::publish_in_background`), in a store of files in the
    /// clear: the thread syncs both slots before anything else it does, and
    /// then removes what nothing names. Where the slot the open takes covers
    /// commits that no page of the log says are on the device, the first
    /// `sync`, `flush` or commit that syncs waits for that, and an open under
    /// `SyncPolicy::Always`, or one that has the device take the log, syncs
    /// that slot itself. A sync of the thread's that fails is the answer of the
    /// store's next commit, `sync`, `flush` and
    /// `settle` and of every one after, as a publish's is, with every file left
    /// as the open found it. The open syncs them itself, and answers that failure,
    /// where it takes a run or writes a slot, and removes what it found
    /// itself where the file system is short of room.
    ///
    /// Where the log's last file ends in a batch that never committed, or in
    /// room a writer kept ahead of its commits, or no page of the log says
    /// that a sync covered all it holds, what this life commits goes to a new
    /// file behind it. The same thread cuts the old one to its last commit;
    /// one the first sync has yet to hold the device to keeps its tail until
    /// it goes. Where the
    /// new file cannot be made, for want of a block, the open has the device
    /// take the log and cuts the old one itself, and this life goes on in it.
    ///
    /// The open removes and writes nothing until the slot it takes is held
    /// to the directory, and refuses, with every file left as it found it,
    /// where that slot cannot be the store: a segment it names is not in
    /// the directory; no slot can be read beside `par-` or `pcs-` files,
    /// or under a cipher beside segments' envelopes, which only a store
    /// with a manifest writes; or, in the clear, a segment the slot does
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
    /// has gone. A store with no slot and only `seg-` files is one from
    /// before manifests and opens from their names. Under
    /// `Options::manifest_pending` a pending segment the open reads back
    /// whole is fsynced, with its ordered index under `Options::ord_durable`
    /// and the directory, before the open writes the slot naming it durable.
    /// A store with one slot file, which the shape before the slots left,
    /// gets the other, the directory fsynced before it is made and after,
    /// before the open removes anything.
    ///
    /// Options are refused as `Db::create` refuses them, before the
    /// directory is read.
    pub fn open(dir: &Path, mut opts: Options) -> crate::Result<Db> {
        loop {
            // SAFETY: the one key of the store an open makes, moved into the
            // `Db` it returns; an open that returns none has let go of what it
            // was making, and of the key with it.
            let key = unsafe { WriterKey::new() };
            let mut again = None;
            let answer = Db::open_as(dir, opts, key, &mut again);
            match again {
                // In doubt of the device, whatever an open answers but a store
                // is not its last word: a slot or a log file that does not read
                // as it should may be the page cache's fault alone.
                Some(asking) if answer.is_err() => opts = asking,
                _ => return answer,
            }
        }
    }

    /// The bytes of the log where an open of the store in `dir` may take the
    /// log's files and the slots as the page cache has them and ask the device
    /// nothing of them (`Options::open_in_doubt`), by the names the directory
    /// lists, the files' lengths and what the page cache holds of the last
    /// one's end: what the slots then read as may say no yet (`Db::open_as`),
    /// and the memory there is.
    ///
    /// Not of a store a run of ordered ingest was left in, whose piece the open
    /// finishes and names in a slot before it returns; nor of one that has a
    /// guard, a `cov-` range or the mark of a directory failure to act on, which
    /// the open does before it has walked the log, or that lacks a slot file;
    /// nor where the segment work is the
    /// writer's own, and what the open owes the slots is owed before it returns;
    /// nor where the live table may be made again from the log's files
    /// (`Options::put_in_place`). And not where it would gain nothing: of a
    /// log that holds nothing but its files' headers, or no page of whose end is
    /// in the page cache, so that whoever reads it reads the device, or
    /// of one on a filesystem that is memory; or cost too much, of as many files
    /// as an open is to leave (`OPEN_LOGS`) or of more bytes than it notes
    /// (`FOUND_LOG_MAX`). Nor where the threads that walk the log would call
    /// into a kernel an emulator stands in for (`supdb_emulated`).
    fn may_doubt(dir: &Path, opts: &Options, names: &[String]) -> Option<u64> {
        /// Of the last log file, what is looked at in the page cache.
        const END: u64 = 256 << 10;
        if !cfg!(target_os = "linux")
            || cfg!(supdb_emulated)
            || !opts.open_in_doubt
            || !opts.publish_in_background
            || opts.put_in_place
        {
            return None;
        }
        let len = |n: &str| vault::len(dir.join(n)).unwrap_or(u64::MAX);
        let mut listed = names.to_vec();
        listed.sort_unstable();
        let logs = Db::log_ids(&listed);
        let log_len = logs
            .iter()
            .map(|&id| vault::len(Db::wal_path(dir, id)).unwrap_or(FOUND_LOG_MAX))
            .fold(0, u64::saturating_add);
        let headers = (logs.len() * (WAL_MAGIC.len() + WAL_PAGE_HEAD)) as u64;
        let may = !listed.iter().any(|n| {
            n.ends_with(vault::GUARD_SUFFIX)
                || vault::marks_lost(n)
                || Db::cov_range(n).is_some()
                || n.starts_with("direct-") && n.ends_with(".tmp") && len(n) > 0
        }) && MANIFEST_SLOTS
            .iter()
            .all(|n| listed.binary_search_by(|l| l.as_str().cmp(n)).is_ok())
            && logs.len() < OPEN_LOGS
            && (headers + 1..FOUND_LOG_MAX).contains(&log_len)
            && logs.last().is_some_and(|&id| {
                vault::open(Db::wal_path(dir, id)).is_ok_and(|f| f.end_cached(END))
            });
        may.then_some(log_len)
    }

    /// The answer of an open in doubt (`Options::open_in_doubt`) that came to
    /// something it can only go on from with what the device holds: `open`
    /// begins again and asks it.
    #[cold]
    fn asks_the_device(what: &str) -> crate::Error {
        crate::Error::from(err(&format!("the open asks the device: {what}")))
    }

    /// `open`, once, `wkey` the writer's key of the store it makes. Where it
    /// takes the log and the slots as the page cache has them
    /// (`Db::may_doubt`), it leaves in `again` what to begin again with, to ask
    /// the device for them.
    fn open_as(
        dir: &Path,
        mut opts: Options,
        mut wkey: WriterKey,
        again: &mut Option<Options>,
    ) -> crate::Result<Db> {
        check_options(&mut opts)?;
        let dir = &std::path::absolute(dir)?;
        // No directory: no store, said as an open says it of an empty one,
        // the system's answer under it, before anything asks the directory
        // anything else.
        if let Err(e) = vault::dir_exists(dir) {
            if e.kind() == std::io::ErrorKind::NotFound {
                let what = format!("no store at {}: there is no directory there", dir.display());
                return Err(crate::error::marked(
                    crate::ErrorKind::NoStore,
                    vault::context(e, &what),
                )
                .into());
            }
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
        // The store under a cipher and, beside it, what is left to do of
        // its opening once the lock is taken. And whether it is under no key
        // at all.
        type Owed = Box<dyn FnOnce() -> Result<()>>;
        let mut keyless = false;
        let (held, owed): (_, Option<Owed>) = match std::mem::take(&mut opts.encryption) {
            Encryption::None => {
                dirkey::refuse_locked(dir)?;
                lock_taken = Db::open_verdict(dir)?;
                vault::refuse_marked(dir)?;
                keyless = true;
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
                let given = cipher.within(opts.stated_room());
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
        let lock = match lock_taken {
            Some(l) => l,
            None => StoreLock::take(dir)?,
        };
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
        // for those reads (`pager::Hold`).
        let opening = held.as_ref().map(|h| h.vault().pager().hold());
        // The manifest is the truth, and every store made by `create` has
        // one from birth; a store without one is refused
        // (`Db::no_slot_refusal`).
        // The newest valid slot whose pending segments -- named at their
        // seal's readable landing, before their fsync returned
        // (`Options::manifest_pending`) -- read back whole; a slot whose do
        // not is the crash window's, and the slot before it is the store,
        // with the WAL holding the writes since it retires only at the
        // durable landing. A store from before the flags, any slot of
        // version 2 or 1, gets both slots rewritten in this version below,
        // since a reader of those versions skips a slot it cannot parse for
        // one it can, and would take the older state for the store.
        let mut names = vault::names(dir)?;
        vault::marks_of_copies(dir, &mut names)?;
        // The platform's one reading for the whole open (`Platform`), taken here
        // where the log is held to it: what is read of it in doubt is kept in
        // memory for as long as it is, which is let be of a quarter of what
        // there is, as the bytes of a log are (`Shared::log_room`), and of no
        // more than is left of it: of its own no memory comes back to a system
        // that runs short, and a store must open under one all the same.
        let mut reading = None;
        let doubt = keyless
            && Db::may_doubt(dir, &opts, &names).is_some_and(|log| {
                let reading = reading.insert(Platform::read(&opts));
                let left = reading.map_or(0, |b| b.budget);
                log <= Db::resolve_log_room(&opts, Platform::Read(reading)).min(left)
            });
        if doubt {
            *again = Some(Options {
                open_in_doubt: false,
                ..opts.clone()
            });
        }
        let mut heard = Db::from_device(dir, names, doubt)?;
        let (mut slots, slot_files) = manifest_read_all(dir)?;
        // Slots the open goes by unasked: both whole, or one beside a file
        // nothing was written to yet, which say of every segment that it is on
        // the device, in the layout this release writes.
        if doubt {
            let unwritten = slot_files.iter().flatten().filter(|(_, b)| b.is_empty());
            if slots.len() + unwritten.count() != 2
                || slots
                    .iter()
                    .any(|m| m.format != STORE_FORMAT || !m.pending.is_empty())
            {
                return Err(Db::asks_the_device(
                    "a manifest slot is not whole and plain",
                ));
            }
        }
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
        // Only the newest slot's pending names are in doubt: the slot
        // before it was written by a publish that waited for that seal's
        // durable landing.
        // A pending name read back whole has had its key section verified
        // by that read, which the open's own check does not do again
        // (`pending_read`).
        let (skipped, pending_read) = match slots.first() {
            Some(m) if !m.pending.is_empty() => match Db::pending_whole(dir, &opts, &m.pending)? {
                true => (false, m.pending.clone()),
                false => (true, Vec::new()),
            },
            _ => (false, Vec::new()),
        };
        let passed_over = if skipped {
            Some(slots.remove(0).seq)
        } else {
            None
        };
        // A store with no slot to read is no store a creation made, each of
        // which has one from birth: refused before anything is synced,
        // removed or written (`Db::no_slot_refusal`).
        if slots.is_empty() {
            return Err(Db::no_slot_refusal(dir, named, held.is_some())?.into());
        }
        let manifest: Manifest = slots.remove(0);
        // The slot taken is the newest that checks: the other only where
        // the newest was passed over for its pending segments, or did not
        // check -- the write a power cut tore, which is the newer, since a
        // publish writes the slot an open did not take, once both are
        // synced (`SlotsRead`). So the sequence the walk of the log takes as
        // covered, and the place it begins at, fall behind what an earlier
        // open took only by damage to a synced slot, or where the log says
        // that everything below that sequence was on the device.
        // A fall back past the other slot is counted (`Db::slot_fell_back`).
        debug_assert!(
            passed_over.is_none_or(|s| s >= manifest.seq)
                && slots.first().is_none_or(|o| o.seq <= manifest.seq),
            "the slot taken is the newest that checks and is not passed over"
        );
        #[cfg(feature = "testing")]
        let slot_fell_back = passed_over.is_some()
            || (slots.is_empty()
                && slot_files[1 - manifest.slot]
                    .as_ref()
                    .is_some_and(|(f, _)| f.len().is_ok_and(|n| n > 0)));
        // Both slots owed an fdatasync before anything unlinks a file the slot
        // read does not name or writes over the other (`SlotsRead`). Paid here
        // where the segment work is the writer's own, and by a store whose
        // slot says more than which segments are live: under a cipher which
        // envelopes are anyone's, and in one file which room is free.
        // From here the slot read is the one a publish keeps off
        // (`Maint::slot`); with no manifest read, none is durable and the
        // first publish writes the first slot.
        let mut slot = SlotChoice::NONE;
        slot.landed(manifest.slot);
        // Per slot file, the sequence an fdatasync here covered
        // (`Shared::slot_synced`).
        let mut synced = [0u64; 2];
        // A test's: every file this open fsyncs, once its fsync has
        // returned (`Shared::open_synced`).
        let mut open_synced: Vec<String> = Vec::new();
        // A test's: the first slot this open writes torn
        // (`Options::tear_open_slot_write`), whichever write is first.
        let mut tear = opts.tear_open_slot_write();
        let take = std::mem::take::<bool>;
        let mut slots_owed = SlotsRead {
            files: slot_files,
            doubted: doubt,
            taken: manifest.slot,
            seq: manifest.seq,
            fail: [opts.fail_open_slot_sync(), opts.fail_open_other_slot_sync()],
        };
        if !opts.publish_in_background || held.is_some() || store_format_in_one(manifest.format) {
            slots_owed.sync(dir, &mut synced)?;
        }
        // A store kept in one file says so in the slot taken
        // (`STORE_FORMAT_ONE`), whatever the options say: its data file
        // opened and its table made what the slot lists, before the
        // directory is listed, which the table's names are part of.
        // Nothing is written by it: the room no row holds is free in
        // memory alone until the open has taken the store.
        let one = match &manifest {
            m if store_format_in_one(m.format) => {
                let refused = |what: String| {
                    err(&format!(
                        "refused: the manifest slot {} is of a store kept in one file, {what}; \
                         nothing was removed",
                        MANIFEST_SLOTS[m.slot]
                    ))
                };
                if opts.manifest_pending {
                    return Err(crate::Error::from(refused(
                        "which opens under no manifest_pending".into(),
                    )));
                }
                match &held {
                    None => {
                        let one =
                            onefile::One::open(dir).map_err(|e| refused(format!("and {e}")))?;
                        one.adopt(m.seq, &m.extents)
                            .map_err(|e| refused(format!("and {e}")))?;
                        Some(vault::hold_one(one))
                    }
                    // Under a cipher the table is the vault's, and the
                    // files it lists places for are envelopes: the ordered
                    // indexes among them are made known to the store now
                    // that the table holds them, the slots having been
                    // read before it did.
                    Some(h) => {
                        let v = h.vault();
                        let one = onefile::One::open(v.real_dir())
                            .map_err(|e| refused(format!("and {e}")))?;
                        one.adopt(m.seq, &m.extents)
                            .map_err(|e| refused(format!("and {e}")))?;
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
        if listed.iter().any(|n| n.ends_with(vault::GUARD_SUFFIX)) {
            let guards: Vec<String> = listed
                .iter()
                .filter(|n| n.ends_with(vault::GUARD_SUFFIX))
                .cloned()
                .collect();
            let mut restored = false;
            for g in &guards {
                let name = &g[..g.len() - vault::GUARD_SUFFIX.len()];
                let file = dir.join(name);
                if listed.binary_search_by(|n| n.as_str().cmp(name)).is_err() {
                    vault::rename(dir.join(g), &file)?;
                    listed.push(name.to_string());
                    restored = true;
                } else {
                    vault::adopt_guard(&file);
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
        let on_disk: Vec<String> = listed
            .iter()
            .filter(|name| {
                (name.starts_with("seg-") || name.starts_with("par-") || name.starts_with("pcs-"))
                    && name.ends_with(".sup")
            })
            .cloned()
            .collect();
        // A slot to write below: pending names verified whole, or a slot
        // skipped, whose file would otherwise read as the newest at the
        // next open and be verified again against segments swept here.
        let had_pending = skipped || !manifest.pending.is_empty();
        // The publish sequence the store is at, moved by every manifest
        // written here and handed to the segment work.
        let mut mseq = manifest.seq;
        // The pending names the slot taken carries, made durable below
        // before a slot names them so (`Options::manifest_pending`).
        let pending: Vec<String> = manifest.pending.clone();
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
        )?;
        Db::number_refusal(&live, &listed)?;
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
        if held.is_none() {
            Db::unnamed_refusals(dir, taken, sealed, &live, &on_disk, &listed)?;
        }
        // And every run of ordered ingest the open will take, walked here
        // once for all that follows: one whose markers name a commit the
        // walk does not reach is refused with the others.
        let ranges = Db::ranges_held(dir, &listed, sealed, &live)?;
        let mut run_walks = Db::run_refusals(dir, &listed, sealed, &live, &ranges)?;
        // What a crash or a failure left that nothing names, and so nothing
        // reads. Orphans: the segments of a merge or a seal whose manifest
        // never landed. The temp names of one that never finished: each is
        // renamed into place when its file is whole. And a data file beside a
        // store of files: a creation's that never wrote its manifest, or what
        // a store made over this one left; one that holds anything beside no
        // slot was refused above.
        let named = Among::of(&live);
        let strays: Vec<PathBuf> = on_disk
            .iter()
            .filter(|n| !named.has(n))
            .chain(listed.iter().filter(|n| {
                (n.starts_with("compact-") || n.starts_with("seal-")) && n.ends_with(".tmp")
            }))
            .map(|n| dir.join(n))
            .chain(
                (one.is_none()
                    && listed
                        .binary_search_by(|n| n.as_str().cmp(onefile::NAME))
                        .is_ok())
                .then(|| dir.join(onefile::NAME)),
            )
            .collect();
        // What the replay below would refuse, decided here, before the
        // open removes or writes anything: the log walked dry wherever
        // something is to go or to be written before the replay -- a run to
        // take, a slot to write -- so a refusal leaves the directory as
        // found. Nothing in the walk reads what the sweeps take: the log's
        // files, the runs' and the ranges' are none of theirs.
        let runs_stand = Db::runs_stand(dir, &listed);
        let acts = had_pending
            || upgrade
            || MANIFEST_SLOTS
                .iter()
                .any(|n| listed.binary_search_by(|l| l.as_str().cmp(n)).is_err())
            || (held.is_none() && listed.iter().any(|n| vault::marks_lost(n)))
            || (runs_stand && !strays.is_empty())
            || held.as_ref().is_some_and(|h| h.vault().sweep_due());
        if doubt && (acts || runs_stand) {
            return Err(Db::asks_the_device("something is to be written first"));
        }
        // The slots durable before the first of either.
        if acts || runs_stand {
            slots_owed.sync(dir, &mut synced)?;
        }
        // An open's sync of what it replays is the policy's: under
        // `SyncPolicy::Always` a handle reads as committed only what is
        // durable, so the open returns with what it replayed durable;
        // under the others a commit is promised by the next sync, flush or
        // close, and so is what an open replayed after a process's death,
        // which stays unsynced until then (`loose_wals`).
        let sync_replays = matches!(opts.sync, SyncPolicy::Always);
        // The log files the walk below finds frames to apply in.
        let mut replays: Vec<u64> = Vec::new();
        let dry_walked = Db::log_named_past_runs(
            dir,
            &listed,
            sealed,
            &live,
            &ranges,
            &run_walks,
            held.is_some(),
            acts,
            runs_stand,
            place,
            expect_seq,
            (sync_replays && !doubt).then_some(&mut replays),
        )?;
        // What the walk found the replay will apply is made durable here,
        // before the open removes or writes anything: a sync that fails
        // leaves the directory as found. In doubt of the device the replay
        // itself finds what of it needs a sync, and nothing is removed or
        // written ahead of that one.
        let mut log_synced: Vec<u64> = Vec::new();
        // Each sync of a log file this open makes, with the length it
        // covered, for a test's trace (`Db::trace_wal_syncs`): made before
        // any trace can be on.
        let mut wal_opened: Vec<(u64, u64)> = Vec::new();
        Wal::sync_replayed(
            dir,
            &replays,
            None,
            &mut log_synced,
            &mut open_synced,
            &mut wal_opened,
        )?;
        // The last life kept a directory failure it could not guard
        // (`vault::DIR_LOST_MARK`), or was killed before the directory's sync
        // behind a file made anew (`vault::marks_of_copies`): its names, seen here in the kernel's cache,
        // may be ones the failed fsync dropped, which an fsync through this
        // open's descriptor says nothing of. Each log file and run temp name
        // has its own entry made anew, which the sync after it covers, before
        // the mark goes: where it stands in the place of another file's, as a
        // file made anew does (`vault::held_to`), the device may still have
        // that one, which a guard beside it would not tell an open. And it gets
        // a guard, where links are not refused. One that has a guard keeps both
        // as they are, since either may be the only one the device has. The
        // slots last, whose own mark goes with the directory's sync behind each.
        if held.is_none() && listed.iter().any(|n| vault::marks_lost(n)) {
            for n in &listed {
                if Db::log_id(n).is_some() || Db::run_id(n).is_some() {
                    let file = dir.join(n);
                    vault::renew_entry(&file)?;
                    let _ = vault::guard(&file)?;
                }
            }
            vault::sync_dir(dir)?;
            for n in MANIFEST_SLOTS {
                vault::renew_slot(&dir.join(n))?;
            }
            for n in listed.extract_if(.., |n| vault::marks_lost(n)) {
                match vault::remove_file(dir.join(n)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
        }
        // The store is what the slot taken names: from here the open
        // removes what nothing names and writes what it owes.
        // A slot file made where a life under the shape before the slots
        // left one, the directory fsynced before it is made and after,
        // before anything is removed: the first fsync is what makes that
        // life's renames durable before the file is there to say they are.
        manifest_make_slots(dir, opts.fail_open_dir_sync(), true)?;
        // Under a cipher the segments the directory holds are known by the
        // slots that name them, and an envelope neither slot names is
        // nobody's and goes here, with a temp name of the marker's that a
        // creation's crash or a rewrap left.
        if let Some(h) = &held {
            h.vault().sweep()?;
        }
        // What nothing names, removed before a run is taken, whose piece is
        // linked under a name an orphan may hold, and before a slot is
        // written. Where the open does neither, which is every open of a
        // store killed beside a seal or a merge and no run, it waits for the
        // replay to decide the store is what it reads, with everything else
        // such an open removes (`behind`).
        let mut behind: Vec<PathBuf> = Vec::new();
        if acts || runs_stand {
            for p in &strays {
                let _ = vault::remove_file(p);
            }
        } else {
            behind = strays;
        }
        if had_pending || upgrade {
            // Every name durable now, in a slot of this version; and the
            // other slot too where it was of a version before, so neither
            // reads as the store to a reader of that version -- written
            // once the first is durable, and the first stays the newest.
            // A pending name the open read back whole was read out of the
            // page cache, where a kill leaves a seal's segments its fsync
            // never covered: each made durable here, with its ordered index
            // where the store keeps those durable and the directory's
            // entries for them, before the slot covers the log frames that
            // were their writes' only durable copy. Under a cipher a
            // pending segment's envelope was written and synced before the
            // slot naming it was (`manifest_image`).
            if !pending.is_empty() && held.is_none() {
                Db::sync_pending(dir, &opts, &pending, &mut open_synced)?;
                vault::sync_dir(dir)?;
                open_synced.push(".".into());
            }
            mseq += 1;
            let to =
                slot.write_shape(dir, mseq, sealed, (needs_log, says), &live, take(&mut tear))?;
            open_synced.push(MANIFEST_SLOTS[to].into());
            synced[to] = mseq;
            if upgrade {
                let older = slot.next();
                manifest_write_slot(
                    dir,
                    older,
                    mseq - 1,
                    sealed,
                    needs_log,
                    says,
                    &live,
                    &[],
                    take(&mut tear),
                )?;
            }
        }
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
        let mut direct_tmps: Vec<(u64, PathBuf)> = Vec::new();
        let mut covs: Vec<(u64, u64)> = Vec::new();
        // Each run this open takes, by its start and its first key
        // (`Db::fill_runs`), for the replay's drop of deletes from before
        // deletes raised the greatest key; and how many it dropped.
        let mut run_firsts: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut stale_deletes = 0u64;
        for name in &listed {
            let name = name.clone();
            if let Some(id) = Db::run_id(&name) {
                direct_tmps.push((id, dir.join(&name)));
            } else if Db::cov_range(&name).is_some_and(|(_, b)| b <= sealed) {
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
        direct_tmps.sort_unstable();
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
        let mut empty_tmps: Vec<PathBuf> = Vec::new();
        let mut noteless: Vec<PathBuf> = Vec::new();
        // The log's bytes this open walks (`Stats::open_replayed_log_bytes`):
        // the WAL's valid frames, and each run's to its last good marker,
        // behind which a finish the crash cut short may have written.
        let mut replay_log_bytes: u64 = run_walks.values().map(|run| run.end).sum();
        for (id, tmp) in direct_tmps {
            if vault::len(&tmp).is_ok_and(|n| n == 0) {
                empty_tmps.push(tmp);
                continue;
            }
            let named = live.iter().any(|n| Db::name_id(n) == Some(id));
            // A run whose note does not read is placed by the piece name its
            // close linked to it where one stands and its walk, held to its
            // markers' CRCs, read its section whole -- never a seeded run's,
            // whose seed was in the note (`SegmentWriter::walk_run`) -- and
            // otherwise held nothing a returned sync covered
            // (`run_refusals`): it stands past where the history ends, and
            // goes with the runs that stand past it, once every run is
            // asked.
            let mut note = SegmentWriter::run_start_of(&tmp)?;
            if note.is_none() && !named {
                note = Db::run_start_by_name(&listed, id, run_walks.get(&id)).map(|s| (s, false));
                if note.is_none() {
                    noteless.push(tmp);
                    continue;
                }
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
                Some((start, _))
                    if start < sealed || covs.iter().any(|&(a, b)| a <= start && start < b) =>
                {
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
                None,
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
                    let path = Db::wal_path(dir, id);
                    let (next, _, e) = Wal::replay(
                        LogMap::open(&path)?.as_ref(),
                        &path,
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
            // the log to such a run's start. Unless such a run says it
            // began with everything before it behind a sync
            // (`RUN_NOTE_CHAINED`): then what is missing before it was
            // promised, a record lost and not a tail a crash may take, and
            // the open refuses as it refuses a gap at a chained file of
            // the log. A run inside the log's frames that holds no commit
            // claims no number: an open before this one removed it and a
            // cut lost the removal, and it goes with the rest. Every run
            // left is asked before any is removed, so a refusal takes
            // nothing with it.
            for (&start, (id, tmp, chained)) in &runs {
                if start < at {
                    if !Db::run_walked(&mut run_walks, *id, tmp)?.is_empty() {
                        return Err(crate::Error::from(err(
                            "a run of ordered ingest starts inside the sequence the log's frames hold",
                        )));
                    }
                    continue;
                }
                if *chained {
                    return Err(crate::Error::from(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "a record is lost: the history ends at sequence {at}, and a run of \
                             ordered ingest that began at {start} says everything before it was synced"
                        ),
                    )));
                }
            }
            let cut = !runs.is_empty() || !noteless.is_empty();
            for (_, (_, tmp, _)) in std::mem::take(&mut runs) {
                vault::remove_file(&tmp)?;
            }
            for tmp in std::mem::take(&mut noteless) {
                vault::remove_file(&tmp)?;
            }
            if cut {
                vault::sync_dir(dir)?;
            }
        }
        if !noteless.is_empty() {
            for tmp in std::mem::take(&mut noteless) {
                vault::remove_file(&tmp)?;
            }
            vault::sync_dir(dir)?;
        }
        (slot, synced) = (slots.slot, slots.synced);
        let mut wal_ids = Db::log_ids(&listed);
        // The log files after the one the log ended at: removed once the
        // open has decided the store is what it reads.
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
                behind.push(dir.join(name));
            }
        }
        let reading = reading.unwrap_or_else(|| Platform::read(&opts));
        let platform = Platform::Read(&reading);
        let block_pool: TablePool = (
            opts.block_pool(platform),
            Some(Default::default()),
            opts.room(vault::piece_standing_bytes(held.as_ref(), opts.one_file)),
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
                &[],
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
        // The keys' and values' bytes, as the live table counts what it is
        // written (`Db::mem_bytes`): the table's the replay is in, and the
        // filled ones'.
        let (mut mem_bytes, mut filled_bytes) = (0usize, 0usize);
        let mut from = sealed;
        let mut valid_len = 0u64;
        // The file the writer appends to: the last, unless the log ended
        // at a loose boundary before it (`Wal::replay`), where it is the
        // file that boundary begins, cut to its header below, with every
        // file after it removed: their records continue a tail a power
        // loss took, and would read as a gap at every open after this one.
        let mut live_wal = wal_ids.len().saturating_sub(1);
        // Which files replay applied frames of: frames an open read back
        // out of the page cache, after a process kill, as readily as off
        // the device, so none of them is known durable.
        let mut applied: Vec<bool> = Vec::with_capacity(wal_ids.len());
        // The sequence each file's records end below, as the walk leaves
        // it: what a slot must cover before it says the file is not needed
        // (`Maint::retiring_wals`).
        let mut file_ends: Vec<u64> = Vec::with_capacity(wal_ids.len());
        // The commits replay applied of each file, for the count
        // `SyncPolicy::EveryN` keeps (`Db::unsynced`): a commit's frame
        // takes the number behind its last record's, so a record whose
        // number is not the one after the record before it begins a
        // batch.
        let mut replayed_commits: Vec<u32> = Vec::with_capacity(wal_ids.len());
        let mut covered_commits = 0u32;
        let mut last_seq: Option<u64> = None;
        // The numbers the pieces of runs taken at an open hold, here or
        // above: no frame has them, and none is missing.
        let mut run_held = |mut next: u64, upto: u64| -> Result<u64> {
            while let Some(&(_, b)) = covs.iter().find(|&&(a, b)| a == next && b <= upto) {
                next = b;
            }
            Ok(next)
        };
        let mut log_ended = false;
        // The files no walk has read a header of, whose first sector may be
        // lost (`wal_set_aside`).
        let mut unread: Vec<u64> = Vec::new();
        // What the page headers of every log file listed say was on the
        // device, the files past where the log may end included: read as
        // each file is replayed, through the replay's own view of it
        // (`Wal::replay`), and held to where the history ends below,
        // before anything is removed.
        let mut named = 0u64;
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
        // A log whose records come to enough is read where it lies from here
        // on: the walk notes each record and lays none, and the notes are the
        // table a freeze would have left (`FoundLog`), sealed when the live
        // table that would hold the records would be (`Db::found`). The
        // files' lengths are asked first, being past what their records come
        // to.
        let log_len: u64 = wal_ids
            .iter()
            .map(|&id| vault::len(Db::wal_path(dir, id)).unwrap_or(0))
            .sum();
        let mut found = (held.is_none()
            && (doubt || (opts.found_log_bytes as u64..FOUND_LOG_MAX).contains(&log_len)))
        .then(|| {
            let shape = opts.block_shape(&block_pool);
            let notes = FoundLog::new(shape.seed);
            (shape, notes)
        });
        // A record laid into the replay's table, as the writer that logged it
        // had it. A block the table cannot be given is the error.
        let lay = |mem: &MemTable, wkey: &mut WriterKey, del: bool, k: &[u8], v: &[u8]| {
            let chunks = if del {
                MemTable::DELETE_BYTES
            } else {
                MemTable::append_bytes(v)
            };
            mem.room(wkey.writing(), k.len(), chunks, &readers)?;
            if del {
                mem.delete(wkey.writing(), mem.hash(k), k, &readers);
            } else {
                mem.append(wkey.writing(), mem.hash(k), k, v, &readers);
            }
            std::io::Result::Ok(())
        };
        // In doubt of the device, what the log holds from the greatest sequence
        // on that one of its pages names is read from pages of the process's own
        // (`Doubted`): only a sync of the log can have laid a word past what the
        // slot covers, and that sync covered every file up to there. Where no
        // page names more than the slot covers nothing is known of any of them,
        // and all of each is, since a walk comes to what lies past the slot
        // through what lies before it. Asked of every file ahead of the walk of
        // the first: they are mapped here, for the walk to go on from.
        let mut left: Vec<Option<LogMap>> = Vec::new();
        let mut most = 0;
        if doubt {
            for &id in &wal_ids {
                let log = LogMap::left(&Db::wal_path(dir, id), true)?;
                if let Some(log) = &log {
                    most = most.max(log.named_at_ends(id)?);
                }
                left.push(log);
            }
        }
        let doubt_from = doubt.then_some(if most > sealed { most } else { 0 });
        for (i, &id) in wal_ids.iter().enumerate() {
            let walk = Wal::walk_of(place, i.checked_sub(1).map(|b| wal_ids[b]), id, &mut link)?;
            if matches!(walk, LogWalk::Covered) {
                named = named.max(Wal::durable_named(&Db::wal_path(dir, id), id)?);
                links.push(None);
                applied.push(false);
                file_ends.push(from);
                replayed_commits.push(0);
                continue;
            }
            let first = !std::mem::replace(&mut walked, true);
            let mut commits = 0u32;
            #[cfg(feature = "cipher")]
            let had = filled.len();
            let path = Db::wal_path(dir, id);
            let log = match left.get_mut(i) {
                Some(log) => log.take(),
                None => LogMap::left(&path, false)?,
            };
            let (next, valid, ended) = match (&mut found, log) {
                (Some((_, f)), Some(log)) => {
                    vault::note("replay", &path);
                    let told = f.read(
                        &path,
                        log,
                        id,
                        from,
                        doubt_from,
                        first,
                        &run_firsts,
                        &mut run_held,
                    )?;
                    commits = told.commits;
                    covered_commits = covered_commits.saturating_add(told.covered);
                    stale_deletes += told.stale;
                    named = named.max(told.named);
                    if told.most > replay_max {
                        replay_max = told.most;
                    }
                    (told.next, told.end, told.ended)
                }
                (_, log) => Wal::replay(
                    log.as_ref(),
                    &path,
                    id,
                    from,
                    if held.is_some() { sealed } else { from },
                    first,
                    walk.place(),
                    Some(&mut named),
                    &mut link,
                    &batch_bytes,
                    |kind, seq, k, v| {
                        if last_seq.and_then(|s| s.checked_add(1)) != Some(seq) {
                            commits = commits.saturating_add(1);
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
                        let del = kind == WAL_DEL;
                        if del && stale_delete(&run_firsts, seq, k) {
                            stale_deletes += 1;
                            return;
                        }
                        if k > replay_max.as_slice() {
                            replay_max.clear();
                            replay_max.extend_from_slice(k);
                        }
                        // The first refusal kept: the open answers it once
                        // the file's walk returns, and the table is dropped
                        // with it.
                        if let Err(e) = lay(&mem, &mut wkey, del, k, v) {
                            refused.get_or_insert(e);
                            return;
                        }
                        mem_bytes += k.len() + if del { 16 } else { v.len() };
                    },
                    &mut run_held,
                )?,
            };
            links.push(link);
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
            // A file the log ended at answers no frame of its own applied
            // (`replay_frames`), and the sequence the fill reached.
            applied.push(next != from && !ended);
            file_ends.push(next);
            replayed_commits.push(commits);
            from = next;
            valid_len = valid;
            replay_log_bytes += valid;
            if valid == 0 {
                unread.push(id);
            }
            if ended {
                live_wal = i;
                wal_later.extend_from_slice(&wal_ids[i + 1..]);
                unread.extend_from_slice(&wal_later);
                log_ended = true;
                // The files past where the log ended, which no replay
                // reads: their headers by a view of their own.
                for &later in &wal_ids[i + 1..] {
                    named = named.max(Wal::durable_named(&Db::wal_path(dir, later), later)?);
                }
                break;
            }
        }
        if !log_ended {
            // The runs taken after the log's last frame.
            from = run_held(from, u64::MAX)?;
        }
        if named > from {
            return Err(crate::Error::from(Wal::named_past(named, from)));
        }
        // A store behind the mark the caller holds, where no walk ahead of
        // the replay was made to say so (`log_named_past_runs`).
        Wal::behind_mark(from, expect_seq)?;
        // What of the log no sync is known to have covered, where the device
        // was not asked for it (`Doubted`). A log that ended at a file's start
        // or in a file with no header is not gone on from without asking, nor
        // is one whose pages name more than they did as the walk began.
        let mut doubted = None;
        if let (true, Some((_, f))) = (doubt, &mut found) {
            if log_ended || !unread.is_empty() || named > most.max(sealed) {
                return Err(Db::asks_the_device("the log is not whole"));
            }
            doubted = f.doubted().map(Box::new);
        }
        // A test's liar: the open leaves the live log's tail past where its
        // walk ended, so that this life appends behind it (`KEEP_TAIL`).
        #[cfg(test)]
        let keep_tail = KEEP_TAIL.with(|k| k.get());
        #[cfg(not(test))]
        let keep_tail = 0u8;
        // Whether the live file holds anything past its last commit: a batch
        // that never committed, or the room a writer keeps ahead of its end.
        // Left where it stands with a file of its own begun behind it, as a
        // rotation begins one, this life's frames follow the walk's end all
        // the same: a walk ends a file at its last whole batch, whatever
        // stands behind, and the segment work cuts it at leisure, but of a
        // file in doubt, whose tail goes with it (`Maint::tail`). Cut off here
        // it costs a sync, and the freeing of
        // what it cuts, which of a file written again in place is megabytes.
        // Cut off here still where the segment work is the writer's own;
        // under a cipher, whose next file says which record it follows; where
        // the log ended at the file's own start, whose records every open
        // after would end at again; where the file holds no header; where
        // as many files stand as an open leaves (`OPEN_LOGS`); where the file
        // is the store's first and the slot does not say that its name is
        // behind a barrier (`MANIFEST_HAS_LOG`), since a second with the first
        // gone reads as the first retired (`Db::log_refusal`); and where the
        // file to begin cannot be made, for want of a block (`fresh`).
        let torn = wal_ids
            .get(live_wal)
            .copied()
            .filter(|&id| vault::len(Db::wal_path(dir, id)).is_ok_and(|len| len > valid_len));
        let may_begin = keep_tail == 0
            && opts.publish_in_background
            && held.is_none()
            && !log_ended
            && valid_len > 0
            && wal_ids.len() < OPEN_LOGS
            && (manifest.has_log || wal_ids != [0]);
        let mut begins = may_begin && torn.is_some();
        // In doubt of the device this life goes on in the last file only where
        // a sync of the log covered all it holds, by the log's own word: a page
        // it would append to may otherwise be one the device refused, and
        // written again in place such a page may read as zeroes after a sync
        // that answered `Ok` (`vault::from_device`). A word that is no more than
        // the slot covers says nothing of the log's pages; and only a file that
        // holds a batch was written by the life whose word it is.
        if doubt {
            begins = doubted.is_some()
                || named <= sealed
                || torn.is_some()
                || applied.last() != Some(&true);
            if begins && !may_begin {
                return Err(Db::asks_the_device("no log file is to be begun"));
            }
        }
        // The records noted are read where they lie from here on where they
        // come to enough to be worth it, the files' lengths aside. Laid where
        // they do not, as the walk would have laid them. Where this life goes on
        // in the last file they lie in, nothing it writes there, and no cut of
        // what stood past its last batch, is of a byte they are read from. Read
        // where they lie too where one table might not take them.
        if let Some((_, f)) = &found {
            mem_bytes = f.written();
        }
        let found = match found {
            Some((shape, f))
                if f.len() > 0
                    && (f.bytes() >= opts.found_log_bytes
                        || !mem.takes(wkey.writing(), log_len as usize)) =>
            {
                Some((shape, f))
            }
            Some((_, f)) => {
                for i in 0..f.len() {
                    let r = f.rec(i);
                    lay(&mem, &mut wkey, r.del, r.key, r.value)?;
                }
                None
            }
            None => None,
        };
        // What the slot taken covers is on the device by that slot alone
        // where no page of the log says that a sync reached as far: the files
        // of the log that hold those commits, where any still stand, may be
        // behind none, and the process that wrote the slot may have died
        // before its sync. It is synced here then, ahead of everything of
        // this life that rests on it: the sequence its pages name as on the
        // device, a header that chains a file over what came before, the
        // commits past the last sync as `SyncPolicy::EveryN` counts them, and
        // what `SyncPolicy::Always` promises of the commits read. A slot the
        // log speaks for is left to the segment work's thread (`SlotsRead`).
        // In doubt this one is too, but under `SyncPolicy::Always`, and what
        // would rest on it says less until the first sync, which waits for that
        // thread to have come to it (`Db::slot_awaited`).
        let slot_unasked =
            (doubt && !sync_replays && named < sealed).then_some((manifest.slot, manifest.seq));
        if named < sealed && slot_unasked.is_none() {
            slots_owed.sync_taken(dir, &mut synced)?;
        }
        // What the replay applied it read back, out of the page cache as
        // readily as off the device. Under `SyncPolicy::Always` it is made
        // durable here, each file it applied a frame of and the directory
        // that names them, before the open rests anything on it and before
        // it returns: a reader of the store this open returns reads those
        // commits as committed, and the life after a power cut must too.
        // Nothing where the walk ahead of the replay synced them already,
        // or where nothing was applied; and not the file the log ends in
        // where a torn tail behind its last commit is cut off below, and
        // synced there, once.
        // In doubt of the device, the files that hold what no sync is known to
        // have covered, and the device held to what the walk read of each: past
        // here nothing of an open under it is in doubt.
        let mut asked = (0, 0);
        if sync_replays {
            let doubted = doubted.take();
            let replayed: Vec<u64> = wal_ids
                .iter()
                .zip(&applied)
                .filter(|&(&id, &a)| match &doubted {
                    Some(d) => d.of(&Db::wal_path(dir, id)).is_some(),
                    None => a && !doubt && (begins || Some(id) != torn),
                })
                .map(|(&id, _)| id)
                .collect();
            let anew = Wal::sync_replayed(
                dir,
                &replayed,
                doubted.as_deref(),
                &mut log_synced,
                &mut open_synced,
                &mut wal_opened,
            )?;
            asked = (doubted.map_or(0, |d| d.files.len() as u64), anew);
        }
        #[cfg(feature = "cipher")]
        for (id, end) in heads {
            Wal::note_heads(dir, &[id], &log_synced, Some(end))?;
        }
        // The open has decided the store is what it reads: a marker of
        // v0.1.0's layout is written anew as of this one's, before a log
        // file is cut, removed or written. A slot of
        // this layout may be written before it, which a build of that
        // release passes over or refuses.
        if let Some(v) = vault::under(dir) {
            v.finish_open()?;
        }
        // After the replay, whose refusals leave every file as found, and
        // before anything below cuts a file or removes one: every log file
        // no header was read of, the ones past where the log ended included.
        let set_aside = wal_set_aside(dir, &unread)?;
        wal_ids.truncate(live_wal + 1);
        // The older files whose frames replay applied are loose, as a
        // rotation that left them unsynced would have left them, unless
        // the open synced them (`sync_replayed`): the first sync by policy
        // syncs each before the live file's header can say chained over it
        // (`Db::sync_wal`). Synced alone, the live file's header would be
        // rewritten chained over files a power cut can still cut, and the
        // open after that cut would read the gap as a record lost.
        // In doubt of the device those that hold what no sync is known to have
        // covered, and no other: the rest is on it by the log's own word.
        let unsynced = |i: usize| match &doubted {
            _ if !doubt => applied[i] && !log_synced.contains(&wal_ids[i]),
            Some(d) => d.of(&Db::wal_path(dir, wal_ids[i])).is_some(),
            None => false,
        };
        // The commits replay read back from files no sync of this open
        // covered, which `SyncPolicy::EveryN` counts as it counts the
        // commits this life writes: read back is not synced, so the count
        // runs across a process's death, and the n-th commit since the
        // last sync syncs them with its own. Those a slot covers that is in
        // doubt itself are among them, no more than the log's files hold: a file
        // goes only once such a slot is on the device.
        let replayed_unsynced = if doubt {
            let covered = slot_unasked.map_or(0, |_| covered_commits);
            let past = doubted.as_ref().map_or(0, |d| d.commits());
            past.saturating_add(covered)
        } else {
            wal_ids
                .iter()
                .zip(&replayed_commits)
                .filter(|&(id, _)| !log_synced.contains(id))
                .fold(0u32, |n, (_, &c)| n.saturating_add(c))
        };
        let mut loose_wals: Vec<PathBuf> = (0..(live_wal + usize::from(begins)).min(applied.len()))
            .filter(|&i| unsynced(i))
            .map(|i| Db::wal_path(dir, wal_ids[i]))
            .collect();
        // What replayed is what the WAL had committed: a reader under
        // `Latest` sees it from the open on, not from the first commit
        // after. The builder ahead of the reader found it missing, reading
        // a reopened store at its watermark.
        mem.commit(wkey.writing());
        let found = found.map(|(shape, f)| {
            std::sync::Arc::new(MemTable::of_found(wkey.writing(), shape, f, sealed))
        });
        // A table the replay laid nothing in, the records noted (`found`)
        // among what it did not, begins where the walk ended: numbers a run
        // holds and no frame does are behind it.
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
                &[],
                &AtomicU64::new(0),
                platform,
            )?
        } else {
            mem
        };
        if !wal_later.is_empty() {
            slots_owed.sync(dir, &mut synced)?;
        }
        for &later in &wal_later {
            vault::remove_file(Db::wal_path(dir, later))?;
        }
        // And behind a barrier before any frame of this life: a log past
        // the end holds frames of a life a cut took back, at sequences this
        // life's frames take, and a removal a cut loses would bring it back
        // to be read after them once those frames are durable. A spare a
        // cut brings back is removed by the next open again.
        if !wal_later.is_empty() {
            vault::sync_dir(dir)?;
        }
        // Ordered indexes no live segment claims go with what nothing names:
        // an index outlives its segment by a crash window at either end,
        // written before a seal's rename, and still there after a merge
        // unlinks its inputs. A promotion renames a segment but keeps the id
        // and end-sequence its index is named by, so the live set below still
        // claims it. And so do the spares a publish under the shape before
        // the slots linked the manifest it replaced under, for an idle sweep
        // that never ran. The listing holds each: one this open wrote since is
        // a live segment's.
        let live_ord: std::collections::HashSet<String> =
            live.iter().filter_map(|n| Db::ord_name_for(n)).collect();
        behind.extend(
            listed
                .iter()
                .filter(|n| {
                    (n.starts_with("ord-") && !live_ord.contains(*n))
                        || n.starts_with("manifest.prev-")
                })
                .map(|n| dir.join(n)),
        );
        // All of it goes behind this open (`Maint::open_left`), but where the
        // file system is short of room: a merge or a seal that ran out of it
        // left what an ordered index made again below asks for, and then the
        // first commits, and no open would come as far as to give it back.
        if !behind.is_empty() && vault::room_left(dir).is_none_or(|n| n < OPEN_ROOM) {
            slots_owed.sync(dir, &mut synced)?;
            for p in behind.drain(..) {
                let _ = vault::remove_file(p);
            }
        }
        // And the same for form files, under either option: one a live segment
        // claims stays, since a store that ran without the option may run
        // with it again and finds the file whole, and every other is a
        // merge's input whose unlink a crash came before, a build that
        // never finished, or a file left by a store that was `Always` and
        // is not. Nothing else removes them: a stale temp name is truncated
        // by the next build of the same name and never looked at again, and
        // a form file no segment names is not attached.
        let zev = zfile::ZEvents::default();
        zfile::ZEvents::add(
            &zev.swept,
            Db::z_sweep(dir, &listed, live.iter().map(String::as_str)),
        );
        // Where the store starts. `Random` starts advised and never moves;
        let starts_random = opts.read_advice.starts_random();
        // Where a failure of a piece a read meets is kept for the store
        // (`StoreChecks`), handed to every segment the open leaves checks to.
        let store_checks = std::sync::Arc::new(crate::flatindex::StoreChecks::default());
        let mut segs = Vec::with_capacity(live.len());
        let (mut bare_walked, mut bare_found) = (0u64, 0u64);
        #[cfg(feature = "testing")]
        let mut pending_again = 0u64;
        let mut jobs = Vec::with_capacity(live.len());
        for name in &live {
            let made = run_facts
                .iter()
                .position(|(n, _)| n == name)
                .map(|i| run_facts.swap_remove(i).1);
            jobs.push(std::sync::Mutex::new((name.as_str(), made)));
        }
        let advise_ord = opts.read_advice != ReadAdvice::Normal;
        let open_one = |(name, made): (&str, Option<(BlockedBloom, Tombs)>)| -> Result<_> {
            let checks = opts.segment.checksums;
            let mut again = 0u64;
            let mut seg = match made {
                // A piece this open made of a run, a moment ago.
                Some(fact) => {
                    Seg::open_landed(dir, name, starts_random, advise_ord, checks, Some(fact))?
                }
                // A pending segment the open read back whole a moment ago,
                // its key section verified by that read: opened as one this
                // process has read, under every check (`Seg::open`'s
                // `verify_index`), so that nothing checks it again.
                None if pending_read.iter().any(|n| n == name) => {
                    Seg::open_full(dir, name, starts_random, advise_ord, checks, false, None)?
                }
                None => {
                    again += u64::from(pending_read.iter().any(|n| n == name));
                    Seg::open(
                        dir,
                        name,
                        starts_random,
                        advise_ord,
                        checks,
                        opts.key_check,
                        &store_checks,
                    )?
                }
            };
            // A partition the slot says nothing of may be one an older
            // release promoted from a piece holding a delete with no value
            // after it (`MANIFEST_CLEAN`): its records walked once, here.
            let bare = if says & MANIFEST_CLEAN == 0 && seg.level > 0 {
                Some(seg.walk_bare(starts_random)?)
            } else {
                None
            };
            Ok((seg, bare, again))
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
            let (seg, bare, again) = opened?;
            segs.push(seg);
            bare_walked += u64::from(bare.is_some());
            bare_found += u64::from(bare == Some(true));
            #[cfg(feature = "testing")]
            {
                pending_again += again;
            }
            #[cfg(not(feature = "testing"))]
            let _ = again;
        }
        // A walk that found every partition clean is said in a slot, once,
        // at the first open after a slot that said nothing of them, so that
        // the next open walks none (`MANIFEST_CLEAN`).
        if bare_walked > 0 && bare_found == 0 {
            mseq += 1;
            slots_owed.sync(dir, &mut synced)?;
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
            Db::widen_below_fence(&mut segs)
        } else {
            0
        };
        #[cfg(not(feature = "testing"))]
        let _ = widened;
        let mut segs: Vec<std::sync::Arc<Seg>> =
            segs.into_iter().map(std::sync::Arc::new).collect();
        // Whether a segment's reader left pieces to its reads: its handles'
        // reads then end where a piece's failure is answered (`ATTN_LAZY`).
        let lazy_keys = segs.iter().any(|s| s.key_checks_pending());
        let l0_aligned = sort_segs(&mut segs);
        let (parts, piece_runs, fence_words) = State::placing(&segs, l0_aligned);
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
        let ord_rebuilt = segs.iter().filter(|s| s.ord_rebuilt).count() as u64;
        let seg_ids: Vec<(u64, u64)> = live
            .iter()
            .filter_map(|n| Some((Db::name_id(n)?, Db::name_end_seq(n)?)))
            .collect();
        // A header written now, for a file begun here, or over one replay
        // found without a header or with nothing behind another's, says
        // whether a file before it is loose. So does one behind a slot no sync
        // is known to have covered, which a power cut may give back older, over
        // files it then does not cover.
        let kind = if loose_wals.is_empty() && slot_unasked.is_none() {
            WAL_CHAINED
        } else {
            WAL_LOOSE
        };
        // What the life's first page header names: every commit replayed,
        // where a sync this open issued covers each file they were read
        // from, and otherwise what the headers say already, and the slot where
        // it is known to be on the device.
        // Left at those where the open had synced the rest, a store of
        // one commit a life never named one, and a record lost before its
        // last read as the log's end. A name behind no barrier yet, lost,
        // takes this header with it.
        let durable = match slot_unasked {
            Some(_) => named,
            None => named.max(sealed),
        };
        let known = |loose: &[PathBuf]| {
            if loose.is_empty() && slot_unasked.is_none() {
                from
            } else {
                durable
            }
        };
        // The file begun behind a torn tail, or behind commits no sync is
        // known to have covered, now that nothing more can refuse the store. It
        // takes a block, and on a file system without one the open is not
        // failed over it. One in doubt begins again and asks the device. One
        // that has asked cuts the tail here instead, which takes none, and this
        // life goes on in the file it found; and what nothing names is unlinked
        // before the open returns, for the first commit to have the room
        // (`short`).
        let mut short = false;
        let mut fresh = None;
        if begins {
            let id = wal_ids.last().copied().unwrap_or(0) + 1;
            let path = Db::wal_path(dir, id);
            let known = known(&loose_wals);
            match Wal::open_append(&path, id, from, kind, true, known, None, 0) {
                Ok(w) => fresh = Some(w),
                Err(_) if doubt => {
                    let _ = vault::remove_file(&path);
                    return Err(Db::asks_the_device("a log file could not be begun"));
                }
                Err(_) => {
                    let _ = vault::remove_file(&path);
                    let live = Db::wal_path(dir, id - 1);
                    loose_wals.retain(|p| *p != live);
                    begins = false;
                    short = true;
                }
            }
        }
        // Older WALs are kept, not swept: their records are in the
        // memtable and the memtable is not durable. They retire at the
        // next seal, when a named segment covers them; each with the
        // sequence its records end below, which a slot covers before it
        // says the file is not needed.
        let retiring: Vec<RetiringWal> = wal_ids
            .iter()
            .zip(&file_ends)
            .rev()
            .skip(usize::from(!begins))
            .map(|(&id, &end)| RetiringWal {
                path: Db::wal_path(dir, id),
                end,
                found: true,
            })
            .collect();
        let wal_id = wal_ids.last().copied().unwrap_or(0) + u64::from(begins);
        let wal_path = Db::wal_path(dir, wal_id);
        // A batch that never committed is cut off before anything is
        // appended behind it: left in place, its records would sit in front
        // of the next batch's commit frame and be adopted by it.
        let mut cut = false;
        // The cut's fdatasync, which makes what the live file keeps
        // durable, and with it the directory's where the replay applied
        // frames of the file and nothing has synced its name: a file a
        // killed process rotated into has its name behind no barrier
        // (`rotate_wal`), and the cut's sync says its frames are durable.
        let mut cut_named = false;
        if torn.is_some() && !begins && keep_tail == 0 {
            let f = vault::open_write(&wal_path)?;
            f.set_len(valid_len)?;
            wal_opened.push((wal_id, f.sync_data().map(|()| valid_len)?));
            cut = true;
            if live_wal < applied.len() && unsynced(live_wal) {
                vault::sync_dir(dir)?;
                open_synced.push(".".into());
                cut_named = true;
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
                || begins
                || vault::len(&wal_path).map_or(true, |n| n <= valid_len)
                    && (!cut || wal_opened.last() == Some(&(wal_id, valid_len))),
            "the live log appended from where its walk ended, its cut synced"
        );
        // What the live file holds needs no sync where the replay applied
        // none of its frames, or the open synced it: above, or at its torn
        // tail's cut just now; or a page of the log says a sync covered all of
        // it (`Doubted`).
        let settled = cut || live_wal >= applied.len() || !unsynced(live_wal);
        // And the directory that names the files it replayed and did not
        // sync: a file a killed process rotated into had its name behind
        // no barrier (`rotate_wal`), and the first sync by policy, which
        // makes its frames durable, owes its name the same (`sync_wal`).
        let replayed_dir_owed =
            (0..applied.len()).any(|i| unsynced(i) && !(cut_named && i == live_wal));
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
        let mut wal = match fresh {
            Some(w) => w,
            None => {
                let known = if settled { known(&loose_wals) } else { durable };
                Wal::open_append(
                    &wal_path, wal_id, from, kind, settled, known, after, valid_len,
                )?
            }
        };
        // Under a slot that says no place none is noted: a table the replay
        // fills then ends at the head of the file that holds the next
        // record (`Wal::note_heads`), which a slot of it leaves standing.
        #[cfg(feature = "cipher")]
        if let Some(p) = place {
            let past = wal_ids.partition_point(|&id| id <= p.id);
            let found = &wal_ids[past..live_wal.max(past)];
            Wal::note_heads(dir, found, &log_synced, None)?;
        }
        wal.note_begun();
        // So does a live file that holds a header alone: one just made, as
        // in a checkpoint, which holds no log, or one a killed process had
        // made and not yet named durably, which says nothing of it.
        let live_name_owed = replayed_dir_owed || wal.written <= wal.head;
        if let Some((cap, frames)) = wal_hold(&opts) {
            wal.set_hold(cap, frames);
        }
        if let Some((ahead, cap)) = wal_ahead(&opts) {
            wal.set_ahead(ahead, cap);
        }
        // Past every id a file found here is named by, live or not: the ones
        // nothing names are unlinked behind this open (`behind`), and a file
        // of this life's under such a name would go with them. But not past an
        // id no life of this store came to, which is a stranger's file's: the
        // store would count on from there, to where every open refuses it
        // (`NUMBER_END`).
        let mut next_seg = seg_ids.iter().map(|&(n, _)| n + 1).max().unwrap_or(0);
        let come_to = next_seg + (1 << 32);
        for n in listed.iter().filter_map(|n| Db::made_id(n)) {
            if n < come_to {
                next_seg = next_seg.max(n + 1);
            }
        }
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
        let store_bytes = Db::store_bytes_of(dir, &segs);
        let data_bytes = Db::data_bytes_of(&segs);
        let segs_tombs = segs.iter().any(|s| s.tombs);
        let segs_bare = segs.iter().any(|s| s.level > 0 && s.bare);
        let parts_scan = !segs_bare && segs.first().is_some_and(|s| s.level > 0);
        let max_key = Db::max_seg_key(&segs).max(replay_max);
        debug_assert_eq!(
            max_key,
            filled
                .iter()
                .map(|(t, _)| t)
                .chain(found.iter().map(|t| &**t))
                .map(|t| Db::max_key_of(&[], t))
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
            forms_moved: std::sync::atomic::AtomicBool::new(false),
            snap: AtomicPtr::new(std::ptr::null_mut()),
            reader_scans: AtomicU64::new(0),
            forms_at: AtomicUsize::new(FORMS_AT_NONE),
            forms_complete: std::sync::atomic::AtomicBool::new(false),
            scans: AtomicU64::new(0),
            forms_bytes: AtomicUsize::new(0),
            segs,
            mem: tables[0].0.clone(),
            // The walk that notes the log lays none of it in a table.
            frozen: found.iter().cloned().collect(),
            gen: 1,
            lives: 0,
            replaced: std::sync::Mutex::new(Vec::new()),
            mean_key_bytes,
            store_bytes,
            data_bytes,
            l0_aligned,
            parts,
            piece_runs,
            fence_words,
            segs_tombs,
            segs_bare,
            parts_scan,
            layout,
        };
        let frozen_bytes = Db::resolve_frozen_bytes(&opts, platform);
        let log_room = Db::resolve_log_room(&opts, platform);
        let shared = std::sync::Arc::new(Shared {
            state: crate::sync::AtomicPtr::new(Box::into_raw(Box::new(state))),
            pager: held.as_ref().map(|h| h.vault().pager().clone()),
            readers,
            retired: RetireList::new(),
            raw_ahead: std::sync::atomic::AtomicBool::new(raw_ahead_on(data_bytes)),
            advice_random: std::sync::atomic::AtomicBool::new(starts_random),
            retired_forms: RetireList::new(),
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
            pending_checks: [pending_read.len() as u64, pending_again],
            #[cfg(feature = "testing")]
            pieces_widened: widened,
            as_older: std::sync::atomic::AtomicBool::new(false),
            cond_hold: std::sync::atomic::AtomicU8::new(0),
            z: zev,
            retired_z: RetireList::new(),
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
            piece_pool: opts.piece_pool(&block_pool),
            table_pool: block_pool.clone(),
            asks: AskCounts::default(),
            run_remaps: AtomicU64::new(0),
            stream_recycled: AtomicU64::new(0),
            runs: Default::default(),
            manifest_seq: AtomicU64::new(0),
            // What the slot taken covers is on the device, by this open's sync
            // of it or by what the log's pages name (`sync_taken`, above), or
            // else the first sync waits for the slot, ahead of any word that
            // rests on it (`Db::slot_unasked`).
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
            merge_cap_cuts: AtomicU64::new(0),
            merge_cut_bytes: AtomicUsize::new(0),
            #[cfg(test)]
            twin_next_merge: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            last_merge_first: AtomicU64::new(0),
            merge_helpers: AtomicU64::new(0),
            reads_near: std::sync::atomic::AtomicBool::new(false),
            scans_far_at: AtomicU64::new(u64::MAX),
            mode_scans: AtomicU64::new(0),
            mode_points: AtomicU64::new(0),
            live_handles: AtomicUsize::new(0),
            table_handles: AtomicUsize::new(0),
            shared_cap: AtomicUsize::new(opts.shared_cap(opts.seal_bytes)),
            writer_slots: std::sync::Mutex::new(Vec::new()),
            write_counts: Grown::new(WriteCount::new),
            slots_claimed: AtomicUsize::new(0),
            writes_departed: AtomicU64::new(0),
            writer_pin: AtomicUsize::new(usize::MAX),
            share_idle: Default::default(),
            shares: opts.shares(),
            ended: std::sync::atomic::AtomicBool::new(false),
            index_facts: opts.key_check == KeyCheck::AtFirstRead,
            merge_asks: merge_asks_of(&opts),
            share_counts: Default::default(),
            share_populated: AtomicU64::new(0),
            shared_write_hold_us: AtomicU64::new(0),
            shared_writes_held: AtomicU64::new(0),
            shared_grace_hold: std::sync::atomic::AtomicU8::new(0),
            writer_forms_off: std::sync::atomic::AtomicBool::new(false),
            write_quiet: std::sync::atomic::AtomicBool::new(false),
            blk_reader: AtomicU64::new(0),
            blk_engine: AtomicU64::new(0),
            blk_upkeep: AtomicU64::new(0),
            forms_events: Default::default(),
            snap_extends: AtomicU64::new(0),
            snap_lean_builds: AtomicU64::new(0),
            snap_refreshes: AtomicU64::new(0),
            next_seg: AtomicU64::new(next_seg),
            seal_counts: SealCounts::default(),
            drain_steps: DrainSteps::new(),
            in_seal: AtomicUsize::new(0),
            in_merge: AtomicUsize::new(0),
            in_merge_bytes: AtomicU64::new(0),
            forms_short: std::sync::atomic::AtomicBool::new(false),
            seal_hold: std::sync::atomic::AtomicU8::new(0),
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
            seal_wedged: crate::sync::AtomicBool::new(false),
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
            keep_bytes: Db::resolve_keep_bytes(&opts, platform),
            frozen_bytes,
            log_room,
            seal_div: Db::seal_div_of(&opts),
            auto_cache_bytes: Db::resolve_auto_cache(&opts, platform),
            tables_bytes: Default::default(),
            tables_refusals: AtomicU64::new(0),
            cache_bindings: AtomicU64::new(0),
            cache_growths: AtomicU64::new(0),
            cache_copies_grants: AtomicU64::new(0),
            cache_copies_revokes: AtomicU64::new(0),
            copies_stand: std::sync::atomic::AtomicBool::new(false),
            cache_seen: AtomicUsize::new(0),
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
            tables_landed: AtomicU64::new(0),
            upkeep_hold_at: std::sync::atomic::AtomicU8::new(0),
            upkeep_holding: std::sync::atomic::AtomicBool::new(false),
            kept_hold: std::sync::atomic::AtomicU8::new(0),
            kept_holding: std::sync::atomic::AtomicU8::new(0),
            trim_wanted: std::sync::atomic::AtomicBool::new(false),
            trim_floor: AtomicUsize::new(0),
            trims: AtomicU64::new(0),
            room_trim_asks: AtomicU64::new(0),
            trim_returned: AtomicU64::new(0),
            trim_for_room: std::sync::atomic::AtomicBool::new(false),
            trim_looks: AtomicU64::new(0),
            trim_ns: AtomicU64::new(0),
            fit_swept: AtomicUsize::new(0),
            fit_skips: std::sync::atomic::AtomicU32::new(0),
            trim_thread: std::sync::OnceLock::new(),
            trimmer: std::sync::Mutex::new(TrimSlot::default()),
            trim_hold: std::sync::atomic::AtomicBool::new(false),
            trim_begun: AtomicU64::new(0),
        });
        shared.list()?;
        // The cache's evictor waits out this table's readers from here on
        // (`PagerGrace`), before any thread of the store exists to read
        // under a pin: set after them, a thread started in between read
        // under a pin nobody waited for.
        #[cfg(feature = "cipher")]
        if let Some(p) = &shared.pager {
            p.set_grace(Some(std::sync::Arc::new(PagerGrace(
                std::sync::Arc::downgrade(&shared),
            ))));
        }
        let writer_pin = shared
            .readers
            .claim_engine()
            .ok_or_else(|| err("reader table: the engine's slots are taken"))?;
        shared.writer_pin.store(writer_pin, AtomicOrdering::Release);
        let pin_slot = Some(writer_pin);
        let merge_asks = shared.merge_asks;
        let line = SlotLine::of(&shared.readers, None, pin_slot);
        let undo_on = opts.put_in_place && !opts.held_frames;
        let r = Reader {
            shared,
            counted: false,
            merge_asks,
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
            layer_reads: std::cell::Cell::new(0),
            placed_reads: std::cell::Cell::new(0),
            live_ended: std::cell::Cell::new(0),
            ord_declined: std::cell::Cell::new(0),
            zmemo: opts.handle_memo(),
            zwin: std::cell::Cell::new(ZWindow::closed()),
            attn_open: std::cell::Cell::new(0),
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
            moved: std::cell::Cell::new(None),
            moved_under: std::cell::RefCell::new(Vec::new()),
            cursors: std::cell::Cell::new(0),
            held: AtomicPtr::new(std::ptr::null_mut()),
            wm: std::cell::Cell::new(SEE_ALL),
            opts,
            fs: FormsCell::with_tables(Db::tables_for(ntables)),
            signalled: std::cell::Cell::new((0, usize::MAX)),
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
        // What this open found that nothing names, unlinked by the segment
        // work's thread before anything else it does: an inode freed is a walk
        // of its cached pages, a quarter of a millisecond a megabyte. In the
        // open instead where the work is the writer's own, and where there was
        // no block for the file to begin.
        behind.extend(empty_tmps);
        // But a copy of a log file that a kill left half made: the writer's first
        // sync makes its own under that name, beside the thread.
        behind.retain(|p| {
            let copy = p.ends_with(vault::ASKED);
            if copy {
                let _ = vault::remove_file(p);
            }
            !copy
        });
        let mut maint = Maint::new(
            r.maint_reader()?,
            dir,
            sealed,
            retiring,
            mseq,
            slot,
            (needs_log, manifest.has_log && !begins),
        )?;
        maint.spares = behind;
        maint.slots_owed = slots_owed;
        // Not of a file in doubt, which the writer's first sync asks the device
        // for (`Db::loose_synced`): a cut writes the page the last batch ends in,
        // and between that sync and what it reads back the device would have what
        // it reads in its own cache alone. Such a tail goes with its file.
        let torn = torn.filter(|_| begins).map(|id| (id, valid_len));
        maint.tail = torn
            .map(|(id, len)| (Db::wal_path(dir, id), len))
            .filter(|(p, _)| doubted.as_ref().is_none_or(|d| d.of(p).is_none()));
        maint.found_live = (!begins && live_wal < applied.len() && held.is_none())
            .then(|| Db::wal_path(dir, wal_id));
        if !maint.spares.is_empty() && (short || !r.opts.publish_in_background) {
            maint.slots_owed_synced()?;
            maint.sweep_spares();
        }
        let maint = MaintHome::Here(Box::new(maint));
        let direct_inline = Db::direct_inline_of(&r.opts);
        let mut db = Db {
            dir_held: vault::hold_dir(dir)?,
            r,
            wkey,
            maint,
            dir: dir.to_path_buf(),
            wal,
            wal_id,
            closed_wals: Vec::new(),
            torn,
            loose_wals,
            doubted,
            slot_unasked,
            loose_wal_files: Vec::new(),
            loose_runs: Vec::new(),
            drain_run: None,
            mem_bytes,
            found: found.map(|table| FoundTable {
                table,
                end: from,
                bytes: mem_bytes,
            }),
            open_replayed: [replay_log_bytes, (filled_bytes + mem_bytes) as u64],
            puts_in_place: 0,
            in_place_at: (u64::MAX, u64::MAX),
            undo: Undo {
                on: undo_on,
                ..Undo::default()
            },
            run_seed: None,
            direct: None,
            mem_handed: None,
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
            share_quiet: false,
            share_flip: std::cell::Cell::new(false),
            pending_err: None,
            pending_refusal: false,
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
            pace_runs: PaceRuns::default(),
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
            unsynced: replayed_unsynced,
            // The caller's own word for it, which the replay has been held to.
            flushed: expect_seq.unwrap_or(0),
            unframed_to: 0,
            phase_ns: [0; 3],
            draining: false,
            presync_failed: None,
            vault: held,
            one,
            hand_early: false,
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
        db.go_away()?;
        db.start_trimmer();
        if db.opts.malloc_mmap_threshold > 0 {
            heap::set_mmap_threshold(db.opts.malloc_mmap_threshold);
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
        if db.found.is_some() {
            SealCounts::add(&db.shared.seal_counts.found_logs, 1);
        }
        SealCounts::add(&db.shared.seal_counts.doubted, u64::from(doubt));
        SealCounts::add(&db.shared.seal_counts.doubt_asked, asked.0);
        SealCounts::add(&db.shared.seal_counts.doubt_anew, asked.1);
        Ok(db)
    }
}
