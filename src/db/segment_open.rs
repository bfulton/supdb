//! Opening a segment and asking it for a key.

use super::*;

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
    /// A test's refusal (`blocks::Refusal`), the store's, is asked first.
    pub(super) fn own_heads(&self, refusal: Option<&blocks::Refusal>) -> bool {
        if self.ord.is_empty() {
            return false;
        }
        let mut held = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_some() {
            return false;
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
        *held = Some(HeadsBuf { p, len: src.len() });
        true
    }

    /// The copy taken out and the index's reads returned to the mapping:
    /// for the caller to retire through the epoch, since a reader pinned
    /// before this may have loaded the copy's address.
    pub(super) fn disown_heads(&self) -> Option<HeadsBuf> {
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
        self.blob.advise_dontneed();
        self.ord.advise_dontneed();
        let names = [Some(self.name.clone()), Db::ord_name_for(&self.name)];
        for name in names.into_iter().flatten() {
            if let Ok(f) = vault::open(dir.join(&name)) {
                f.drop_all();
            }
        }
        self.z_drop_noted.store(true, AtomicOrdering::Release);
        zfile::ZEvents::add(&ev.raw_dropped, 1);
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

    /// Whether pieces of the key section are left to a read's first touch.
    pub(super) fn key_checks_pending(&self) -> bool {
        self.lazy
            .as_ref()
            .and_then(|l| l.keys.as_ref())
            .is_some_and(|c| !c.all())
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

    /// `random` is the mode the *store* is in right now, not the option: a
    /// segment from a seal or a merge has to join the mode its store is
    /// already in. Passing the option here instead is silent -- reads stay
    /// correct and only the advice goes stale -- which is why `advice_random`
    /// is there to be checked against the mappings rather than trusted.
    /// `verify` is the store's own checksum option; a file written without
    /// block checksums says so and is read unverified whatever it says
    /// (`Blob::block_checksums`).
    /// `verify` reads the block checksums as blocks are read, and `row`
    /// says whether the key index's checksum row is read here, once.
    pub(super) fn open(
        dir: &Path,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        key_check: KeyCheck,
        damage: &std::sync::Arc<crate::flatindex::StoreChecks>,
    ) -> Result<Seg> {
        match key_check {
            KeyCheck::AtFirstRead => {
                Seg::open_first_read(dir, name, random, advise_ord, verify, damage, None)
            }
            k => {
                let mut seg = Seg::open_full(
                    dir,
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
        dir: &Path,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        facts: Option<(BlockedBloom, Tombs)>,
    ) -> Result<Seg> {
        Seg::open_full(dir, name, random, advise_ord, verify, KeyRow::Known, facts)
    }

    /// `open_landed` for a segment in its place whose sync is still running:
    /// its ordered index has its name only once synced (`sync_landing`), and
    /// stands under its temp name before.
    pub(super) fn open_landing(
        dir: &Path,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        facts: Option<(BlockedBloom, Tombs)>,
    ) -> Result<Seg> {
        Seg::open_full(
            dir,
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
        dir: &Path,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        facts: Option<(BlockedBloom, Tombs)>,
        blocks_sum: Option<u32>,
    ) -> Result<Seg> {
        let row = KeyRow::Copied(blocks_sum);
        Seg::open_full(dir, name, random, advise_ord, verify, row, facts)
    }

    /// Whether the segment and its ordered index are both lent from memory
    /// still: nothing a reader is handed of it then rests on a sync.
    pub(super) fn copied(&self) -> bool {
        self.blob.source().copied() && self.ord.source().copied()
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
    /// copy; whether it was is the answer.
    #[cold]
    #[inline(never)]
    pub(super) fn check(dir: &Path, name: &str, opts: &Options, removes: bool) -> Result<bool> {
        let row = match opts.key_check {
            KeyCheck::AtFirstRead if !removes => KeyRow::Unread,
            KeyCheck::Never => KeyRow::Unread,
            _ => KeyRow::Verify,
        };
        Seg::map(dir, name, opts.segment.checksums, row)?;
        if !Db::holds_keys_of(dir, name, Db::name_fits) {
            return Err(Seg::refused(dir, name, err(OUT_OF_RANGE)));
        }
        Ok(row == KeyRow::Verify)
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
        dir: &Path,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        row: KeyRow,
        facts: Option<(BlockedBloom, Tombs)>,
    ) -> Result<Seg> {
        let copy = match row {
            KeyRow::Copied(sum) => Seg::map_copied(dir, name, verify, sum),
            _ => None,
        };
        let blob = match copy {
            Some(blob) => blob,
            None => Seg::map(dir, name, verify, row)?,
        };
        let file_len = crate::bytes::Bytes::len(blob.source());
        // A plain segment opened outside a phase of point reads keeps
        // the kernel's default advice, which reads around a fault; a
        // paged mapping's envelope is opened advised for reads far
        // apart (`pager::Back::open`), so it is given the default here
        // (`Bytes::advise_default`, nothing for a mapped file), as
        // `Db::advise` gives it every segment at a switch, and kept for
        // the envelope where a seal's segment is opened before it
        // has one (`pager::Paged::advise`). Left random, a segment
        // landed in a phase of long scans was read a page a fault where
        // the plain store's was read a window a fault, until the next
        // switch. The open's own walks of the key section -- an ordered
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
                let own = key_row_crc(&blob).is_ok_and(|crc| {
                    crate::ordindex::OrdIndex::open_bound(&dir.join(&oname), blob.keys(), crc)
                        .is_ok()
                });
                if !own {
                    return Seg::open_full(
                        dir,
                        name,
                        random,
                        advise_ord,
                        verify,
                        KeyRow::Verify,
                        facts,
                    );
                }
            }
            if row == KeyRow::Verify || !Db::holds_keys_of(dir, name, Db::name_fits) {
                return Err(Seg::refused(dir, name, err(OUT_OF_RANGE)));
            }
        }
        let ends = (first.unwrap_or_default(), last);
        let found = Seg::open_ord(dir, name, &oname, &blob, ends, random, row)
            .map_err(|e| Seg::refused(dir, name, e))?;
        // An index is written again from keys that have been verified alone:
        // out of a damaged key it would take the place of a good one, and
        // the segment be refused behind it.
        let Some((mut ord, ord_rebuilt)) = found else {
            let row = KeyRow::Verify;
            return Seg::open_full(dir, name, random, advise_ord, verify, row, facts);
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
        dir: &Path,
        name: &str,
        oname: &str,
        blob: &Blob<MmapBytes>,
        (first_key, last_key): (&[u8], &[u8]),
        random: bool,
        known: KeyRow,
    ) -> Result<Option<(crate::ordindex::OrdIndex, bool)>> {
        let path = dir.join(oname);
        let row = key_row_crc(blob)?;
        let at = |p: &Path| {
            let open = match known {
                KeyRow::Copied(_) => crate::ordindex::OrdIndex::open_copied,
                _ => crate::ordindex::OrdIndex::open_bound,
            };
            open(p, blob.keys(), row).and_then(|ord| match known {
                KeyRow::Reopened => Ok(ord),
                _ => ord.of_ends(first_key, last_key),
            })
        };
        // The temp name first: the seal's thread takes the one away as it
        // gives the other.
        let found = if matches!(known, KeyRow::Landing | KeyRow::Copied(_)) {
            at(&dir.join(format!("{oname}.tmp"))).or_else(|_| at(&path))
        } else {
            at(&path)
        };
        let first = match found {
            Ok(ord) => return Ok(Some((ord, false))),
            Err(_) if matches!(known, KeyRow::Unread | KeyRow::Reopened) => return Ok(None),
            Err(e) => e,
        };
        let b = Seg::read_around(blob, random, || Seg::ord_builder(blob, Walk::OrdRebuild))?;
        let bytes = b.finish_bound_in(row);
        if !Seg::ord_written(dir, name, &bytes)? {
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

    /// An index an open composed again written under its name (`write_ord`), or
    /// `false` where there was no room for it (`no_room`): a file the store
    /// can do without refuses no store.
    #[cold]
    #[inline(never)]
    fn ord_written(dir: &Path, name: &str, bytes: &[u8]) -> Result<bool> {
        match write_ord(dir, name, bytes) {
            Err(e) if no_room(&e).is_some() => {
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
    /// Where there is no room to write it (`ord_written`) the next open walks
    /// for the facts again, and the index is handed back for this one.
    pub(super) fn write_facts(
        dir: &Path,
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
        Ok((!Seg::ord_written(dir, name, &ord)?).then_some(ord))
    }

    /// The ordered index taken again from its file, as the open takes it,
    /// once the open has written it again from this piece's keys
    /// (`write_facts`) over one it took that was another piece's: counted
    /// as rebuilt (`Db::ord_rebuilt`). From `unwritten` where there was no
    /// room for it, the file being the other piece's still.
    pub(super) fn retake_ord(
        &mut self,
        dir: &Path,
        name: &str,
        advise_ord: bool,
        unwritten: Option<crate::ordindex::IndexBytes>,
    ) -> Result<()> {
        let oname = Db::ord_name_for(name).ok_or_else(|| err("segment name is malformed"))?;
        let (keys, row) = (self.blob.0.keys(), key_row_crc(&self.blob.0)?);
        let mut ord = match unwritten {
            Some(b) => crate::ordindex::OrdIndex::open_in_memory(&b, keys, row)?,
            None => crate::ordindex::OrdIndex::open_bound(&dir.join(oname), keys, row)?,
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
        dir: &Path,
        name: &str,
        random: bool,
        advise_ord: bool,
        verify: bool,
        damage: &std::sync::Arc<crate::flatindex::StoreChecks>,
        carried: Option<std::sync::Arc<crate::flatindex::PieceChecks>>,
    ) -> Result<Seg> {
        // `misbound`: the index is another piece's, its heads with its
        // facts, and is written again from this piece's keys and taken
        // again, counted as rebuilt.
        // Opened as a segment outside a phase of point reads, and advised
        // random once the index's writing again has walked its keys in
        // order (`Walk`).
        let checked = |walked: bool, rebuilt: bool, misbound: bool| -> Result<Seg> {
            let mut seg =
                Seg::open_full(dir, name, false, advise_ord, verify, KeyRow::Verify, None)?;
            seg.ord_rebuilt |= rebuilt;
            let mut unwritten = None;
            if walked {
                unwritten =
                    Seg::write_facts(dir, name, &seg).map_err(|e| Seg::refused(dir, name, e))?;
            }
            if misbound && !seg.ord_rebuilt {
                seg.retake_ord(dir, name, advise_ord, unwritten)
                    .map_err(|e| Seg::refused(dir, name, e))?;
            }
            if random {
                seg.blob.advise_random();
            }
            seg.lazy = Some(Box::new(SegLazy {
                keys: None,
                #[cfg(feature = "testing")]
                facts_walked: walked,
                no_return: Default::default(),
                unverified: false,
                build_checks: Default::default(),
            }));
            Ok(seg)
        };
        let facts = if name.starts_with("par-") {
            None
        } else {
            let oname = Db::ord_name_for(name).ok_or_else(|| err("segment name is malformed"))?;
            match crate::ordindex::read_facts(&dir.join(oname))
                .and_then(|(f, n)| stored_facts(&f, n).map(|f| (f, n)))
            {
                Some(f) => Some(f),
                None => return checked(true, false, false),
            }
        };
        let keys = facts.as_ref().map(|(_, n)| *n);
        let row = facts.as_ref().map(|((_, _, r), _)| *r);
        let mut seg = Seg::open_full(
            dir,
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

    /// `e`, met by `step` in this segment, with the two named: the segment
    /// by its file's name, and under a cipher by the kind and the id that
    /// begin it, since the rest carries keys.
    #[cold]
    #[inline(never)]
    pub(super) fn said(&self, step: &str, e: impl Into<std::io::Error>) -> std::io::Error {
        vault::context(e.into(), &format!("{step}, segment {}", self.shown()))
    }

    #[cold]
    #[inline(never)]
    fn shown(&self) -> &str {
        if !crate::bytes::Bytes::piecewise(self.blob.0.source()) {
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
