//! Opening a segment and asking it for a key.

use super::*;

#[cfg(test)]
std::thread_local! {
    /// A test's: the segments this thread asked whether they are level-0
    /// pieces (`Seg::is_piece`).
    pub(super) static PIECES_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// What is said of a segment whose keys are not of the range its name gives.
pub(super) const OUT_OF_RANGE: &str =
    "it holds keys outside the range its name gives, as another segment's file does";

#[cfg(test)]
thread_local! {
    /// The segments this thread mapped under a verification of their key
    /// sections (`Seg::map`).
    pub(super) static KEY_ROWS_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The keys of a segment on their way into an ordered index, counted
/// against the bytes its records hold (`Seg::keys_within`).
pub(super) struct KeysWithin {
    pub(super) b: crate::ordindex::Builder,
    pub(super) bytes: usize,
    pub(super) room: usize,
}

impl KeysWithin {
    pub(super) fn new(records: usize) -> KeysWithin {
        KeysWithin {
            b: crate::ordindex::Builder::new(),
            bytes: 0,
            // The builder's offsets are of four bytes.
            room: records.min(u32::MAX as usize),
        }
    }

    pub(super) fn push(&mut self, k: &[u8]) {
        self.bytes = self.bytes.saturating_add(k.len());
        if self.bytes <= self.room {
            self.b.push(k);
        }
    }
}

impl Seg {
    /// What `old`, the same file's reader before this one, learned of its
    /// records as it was opened or published, carried over: the file may
    /// have been damaged since, and this open read it unverified.
    pub(super) fn learned_from(&mut self, old: &Seg) {
        self.bare = old.bare;
        self.last.clone_from(&old.last);
    }

    /// Whether this segment is a level-0 piece and not a partition.
    #[inline]
    pub(super) fn is_piece(&self) -> bool {
        #[cfg(test)]
        PIECES_ASKED.with(|n| n.set(n.get() + 1));
        self.level == 0
    }

    /// What this segment's values alone come to where its keys are of its
    /// first key's width: its payload, keys and values, less a key of that
    /// width for each of its keys. The stride form's size for a partition
    /// the form takes, which holds one value of one width a key and keys
    /// of one width (`Maint::z_stride_fits`); for any other an estimate.
    pub(super) fn stride_bytes(&self) -> u64 {
        self.data
            .saturating_sub(self.ord.len() as u64 * u64::from(self.key0_len))
    }

    /// The ordered index's heads copied into anonymous memory and read
    /// from there from here on (`Options::heads_owned`): whether this call
    /// made the copy. The mapping's pages are asked for whole first, since
    /// the copy reads every one and the mapping is advised for seeks.
    /// The copy this segment gave up before, where a snapshot has kept it
    /// since, is taken again in the place of a new one
    /// (`RetireList::take_back`). A
    /// test's refusal (`blocks::Refusal`), the store's, is asked first.
    pub(super) fn own_heads(&self, shared: &Shared) -> bool {
        let refusal = shared.block_pool.as_deref().map(|p| &p.refusal);
        if self.ord.is_empty() {
            return false;
        }
        let mut held = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_some() {
            return false;
        }
        let of = self.blob.id();
        let born = self.born.load(AtomicOrdering::Relaxed);
        if let Some(buf) = shared
            .retired_heads
            .take_back(&shared.readers, born, |b| b.of == of)
        {
            // SAFETY: a copy made whole below for this index, freed as one
            // made now is.
            unsafe { self.ord.set_heads(buf.p) };
            *held = Some(buf);
            return true;
        }
        self.ord.willneed_heads_all();
        // A mapping read by the piece has no heads to copy: its reads go
        // through the store's cache (`OrdIndex::mapped_heads`).
        let Some(src) = self.ord.mapped_heads() else {
            return false;
        };
        // A copy the kernel will not map leaves the index reading the
        // mapping, as it reads before any copy: the copy is a speed, never
        // a need, and the next look asks again.
        let made = refusal
            .map_or(Ok(()), |r| r.ask(blocks::FOR_HEADS, blocks::BY_MAP))
            .and_then(|()| blocks::alloc(src.len(), false, true));
        let Ok(p) = made else {
            return false;
        };
        // SAFETY: `p` is `src.len()` bytes just allocated, apart from the
        // mapping `src` borrows.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), p, src.len()) };
        // SAFETY: the copy is whole, and it is freed with the segment or
        // through the epoch by whoever takes it out (`disown_heads`).
        unsafe { self.ord.set_heads(p) };
        *held = Some(std::sync::Arc::new(HeadsBuf {
            p,
            len: src.len(),
            of,
        }));
        true
    }

    /// The copy taken out and the index's reads returned to the mapping:
    /// for the caller to retire through the epoch, since a reader pinned
    /// before this may have loaded the copy's address.
    pub(super) fn disown_heads(&self) -> Option<std::sync::Arc<HeadsBuf>> {
        let mut held = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        let buf = held.take()?;
        self.ord.reset_heads();
        Some(buf)
    }

    /// The bytes of the heads' copy, none where the mapping is read.
    pub(super) fn heads_bytes(&self) -> usize {
        self.heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |b| b.len)
    }

    /// The partition's raw file and its ordered index dropped from the page
    /// cache once its form file serves it (`Options::zpages_drop_raw`): the
    /// store's mappings of them unmapped, then the files' clean pages
    /// dropped. Neither changes a byte, and a later read of the raw form
    /// reads them back from the file, which both files' syncs have made the
    /// device's. An index with no file (`OrdIndex::open_in_memory`) keeps its
    /// memory.
    pub(super) fn drop_raw_pages(&self, dir: &Path, ev: &zfile::ZEvents) {
        self.drop_keys_again(dir);
        self.drop_ord_again(dir);
        zfile::ZEvents::add(&ev.raw_dropped, 1);
    }

    /// The raw file's half of `drop_raw_pages`, made again where the
    /// background check has read the file through this mapping
    /// (`Maint::key_check_return`).
    pub(super) fn drop_keys_again(&self, dir: &Path) {
        self.blob.advise_dontneed();
        if let Ok(f) = vault::open(dir.join(&self.name)) {
            f.drop_all();
        }
    }

    /// The ordered index's half of `drop_raw_pages`, made again where a
    /// promotion's open has read the index through a mapping of its own: a
    /// page a mapping holds is not the file's advice to take. Its pages
    /// still dirty are owed to the second drop.
    pub(super) fn drop_ord_again(&self, dir: &Path) {
        self.ord.advise_dontneed();
        if let Some(name) = Db::ord_name_for(&self.name) {
            if let Ok(f) = vault::open(dir.join(name)) {
                f.drop_all();
            }
        }
        self.z_drop_noted.store(true, AtomicOrdering::Release);
    }

    /// The ordered index's drop made again (`Options::zpages_drop_again`),
    /// for the pages the first advice left, which nothing takes after that
    /// but a reclaim.
    /// The file's advice alone: the mapping's pages went at the first, and
    /// no read of a partition its form file serves has mapped one since.
    /// Answers the index's bytes the page cache held before the advice and
    /// after it, and the pages it held after that the advice skipped for
    /// their writeback, dirty or under writeback, by the kernel's count
    /// through the same open (`vault::File::cache_held`): where the kernel
    /// keeps no such count, every page left, since nothing then tells a
    /// writeback from another hold.
    pub(super) fn redrop_ord_pages(&self, dir: &Path) -> (u64, u64, u64) {
        let held = |s: &Seg| (s.ord.resident_share() * s.ord.file_bytes() as f64) as u64;
        let before = held(self);
        let mut busy = 0;
        if let Some(name) = Db::ord_name_for(&self.name) {
            if let Ok(f) = vault::open(dir.join(&name)) {
                f.drop_all();
                busy = match f.cache_held(0, 0) {
                    Some(c) => c.busy(),
                    None => f.cached_pages(0, 0).unwrap_or(0),
                };
            }
        }
        (before, held(self), busy)
    }

    /// The form file `side` put in the partition's empty cell, and the
    /// reason it had none given up with it: a build that failed or a file
    /// refused before this one is no part of a partition that is served,
    /// and one still marked is left out of the coverage the form is
    /// installed on (`Maint::z_report_take`).
    pub(super) fn z_install(&self, side: zfile::ZFile) -> bool {
        let installed = self.z.install(side);
        if installed {
            self.z_declined.store(0, AtomicOrdering::Relaxed);
        }
        installed
    }

    /// A read of this partition through the raw form while the hot-raw
    /// policy holds it there (`Options::zpages_hot_raw`): counted once in
    /// sixteen per thread on the segment's own word, as a form file counts
    /// its opens (`zfile::ZFile::opens16`). Every other raw read pays a
    /// byte's load and a branch here.
    #[inline]
    pub(super) fn hot_read(&self) {
        if self.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_HOT_RAW {
            self.hot_read_counted(0);
        }
    }

    /// `hot_read` for a scan of `n` records, counted as the groups the form
    /// file's walk of them would open, since the policy holds a raw
    /// partition's reads against the form files' opens: a covered scan of a
    /// hundred records opens seven groups and counted seven, the same scan
    /// of a raw partition counted one, and a raw partition under the scans
    /// read a fifth as hot as the partitions beside it that the policy had
    /// released it for being hotter than.
    #[inline]
    pub(super) fn hot_scan(&self, n: usize) {
        if self.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_HOT_RAW {
            self.hot_read_counted(n);
        }
    }

    #[inline(never)]
    pub(super) fn hot_read_counted(&self, scanned: usize) {
        thread_local! {
            static TICK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        let due = TICK.with(|t| {
            let v = t.get().wrapping_add(1);
            t.set(v);
            v % 16 == 0
        });
        if due {
            let groups = if scanned == 0 {
                1
            } else {
                let keys = self.blob.keys().max(1) as u64;
                let per_record = (self.foot().1 / keys).max(1);
                1 + scanned as u64 * per_record / zpages::ZGROUP_BYTES as u64
            };
            self.hot_reads16.fetch_add(groups, AtomicOrdering::Relaxed);
        }
    }

    /// The bytes this partition's raw form holds in the page cache while it
    /// serves: the hash region, the record region and the ordered index,
    /// what a release under the hot-raw policy charges the budget with.
    pub(super) fn raw_bytes(&self) -> u64 {
        let (h, r) = self.foot();
        h.saturating_add(r).saturating_add(self.ord.file_bytes())
    }

    /// The two populations a raw point read of this partition touches one
    /// page of each, bytes (`zselect::model_raw`): the hash region, which
    /// every read probes, and the record region, which every read lands in.
    /// Not the index section: the record region lies inside it for a record
    /// whose value is inline, so a section-sized hash population counts the
    /// records twice, and did, for as long as the controller shipped
    /// (`tests/zpages.rs`, the model's populations). Read through the form
    /// file's door, since it is a fact of the file and not a touch of its
    /// records: both are words of the section's header, the same however
    /// the reader holds the section.
    pub(super) fn foot(&self) -> (u64, u64) {
        let raw = self.blob.for_zfile();
        (
            raw.hash_region_bytes() as u64,
            raw.record_region_bytes() as u64,
        )
    }

    /// The segment's file, bytes of plaintext: what a cache that holds the
    /// file whole holds of it.
    pub(super) fn file_bytes(&self) -> u64 {
        crate::bytes::Bytes::len(self.blob.for_zfile().source())
    }

    /// The share of `len` bytes at `at` of the segment's file a read would
    /// find in memory now (`Bytes::resident_share`).
    pub(super) fn file_resident(&self, at: u64, len: usize) -> f64 {
        crate::bytes::Bytes::resident_share(self.blob.for_zfile().source(), at, len).unwrap_or(0.0)
    }

    /// The share of the record region a read would find in memory now,
    /// asked of the segment's source (`Bytes::resident_share`): whether a
    /// build would read the records from memory or from the device. For a
    /// mapped file the share of its pages the page cache holds; for a file
    /// read through the store's cache, of its chunks the cache holds or the
    /// kernel's holds the ciphertext of.
    pub(super) fn records_resident(&self) -> f64 {
        let raw = self.blob.for_zfile();
        raw.record_region_place()
            .and_then(|(off, len)| crate::bytes::Bytes::resident_share(raw.source(), off, len))
            .unwrap_or(0.0)
    }

    /// Whether the key section is read by the piece on its checks: from an
    /// open under `KeyCheck::AtFirstRead` until the segment's return to the
    /// plain mapping (`Maint::key_check_step`), a section whose every piece
    /// the open itself verified included.
    pub(super) fn on_key_checks(&self) -> bool {
        self.lazy.as_ref().is_some_and(|l| l.keys.is_some())
    }

    /// The record region's place in the segment's file, where the file is
    /// one the directory holds under its name and its descriptor is what a
    /// drop of its page cache is given: a reader that holds its section
    /// whole. `None` for a reader by the piece, whose file is read through
    /// the store's cache and is dropped and asked for through its source.
    pub(super) fn records_by_descriptor(&self) -> Option<(u64, u64)> {
        let raw = self.blob.for_zfile();
        match raw.records()? {
            crate::blob::Records::Whole(..) => {
                raw.record_region_place().map(|(at, len)| (at, len as u64))
            }
            crate::blob::Records::Pieces(..) => None,
        }
    }

    /// The raw form, for a read of the records on purpose (`SegBlob`):
    /// counted while a form file is installed, under debug assertions, so
    /// that a test can hold a covered partition's reads to the form file.
    #[inline]
    pub(super) fn raw(&self) -> &Blob<MmapBytes> {
        #[cfg(all(debug_assertions, feature = "testing"))]
        if self.z.get().is_some() {
            self.raw_touches.fetch_add(1, AtomicOrdering::Relaxed);
        }
        &self.blob.0
    }

    /// Cheap ordered key walk: O(extents), no block touched. Every
    /// record's key, a record with no value among them, since what is built
    /// of it -- an ordered index, a merge's slicing -- is built of the
    /// segment's records (`Blob::for_each_record_key`); a scan's count
    /// passes such a record over.
    pub(super) fn for_each_key(
        blob: &Blob<MmapBytes>,
        walk: Walk,
        f: impl FnMut(&[u8]),
    ) -> Result<()> {
        walk.note(blob);
        blob.for_each_record_key(f)
            .map_err(|e| vault::context(e, "segment key walk"))?;
        Ok(())
    }

    /// `random` is what the *store* gives a segment opened now
    /// (`Reader::opens_random`), not the option alone: one from a seal or a
    /// merge is left the kernel's advice while a fill stands, as the rest
    /// of the store is.
    /// `verify` is the store's own checksum option; a file written without
    /// block checksums says so and is read unverified whatever it says
    /// (`Blob::block_checksums`).
    /// `verify` reads the block checksums as blocks are read, and `row`
    /// says whether the key index's checksum row is read here, once.
    pub(super) fn open(
        home: Home<'_>,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        key_check: KeyCheck,
        damage: &std::sync::Arc<crate::flatindex::StoreChecks>,
    ) -> Result<Seg> {
        match key_check {
            KeyCheck::AtFirstRead => {
                Seg::open_first_read(home, name, random, advise_ord, verify, damage, None)
            }
            k => {
                let mut seg = Seg::open_full(
                    home,
                    name,
                    random,
                    advise_ord,
                    verify,
                    if k == KeyCheck::AtOpen {
                        KeyRow::Verify
                    } else {
                        KeyRow::Unread
                    },
                    None,
                )?;
                if k == KeyCheck::Never {
                    seg.lazy = Some(Box::new(SegLazy::unverified()));
                }
                Ok(seg)
            }
        }
    }

    /// How a form build holds this segment's key section to its checksum
    /// row before it copies the records (`zfile::KeyVerify`): through the
    /// segment's own checks while pieces are left to them, and through the
    /// ones it keeps for its builds where nothing else checks it, so that
    /// what is verified is not hashed again; not at all where its open
    /// verified it, its writer handed it, or its checks verified every
    /// piece.
    pub(super) fn build_verify(
        &self,
        store: &std::sync::Arc<crate::flatindex::StoreChecks>,
    ) -> zfile::KeyVerify {
        match self.lazy.as_ref().and_then(|l| l.keys.as_ref()) {
            Some(checks) if !checks.all() => zfile::KeyVerify::Through(checks.clone()),
            Some(_) => zfile::KeyVerify::No,
            None => match self.lazy.as_deref() {
                Some(l) if l.unverified => {
                    let checks = l.build_checks.get_or_init(|| {
                        let c = self.blob.for_zfile().key_piece_checks().unwrap_or_else(|| {
                            // No checksum row: no piece to verify.
                            crate::flatindex::PieceChecks::new(0, 0, 0)
                        });
                        c.keep_for(store.clone(), &self.name);
                        std::sync::Arc::new(c)
                    });
                    zfile::KeyVerify::Through(checks.clone())
                }
                _ => zfile::KeyVerify::No,
            },
        }
    }

    /// `open` for a segment this process has just written and synced:
    /// the key section's checksum row is not verified, and the Bloom and
    /// the tombstone flag come from the writer (`facts`) where it has
    /// them, so no record is walked at the landing.
    pub(super) fn open_landed(
        home: Home<'_>,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        facts: Option<(BlockedBloom, Tombs)>,
    ) -> Result<Seg> {
        Seg::open_full(home, name, random, advise_ord, verify, KeyRow::Known, facts)
    }

    /// `open_landed` for a segment in its place whose sync is still running:
    /// its ordered index has its name only once synced (`sync_landing`), and
    /// stands under its temp name before.
    pub(super) fn open_landing(
        home: Home<'_>,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        facts: Option<(BlockedBloom, Tombs)>,
    ) -> Result<Seg> {
        Seg::open_full(
            home,
            name,
            random,
            advise_ord,
            verify,
            KeyRow::Landing,
            facts,
        )
    }

    /// `open_landing`, the segment and its ordered index each lent from a
    /// copy in memory until their syncs have answered (`Seg::file_back`),
    /// where a copy can be had and is what was written; from its file, as
    /// `open_landing` has it, where not (`Seg::copied`).
    #[cold]
    #[inline(never)]
    pub(super) fn open_copied(
        home: Home<'_>,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        facts: Option<(BlockedBloom, Tombs)>,
        blocks_sum: Option<u32>,
    ) -> Result<Seg> {
        let row = KeyRow::Copied(blocks_sum);
        Seg::open_full(home, name, random, advise_ord, verify, row, facts)
    }

    /// Whether the segment and its ordered index are both lent from memory
    /// still: nothing a reader is handed of it then rests on a sync.
    pub(super) fn copied(&self) -> bool {
        let ord = self.ord.source();
        self.blob.source().copied() && (ord.copied() || ord.no_file())
    }

    /// `charge`, of both copies, kept for as long as the segment's stands:
    /// the index's goes ahead of it (`file_back`).
    pub(super) fn charge_copies(&self, charge: &std::sync::Arc<dyn crate::bytes::MapHeld>) {
        self.blob.source().charge_copy(charge);
    }

    /// The files put in their copies' places: once their syncs have both
    /// answered `Ok` (`MmapBytes::file_back`).
    pub(super) fn file_back(&self) {
        self.ord.source().file_back();
        self.blob.source().file_back();
    }

    /// Segment `name` lent from a copy of its file in memory, every byte of
    /// it a read is handed held to the file's checksums, and where it keeps
    /// none of its blocks to the writer's, `blocks_sum`. `None` where no
    /// copy was made or one does not hold: the file's pages may be gone
    /// already, dropped at a write of the kernel's own that failed, and what
    /// was read back is then the device's.
    #[cold]
    #[inline(never)]
    pub(super) fn map_copied(
        dir: &Path,
        name: &str,
        verify: bool,
        blocks_sum: Option<u32>,
    ) -> Option<Blob<MmapBytes>> {
        let src = vault::map_copied(&dir.join(name)).ok()?;
        if !src.copied() {
            return None;
        }
        let opts = crate::blob::BlobOptions {
            verify_checksums: verify,
            verify_index: true,
            ..Default::default()
        };
        Blob::open_with(src, opts)
            .ok()
            .filter(|b| b.blocks_hold(blocks_sum))
    }

    /// What an open of segment `name` that failed with `e` answers. Under
    /// a cipher a chunk that failed its tag reads as bytes that are not
    /// there, and the reader's complaint about what it then found is not
    /// the cause: the cache's failure is answered first (`vault::check`),
    /// and the segment is named by its label (`vault::shown`), since its
    /// own name carries its fences.
    #[cold]
    #[inline(never)]
    pub(super) fn refused(dir: &Path, name: &str, e: std::io::Error) -> std::io::Error {
        if let Err(failed) = vault::check(dir) {
            return failed;
        }
        // Of its kind: a segment refused as a newer writer's
        // (`ErrorKind::Unsupported`, its superblock's flags) is not one
        // refused as damaged.
        vault::reworded(&e, format!("segment {}: {e}", vault::shown(dir, name)))
    }

    /// Whether segment `name`, which a slot names, reads as one: mapped, its
    /// superblock and its key section's checksum row held, its first and last
    /// keys in the range its name gives, and nothing written, its ordered
    /// index not asked for. The row is held where the open holds it and,
    /// `removes`, where a read would, what is about to go being the one other
    /// copy; whether it was is the answer. It is held under every check where
    /// the open writes an older version's slots anew (`upgrade`): one of them
    /// may be the one other way to the records, and the older version's ordered
    /// indexes are composed again, which verifies the row behind the slots.
    ///
    /// `whole`, of a segment that may hold the records of a file about to go
    /// (`Db::may_hold`), or that an older version's slot about to be written
    /// over leads to another way (`Db::older_log_reaches`), every byte a read
    /// could need is read, and how many is the answer beside: its value
    /// blocks, and under a cipher the whole file, whose check is its chunks'
    /// tags and is left to the reads otherwise (`Bytes::authenticated`).
    /// `rest` is called between the reads for the thread's hold on the cache.
    /// Not under `KeyCheck::Never`.
    ///
    /// And no segment passes while the store's cache keeps a failure
    /// (`vault::check`): a read may take what it was not lent for what is not
    /// there.
    #[cold]
    #[inline(never)]
    pub(super) fn check(
        dir: &Path,
        name: &str,
        opts: &Options,
        (removes, upgrade, whole): (bool, bool, bool),
        rest: &dyn Fn(),
    ) -> Result<(bool, u64)> {
        let row = match opts.key_check {
            _ if upgrade => KeyRow::Verify,
            KeyCheck::AtFirstRead if !removes => KeyRow::Unread,
            KeyCheck::Never => KeyRow::Unread,
            _ => KeyRow::Verify,
        };
        let blob = Seg::map(dir, name, opts.segment.checksums, row)?;
        let whole = whole && opts.key_check != KeyCheck::Never;
        let read = match whole && row == KeyRow::Verify {
            true => blob
                .reads_whole(rest)
                .map_err(|e| Seg::refused(dir, name, e))?,
            false => 0,
        };
        let last = blob.keys().checked_sub(1);
        if last.is_some_and(|last| [0, last].iter().any(|&i| blob.key_at(i).is_none())) {
            // The checksums say where, if they were not asked.
            Seg::map(dir, name, opts.segment.checksums, KeyRow::Verify)?;
            let why = "its first or last key does not read";
            return Err(Seg::refused(dir, name, err(why)));
        }
        if !Db::holds_keys_of(dir, name, Db::name_fits)? {
            return Err(Seg::refused(dir, name, err(OUT_OF_RANGE)));
        }
        vault::check(dir)?;
        Ok((row == KeyRow::Verify, read))
    }

    /// Segment `name` mapped and its superblock read, `verify` and
    /// `row` as `open` has them.
    fn map(dir: &Path, name: &str, verify: bool, row: KeyRow) -> Result<Blob<MmapBytes>> {
        #[cfg(test)]
        KEY_ROWS_READ.with(|n| n.set(n.get() + u64::from(row == KeyRow::Verify)));
        let src = vault::map(dir.join(name)).map_err(|e| {
            // A manifest naming a segment that is not on disk is a damaged
            // store, not a missing file, and saying so is the difference
            // between a diagnosis and an ENOENT. Any other failure to map
            // it is the failure's own, of its kind.
            let shown = vault::shown(dir, name);
            if e.kind() == std::io::ErrorKind::NotFound {
                vault::damaged(
                    e,
                    &format!("the manifest names segment {shown}, which is not in the store"),
                )
            } else {
                vault::context(e, &format!("segment {shown}"))
            }
        })?;
        Blob::open_with(
            src,
            crate::blob::BlobOptions {
                verify_checksums: verify,
                verify_index: row == KeyRow::Verify,
                ..Default::default()
            },
        )
        .map_err(|e| Seg::refused(dir, name, std::io::Error::from(e)))
    }

    pub(super) fn open_full(
        home: Home<'_>,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        row: KeyRow,
        facts: Option<(BlockedBloom, Tombs)>,
    ) -> Result<Seg> {
        let dir = home.dir;
        let copy = match row {
            KeyRow::Copied(sum) => Seg::map_copied(dir, name, verify, sum),
            _ => None,
        };
        let blob = match copy {
            Some(blob) => blob,
            None => Seg::map(dir, name, verify, row)?,
        };
        let file_len = crate::bytes::Bytes::len(blob.source());
        // A plain segment opened while a fill stands, or by a store that
        // gives no advice, keeps the kernel's default, which reads around a
        // fault; a paged mapping's envelope is opened advised for reads far
        // apart (`pager::Back::open`), so it is given the default here
        // (`Bytes::advise_default`, nothing for a mapped file), and kept
        // for the envelope where a seal's segment is opened before it
        // has one (`pager::Paged::advise`). The open's own walks of the key
        // section -- an ordered
        // index's rebuild, a level-0 piece's walk for its facts -- read it
        // in order, and are read around a fault whatever the advice
        // (`Seg::read_around`).
        if random {
            blob.advise_random();
        } else {
            blob.advise_default();
        }
        let data = blob
            .payload_bytes()
            .unwrap_or(file_len / DATA_PER_FILE.1 * DATA_PER_FILE.0)
            .min(DATA_MOST);
        let oname = Db::ord_name_for(name).ok_or_else(|| err("segment name is malformed"))?;
        let first = blob.key_at(0);
        let last = blob
            .keys()
            .checked_sub(1)
            .and_then(|i| blob.key_at(i))
            .unwrap_or_default();
        // Before the ordered index, which an open that finds it to be of
        // other bytes writes again from these.
        if first.is_some_and(|first| !Db::name_fits(name, first, last)) {
            // Said of keys no checksum was asked of: those first, all of them
            // where the index is another file's too. Beside its own index, a
            // key whose piece is damaged says nothing of the file's range,
            // and the reads of that piece answer for it.
            if row != KeyRow::Verify {
                let own = key_row_crc(&blob)
                    .is_ok_and(|crc| home.open_ord(&oname, blob.keys(), crc).is_ok());
                if !own {
                    return Seg::open_full(
                        home,
                        name,
                        random,
                        advise_ord,
                        verify,
                        KeyRow::Verify,
                        facts,
                    );
                }
            }
            if row == KeyRow::Verify || !Db::holds_keys_of(dir, name, Db::name_fits)? {
                return Err(Seg::refused(dir, name, err(OUT_OF_RANGE)));
            }
        }
        let ends = (first.unwrap_or_default(), last);
        let found = Seg::open_ord(home, name, &oname, &blob, ends, random, row)
            .map_err(|e| Seg::refused(dir, name, e))?;
        // An index is written again from keys that have been verified alone:
        // out of a damaged key it would take the place of a good one, and
        // the segment be refused behind it.
        let Some((mut ord, ord_rebuilt)) = found else {
            let row = KeyRow::Verify;
            return Seg::open_full(home, name, random, advise_ord, verify, row, facts);
        };
        // The common prefix, once, off the first key, so a seek's prefix
        // check reads no record.
        let mut key0_len = 0u32;
        if let Some(first) = first {
            ord.learn_prefix(first);
            key0_len = first.len() as u32;
        }
        let last = last.into();
        // Taken from the POLICY, not from the phase the store is in. The
        // segment's advice follows the workload and `Db::advise` flips it;
        // the companion is binary-searched in either phase, so a segment
        // opened mid-scan -- by a seal or a merge, which pass
        // `advice_random.get()` -- would otherwise get an unadvised index
        // for the life of the store.
        if advise_ord {
            ord.advise_random();
        }
        let slot_ask = blob.slot_table().map_or([0, 0], |(a, m)| [a, m]);
        let key_hash = blob.key_hash().unwrap_or(flatindex::KeyHash::Fnv);
        // `pcs-` is a range-ALIGNED L0 piece: a seal split at the live
        // partition boundaries, and at the key section's limit where a
        // batch passes it, so it carries a fence like a partition and
        // overlaps only the pieces of its own range. That alignment is what
        // makes a merge O(range) instead of O(store).
        if let Some(rest) = name
            .strip_prefix("pcs-")
            .and_then(|r| r.strip_suffix(".sup"))
        {
            let f: Vec<&str> = rest.split('-').collect();
            if f.len() != 4 {
                return Err(err("aligned piece name is malformed"));
            }
            let lo = unhex(f[2]).ok_or_else(|| err("segment fence is malformed"))?;
            let hi = if f[3].is_empty() {
                None
            } else {
                Some(unhex(f[3]).ok_or_else(|| err("segment fence is malformed"))?)
            };
            // The first key against the fence the name gives, on the key
            // the prefix was learned from: no read of its own. An empty
            // fence is below every key, and no compare is made of it.
            let below_fence = !lo.is_empty() && first.is_some_and(|k| k < lo.as_slice());
            let (bloom, tombs) = match facts {
                Some(f) => f,
                None => {
                    Seg::read_around(&blob, random, || Seg::bloom_and_tombs(&blob, Walk::Facts))?
                }
            };
            let (tombs, dels) = (tombs.any, tombs.dels);
            return Ok(Seg {
                keyseq: KeySeq(blob.id()),
                blob: SegBlob(blob),
                #[cfg(feature = "testing")]
                raw_touches: AtomicU64::new(0),
                near: std::sync::atomic::AtomicBool::new(false),
                name: name.to_string(),
                ranks: IdCache::default(),
                bounds: IdCache::default(),
                level: 0,
                seq: Db::name_end_seq(name).unwrap_or(0),
                lo,
                hi,
                ord,
                ord_rebuilt,
                lazy: None,
                tombs,
                bare: dels > 0,
                dels,
                data,
                born: AtomicU64::new(0),
                left: std::sync::atomic::AtomicBool::new(false),
                z: zfile::ZCell::new(),
                hot_reads16: AtomicU64::new(0),
                z_declined: std::sync::atomic::AtomicU8::new(0),
                z_hot_asked: std::sync::atomic::AtomicU8::new(0),
                z_drop_noted: std::sync::atomic::AtomicBool::new(false),
                z_stride_no: std::sync::atomic::AtomicU8::new(0),
                key0_len,
                last,
                slot_ask,
                key_hash,
                bloom: Some(bloom),
                z_rebuilds: std::sync::atomic::AtomicU8::new(0),
                z_retry: std::sync::Mutex::new(None),
                z_backoff: AtomicU64::new(0),
                z_warmed: std::sync::atomic::AtomicBool::new(false),
                z_ahead_cold: std::sync::atomic::AtomicBool::new(false),
                heads: std::sync::Mutex::new(None),
                below_fence,
            });
        }
        if let Some(rest) = name
            .strip_prefix("par-")
            .and_then(|r| r.strip_suffix(".sup"))
        {
            // par-<id>-<endseq>-<lo hex>-<hi hex>: fences route this one,
            // so nothing is walked at open. The unbounded high fence is the
            // empty string.
            let f: Vec<&str> = rest.split('-').collect();
            if f.len() != 4 {
                return Err(err("partitioned segment name is malformed"));
            }
            let lo = unhex(f[2]).ok_or_else(|| err("segment fence is malformed"))?;
            let hi = if f[3].is_empty() {
                None
            } else {
                Some(unhex(f[3]).ok_or_else(|| err("segment fence is malformed"))?)
            };
            return Ok(Seg {
                keyseq: KeySeq(blob.id()),
                blob: SegBlob(blob),
                #[cfg(feature = "testing")]
                raw_touches: AtomicU64::new(0),
                near: std::sync::atomic::AtomicBool::new(false),
                name: name.to_string(),
                ranks: IdCache::default(),
                bounds: IdCache::default(),
                level: 1,
                seq: Db::name_end_seq(name).unwrap_or(0),
                lo,
                hi,
                ord,
                ord_rebuilt,
                lazy: None,
                tombs: false,
                bare: false,
                dels: 0,
                data,
                born: AtomicU64::new(0),
                left: std::sync::atomic::AtomicBool::new(false),
                z: zfile::ZCell::new(),
                hot_reads16: AtomicU64::new(0),
                z_declined: std::sync::atomic::AtomicU8::new(0),
                z_hot_asked: std::sync::atomic::AtomicU8::new(0),
                z_drop_noted: std::sync::atomic::AtomicBool::new(false),
                z_stride_no: std::sync::atomic::AtomicU8::new(0),
                key0_len,
                last,
                slot_ask,
                key_hash,
                bloom: None,
                z_rebuilds: std::sync::atomic::AtomicU8::new(0),
                z_retry: std::sync::Mutex::new(None),
                z_backoff: AtomicU64::new(0),
                z_warmed: std::sync::atomic::AtomicBool::new(false),
                z_ahead_cold: std::sync::atomic::AtomicBool::new(false),
                heads: std::sync::Mutex::new(None),
                below_fence: false,
            });
        }
        // L0: the Bloom from the writer where it had the keys' hashes, and
        // otherwise by walking the segment's keys. That walk is O(keys)
        // and it is affordable for exactly one reason -- L0 is bounded at
        // `l0_trigger` segments of at most `seal_bytes` each, so this cost
        // is bounded where the level below it is not.
        let (bloom, tombs) = match facts {
            Some(f) => f,
            None => Seg::read_around(&blob, random, || Seg::bloom_and_tombs(&blob, Walk::Facts))?,
        };
        let (tombs, dels) = (tombs.any, tombs.dels);
        Ok(Seg {
            keyseq: KeySeq(blob.id()),
            blob: SegBlob(blob),
            #[cfg(feature = "testing")]
            raw_touches: AtomicU64::new(0),
            near: std::sync::atomic::AtomicBool::new(false),
            name: name.to_string(),
            ranks: IdCache::default(),
            bounds: IdCache::default(),
            level: 0,
            seq: Db::name_end_seq(name).unwrap_or(0),
            lo: Vec::new(),
            hi: None,
            ord,
            ord_rebuilt,
            lazy: None,
            tombs,
            bare: dels > 0,
            dels,
            data,
            born: AtomicU64::new(0),
            left: std::sync::atomic::AtomicBool::new(false),
            z: zfile::ZCell::new(),
            hot_reads16: AtomicU64::new(0),
            z_declined: std::sync::atomic::AtomicU8::new(0),
            z_hot_asked: std::sync::atomic::AtomicU8::new(0),
            z_drop_noted: std::sync::atomic::AtomicBool::new(false),
            z_stride_no: std::sync::atomic::AtomicU8::new(0),
            key0_len,
            last,
            slot_ask,
            key_hash,
            bloom: Some(bloom),
            z_rebuilds: std::sync::atomic::AtomicU8::new(0),
            z_retry: std::sync::Mutex::new(None),
            z_backoff: AtomicU64::new(0),
            z_warmed: std::sync::atomic::AtomicBool::new(false),
            z_ahead_cold: std::sync::atomic::AtomicBool::new(false),
            heads: std::sync::Mutex::new(None),
            below_fence: false,
        })
    }

    /// This segment with its checks behind it: every piece of its key
    /// section verified (`SegLazy::keys`), it reads the plain mapping under
    /// it (`Blob::plain`) and is otherwise the segment it was, over the same
    /// file, the same mapping and the same identity. Nothing is opened or
    /// read, so nothing a read, a build or a drop did to the segment is done
    /// again or forgotten. `None` where there is no mapped file under it.
    /// For the segment work's thread, which is the one that takes a form
    /// file or a heads' copy out of a segment.
    pub(super) fn returned(&self) -> Option<Seg> {
        // Taken apart by name, so that a field added does not compile until
        // it is said here to be carried, made again or dropped.
        let Seg {
            blob,
            keyseq,
            #[cfg(feature = "testing")]
                raw_touches: _,
            // Handed over past the publish, with the list it is on
            // (`Maint::advice_follows`).
            near: _,
            // The returned one's publish says it.
            born: _,
            left: _,
            name,
            ranks,
            bounds,
            level,
            seq,
            // Where its open left it and not its name's: a piece laid below
            // its name's low fence was widened to where its keys lie
            // (`Db::widen_below_fence`).
            lo,
            hi,
            bloom,
            ord,
            ord_rebuilt,
            // Dropped: every piece is verified, so nothing is left to a
            // read, and a build verifies nothing (`Seg::build_verify`).
            lazy: _,
            tombs,
            bare,
            dels,
            // Read through the checks at the open, and so kept.
            last,
            data,
            z: _,
            z_declined: _,
            z_hot_asked: _,
            z_drop_noted: _,
            z_stride_no: _,
            key0_len,
            below_fence,
            slot_ask,
            key_hash,
            hot_reads16: _,
            z_rebuilds: _,
            z_retry: _,
            z_backoff: _,
            z_warmed: _,
            z_ahead_cold: _,
            heads: _,
        } = self;
        let mut seg = Seg {
            blob: SegBlob(blob.0.plain()?),
            keyseq: *keyseq,
            #[cfg(feature = "testing")]
            raw_touches: AtomicU64::new(0),
            near: Default::default(),
            born: AtomicU64::new(0),
            left: std::sync::atomic::AtomicBool::new(false),
            name: name.clone(),
            ranks: ranks.again(),
            bounds: bounds.again(),
            level: *level,
            seq: *seq,
            lo: lo.clone(),
            hi: hi.clone(),
            bloom: bloom.clone(),
            ord: ord.again()?,
            ord_rebuilt: *ord_rebuilt,
            lazy: None,
            tombs: *tombs,
            bare: *bare,
            dels: *dels,
            last: last.clone(),
            data: *data,
            // Below, with everything else the two routes carry.
            z: zfile::ZCell::new(),
            z_declined: Default::default(),
            z_hot_asked: Default::default(),
            z_drop_noted: Default::default(),
            z_stride_no: Default::default(),
            key0_len: *key0_len,
            below_fence: *below_fence,
            slot_ask: *slot_ask,
            key_hash: *key_hash,
            hot_reads16: Default::default(),
            z_rebuilds: Default::default(),
            z_retry: Default::default(),
            z_backoff: Default::default(),
            z_warmed: Default::default(),
            z_ahead_cold: Default::default(),
            heads: Default::default(),
        };
        seg.take_over(self);
        Some(seg)
    }

    /// What the store has decided, counted and attached for `old`, taken
    /// over by this segment, which replaces it over the same bytes: the
    /// segment returned to the plain mapping (`returned`) and a promotion's
    /// re-open under its new name (`Maint::apply_promotion`). The form file
    /// and the heads' copy are the ones `old` holds, each counted once more,
    /// since `old` stands until its last reader has left. A read still
    /// counted on `old` after this is not on this one: the heat is a
    /// sample's, and those reads are the ones in flight at the publish.
    pub(super) fn take_over(&mut self, old: &Seg) {
        let Seg {
            z,
            z_declined,
            z_hot_asked,
            z_drop_noted,
            z_stride_no,
            hot_reads16,
            z_rebuilds,
            z_retry,
            z_backoff,
            z_warmed,
            z_ahead_cold,
            heads,
            #[cfg(feature = "testing")]
            raw_touches,
            // The file's own, its name's and its open's, which each caller
            // answers for.
            blob: _,
            keyseq: _,
            near: _,
            name: _,
            ranks: _,
            bounds: _,
            level: _,
            seq: _,
            lo: _,
            hi: _,
            bloom: _,
            ord: _,
            ord_rebuilt: _,
            lazy: _,
            tombs: _,
            bare: _,
            dels: _,
            last: _,
            data: _,
            key0_len: _,
            below_fence: _,
            slot_ask: _,
            // Its publish says it.
            born: _,
            left: _,
            key_hash: _,
        } = old;
        let byte = |b: &std::sync::atomic::AtomicU8| {
            std::sync::atomic::AtomicU8::new(b.load(AtomicOrdering::Relaxed))
        };
        let word = |w: &AtomicU64| AtomicU64::new(w.load(AtomicOrdering::Relaxed));
        let flag = |f: &std::sync::atomic::AtomicBool| {
            std::sync::atomic::AtomicBool::new(f.load(AtomicOrdering::Acquire))
        };
        self.z = z.share();
        self.z_declined = byte(z_declined);
        self.z_hot_asked = byte(z_hot_asked);
        self.z_drop_noted = flag(z_drop_noted);
        self.z_stride_no = byte(z_stride_no);
        self.hot_reads16 = word(hot_reads16);
        self.z_rebuilds = byte(z_rebuilds);
        self.z_retry = std::sync::Mutex::new(*z_retry.lock().unwrap_or_else(|e| e.into_inner()));
        self.z_backoff = word(z_backoff);
        self.z_warmed = flag(z_warmed);
        self.z_ahead_cold = flag(z_ahead_cold);
        #[cfg(feature = "testing")]
        {
            self.raw_touches = word(raw_touches);
        }
        let held = heads.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(buf) = &held {
            // SAFETY: a copy of the heads of these same bytes, whole since
            // `own_heads` made it, and held by this segment as `old` holds
            // it, to be given up through the epoch (`disown_heads`).
            unsafe { self.ord.set_heads(buf.p) };
        }
        self.heads = std::sync::Mutex::new(held);
    }

    /// A failed form file build scheduled for another try: after the
    /// segment's backoff, which starts at `base_ms` and doubles at each
    /// failure up to an hour.
    pub(super) fn z_schedule_retry(&self, base_ms: u64) {
        let cur = self.z_backoff.load(AtomicOrdering::Relaxed);
        let ms = if cur == 0 { base_ms } else { cur };
        *self.z_retry.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(ms));
        self.z_backoff.store(
            ms.saturating_mul(2).min(3_600_000).max(base_ms),
            AtomicOrdering::Relaxed,
        );
    }

    /// Whether a build that failed may be tried again now.
    pub(super) fn z_retry_due(&self) -> bool {
        self.z_retry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|t| std::time::Instant::now() >= t)
    }

    /// The segment's ordered index, mapped, and whether it had to be
    /// rebuilt: an index missing, damaged, describing another segment, of a
    /// prefix that is not its `(first_key, last_key)`'s (`of_ends`) or
    /// named unsynced -- what a power cut before the name was durable
    /// leaves, an orphan a crashed merge left under an id handed out again,
    /// or an older release's (`ordindex::SOURCE_SYNCED`) -- is composed again from the
    /// segment's keys exactly as its writer composed it, written synced
    /// under its name, and mapped. The walk is one pass over the key
    /// section, on an open after a crash and nowhere else. Where there is no
    /// room to write it, the open goes on over the index in memory, and the
    /// next one composes it again. `None`, with nothing written, where it is
    /// to be composed and `known` says that nobody verified the keys (`Unread`, `Reopened`).
    pub(super) fn open_ord(
        home: Home<'_>,
        name: &str,
        oname: &str,
        blob: &Blob<MmapBytes>,
        (first_key, last_key): (&[u8], &[u8]),
        random: bool,
        known: KeyRow,
    ) -> Result<Option<(crate::ordindex::OrdIndex, bool)>> {
        let path = home.dir.join(oname);
        let row = key_row_crc(blob)?;
        let whose = |ord: crate::ordindex::OrdIndex| match known {
            KeyRow::Reopened => Ok(ord),
            _ => ord.of_ends(first_key, last_key),
        };
        let at = |p: &Path| {
            let open = match known {
                KeyRow::Copied(_) => crate::ordindex::OrdIndex::open_copied,
                _ => crate::ordindex::OrdIndex::open_bound,
            };
            open(p, blob.keys(), row).and_then(whose)
        };
        // One in memory still first: the file its name may have is an older
        // one, which it was composed in place of. Then the temp name: the
        // seal's thread takes the one away as it gives the other.
        let owed = home.owed(oname).and_then(|m| {
            crate::ordindex::OrdIndex::open_owed(m, blob.keys(), row)
                .and_then(whose)
                .ok()
        });
        let found = match owed {
            Some(ord) => Ok(ord),
            None if matches!(known, KeyRow::Landing | KeyRow::Copied(_)) => {
                at(&home.dir.join(format!("{oname}.tmp"))).or_else(|_| at(&path))
            }
            None => at(&path),
        };
        let first = match found {
            Ok(ord) => return Ok(Some((ord, false))),
            // One the kernel has no mapping for is not read: to compose it
            // again would take more of what there is none of.
            Err(e) => match std::io::Error::from(e) {
                e if crate::error::raw_code(&e) == Some(libc::ENOMEM) => return Err(e),
                _ if matches!(known, KeyRow::Unread | KeyRow::Reopened) => return Ok(None),
                e => e,
            },
        };
        let b = Seg::read_around(blob, random, || Seg::ord_builder(blob, Walk::OrdRebuild))?;
        let bytes = b.finish_bound_in(row);
        if let Some(m) = home.owe(name, &bytes) {
            let ord = crate::ordindex::OrdIndex::open_owed(m, blob.keys(), row)?;
            return Ok(Some((ord, true)));
        }
        if !Seg::ord_written(home.dir, name, &bytes, |e| no_room(e).is_some())? {
            let ord = crate::ordindex::OrdIndex::open_in_memory(&bytes, blob.keys(), row)?;
            return Ok(Some((ord, true)));
        }
        let ord = crate::ordindex::OrdIndex::open_bound(&path, blob.keys(), row).map_err(|e| {
            vault::context(
                std::io::Error::from(e),
                &format!("ordered index rebuilt after `{first}` and refused again"),
            )
        })?;
        Ok(Some((ord, true)))
    }

    /// An index the store can do without written under its name
    /// (`write_ord`), or `false`, and nothing of it left, where that fails
    /// in a way that is `let_go`: for one an open writes, no room (`no_room`),
    /// since a file the store can do without refuses no store.
    #[cold]
    #[inline(never)]
    pub(super) fn ord_written(
        dir: &Path,
        name: &str,
        bytes: &[u8],
        let_go: impl FnOnce(&std::io::Error) -> bool,
    ) -> Result<bool> {
        match write_ord(dir, name, bytes) {
            Err(e) if let_go(&e) => {
                // Part of one is no index, and the room it takes is the
                // store's.
                if let Some(o) = Db::ord_name_for(name) {
                    let _ = vault::remove_file(dir.join(format!("{o}.tmp")));
                }
                Ok(false)
            }
            r => r.map(|()| true),
        }
    }

    /// The builder an open composes `blob`'s ordered index in again, every
    /// key of the segment pushed by a walk counted as `walk`.
    fn ord_builder(blob: &Blob<MmapBytes>, walk: Walk) -> Result<crate::ordindex::Builder> {
        let first = blob.key_at(0).map_or(0, |k| k.len());
        Seg::keys_within(blob.keys(), first, blob.record_region_bytes(), |push| {
            Seg::for_each_key(blob, walk, push)
        })
    }

    /// A builder of the `n` keys `walk` hands over, with room for them as if
    /// each were as long as the `first`, and for no more than the `records`
    /// bytes their records hold, each key being whole in its record: one
    /// long key ahead of a million short ones asks for the segment's size
    /// and not for the product. Keys that come to more than their records
    /// are records counted twice, a section forged under good checksums:
    /// none past that is kept, and the segment is refused.
    pub(super) fn keys_within(
        n: usize,
        first: usize,
        records: usize,
        walk: impl FnOnce(&mut dyn FnMut(&[u8])) -> Result<()>,
    ) -> Result<crate::ordindex::Builder> {
        let mut keys = KeysWithin::new(records);
        keys.b.reserve(n, n.saturating_mul(first).min(keys.room));
        walk(&mut |k| keys.push(k))?;
        let KeysWithin { b, bytes, room } = keys;
        if bytes > room {
            return Err(err(&format!(
                "the segment's keys come to {bytes} bytes and its records hold {records}: \
                 records that overlap"
            )));
        }
        Ok(b)
    }

    /// A level-0 piece's ordered index written again from its keys with the
    /// Bloom and tombstone flags its open walked for (`piece_facts`), so the
    /// next open under `KeyCheck::AtFirstRead` takes them from there: a new
    /// file renamed over the old, as an open's rebuild of an index is.
    ///
    /// Written behind the open where the store writes them so (`Home::owe`).
    /// Where there is no room to write it (`ord_written`) the next open walks
    /// for the facts again, and the index is handed back for this one.
    pub(super) fn write_facts(
        home: Home<'_>,
        name: &str,
        seg: &Seg,
    ) -> Result<Option<crate::ordindex::IndexBytes>> {
        let Some(bloom) = seg.bloom.as_ref() else {
            return Ok(None);
        };
        let blob = &seg.blob.0;
        let b = Seg::ord_builder(blob, Walk::WriteFacts)?;
        let tombs = Tombs {
            any: seg.tombs,
            dels: seg.dels,
        };
        let row = row_crc_in(blob);
        // Bound to the row as every index the store writes is
        // (`ordindex::SOURCE_AT`), or the open after refuses it.
        let ord =
            crate::ordindex::with_facts(b.finish_bound_in(row), &piece_facts(bloom, tombs, row));
        if home.owe(name, &ord).is_some() {
            return Ok(None);
        }
        let written = Seg::ord_written(home.dir, name, &ord, |e| no_room(e).is_some())?;
        Ok((!written).then_some(ord))
    }

    /// The ordered index taken again from its file, as the open takes it,
    /// once the open has written it again from this piece's keys
    /// (`write_facts`) over one it took that was another piece's: counted
    /// as rebuilt (`Db::ord_rebuilt`). From `unwritten` where there was no
    /// room for it, the file being the other piece's still.
    pub(super) fn retake_ord(
        &mut self,
        home: Home<'_>,
        name: &str,
        advise_ord: bool,
        unwritten: Option<crate::ordindex::IndexBytes>,
    ) -> Result<()> {
        let oname = Db::ord_name_for(name).ok_or_else(|| err("segment name is malformed"))?;
        let (keys, row) = (self.blob.0.keys(), key_row_crc(&self.blob.0)?);
        let mut ord = match unwritten {
            Some(b) => crate::ordindex::OrdIndex::open_in_memory(&b, keys, row)?,
            None => home.open_ord(&oname, keys, row)?,
        };
        if let Some(first) = self.blob.0.key_at(0) {
            ord.learn_prefix(first);
        }
        if advise_ord {
            ord.advise_random();
        }
        self.ord = ord;
        self.ord_rebuilt = true;
        Ok(())
    }

    /// `open` under `KeyCheck::AtFirstRead`: the segment opened with its key
    /// section unverified, then its reader made one that verifies a piece
    /// at the first read that touches it (`Blob::check_as_read`), the
    /// checks kept (`SegLazy`). What the open read of the section before
    /// that -- its first key, for the prefix -- is read again through the
    /// checks. A level-0 piece's Bloom and tombstone flags are taken from
    /// its ordered index (`ordindex::read_facts`, `stored_facts`), since
    /// their walk would read every key unverified; one whose index carries
    /// none that check out is opened verifying every piece, as
    /// `KeyCheck::AtOpen` opens it, and its index written again with the
    /// facts its open walked for (`write_facts`); a segment whose ordered
    /// index has to be composed again is opened verified for it. The ordered index itself is checked at the open, as every
    /// open checks it. Out of line of every other open.
    ///
    /// `damage` is where a failure of one of its pieces is kept for the
    /// store (`StoreChecks`), and `carried` the checks the same file's reader
    /// under another name made, a promotion's: taken over, what was
    /// verified and what failed under them stands.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_first_read(
        home: Home<'_>,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        damage: &std::sync::Arc<crate::flatindex::StoreChecks>,
        carried: Option<std::sync::Arc<crate::flatindex::PieceChecks>>,
    ) -> Result<Seg> {
        let dir = home.dir;
        // `misbound`: the index is another piece's, its heads with its
        // facts, and is written again from this piece's keys and taken
        // again, counted as rebuilt.
        // Opened as a segment outside a phase of point reads, and advised
        // random once the index's writing again has walked its keys in
        // order (`Walk`).
        let checked = |walked: bool, rebuilt: bool, misbound: bool| -> Result<Seg> {
            let mut seg =
                Seg::open_full(home, name, false, advise_ord, verify, KeyRow::Verify, None)?;
            seg.ord_rebuilt |= rebuilt;
            let mut unwritten = None;
            if walked {
                unwritten =
                    Seg::write_facts(home, name, &seg).map_err(|e| Seg::refused(dir, name, e))?;
            }
            let misbound = misbound && !seg.ord_rebuilt;
            // One the walk left in memory is the one that will be written,
            // and the segment reads that one.
            if misbound || walked && home.owes(name) {
                let rebuilt = seg.ord_rebuilt || misbound;
                seg.retake_ord(home, name, advise_ord, unwritten)
                    .map_err(|e| Seg::refused(dir, name, e))?;
                seg.ord_rebuilt = rebuilt;
            }
            if random {
                seg.blob.advise_random();
            }
            seg.lazy = Some(Box::new(SegLazy {
                keys: None,
                #[cfg(feature = "testing")]
                facts_walked: walked,
                no_return: Default::default(),
                heir: Default::default(),
                unverified: false,
                build_checks: Default::default(),
            }));
            Ok(seg)
        };
        let facts = if name.starts_with("par-") {
            None
        } else {
            let oname = Db::ord_name_for(name).ok_or_else(|| err("segment name is malformed"))?;
            match home
                .facts_of(&oname)
                .and_then(|(f, n)| stored_facts(&f, n).map(|f| (f, n)))
            {
                Some(f) => Some(f),
                None => return checked(true, false, false),
            }
        };
        let keys = facts.as_ref().map(|(_, n)| *n);
        let row = facts.as_ref().map(|((_, _, r), _)| *r);
        let mut seg = Seg::open_full(
            home,
            name,
            random,
            advise_ord,
            verify,
            KeyRow::Unread,
            facts.map(|((b, t, _), _)| (b, t)),
        )?;
        // A partition whose index was composed again was opened verified for
        // it, and has no facts to walk for.
        if seg.ord_rebuilt && keys.is_none() {
            seg.lazy = Some(Box::new(SegLazy::verified()));
            return Ok(seg);
        }
        // An index the open rebuilt from the piece's keys -- another
        // piece's by its count, or by the row it is bound to
        // (`ordindex::SOURCE_AT`), whose facts are that piece's as well --
        // carries no facts: the piece is opened again verified, walked for
        // its own, and its index written again with them, as for facts
        // that do not check out.
        if seg.ord_rebuilt || keys.is_some_and(|n| n != seg.blob.0.keys()) {
            drop(seg);
            return checked(true, true, false);
        }
        // Facts bound to another piece's checksum row are that piece's, and
        // so is the index that carries them: the piece is walked for its
        // own and its index written again from its keys, as for facts
        // that do not check out.
        if row.is_some_and(|r| r != u64::from(row_crc_in(&seg.blob.0))) {
            drop(seg);
            return checked(true, false, true);
        }
        let checks = seg
            .blob
            .0
            .check_as_read(
                crate::blob::BlobOptions {
                    verify_checksums: verify,
                    ..Default::default()
                },
                carried,
            )
            .map_err(|e| Seg::refused(dir, name, std::io::Error::from(e)))?;
        if let Some(c) = &checks {
            c.keep_for(damage.clone(), name);
        }
        if seg.blob.0.keys() > 0 {
            match seg.blob.0.key_at(0) {
                Some(first) if first.len() as u32 == seg.key0_len => {
                    seg.ord.learn_prefix(first);
                }
                _ => {
                    let why = match checks.as_ref().and_then(|c| c.failed()) {
                        Some(p) => format!("key index checksum mismatch in piece {p}"),
                        None => "its first key does not read".to_string(),
                    };
                    return Err(Seg::refused(dir, name, err(&why)));
                }
            }
            // The last key again too, through the checks: the store counts
            // its greatest key from it (`Seg::last`).
            match seg.blob.0.key_at(seg.blob.0.keys() - 1) {
                Some(last) => seg.last = last.into(),
                None => {
                    let why = match checks.as_ref().and_then(|c| c.failed()) {
                        Some(p) => format!("key index checksum mismatch in piece {p}"),
                        None => "its last key does not read".to_string(),
                    };
                    return Err(Seg::refused(dir, name, err(&why)));
                }
            }
        }
        seg.lazy = Some(Box::new(SegLazy {
            keys: checks,
            #[cfg(feature = "testing")]
            facts_walked: false,
            no_return: Default::default(),
            heir: Default::default(),
            unverified: false,
            build_checks: Default::default(),
        }));
        Ok(seg)
    }

    /// The Bloom for a level-0 piece, whether any of its extents carries
    /// the tombstone flag and whether any of its records holds no value:
    /// one walk of the key section for all three, which a piece pays for
    /// the Bloom anyway.
    pub(super) fn bloom_and_tombs(
        blob: &Blob<MmapBytes>,
        walk: Walk,
    ) -> Result<(BlockedBloom, Tombs)> {
        walk.note(blob);
        let mut bloom = BlockedBloom::with_capacity(blob.keys());
        let mut tombs = Tombs::default();
        // Keyed by the words the key index takes, so a read's word asks both.
        let kh = blob.key_hash().unwrap_or(flatindex::KeyHash::Fnv);
        for rank in 0..blob.keys() {
            let (k, exts) = blob.exts_at(rank).ok_or_else(|| blob.unread_record(rank))?;
            bloom.add_word(kh.hash(k).bits());
            // A record with no value is a delete's, which carries the flag:
            // only a flagged record is asked whether it holds one.
            if exts.iter().any(|e| e.is_tombstone()) {
                tombs.any = true;
                tombs.dels += usize::from(exts.iter().all(|e| e.records() == 0));
            }
        }
        Ok((bloom, tombs))
    }

    /// Whether this partition holds a record with no value, found by a walk
    /// of its records and kept in `bare`: for a partition a slot names
    /// without saying it holds none (`MANIFEST_CLEAN`), which a release
    /// from before the rule may have promoted from a piece holding a delete
    /// with nothing written after it.
    ///
    /// The walk reads the key section in order, so a segment opened in a
    /// phase of point reads (`random`) is read around a fault for it and
    /// advised random again after it, as its open's own walks are
    /// (`Seg::open_full`).
    pub(super) fn walk_bare(&mut self, random: bool) -> Result<bool> {
        let b = self.raw();
        let found = Seg::read_around(b, random, || -> Result<bool> {
            Walk::Bare.note(b);
            for rank in 0..b.keys() {
                let Some((_, exts)) = b.exts_at(rank) else {
                    return Err(self.walk_refused());
                };
                if exts.iter().all(|e| e.records() == 0) {
                    return Ok(true);
                }
            }
            Ok(false)
        })?;
        self.bare |= found;
        Ok(found)
    }

    /// The segment's least key, nothing where it holds none. A key that
    /// does not read is an error and never nothing, in this and in
    /// `last_key`: what the store publishes, names or appends by these
    /// takes a segment with no key for one that stands below no write, so
    /// a promotion over a partition taken for empty closes its fence below
    /// keys it holds.
    pub(super) fn first_key(&self) -> Result<Option<&[u8]>> {
        self.end_key(0)
    }

    /// The segment's greatest key, as `first_key`: an error where it no
    /// longer reads, and otherwise the key as it was learned (`Seg::last`),
    /// whatever the file has become since.
    pub(super) fn last_key(&self) -> Result<Option<&[u8]>> {
        Ok(self.end_key(self.last_rank())?.map(|_| &*self.last))
    }

    /// The greatest key read through the segment's checks and kept
    /// (`Seg::last`): for the open, which refuses one that does not read.
    pub(super) fn learn_last(&mut self) -> Result<()> {
        let last = self.end_key(self.last_rank())?.unwrap_or_default().into();
        self.last = last;
        Ok(())
    }

    fn last_rank(&self) -> usize {
        self.blob.keys().saturating_sub(1)
    }

    fn end_key(&self, rank: usize) -> Result<Option<&[u8]>> {
        if self.blob.keys() == 0 {
            return Ok(None);
        }
        match self.raw().key_at(rank) {
            Some(k) => Ok(Some(k)),
            None => Err(self.walk_refused()),
        }
    }

    /// `e`, met by `step` in this segment, with the two named: the segment
    /// by its file's name, and under a cipher by the kind and the id that
    /// begin it, since the rest carries keys.
    #[cold]
    #[inline(never)]
    pub(super) fn said(&self, step: &str, e: impl Into<std::io::Error>) -> std::io::Error {
        vault::context(e.into(), &format!("{step}, segment {}", self.shown()))
    }

    /// The name a message gives the segment. A segment is under a cipher
    /// where its source vouches for every byte it lends
    /// (`Bytes::authenticated`); one read through its own checks
    /// (`KeyCheck::AtFirstRead`) lends by the piece too, in the clear.
    #[cold]
    #[inline(never)]
    pub(super) fn shown(&self) -> &str {
        if !crate::bytes::Bytes::authenticated(self.blob.0.source()) {
            return &self.name;
        }
        let id_ends = self.name.match_indices('-').nth(1);
        &self.name[..id_ends.map_or(0, |(at, _)| at)]
    }

    /// A walk of the segment that gave fewer keys than it holds.
    #[cold]
    #[inline(never)]
    pub(super) fn stopped_short(&self) -> std::io::Error {
        err(&format!(
            "segment scan, segment {}: the walk stopped short of its key count",
            self.shown()
        ))
    }

    /// What a walk of the key section answers where a rank is not there:
    /// the store's damage where a piece the walk reached failed its check,
    /// as a read meeting it answers (`PieceChecks::failed_damage`), and
    /// otherwise the rank, of this segment, missing.
    #[cold]
    #[inline(never)]
    pub(super) fn walk_refused(&self) -> std::io::Error {
        let checks = self.lazy.as_ref().and_then(|l| l.keys.as_ref());
        match checks.and_then(|c| c.failed_damage()) {
            Some(why) => err(why),
            None => err(&format!(
                "segment {}: key walk: a rank the index does not have",
                self.name
            )),
        }
    }

    /// `walk`, a walk of `blob`'s key section in order, read around a
    /// fault: a segment advised for reads far apart (`random`) is advised
    /// normal for it and random again after. Under the random advice a
    /// recovered store's open under `KeyCheck::Never` read its level-0
    /// pieces for their facts a page a fault, 135,666 faults for 750 MB,
    /// where read around a fault it took 1,164 (`Walk`). Out of line of
    /// the open of a segment that walks nothing.
    #[cold]
    #[inline(never)]
    pub(super) fn read_around<T>(
        blob: &Blob<MmapBytes>,
        random: bool,
        walk: impl FnOnce() -> T,
    ) -> T {
        if random {
            blob.advise_normal();
        }
        let out = walk();
        if random {
            blob.advise_random();
        }
        out
    }

    /// Whether `key` sorts below this segment's lower fence. An open fence
    /// is the empty vector, and nothing is below it -- which the compare
    /// would also answer, at a price: `Vec::new()` holds a dangling
    /// non-null pointer, and glibc's memcmp reads through its left operand
    /// before it honours a zero length, so the compare costs a failed page
    /// walk every call, 81 ns measured against 2 ns on a real pointer.
    /// Every read that reaches the first partition or a level-0 piece was
    /// paying it, and so was every scan that started there.
    #[inline]
    pub(super) fn below_lo(&self, key: &[u8]) -> bool {
        !self.lo.is_empty() && key < self.lo.as_slice()
    }

    /// The scan's cursor into this segment: `from`, or the lower fence if
    /// that is higher. See `below_lo` for why the empty fence is not
    /// compared.
    #[inline]
    pub(super) fn cursor_from<'a>(&'a self, from: &'a [u8]) -> &'a [u8] {
        if !self.lo.is_empty() && self.lo.as_slice() > from {
            self.lo.as_slice()
        } else {
            from
        }
    }

    /// The block cache's blocks over this segment: one per `CACHE_BLOCK`
    /// records, and one for a partition with no record at all. A
    /// partition emptied by a merge keeps its range, and the memtables'
    /// and pieces' keys over that range are filed under its blocks:
    /// counted as none, the settle dropped every write resolved into it
    /// and the block scan walked past it, so a key written into the range
    /// was in no scan through the cache while the point read beside it,
    /// through the memtable, was right. Every table, bound and form over
    /// a partition is sized by this one count.
    #[inline]
    pub(super) fn blocks(&self) -> usize {
        self.blob.keys().div_ceil(CACHE_BLOCK).max(1)
    }

    /// Could this segment hold `key`? A fence answers exactly; a Bloom
    /// answers with false positives and never a false negative. The reads
    /// ask `covers` and `filter_may`, over the key's one word here
    /// (`SegWord`); this is the tests'.
    #[cfg(test)]
    #[inline]
    pub(super) fn may_hold(&self, key: &[u8]) -> bool {
        if self.below_lo(key) {
            return false;
        }
        if self.hi.as_ref().is_some_and(|h| key >= h.as_slice()) {
            return false;
        }
        self.bloom
            .as_ref()
            .is_none_or(|b| b.maybe_contains(&self.key_hash, key))
    }

    /// This segment's key index word for `key`, under the seed the
    /// segment carries, or FNV-1a's for a segment from before seeds: a
    /// table's word is its own (`Seed::table_hash`) and a file draws its
    /// seed when it is written, so no word a read took is a segment's. A
    /// call of its own, as `KeyWord::of` is, and one a read makes once a
    /// segment (`SegWord`).
    #[inline(never)]
    pub(super) fn word(&self, key: &[u8]) -> SegWord {
        SegWord {
            w: self.key_hash.hash(key),
            #[cfg(debug_assertions)]
            of: self.blob.id(),
        }
    }

    /// The bits of `w`, which is this segment's word and no other's: for
    /// this segment's filter, its slots and its lookup.
    #[inline(always)]
    pub(super) fn bits(&self, w: SegWord) -> flatindex::IndexHash {
        #[cfg(debug_assertions)]
        assert!(
            w.of == self.blob.id(),
            "a key's word under one segment's seed was handed to another segment"
        );
        w.w
    }

    /// Whether `key` lies within this segment's fences: what `may_hold`
    /// asks before the filter, with no word taken.
    #[inline(always)]
    pub(super) fn covers(&self, key: &[u8]) -> bool {
        !self.below_lo(key) && self.hi.as_ref().is_none_or(|h| key < h.as_slice())
    }

    /// Whether this segment's filter lets the key whose word here is `w`
    /// through; a segment without a filter lets every key through.
    #[inline(always)]
    pub(super) fn filter_may(&self, w: SegWord) -> bool {
        self.bloom
            .as_ref()
            .is_none_or(|b| b.maybe_contains_word(self.bits(w).bits()))
    }

    /// `may_hold` for a read that may never look the key up here, the
    /// partition of a read over every source: the fences alone where the
    /// segment has no filter, with no word taken; with a filter, by the
    /// word its ask takes, left in `word` for the lookup.
    #[inline(always)]
    pub(super) fn may_hold_lazy(&self, key: &[u8], word: &mut Option<SegWord>) -> bool {
        if !self.covers(key) {
            return false;
        }
        if self.bloom.is_none() {
            return true;
        }
        let w = self.word(key);
        *word = Some(w);
        self.filter_may(w)
    }

    /// A hint to fetch the lines a point read of the key whose word here
    /// is `w` will load first: the filter's block, where the segment has
    /// a filter, else the index's first hash slot. Nothing is read.
    #[inline(always)]
    pub(super) fn prefetch_probe(&self, w: SegWord) {
        match &self.bloom {
            Some(b) => b.prefetch_word(self.bits(w).bits()),
            None => self.prefetch_slot(w),
        }
    }

    /// A hint to fetch the line of the first hash slot a lookup of the
    /// key whose word here is `w` reads, by the address the open took
    /// (`slot_ask`); nothing is read, and nothing is asked of an index
    /// without a slot table.
    #[inline(always)]
    pub(super) fn prefetch_slot(&self, w: SegWord) {
        if let Some(a) = self.slot_addr(self.bits(w).bits()) {
            prefetch_lines(a as *const u8, crate::flatindex::SLOT_BYTES);
        }
    }

    /// The address of the first hash slot a lookup of the key whose word
    /// in this segment (`Seg::word`) is `w` reads, by the slot table the
    /// open took; `None` for an index without one.
    #[inline(always)]
    pub(super) fn slot_addr(&self, w: u64) -> Option<usize> {
        let [base, mask] = self.slot_ask;
        (base != 0)
            .then(|| base + crate::flatindex::first_slot(w, mask) * crate::flatindex::SLOT_BYTES)
    }

    /// Could this segment hold anything at or after `from`?
    #[inline]
    pub(super) fn may_reach(&self, from: &[u8]) -> bool {
        self.hi.as_ref().is_none_or(|h| from < h.as_slice())
    }
}

/// What a segment is replaced by itself over the same bytes keeps
/// (`Seg::take_over`), by each of the two ways it is: returned to the plain
/// mapping (`Seg::returned`) and opened again under a promotion's name
/// (`Maint::apply_promotion`).
#[cfg(test)]
mod taken_over_tests {
    use super::*;
    use std::sync::Arc;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = crate::scratch::path(&format!("taken-{name}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The segment work run by the writer's calls alone, no form file built,
    /// and partitions a load of three thousand keys leaves several of.
    fn opts() -> Options {
        Options {
            key_check: KeyCheck::AtFirstRead,
            publish_in_background: false,
            partition_bytes: Some(64 << 10),
            direct_puts: false,
            direct_ingest: false,
            zpages: ZPages::Off,
            ..Options::default()
        }
    }

    fn load(db: &mut Db, keys: std::ops::Range<u32>) {
        for k in keys {
            db.append(format!("key-{k:05}").as_bytes(), &[b'v'; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }

    /// Everything the store decides, counts or attaches for a segment after
    /// its open, but the form file: each a value apart from the one a
    /// segment opens with.
    fn mark(seg: &Seg, sh: &Shared) {
        seg.z_declined.store(3, AtomicOrdering::Relaxed);
        seg.z_hot_asked.store(1, AtomicOrdering::Relaxed);
        seg.z_drop_noted.store(true, AtomicOrdering::Release);
        seg.z_stride_no.store(5, AtomicOrdering::Relaxed);
        seg.hot_reads16.store(7, AtomicOrdering::Relaxed);
        seg.z_rebuilds.store(2, AtomicOrdering::Relaxed);
        *seg.z_retry.lock().unwrap() = Some(std::time::Instant::now());
        seg.z_backoff.store(11, AtomicOrdering::Relaxed);
        seg.z_warmed.store(true, AtomicOrdering::Release);
        seg.z_ahead_cold.store(true, AtomicOrdering::Release);
        assert!(seg.own_heads(sh), "premise: a copy of the heads made");
        #[cfg(feature = "testing")]
        seg.raw_touches.store(13, AtomicOrdering::Relaxed);
    }

    /// `new` holds what `mark` left on `old`, and the copy of the heads is
    /// the one `old` reads, which its index reads too.
    fn holds_the_marks(new: &Seg, old: &Seg) {
        let byte = |b: &std::sync::atomic::AtomicU8| b.load(AtomicOrdering::Relaxed);
        assert_eq!(byte(&new.z_declined), 3, "the decline");
        assert_eq!(byte(&new.z_hot_asked), 1, "the hot-raw policy's ask");
        assert!(
            new.z_drop_noted.load(AtomicOrdering::Acquire),
            "the drop owed"
        );
        assert_eq!(byte(&new.z_stride_no), 5, "the stride form's decline");
        assert_eq!(new.hot_reads16.load(AtomicOrdering::Relaxed), 7, "the heat");
        assert_eq!(byte(&new.z_rebuilds), 2, "the rebuilds counted");
        let retry = *old.z_retry.lock().unwrap();
        assert!(retry.is_some(), "premise: a retry marked");
        assert_eq!(*new.z_retry.lock().unwrap(), retry, "the retry's time");
        assert_eq!(new.z_backoff.load(AtomicOrdering::Relaxed), 11, "backoff");
        assert!(new.z_warmed.load(AtomicOrdering::Acquire), "the warm");
        assert!(
            new.z_ahead_cold.load(AtomicOrdering::Acquire),
            "found cold ahead"
        );
        #[cfg(feature = "testing")]
        assert_eq!(new.raw_touches.load(AtomicOrdering::Relaxed), 13);
        let (a, b) = (new.heads.lock().unwrap(), old.heads.lock().unwrap());
        let (a, b) = (a.as_ref().expect("the heads' copy"), b.as_ref().unwrap());
        assert!(Arc::ptr_eq(a, b), "the copy of the heads made once");
        assert!(new.ord.heads_owned(), "the index reads the copy");
    }

    /// A segment returned to the plain mapping is the segment it was: the
    /// same mapping under the same identity, so that whatever is cached by
    /// it is its own still, with its fences, facts and flags, what was
    /// computed for its blocks, and every mark the store left on it; and it
    /// is on no check.
    #[test]
    fn a_returned_segment_is_the_segment_it_was() {
        let d = scratch("returned");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        db.delete(b"key-00007");
        db.commit().unwrap();
        drop(db);
        // The log's writes sealed at the open into a piece with a delete,
        // over the partition.
        let db = Db::open(&d, opts()).unwrap();
        let _entered = db.entered();
        let old = db
            .segs()
            .iter()
            .find(|s| s.lazy.as_ref().is_some_and(|l| l.keys.is_some()))
            .expect("premise: a segment on its checks")
            .clone();
        mark(&old, &db.shared);
        old.ranks.put(41, Arc::new(vec![1]));
        old.bounds.put(43, Arc::new(vec![2]));
        // What an open finds of a segment and no segment here has: a fence
        // that is not its name's, and its flags.
        let mut was = old.returned().expect("a mapped segment");
        was.lo = b"a widened fence".to_vec();
        was.hi = Some(b"its other".to_vec());
        was.tombs = true;
        was.bare = true;
        was.ord_rebuilt = true;
        was.below_fence = true;
        let new = was.returned().expect("a plain segment again");
        assert_eq!(new.blob.id(), old.blob.id(), "the identity");
        assert_eq!(new.keyseq.0, old.keyseq.0, "the key sequence's");
        assert_eq!(new.name, old.name);
        assert_eq!(
            (new.level, new.seq, new.data),
            (old.level, old.seq, old.data)
        );
        assert_eq!((&new.lo, &new.hi), (&was.lo, &was.hi), "the fences");
        assert!(new.tombs && new.bare && new.ord_rebuilt && new.below_fence);
        assert_eq!(new.last, old.last, "the greatest key");
        assert!(!new.last.is_empty(), "premise: a segment with keys");
        assert_eq!(new.bloom.is_some(), old.bloom.is_some());
        assert_eq!(new.key0_len, old.key0_len);
        assert_eq!(new.slot_ask, old.slot_ask, "the same bytes at one address");
        assert_eq!(new.ranks.get(41).as_deref(), Some(&vec![1]));
        assert_eq!(new.bounds.get(43).as_deref(), Some(&vec![2]));
        assert!(new.lazy.is_none(), "on no check");
        holds_the_marks(&new, &old);
        drop(_entered);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A builder ahead that reaches its state after a return holds the one
    /// the return published, which is made of what the commit it was named
    /// is; one that reaches it after a publish that changed the pieces holds
    /// none (`Reader::pin_at`).
    #[test]
    fn a_builder_pins_past_a_return_and_not_past_a_landing() {
        let d = scratch("pin-at");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        drop(db);
        let mut db = Db::open(&d, opts()).unwrap();
        let mark = |db: &Db| {
            let _entered = db.entered();
            (db.state().gen, db.state().forms_gen)
        };
        let named = mark(&db);
        let (log, len, wm) = {
            let _entered = db.entered();
            db.commit_at()
        };
        let at = AtCommit {
            gen: named.1,
            wm,
            log,
            len,
        };
        let r = db.reader().unwrap();
        db.settle().unwrap();
        let returned = mark(&db);
        assert!(returned.0 > named.0, "premise: a return published");
        assert_eq!(returned.1, named.1, "what a form is made of moved");
        assert!(r.pin_at(&at), "refused over a return");
        r.release();
        db.append(b"key-00001x", b"more");
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert!(mark(&db).1 > named.1, "a landing left the mark");
        assert!(!r.pin_at(&at), "pinned over other pieces");
        // A merge lands no table: the pieces go and the partitions are new.
        let landed = mark(&db);
        assert!(db.levels().1 > 0, "premise: a piece to merge");
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels().1, 0, "premise: merged");
        assert!(mark(&db).1 > landed.1, "a merge left the mark");
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A return is counted before a reader can see it: with its publish held
    /// before the swap, the count says every segment and the store none.
    #[test]
    fn a_return_is_counted_before_it_is_seen() {
        let d = scratch("counted-first");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        drop(db);
        let held = Options {
            publish_in_background: false,
            ..opts()
        };
        let mut db = Db::open(&d, held).unwrap();
        let on_checks = db.segments_checked_as_read();
        assert!(on_checks > 0, "premise: opened on its checks");
        let shared = db.shared.clone();
        shared.kept_hold.fetch_or(1, AtomicOrdering::AcqRel);
        let seen = std::thread::spawn(move || {
            crate::bytes::wait_for("the return at its publish", || {
                shared.kept_holding.load(AtomicOrdering::Acquire) & 1 != 0
            });
            let counted = shared.key_returns[0].load(AtomicOrdering::Relaxed);
            shared.kept_hold.fetch_and(!1, AtomicOrdering::AcqRel);
            counted
        });
        db.settle().unwrap();
        assert_eq!(seen.join().unwrap(), on_checks);
        assert_eq!(db.segments_checked_as_read(), 0);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A segment of one piece, which its open verified whole as it read the
    /// first key, is returned to the plain mapping as one of more is: a
    /// settle leaves neither on its checks.
    #[test]
    fn a_segment_its_open_verified_whole_is_returned() {
        for (keys, pending) in [(1, false), (3000, true)] {
            let d = scratch(&format!("whole-{keys}"));
            let mut db = Db::create(&d, opts()).unwrap();
            load(&mut db, 0..keys);
            drop(db);
            let held = Options {
                publish_in_background: false,
                ..opts()
            };
            let mut db = Db::open(&d, held).unwrap();
            {
                let _entered = db.entered();
                assert!(!db.segs().is_empty(), "premise: a segment");
                assert!(
                    db.segs().iter().all(|s| s.lazy.is_some()),
                    "premise: opened on its checks"
                );
                let left = db.segs().iter().any(|s| {
                    let lazy = s.lazy.as_ref().and_then(|l| l.keys.as_ref());
                    lazy.is_some_and(|c| !c.all())
                });
                assert_eq!(left, pending, "premise: pieces left of {keys} keys");
            }
            db.settle().unwrap();
            {
                let _entered = db.entered();
                assert!(
                    db.segs().iter().all(|s| s.lazy.is_none()),
                    "{keys} keys: on its checks after a settle"
                );
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// The return reads the state it replaces inside an operation of its
    /// own: held between its load of the state and its use of it, with the
    /// writer publishing over that state and sweeping meanwhile, the state
    /// stands in the retire list and is not freed until the return is done.
    #[test]
    fn a_state_a_return_has_loaded_outlives_the_writers_publish_over_it() {
        let d = scratch("return-pinned");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        drop(db);
        let mut db = Db::open(&d, opts()).unwrap();
        // The segment work on a thread of its own, as in the background.
        let away = MaintHome::Away(MaintAway {
            tx: None,
            thread: None,
            handle: None,
        });
        let MaintHome::Here(mut maint) = std::mem::replace(&mut db.maint, away) else {
            unreachable!("premise: the segment work inline")
        };
        let shared = db.shared.clone();
        Db::set_hold_bit(&shared.kept_hold, 1, true);
        std::thread::scope(|s| {
            let step = s.spawn(|| {
                while !maint.key_check_step(std::time::Duration::from_secs(60)) {}
                maint
            });
            while shared.kept_holding.load(AtomicOrdering::Acquire) & 1 == 0 {
                assert!(!step.is_finished(), "premise: the return reached its hold");
                std::thread::yield_now();
            }
            {
                let _op = db.op();
                let table = db.mem().clone();
                let fresh = Arc::new(db.fresh_table().unwrap());
                assert!(
                    db.freeze_swap(&table, fresh),
                    "premise: the writer publishes"
                );
            }
            db.sweep_retired_states();
            if shared.retired.len() != 1 {
                // Let go, the return would read what was freed: said here,
                // and the process ended with it held.
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr(),
                    b"the state the return had loaded was freed under it\n",
                );
                std::process::exit(101);
            }
            Db::set_hold_bit(&shared.kept_hold, 1, false);
            db.maint = MaintHome::Here(step.join().unwrap());
        });
        let n = db.read_all(b"key-00000", |v| assert_eq!(v, [b'v'; 100]));
        assert_eq!(n.unwrap(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The segment work is not at rest while a segment is on checks a turn
    /// would verify or return, and is at rest again where what is left is on
    /// its checks for the open's life: a piece that failed, a return refused.
    #[test]
    fn the_segment_work_rests_only_with_no_checks_owed() {
        let d = scratch("checks-owed");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        drop(db);
        let rests = |db: &mut Db| {
            db.with_maint(|m| {
                // What a turn's other looks take before this one.
                m.idle_life = m.scan_life();
                m.run_spare_look();
                Ok(m.idle_now())
            })
            .unwrap()
        };
        let lazies = |db: &Db, f: &dyn Fn(&SegLazy)| {
            let _entered = db.entered();
            let on: Vec<_> = db.segs().iter().filter_map(|s| s.lazy.as_ref()).collect();
            assert!(!on.is_empty(), "premise: segments on their checks");
            on.iter().for_each(|l| f(l));
        };
        let at_open = Options {
            key_check: KeyCheck::AtOpen,
            ..opts()
        };
        let mut db = Db::open(&d, at_open).unwrap();
        assert!(rests(&mut db), "premise: a store on no check rests");
        drop(db);
        // Pieces left, then every piece verified and no segment returned.
        let mut db = Db::open(&d, opts()).unwrap();
        assert!(!rests(&mut db), "pieces left to verify");
        // Refused for the open's life.
        lazies(&db, &|l| l.no_return.store(true, AtomicOrdering::Relaxed));
        assert!(rests(&mut db), "no return left to make");
        // One of them owed again.
        lazies(&db, &|l| l.no_return.store(false, AtomicOrdering::Relaxed));
        assert!(!rests(&mut db));
        // A piece of each failed: read from bytes that are not the
        // section's.
        lazies(&db, &|l| {
            let checks = l.keys.as_ref().expect("premise: on its checks");
            let last = checks.pieces() - 1;
            assert!(!checks.is_verified(last), "premise: a piece left");
            assert!(!checks.ensure_piece(&[], last));
        });
        assert!(rests(&mut db), "nothing of a damaged section is owed");
        drop(db);
        // A segment that cannot be made again on the plain mapping is on its
        // checks for the open's life, alone: the others are returned.
        let mut db = Db::open(&d, opts()).unwrap();
        let on: Vec<_> = {
            let _entered = db.entered();
            db.segs()
                .iter()
                .filter(|s| s.lazy.is_some())
                .cloned()
                .collect()
        };
        assert!(on.len() > 1, "premise: several segments on their checks");
        let first = on[0].blob.id();
        let made = db
            .with_maint(|m| {
                let again = |s: &Seg| (s.blob.id() != first).then(|| s.returned()).flatten();
                Ok(m.key_check_return_as(&on, again))
            })
            .unwrap();
        assert!(made, "the others returned");
        lazies(&db, &|l| {
            assert!(
                l.no_return.load(AtomicOrdering::Relaxed),
                "a segment refused its return is owed one"
            );
        });
        assert!(rests(&mut db), "no return left to make");
        drop(on);
        drop(db);
        // The turns' own end: returned, then the route taken down.
        let mut db = Db::open(&d, opts()).unwrap();
        while db
            .with_maint(|m| Ok(m.key_check_step(KEY_CHECK_STEP)))
            .unwrap()
        {
            assert!(!rests(&mut db), "a turn is owed until the route is down");
        }
        assert!(rests(&mut db), "every segment returned");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A partition whose fence closes under a piece promoted above it is
    /// opened again under its new name with every mark the store left on
    /// it. What stands on its fences starts empty: the identity of its key
    /// sequence.
    #[test]
    fn a_partition_a_promotion_closes_keeps_what_was_decided_of_it() {
        let d = scratch("promoted");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        let old = last(&db);
        mark(&old, &db.shared);
        let before = db.promotions().0;
        load(&mut db, 3000..6000);
        assert!(db.promotions().0 > before, "premise: the piece promoted");
        let new = at(&db, &old);
        assert!(new.hi.is_some(), "premise: closed");
        assert_eq!(new.data, old.data, "premise: over the same records");
        holds_the_marks(&new, &old);
        assert_ne!(new.keyseq.0, old.keyseq.0, "another key sequence");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Form files built as soon as a partition is there, each held before
    /// it starts.
    fn building(o: Options) -> Options {
        Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            zpages_eager: true,
            zpages_hold_build: true,
            ..o
        }
    }

    /// The store's last partition: the one a promotion closes.
    fn last(db: &Db) -> Arc<Seg> {
        let _entered = db.entered();
        let seg = db.segs().iter().rfind(|s| s.level > 0);
        let seg = seg.expect("a partition").clone();
        assert!(seg.hi.is_none(), "premise: open above");
        seg
    }

    /// The partition of the store that starts where `old` does.
    fn at(db: &Db, old: &Seg) -> Arc<Seg> {
        let _entered = db.entered();
        at_state(db.segs(), old).clone()
    }

    fn at_state<'a>(segs: &'a [Arc<Seg>], old: &Seg) -> &'a Arc<Seg> {
        let seg = segs.iter().find(|s| s.level > 0 && s.lo == old.lo);
        seg.expect("the partition")
    }

    /// The build in flight, one told to fail (`Db::fail_next_zpage_build`),
    /// ends, and the failure is on the store's
    /// segment: its retry is set where the next look reads it.
    fn the_failure_is_the_live_segments(db: &mut Db, old: &Seg) {
        let live = at(db, old);
        assert!(!std::ptr::eq(&*live, old), "premise: replaced");
        db.hold_zpage_build(false);
        db.with_maint(|m| {
            let b = m.zbuild.take().expect("premise: a build in flight");
            assert!(live.z_retry.lock().unwrap().is_none(), "premise");
            m.z_collect(b);
            assert!(
                live.z_retry.lock().unwrap().is_some(),
                "the build's failure noted on a segment no longer the store's"
            );
            Ok(())
        })
        .unwrap();
    }

    /// A form file's build in flight as its segment is returned is the
    /// returned segment's from there on.
    #[test]
    fn a_build_in_flight_follows_a_returned_segment() {
        let d = scratch("build-returned");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        drop(db);
        let mut db = Db::open(&d, building(opts())).unwrap();
        db.fail_next_zpage_build();
        let old = db
            .with_maint(|m| {
                m.z_step();
                let b = m.zbuild.as_ref().expect("premise: a build in flight");
                let old = b.seg.clone();
                assert!(old.lazy.is_some(), "premise: of a segment on its checks");
                while m.key_check_step(std::time::Duration::from_secs(1)) {}
                Ok(old)
            })
            .unwrap();
        the_failure_is_the_live_segments(&mut db, &old);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// And one in flight as a promotion closes its partition is the
    /// partition's under its new name.
    #[test]
    fn a_build_in_flight_follows_a_partition_a_promotion_closes() {
        let d = scratch("build-promoted");
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, 0..3000);
        drop(db);
        let o = Options {
            key_check: KeyCheck::AtOpen,
            ..building(opts())
        };
        let mut db = Db::open(&d, o).unwrap();
        let old = last(&db);
        db.fail_next_zpage_build();
        db.with_maint(|m| {
            // Every partition but the last left to no build.
            for s in m.segs().iter().filter(|s| s.lo != old.lo) {
                s.z_declined.store(1, AtomicOrdering::Relaxed);
            }
            m.z_step();
            let b = m.zbuild.as_ref().expect("premise: a build in flight");
            assert!(Arc::ptr_eq(&b.seg, &old), "premise: of the last partition");
            Ok(())
        })
        .unwrap();
        let before = db.promotions().0;
        load(&mut db, 3000..6000);
        assert!(db.promotions().0 > before, "premise: the piece promoted");
        the_failure_is_the_live_segments(&mut db, &old);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A segment returned, and a partition a promotion closes, hold the form
    /// file the segment they replace holds, attached once: a page damage was
    /// found in is known to both, and its bytes are mapped once.
    #[test]
    fn the_form_file_moves_and_is_not_attached_again() {
        let d = scratch("form");
        let o = Options {
            zpages_hold_build: false,
            zpages_drop_raw: true,
            partition_bytes: Some(4 << 20),
            ..building(opts())
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        load(&mut db, 0..20_000);
        db.zpages_settle().unwrap();
        drop(db);
        let mut db = Db::open(&d, o).unwrap();
        let first = last(&db);
        let serving = |db: &Db| {
            let seg = at(db, &first);
            let z = seg.z.get().expect("a form file serving");
            (std::ptr::from_ref(z), seg.lazy.is_some(), seg.name.clone())
        };
        let (z, lazy, name) = serving(&db);
        assert!(lazy, "premise: on its checks, its form file attached");
        {
            let seg = at(&db, &first);
            let checks = seg.lazy.as_ref().and_then(|l| l.keys.clone()).unwrap();
            let (done, of) = (checks.verified(), checks.pieces() as u64);
            assert!(done * 4 < of, "premise: left to the check: {done} of {of}");
        }
        db.with_maint(|m| {
            while m.key_check_step(std::time::Duration::from_secs(1)) {}
            Ok(())
        })
        .unwrap();
        assert_eq!(serving(&db), (z, false, name.clone()), "returned");
        #[cfg(all(target_os = "linux", not(supdb_emulated)))]
        {
            let seg = at(&db, &first);
            let file = seg.blob.0.source();
            use crate::bytes::Bytes as _;
            let mapped = file.mapped_share(0, file.len() as usize);
            assert!(
                mapped.is_some_and(|m| m < 0.5),
                "raw pages the check read: {mapped:?}"
            );
        }
        at(&db, &first)
            .z_drop_noted
            .store(false, AtomicOrdering::Release);
        let before = db.promotions().0;
        load(&mut db, 20_000..23_000);
        assert!(db.promotions().0 > before, "premise: the piece promoted");
        let (now, _, closed) = serving(&db);
        assert_ne!(closed, name, "premise: closed under another name");
        assert_eq!(now, z, "the partition's form file through a promotion");
        #[cfg(all(target_os = "linux", not(supdb_emulated)))]
        {
            let mapped = at(&db, &first).ord.mapped_share();
            assert!(
                mapped.is_some_and(|m| m < 0.5),
                "raw pages the open read: {mapped:?}"
            );
        }
        // The promotion's open read the ordered index, whose pages the
        // attach had dropped: the drop is owed again.
        db.with_maint(|m| {
            let owed = at_state(m.segs(), &first)
                .z_drop_noted
                .load(AtomicOrdering::Acquire);
            assert!(owed || m.z_redrop.iter().any(|(n, _, _)| *n == closed));
            Ok(())
        })
        .unwrap();
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
