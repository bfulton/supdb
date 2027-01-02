//! Writing a segment: the aligned file writer, the runs of ordered ingest, and
//! the writer a seal and a merge share.

use super::*;

/// The segment file's output, written in pieces of
/// `SegmentOptions::write_piece` at multiples of it.
///
/// The page cache sizes a folio by the write that creates it, at that
/// write's alignment, so the piece is the folio too. This buffers to the
/// next boundary of the file and writes the piece there whole; a flush
/// before the boundary writes what there is, and the direct segment's
/// commits do that by design. The WAL recycler met the folio rule from
/// the other side, a folio sized by a write far larger than the commits
/// after it.
pub(super) struct AlignedWriter {
    pub(super) file: vault::File,
    /// A piece of the file's bytes, a mapping of its own where the store
    /// maps its jobs' arrays (`blocks::PieceBuf`): a megabyte a writer, which
    /// a seal's threads took from their arenas a piece writer at a time and
    /// left there free and resident -- at thirty million keys under
    /// 332 MiB, 560 of them freed between the shuffled load's end and the
    /// kill, the most of the 77 MB the allocator held free at it.
    pub(super) buf: blocks::PieceBuf,
    /// Bytes on the file so far: where the buffer's contents land.
    pub(super) written: u64,
    /// The record stream a table keeps as the file's record section
    /// (`stream_hash`): the table, and the arena range hashed and not yet
    /// written, which lands at `written` on, a whole piece at a time
    /// (`stream_flush`) or ahead of the buffer's bytes in the write that
    /// takes those. Equal when nothing is held.
    pub(super) stream_src: Option<std::sync::Arc<MemTable>>,
    pub(super) held_from: usize,
    pub(super) held_to: usize,
    /// The file offset the stream's first byte landed at, from the first
    /// `stream_hash`; what a stream offset is added to for its place in
    /// the file.
    pub(super) stream_base: Option<u64>,
    /// The piece, and the boundary every write but a flush's ends on.
    pub(super) piece: u64,
    /// The boundary after the buffer's first byte as last worked out
    /// (`until_boundary`): a multiple of `piece` past `pos()` by a piece at
    /// most, or anything else where it has to be worked out again. Kept
    /// because every record written asks how far the boundary is, and
    /// worked out it is a divide a record.
    pub(super) bound: u64,
    /// Start the device on each piece as it lands (`begin_writeback`): not for
    /// a file of a store's data file, which hands its writes to the device
    /// itself.
    pub(super) writeback: bool,
    /// The bytes it started the device on.
    #[cfg(test)]
    pub(super) begun: std::cell::Cell<u64>,
    /// `SegmentOptions::sync_ahead`; the thread once the file is that
    /// long; how far the writer's own syncs reach, which the thread syncs
    /// nothing below; and where the key section starts, for the thread's
    /// hashing, once the layout has said.
    pub(super) ahead: u64,
    /// Bytes the thread waits for the writeback of at a time, for a run
    /// whose table gives its blocks up behind them (`RUN_BACK`): its thread
    /// starts at two of these, or where it writes the run's pieces (`behind`)
    /// for the first of them, and is handed the hashing at `ahead` as any is.
    /// Zero for no such waits, as from the finish on (`end_waits`).
    pub(super) back: u64,
    /// The pool the run's table takes its blocks from, for a run that gives
    /// them up (`set_gives_up`): the helper keeps the next ones there.
    pub(super) stock: Option<std::sync::Arc<blocks::BlockPool>>,
    /// The most bytes of the stream that wait for the helper to write them
    /// (`left_behind`), for a run whose commits promise nothing until a sync:
    /// it writes the whole pieces, and the writer what a sync or the close
    /// finds left. Zero for a writer that writes its own.
    pub(super) behind: u64,
    pub(super) helper: Option<WriterHelper>,
    pub(super) helper_done: bool,
    pub(super) synced: u64,
    /// The bytes the writer hands the file between fdatasyncs of its own
    /// (`SegmentWriter::set_sync_every`); zero for none.
    pub(super) spread: u64,
    pub(super) section: Option<u64>,
    /// The file's head, written as its own small write ahead of the first
    /// piece so the superblock, the reserve and the section header -- the
    /// bytes the finish patches in place -- live in small folios: a patch
    /// re-dirties its whole folio, and a 1 MB piece makes a 1 MB folio,
    /// which `/proc/self/io` counts again in full though the device sees
    /// a page (`SegmentOptions::sync_ahead`). Zero for no split.
    pub(super) prefix: u64,
    /// The thread's fdatasyncs and the pieces it hashed so far, for the
    /// tests.
    pub(super) flushes: std::sync::Arc<AtomicU64>,
    pub(super) hashed: std::sync::Arc<AtomicU64>,
    /// The key section's checksum pieces hashed on the writer's own thread
    /// as their bytes are buffered, while they are hot, from the section's
    /// first piece boundary until the helper takes over, the file an
    /// `ahead` long, or the section ends: a segment too small for the helper -- every
    /// segment the small rungs' drains close -- had every piece read back
    /// and hashed at its finish instead, 0.3 ms of a drain of 3 at ten
    /// thousand keys. `own_from` is the
    /// first boundary, `own_row` the whole pieces' CRCs from it, `own_at`
    /// the next byte to hash and `own_crc` the piece in progress.
    pub(super) own_on: bool,
    pub(super) own_from: u64,
    pub(super) own_at: u64,
    pub(super) own_crc: u32,
    pub(super) own_row: Vec<u32>,
    /// Whether the helper hashes pieces at all: not for a marking segment,
    /// whose writer hashes every record once for its commit markers and
    /// folds the pieces' CRCs out of the same pass (`write_hashed`), so the
    /// helper there only syncs.
    pub(super) helper_hashes: bool,
    /// What the writer's file asks of a write and a sync, zero for
    /// nothing: a test's armed failure (`RUN_FAULT_*`) and the writer's
    /// own state after a failure (`RUN_ATTN_*`). A sync asks it once
    /// before anything (`SegmentWriter::sync`), a write once beside its
    /// syscall (`pwritev_all`), every value but the sync's seam past the
    /// write's compare, and a commit with nothing new for the run once
    /// (`SegmentWriter::attends`), so a writer with nothing to answer pays
    /// those compares and no other.
    pub(super) fault: u8,
    /// Once a sync of the file has failed (`RUN_ATTN_LOST`), that
    /// failure, answered by every sync after it.
    pub(super) held_err: Option<std::io::Error>,
    /// `SegmentOptions::fail_helper_syncs`, handed to the helper.
    pub(super) fail_helper: Option<std::sync::Arc<AtomicU64>>,
    /// `SegmentOptions::helper_fault`, handed to the helper and asked by
    /// the writer's syncs (`RUN_FAULT_WB`).
    pub(super) helper_fault: Option<std::sync::Arc<HelperFault>>,
    /// The forks behind the process that made the writer: a child of it
    /// writes nothing to the file, which a batch the child never commits
    /// would otherwise reach (`db::forked`).
    pub(super) forks: u64,
}

/// The pieces of the key section the helper hashed: `crcs[i]` is the CRC
/// of the file's bytes `[from + i * P, from + (i + 1) * P)`, `P` the
/// checksum piece, and `to` is where the hashed run ends.
pub(super) struct HelperRow {
    pub(super) from: u64,
    pub(super) to: u64,
    pub(super) crcs: Vec<u32>,
}

impl AlignedWriter {
    pub(super) fn new(
        file: vault::File,
        piece: usize,
        ahead: u64,
        maps: blocks::PieceMaps,
    ) -> Result<AlignedWriter> {
        let forks = forked::forks()?;
        // A store's is checked where it opens; a writer made alone has its
        // options from its caller unasked.
        let piece = piece.clamp(4096, bounds::WRITE_PIECE_MOST);
        // A file of a store's data file says so in the byte every write
        // and sync of the writer asks (`RUN_FILE_PLACED`), and hands its
        // own writes to the device where the writer would have after each
        // piece: its writes are made off the paths that hint.
        let placed = file.is_placed();
        if placed {
            file.hint_writes(true);
        }
        Ok(AlignedWriter {
            file,
            buf: blocks::PieceBuf::with_capacity(piece, blocks::Site::WriterBuf, maps),
            written: 0,
            stream_src: None,
            held_from: 0,
            held_to: 0,
            stream_base: None,
            piece: piece as u64,
            bound: 0,
            writeback: !placed,
            #[cfg(test)]
            begun: Default::default(),
            ahead,
            back: 0,
            stock: None,
            behind: 0,
            helper: None,
            helper_done: false,
            synced: 0,
            spread: 0,
            section: None,
            prefix: 0,
            flushes: std::sync::Arc::new(AtomicU64::new(0)),
            hashed: std::sync::Arc::new(AtomicU64::new(0)),
            own_on: false,
            own_from: 0,
            own_at: 0,
            own_crc: 0,
            own_row: Vec::new(),
            helper_hashes: true,
            fault: if placed { RUN_FILE_PLACED } else { 0 },
            fail_helper: None,
            helper_fault: None,
            forks,
            held_err: None,
        })
    }

    /// The buffer written at `at` by a writer with something to answer
    /// (`fault`): through the write's own compare (`pwritev_all`), or, for
    /// a file of a store's data file with nothing else to answer, its
    /// head on its own ahead of the rest as a file of the directory's own
    /// has it (`prefix`), each write made on the file as the kind it is.
    #[cold]
    #[inline(never)]
    pub(super) fn flush_attended(&mut self, at: u64, split: usize) -> std::io::Result<()> {
        if self.fault == RUN_FILE_PLACED && at == 0 && split > 0 && split < self.buf.len() {
            self.file.write_all_at(&self.buf[..split], 0)?;
            self.file.write_all_at(&self.buf[split..], split as u64)
        } else {
            pwritev_all(&self.file, at, &[&self.buf], &mut self.fault)
        }
    }

    /// Whether the helper hashes the section's pieces once it runs; a
    /// writer that hashes them itself in the pass its markers need turns
    /// it off and keeps the row to the end.
    pub(super) fn set_helper_hashes(&mut self, on: bool) {
        self.helper_hashes = on;
    }

    /// `bytes` laid over the file's head at `off`: in the buffer while the
    /// head is still there, and on the file where a write piece no longer
    /// than the head has carried it there already.
    pub(super) fn patch_head(&mut self, off: usize, bytes: &[u8]) -> std::io::Result<()> {
        let end = off + bytes.len();
        if self.written == 0 && self.buf.len() >= end {
            self.buf[off..end].copy_from_slice(bytes);
            Ok(())
        } else if self.written >= end as u64 {
            self.file.write_all_at(bytes, off as u64)
        } else {
            Err(internal(
                "segment writer: the file's head is neither buffered nor written",
            ))
        }
    }

    /// `write`, hashing `data` once: the CRC of the whole of it is
    /// returned, and the aligned pieces it completes go into the writer's
    /// own row, each piece's CRC folded from the same chunk CRCs
    /// (`block::crc32_combine`), so a marking segment's batch costs one
    /// pass for its marker and its row together.
    pub(super) fn write_hashed(&mut self, data: &[u8]) -> std::io::Result<u32> {
        let piece = 1u64 << flatindex::PIECE_SHIFT;
        let at0 = self.pos() + self.buf.len() as u64;
        let end = at0 + data.len() as u64;
        let own = self.own_on && self.section.is_some();
        let mut whole = 0u32;
        let mut p = at0;
        while p < end {
            let boundary = (p / piece + 1) * piece;
            let stop = boundary.min(end);
            let chunk = &data[(p - at0) as usize..(stop - at0) as usize];
            let c = block::crc32(chunk);
            whole = block::crc32_combine(whole, c, chunk.len() as u64);
            if own && stop > self.own_at {
                // The chunk is within one piece, and the row's pieces
                // start at the first boundary past the section's start.
                debug_assert!(p >= self.own_at, "a chunk hashed twice into the row");
                self.own_crc = block::crc32_combine(self.own_crc, c, chunk.len() as u64);
                if stop == boundary {
                    self.own_row.push(self.own_crc);
                    self.own_crc = 0;
                }
                self.own_at = stop;
            }
            p = stop;
        }
        let was = self.own_on;
        // The bytes are hashed; the buffering must not hash them again.
        self.own_on = false;
        let r = std::io::Write::write_all(self, data);
        self.own_on = was;
        r.map(|()| whole)
    }

    /// Bytes `from..to` of `src` -- the record stream a table keeps as the
    /// file's record section -- hashed as
    /// `write_hashed` hashes a slice, in the row's pieces for the row where
    /// the key section is on and once over for the whole range's CRC, which
    /// is returned; and held, not written. The stream is the table's and
    /// stays where it is, so the file takes it as the buffer path's pieces
    /// reached it, a whole write piece at a time (`stream_flush`), and the
    /// hashing runs ahead of the writes at the positions they will land.
    /// Whatever the buffer holds goes to the file first, so the file's
    /// order is the caller's; the ranges come in order, each from where the
    /// last ended.
    ///
    /// The first shape of this wrote each range as it was hashed, and cut
    /// the writes and the writeback hints at the row's piece
    /// (`flatindex::PIECE_SHIFT`, 16 KB), the hashing's unit and nothing
    /// else's: seventy-seven hints and a hundred writes over a load of ten
    /// thousand keys where the buffer made two and three, and the commits
    /// ran at three times their time -- `strace` counted the hints, after a
    /// profile had put a tenth of the thread in the hint's doorbell write
    /// and a fifth more in the kernel's copy. Cut at the write piece but
    /// written at every commit, the commits came below the buffer path's
    /// and every read over the segment trailed, at ten thousand keys and
    /// three hundred, over a file byte for byte the buffer's: the page
    /// cache a write leaves is sized by the write, and twenty-two writes of
    /// a commit's batch at the offsets they fell on left ten times the
    /// folios the buffer's whole pieces did. A commit writes what it holds
    /// short of a whole piece all the same now under every policy that
    /// promises anything of it (`SegmentWriter::write_out`,
    /// `Db::commit_direct`): held for the piece, up to a megabyte of
    /// acknowledged commits went with a killed process. Under those that
    /// promise nothing of a commit until a sync (`SyncPolicy::Explicit`,
    /// `SyncPolicy::Unlogged`) it is held for the piece
    /// (`Options::held_runs_whole`).
    pub(super) fn stream_hash(&mut self, from: usize, to: usize) -> std::io::Result<u32> {
        if !self.buf.is_empty() {
            // The file's head, ahead of the stream's first byte.
            self.write_buf_with(false)?;
            debug_assert!(self.buf.is_empty(), "a buffer is never behind the stream");
        }
        if self.held_from == self.held_to {
            self.held_from = from;
            self.held_to = from;
        }
        debug_assert_eq!(from, self.held_to, "the stream is hashed in order");
        if self.stream_base.is_none() {
            // The file offset of the stream's first byte: constant from
            // here on, since the file and the held range advance together.
            self.stream_base = Some(self.written - self.held_from as u64);
        }
        let src = self.stream_src.clone().expect("a stream has its table");
        let arena = src.stream_arena();
        let row_piece = 1u64 << flatindex::PIECE_SHIFT;
        let own = self.own_on && self.section.is_some();
        let mut whole = 0u32;
        let mut p = from;
        while p < to {
            let part = (to - p).min(arena.block_len() - (p & (arena.block_len() - 1)));
            let s = arena.slice(p, part);
            let at0 = self.written + (p - self.held_from) as u64;
            let mut q = 0usize;
            while q < part {
                let at = at0 + q as u64;
                let boundary = (at / row_piece + 1) * row_piece;
                let take = (part - q).min((boundary - at) as usize);
                let c = block::crc32(&s[q..q + take]);
                whole = block::crc32_combine(whole, c, take as u64);
                let stop = at + take as u64;
                if own && stop > self.own_at {
                    debug_assert!(at >= self.own_at, "a chunk hashed twice into the row");
                    self.own_crc = block::crc32_combine(self.own_crc, c, take as u64);
                    if stop == boundary {
                        self.own_row.push(self.own_crc);
                        self.own_crc = 0;
                    }
                    self.own_at = stop;
                }
                q += take;
            }
            p += part;
        }
        self.held_to = to;
        Ok(whole)
    }

    /// The held stream written: the whole write pieces it completes, or
    /// `all` of it -- at a sync, and before the close writes the index
    /// behind the records -- one `write` per arena block, with the
    /// writeback hint per whole piece as the buffer gives it. The tail is
    /// not hinted: an fsync follows it at once in both cases, and a hint
    /// over it wrote its last page to the device once for the hint and
    /// again when the index behind it dirtied the page.
    pub(super) fn stream_flush(&mut self, all: bool) -> std::io::Result<()> {
        if self.behind > 0 && self.left_behind(all) {
            return Ok(());
        }
        let held = self.stream_held() as u64;
        let piece = self.piece;
        let end = self.written + held;
        let target = if all { end } else { end / piece * piece };
        if target <= self.written {
            return Ok(());
        }
        debug_assert!(
            self.buf.is_empty(),
            "the buffer went when the stream was hashed"
        );
        let src = self
            .stream_src
            .clone()
            .expect("a held stream has its table");
        let arena = src.stream_arena();
        while self.written < target {
            // One write per piece, whatever arena blocks it spans: the
            // kernel sizes a folio by the write it sees and the offset it
            // starts at, and a piece in two writes -- the second at the
            // offset an arena block's end fell on -- left nine of a 40 MB
            // partition's forty pieces as ladders of 512 KB down to 4 KB
            // where the buffer path's were one folio each, read from the
            // page flags; and never a write longer than a piece, which is the
            // folio its size was chosen for.
            let stop = ((self.written / piece + 1) * piece).min(target);
            let n = (stop - self.written) as usize;
            let (mut p, to) = (self.held_from, self.held_from + n);
            let mut parts: Vec<&[u8]> = Vec::with_capacity(2);
            while p < to {
                let part = (to - p).min(arena.block_len() - (p & (arena.block_len() - 1)));
                parts.push(arena.slice(p, part));
                p += part;
            }
            pwritev_all(&self.file, self.written, &parts, &mut self.fault)?;
            self.written = stop;
            self.held_from = to;
            if stop % piece == 0 {
                self.begin_writeback(stop - piece, piece);
            }
        }
        if self.ahead > 0 {
            self.landed()?;
        }
        if self.spread > 0 {
            self.spread_sync()?;
        }
        Ok(())
    }

    /// `stream_flush` of a run whose whole pieces its helper writes: whether
    /// they are left to it. They are not where `all` is asked, of which every
    /// piece the helper was asked for is on the file as this returns, nor
    /// where there is none to ask, its write was refused, or the writer has
    /// something of its own to answer at a write (`fault`): it goes on from
    /// where the helper ended, and what the device refuses it is its
    /// caller's failure.
    #[inline(never)]
    fn left_behind(&mut self, all: bool) -> bool {
        let end = self.written + self.stream_held() as u64;
        let whole = self.whole_to();
        let alone = all || self.fault & !RUN_FAULT_WB >= RUN_FAULT_WRITE;
        if self.helper.is_none() && !alone && whole > self.written {
            // The first piece: the thread that writes it. What it cannot be
            // started for the writer does from here on.
            if self.landed().is_err() || self.helper.is_none() {
                self.behind = 0;
                return false;
            }
        }
        let Some(h) = &self.helper else {
            return !alone;
        };
        let s = &h.shared;
        if !alone && whole > s.asked.load(AtomicOrdering::Relaxed) {
            s.asked.store(whole, AtomicOrdering::Release);
            h.unpark();
        }
        let least = if alone {
            u64::MAX
        } else {
            end.saturating_sub(self.behind)
        };
        self.take_in(least);
        !alone && self.behind > 0
    }

    /// Where the last write piece the stream completes ends in the file, or the
    /// boundary before `written` where it holds no whole one.
    fn whole_to(&self) -> u64 {
        (self.written + self.stream_held() as u64) / self.piece * self.piece
    }

    /// What the helper wrote is the file's, and no longer held: `least` of the
    /// file waited for, as far as it was asked. One it was refused, or whose
    /// thread ended, writes no more.
    pub(super) fn take_in(&mut self, least: u64) {
        let Some(h) = &self.helper else { return };
        let least = least.min(h.shared.asked.load(AtomicOrdering::Relaxed));
        if let Some(f) = &self.helper_fault {
            f.taken_in(h.shared.landed.load(AtomicOrdering::Acquire) < least);
        }
        let (landed, refused) = h.shared.wrote(least);
        if let Some(n) = landed.checked_sub(self.written) {
            self.written = landed;
            self.held_from += n as usize;
            self.held_to = self.held_to.max(self.held_from);
        }
        if refused {
            self.behind = 0;
        }
    }

    /// The file synced where `spread` bytes have landed on it since a sync
    /// last covered it, the writer's own or its helper's. One that fails is
    /// kept, as every sync of the file is (`lose`).
    #[cold]
    #[inline(never)]
    pub(super) fn spread_sync(&mut self) -> std::io::Result<()> {
        let helper = self
            .helper
            .as_ref()
            .map_or(0, |h| h.shared.synced.load(AtomicOrdering::Acquire));
        if self.written.saturating_sub(self.synced.max(helper)) < self.spread {
            return Ok(());
        }
        // A test's armed failure of the fdatasync stands in for it.
        let r = if self.fault & RUN_FAULT_SEAM == RUN_FAULT_SYNC {
            self.fault &= !RUN_FAULT_SEAM;
            Err(err("the run's fdatasync failed (injected)"))
        } else {
            self.file.sync_data().and_then(|()| self.synced_all())
        };
        r.map_err(|e| self.lose(e))
    }

    /// Bytes of the stream hashed and not yet on the file.
    pub(super) fn stream_held(&self) -> usize {
        self.held_to - self.held_from
    }

    /// What is held of the stream from its offset `to` on let go, never to be
    /// written by this writer: a batch its run's commit failed on, hashed into
    /// the writer's rows, so that the writer is good for writing what it holds
    /// before it and for nothing after (`Db::run_commit_failed`).
    pub(super) fn let_go_past(&mut self, to: usize) {
        self.held_to = self.held_to.min(to).max(self.held_from);
    }

    /// The file offset the stream's first byte landed at, once hashed.
    pub(super) fn stream_base(&self) -> Option<u64> {
        self.stream_base
    }

    /// The table whose record stream this writer takes as the file's
    /// record section, before the first
    /// `stream_hash`.
    pub(super) fn set_stream_source(&mut self, table: std::sync::Arc<MemTable>) {
        debug_assert!(table.stream, "a stream source streams");
        self.stream_src = Some(table);
    }

    /// Bytes at file offset `at`, just buffered: the whole pieces they
    /// complete go into the writer's own row.
    pub(super) fn own_hash(&mut self, at: u64, bytes: &[u8]) {
        let piece = 1u64 << flatindex::PIECE_SHIFT;
        let end = at + bytes.len() as u64;
        if end <= self.own_at {
            return;
        }
        let mut p = self.own_at.max(at);
        while p < end {
            let boundary = (p / piece + 1) * piece;
            let stop = boundary.min(end);
            self.own_crc = block::crc32_resume(
                self.own_crc,
                &bytes[(p - at) as usize..(stop - at) as usize],
            );
            if stop == boundary {
                self.own_row.push(self.own_crc);
                self.own_crc = 0;
            }
            p = stop;
        }
        self.own_at = end;
        debug_assert!(self.own_at >= self.own_from);
    }

    /// The writer's own row as it stands: the whole pieces from the
    /// section's first boundary; none where no section started.
    pub(super) fn own_row_so_far(&mut self) -> Option<HelperRow> {
        self.section?;
        let piece = 1u64 << flatindex::PIECE_SHIFT;
        let crcs = std::mem::take(&mut self.own_row);
        let to = self.own_from + crcs.len() as u64 * piece;
        Some(HelperRow {
            from: self.own_from,
            to,
            crcs,
        })
    }

    pub(super) fn get_ref(&self) -> &vault::File {
        &self.file
    }

    /// The file, every buffered byte written and the helper joined; what
    /// it synced is synced, and the caller's fsync covers the rest.
    ///
    /// A writer whose fdatasync failed (`RUN_ATTN_LOST`) refuses here,
    /// since the caller's fsync would be the retry no sync of the file is
    /// trusted for: every write of such a file fails (`run_write_fault`),
    /// and a finish has its trailer at least to write, which no write
    /// before this one can have taken from the buffer.
    pub(super) fn into_inner(mut self) -> std::io::Result<vault::File> {
        std::io::Write::flush(&mut self)?;
        self.join_helper()?;
        Ok(self.file)
    }

    /// The helper joined, with the section pieces it hashed; none is
    /// started after. Idempotent.
    pub(super) fn join_helper(&mut self) -> std::io::Result<Option<HelperRow>> {
        self.helper_done = true;
        self.hashed_so_far()
    }

    /// The section pieces hashed so far, by the helper, which is joined, or
    /// by the writer.
    fn hashed_so_far(&mut self) -> std::io::Result<Option<HelperRow>> {
        match self.helper.take() {
            Some(h) => match h.finish().map_err(|e| self.file.said(e, "syncing"))? {
                Some(row) => Ok(Some(row)),
                None => Ok(self.own_row_so_far()),
            },
            None => Ok(self.own_row_so_far()),
        }
    }

    /// `prefix` bytes of the file's head written on their own ahead of the
    /// first piece. Before the first piece lands.
    pub(super) fn set_prefix(&mut self, prefix: u64) {
        self.prefix = prefix;
    }

    /// `dst.len()` bytes of the output from `off`: from the file where
    /// they have landed, from the buffer where they have not.
    pub(super) fn read_section(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        let on_file = (self.written.saturating_sub(off) as usize).min(dst.len());
        if on_file > 0 {
            self.file.read_exact_at(&mut dst[..on_file], off)?;
        }
        let mut done = on_file;
        let held = self.stream_held();
        if done < dst.len() && held > 0 {
            // The held stream, from the table's arena.
            let src = self
                .stream_src
                .as_ref()
                .expect("a held stream has its table");
            let arena = src.stream_arena();
            let start = (off + done as u64 - self.written) as usize;
            if start < held {
                let n = (held - start).min(dst.len() - done);
                let (mut p, to) = (self.held_from + start, self.held_from + start + n);
                while p < to {
                    let part = (to - p).min(arena.block_len() - (p & (arena.block_len() - 1)));
                    dst[done..done + part].copy_from_slice(arena.slice(p, part));
                    p += part;
                    done += part;
                }
            }
        }
        if done < dst.len() {
            let start = (off + done as u64 - self.written - held as u64) as usize;
            let n = dst.len() - done;
            let buffered = self.buf.get(start..start + n).ok_or_else(|| {
                std::io::Error::other("segment writer: a read past what was written")
            })?;
            dst[done..].copy_from_slice(buffered);
        }
        Ok(())
    }

    /// The device started on `len` bytes just written at `at`, for the sync
    /// that follows to be shorter. By the writer of a run whose commits wait
    /// for no sync only ahead of its helper's first wait (`helped_from`), which
    /// starts what it waits for: a commit would wait here wherever the device has
    /// much to write already, since the kernel holds up who asks for more
    /// (its queue's `wbt_lat_usec`), and on one of Intel's processors that
    /// was the longest commit of half the loads (`PERF_BASE=eee5b8bca sh
    /// bench/scripts/duet.sh all supdb-ingest:load:60000` at d52071356). A
    /// run that ends before then leaves its closing sync all it did not
    /// start: loads of thirty thousand keys were 3 to 9% slower for it on
    /// two processors (`supdb-ingest:load:30000` at f73c2a215).
    fn begin_writeback(&self, at: u64, len: u64) {
        if self.writeback && (self.back == 0 || at + len < self.helped_from()) {
            #[cfg(test)]
            self.begun.set(self.begun.get() + len);
            self.file.plain().start_writeback(at, len);
        }
    }

    /// Where the helper starts: at an `ahead` of the file, its first sync, or
    /// for a run that gives its blocks up (`set_gives_up`) at two `back`, its
    /// first wait. One that writes its run's pieces starts for the first of
    /// them instead (`left_behind`).
    fn helped_from(&self) -> u64 {
        match self.back {
            0 => self.ahead,
            back => (2 * back).min(self.ahead),
        }
    }

    /// A piece landed on the file: the helper, started where the first of
    /// its work falls due, is told how far the file goes. That is at
    /// `helped_from`, or, for one that writes its run's pieces (`behind`),
    /// where the first whole one is held for it (`left_behind`): it is told as
    /// it starts where their stream lies, which the file's head, written
    /// first, leaves unknown however short `helped_from` is. A run that never
    /// holds a whole piece starts none, since a flush of everything, at a
    /// sync, a close or a drop, leaves nothing held.
    pub(super) fn landed(&mut self) -> std::io::Result<()> {
        if self.helper.is_none() {
            if self.helper_done {
                return Ok(());
            }
            let starts = if self.behind > 0 {
                self.whole_to() > self.written
            } else {
                self.written >= self.helped_from()
            };
            if !starts {
                return Ok(());
            }
            // The helper's own open file description of the file, so that a
            // writeback error its fdatasync meets is reported to the
            // writer's own as well (`helper_description`). Where it cannot
            // be had, there is no helper: the writer syncs and hashes alone.
            let Ok(desc) = self.helper_description() else {
                self.helper_done = true;
                return Ok(());
            };
            // One started sooner for its waits is handed the hashing below,
            // where every other starts: it reads the pieces back from the
            // file, and the writer has them in hand.
            let hashes = self.helper_hashes && self.written >= self.ahead;
            let own = if hashes && self.own_on {
                self.own_row_so_far()
            } else {
                None
            };
            if hashes {
                self.own_on = false;
            }
            let section = if hashes { self.section } else { None };
            let (flushes, hashed) = (self.flushes.clone(), self.hashed.clone());
            let writes = (self.behind > 0).then(|| Writes {
                table: self.stream_src.clone().expect("a stream has its table"),
                base: self.stream_base.expect("a stream was hashed"),
                piece: self.piece,
            });
            let behind = Behind {
                ahead: self.ahead,
                back: self.back,
                stock: self.stock.clone(),
                writes,
            };
            // A test's seams choose the thread's body, so a writer with none
            // spawns the thread it always did.
            let made = if self.fail_helper.is_some() || self.helper_fault.is_some() {
                WriterHelper::spawn::<true>(
                    desc,
                    behind,
                    self.synced,
                    section,
                    flushes,
                    hashed,
                    Some(HelperSeams {
                        fail: self.fail_helper.clone(),
                        fault: self.helper_fault.clone(),
                    }),
                )
            } else {
                WriterHelper::spawn::<false>(
                    desc,
                    behind,
                    self.synced,
                    section,
                    flushes,
                    hashed,
                    None,
                )
            };
            let Ok(h) = made else {
                // Nor is there one where the system has no thread for it:
                // the piece is on the file, and the writer hashes on from
                // the row it was to hand over.
                self.helper_done = true;
                if let Some(own) = own {
                    self.own_row = own.crcs;
                    self.own_on = true;
                }
                return Ok(());
            };
            if let Some(f) = &self.helper_fault {
                f.before_row();
            }
            // The pieces the writer hashed before the helper ran are the
            // helper's row's prefix, and the helper hashes on from there.
            // Handed over before the helper is first told of a byte on the
            // file, by the store below, which it reads before it reads
            // where to hash from.
            if let Some(own) = own {
                *h.shared.row.lock().unwrap_or_else(|e| e.into_inner()) = own.crcs;
                h.shared.hashed_to.store(own.to, AtomicOrdering::Release);
            }
            if let Some(f) = &self.helper_fault {
                f.row_handed();
            }
            self.helper = Some(h);
        }
        if self.own_on && self.helper_hashes && self.written >= self.ahead {
            if let Some(own) = self.own_row_so_far() {
                self.own_on = false;
                let s = &self.helper.as_ref().expect("spawned above").shared;
                *s.row.lock().unwrap_or_else(|e| e.into_inner()) = own.crcs;
                s.hashed_to.store(own.to, AtomicOrdering::Release);
                // Last: what the thread reads before the two above.
                s.hash_from.store(own.from, AtomicOrdering::Release);
            }
        }
        let h = self.helper.as_mut().expect("spawned above");
        h.shared.landed.store(self.written, AtomicOrdering::Release);
        // Behind a run that gives its blocks up, whose commits wait for no
        // sync, woken for work and at no landing between: a wake gives the
        // writer's processor away where the two share one, for a turn that
        // finds nothing to do. Behind any other writer woken at every
        // landing, though most find nothing owed: without those the reads
        // after a load are no slower, ordered loads are faster, and appends
        // to keys of several values were slower, and why is not
        // known (`ROADMAP.md`, *The wakes of a segment's helper*).
        if self.back == 0 || h.shared.owes(self.written) {
            #[cfg(test)]
            {
                h.wakes += 1;
            }
            h.unpark();
        }
        Ok(())
    }

    /// The file opened again for the helper thread, a second open file
    /// description of it (`/proc/self/fd`, which reopens a memory file as
    /// well), where a duplicate of the writer's descriptor would share the
    /// writer's: Linux reports a writeback error to the first fdatasync of
    /// each description that runs after it, so with one description
    /// between them the helper's fdatasync could take the error and the
    /// writer's, returning first, answer `Ok` before the helper had stored
    /// it. One open where the helper is spawned; its syncs, its reads and
    /// a run's pieces (`behind`) go through it, and it is closed with the
    /// thread.
    ///
    /// Opened once bytes are on the file (`landed`), so after writes its syncs
    /// cover: the one open inside a process taken late, and sound for it.
    /// The writer's own description, open from the file's making, syncs the
    /// same bytes and is told any writeback error on them, and keeps it
    /// (`Db::lost`); the helper's own answer is passed back to the writer
    /// (`synced_all`). A helper told nothing acknowledges nothing.
    pub(super) fn helper_description(&self) -> std::io::Result<vault::File> {
        if self.helper_fault.as_ref().is_some_and(|f| f.refuses()) {
            return Err(std::io::Error::from_raw_os_error(libc::ENOENT));
        }
        self.file.reopen(self.behind > 0)
    }

    /// The writer synced the file itself, to its end: nothing on it is the
    /// thread's to sync -- unless the thread's own fdatasync failed before
    /// it: that failure is the sync's answer, and nothing counts as synced.
    /// The thread syncs on a description of its own, so the writer's
    /// fdatasync is told of the same writeback error whether or not the
    /// thread has stored its word yet; the word answers it where the
    /// writer's description was not told. A sync of the thread's still in
    /// flight is not waited for: a failed writeback is told to both
    /// descriptions, and a flush of the device's cache that fails there
    /// covers no byte this sync's own flush, made after its pages were
    /// written, did not.
    pub(super) fn synced_all(&mut self) -> std::io::Result<()> {
        if let Some(h) = &self.helper {
            if let Some(e) = h.shared.failure(|e| self.file.said(e, "syncing")) {
                return Err(e);
            }
            for to in [&h.shared.synced, &h.shared.taken] {
                to.fetch_max(self.written, AtomicOrdering::AcqRel);
            }
        }
        self.synced = self.written;
        Ok(())
    }

    /// An fdatasync that failed, the writer's or its helper's: kept, and
    /// the answer of every sync and the finish from here on. Linux reports
    /// a writeback error once per open file description and marks the
    /// pages clean, so no later sync of this file is trusted, and nothing
    /// is owed: no sync can pay it.
    #[cold]
    #[inline(never)]
    pub(super) fn lose(&mut self, e: std::io::Error) -> std::io::Error {
        self.fault |= RUN_ATTN_LOST;
        self.held_err = Some(vault::reworded(&e, e.to_string()));
        e
    }

    /// The finish begins, behind the run's last commit: no block is taken or
    /// given up from here, so none is made and no writeback is waited for, by
    /// the helper or by one the finish's own writes would start. Those start
    /// the device themselves, no commit behind them (`begin_writeback`).
    pub(super) fn end_waits(&mut self) {
        self.back = 0;
        self.stock = None;
        if let Some(h) = &self.helper {
            h.shared.back.store(0, AtomicOrdering::Relaxed);
            h.shared.stocks.store(false, AtomicOrdering::Relaxed);
        }
    }

    /// The key section starts at `at`, the next byte written: the helper
    /// hashes its checksum pieces from the first piece boundary after it.
    /// Before any of the section is written.
    pub(super) fn start_section(&mut self, at: u64) {
        self.section = Some(at);
        let piece = 1u64 << flatindex::PIECE_SHIFT;
        self.own_from = at.div_ceil(piece) * piece;
        self.own_at = self.own_from;
        self.own_crc = 0;
        self.own_row.clear();
        if let Some(h) = &self.helper {
            if self.helper_hashes {
                h.shared.set_section(at);
                // The helper hashes from here; the writer's own hashing is
                // for a section the helper is not yet running over.
                self.own_on = false;
            }
        } else {
            // None runs: one was joined at a turn, or refused while no
            // section stood to hash. The writer hashes this one, up to
            // where a helper started later takes the row over (`landed`).
            self.own_on = true;
        }
    }

    /// The key section ends at `end`, every byte of it given to the output:
    /// the helper hashes the whole pieces that are on the file and exits, and
    /// the writer hashes the rest, some of it still in the buffer
    /// (`SegmentWriter::row_for`). Before anything is written
    /// past the section, since a piece the helper finds whole is one it
    /// hashes.
    pub(super) fn end_section(&mut self, end: u64) {
        self.own_on = false;
        if let Some(h) = &self.helper {
            h.shared.section_end.store(end, AtomicOrdering::Release);
            h.request_stop();
        }
    }

    /// The output taken back to `at`, where the next byte is written:
    /// the bytes from `at` that were still in the buffer, where the file
    /// ended, and the section's pieces hashed so far. What the file holds
    /// from `at` to there stays readable until a write reaches it
    /// (`SegmentWriter::hold_records`). The section started is forgotten,
    /// and the helper is joined, its failure the answer; one is started
    /// again where the file calls for it (`landed`), as it does at once
    /// where there was one, more bytes taking the place of those taken
    /// back.
    pub(super) fn take_back(
        &mut self,
        at: u64,
    ) -> std::io::Result<(Vec<u8>, u64, Option<HelperRow>)> {
        debug_assert!(self.stream_src.is_none(), "a table's stream stays put");
        let hashed = self.hashed_so_far()?;
        // A spread sync may have covered what is written over: the bytes
        // that come are owed one of their own.
        self.synced = self.synced.min(at);
        let ended = self.written;
        let keep = at.saturating_sub(ended) as usize;
        let tail = self.buf[keep..].to_vec();
        self.buf.truncate(keep);
        self.written = ended.min(at);
        self.section = None;
        Ok((tail, ended, hashed))
    }

    /// Bytes from the file's end to the next boundary: what the buffer
    /// holds before it is written.
    ///
    /// `piece - pos() % piece`, from the boundary kept (`bound`) wherever
    /// that is still the one after `pos()`, which it is from one piece's
    /// write to the next: a subtraction and a compare a record where the
    /// remainder was a divide.
    #[inline]
    pub(super) fn until_boundary(&mut self) -> usize {
        let pos = self.pos();
        let to = self.bound.wrapping_sub(pos);
        if to.wrapping_sub(1) >= self.piece {
            return self.find_boundary(pos);
        }
        to as usize
    }

    /// The boundary after `pos` worked out and kept.
    #[cold]
    #[inline(never)]
    pub(super) fn find_boundary(&mut self, pos: u64) -> usize {
        self.bound = (pos / self.piece + 1) * self.piece;
        (self.bound - pos) as usize
    }

    /// Where the buffer's first byte lands: the file's end, past the held
    /// stream.
    pub(super) fn pos(&self) -> u64 {
        self.written + self.stream_held() as u64
    }

    pub(super) fn write_buf(&mut self) -> std::io::Result<()> {
        self.write_buf_with(true)
    }

    /// The buffer written as a whole piece. Out of line, so that `write`'s
    /// loop has one call that returns an answer at its boundary: with a
    /// second arm written into the loop, the loop's latch had a path
    /// through two calls to rejoin, and the loop reloaded the write's
    /// length from the stack at every turn for it, an instruction a write
    /// (`write_all`, the seal probe of `scripts/cost.sh`).
    #[inline(never)]
    pub(super) fn write_piece(&mut self) -> std::io::Result<()> {
        self.write_buf()
    }

    /// `write_buf`, with the writeback hint or without: the head a stream
    /// pushes out ahead of its first piece (`stream_hash`) is hinted with
    /// that piece, as the buffer path's head is, and not on its own -- a
    /// hint over the head alone wrote its page to the device once early
    /// and again at the finish's patch.
    pub(super) fn write_buf_with(&mut self, hint: bool) -> std::io::Result<()> {
        if self.forks != forked::forks_now() {
            return Err(forked::refusal());
        }
        let at = self.written;
        let held = self.stream_held();
        if held > 0 {
            // The stream's tail, held for a whole piece, ahead of the
            // buffer's bytes in one write: the close's records and the
            // index behind them as the buffer path writes them, one write
            // and the folios it makes.
            let src = self
                .stream_src
                .clone()
                .expect("a held stream has its table");
            let arena = src.stream_arena();
            let mut parts: Vec<&[u8]> = Vec::with_capacity(3);
            let (mut p, to) = (self.held_from, self.held_to);
            while p < to {
                let part = (to - p).min(arena.block_len() - (p & (arena.block_len() - 1)));
                parts.push(arena.slice(p, part));
                p += part;
            }
            parts.push(&self.buf);
            pwritev_all(&self.file, at, &parts, &mut self.fault)?;
            self.held_from = self.held_to;
        } else {
            let split = (self.prefix as usize).min(self.buf.len());
            if self.fault >= RUN_FAULT_WRITE {
                self.flush_attended(at, split)?;
            } else if at == 0 && split > 0 && split < self.buf.len() {
                self.file.plain().write_all_at(&self.buf[..split], 0)?;
                self.file
                    .plain()
                    .write_all_at(&self.buf[split..], split as u64)?;
            } else {
                self.file.plain().write_all_at(&self.buf, at)?;
            }
        }
        let total = (held + self.buf.len()) as u64;
        self.written += total;
        if hint {
            self.begin_writeback(at, total);
        }
        self.buf.clear();
        if self.ahead > 0 {
            self.landed()?;
        }
        if self.spread > 0 {
            self.spread_sync()?;
        }
        Ok(())
    }
}

/// `parts` written whole at file offset `at`, as one `pwritev` where the
/// kernel takes them in one: the kernel sizes the page cache's folios by
/// the write it sees and the offset it starts at, so a piece in two parts
/// -- a stream across an arena block, a tail with the index behind it --
/// goes as one write, as the buffer's pieces do. At the offset the writer
/// counts and not at the file's cursor: the same pieces at the same
/// offsets as a `writev` at the cursor, so the same folios, and the bytes
/// of a write that failed part way move nothing -- the next write lands
/// over them, at the offset the file is good to. A test's armed failure
/// (`RUN_FAULT_*`) stands in for the write: one that writes nothing, or
/// one that writes half of its first part and then fails, as a short
/// write followed by an error does; and a writer's state after a failure
/// (`RUN_ATTN_*`) is asked in the same compare (`run_write_fault`).
pub(super) fn pwritev_all(
    file: &vault::File,
    at: u64,
    parts: &[&[u8]],
    fault: &mut u8,
) -> std::io::Result<()> {
    if *fault >= RUN_FAULT_WRITE {
        return run_write_fault(file, at, parts, fault);
    }
    // A file of the directory's own, since one of a store's data file is
    // past the compare above (`RUN_FILE_PLACED`).
    let plain = file.plain();
    pwritev_loop(at, parts, |iov: &[std::io::IoSlice<'_>], at: u64| {
        plain.pwritev(iov, at)
    })
    .map_err(|e| file.said(e, "writing"))
}

/// A write past `pwritev_all`'s compare: the loop over `File::pwritev`, on
/// the file whichever kind it is.
pub(super) fn pwritev_at(file: &vault::File, at: u64, parts: &[&[u8]]) -> std::io::Result<()> {
    pwritev_loop(at, parts, |iov: &[std::io::IoSlice<'_>], at: u64| {
        file.pwritev(iov, at)
    })
    .map_err(|e| file.said(e, "writing"))
}

/// The loop of a positioned write: `call` is one `pwritev` of the slices
/// left at the offset reached, and a short count moves both on. Its one
/// caller on a write's path hands it the syscall itself; a test's short
/// write (`RUN_FAULT_SHORT`) hands it a call that is short once.
#[inline(always)]
pub(super) fn pwritev_loop(
    at: u64,
    parts: &[&[u8]],
    call: impl FnMut(&[std::io::IoSlice<'_>], u64) -> isize,
) -> std::io::Result<()> {
    // The slices on the stack for the few parts every caller hands it, a
    // vector past them. An empty part is a slice of no bytes, which the
    // call passes over.
    let left: usize = parts.iter().map(|p| p.len()).sum();
    let mut held = [std::io::IoSlice::new(&[]); WAL_SLICES];
    let mut iovs: Vec<std::io::IoSlice<'_>>;
    let iov: &mut [std::io::IoSlice<'_>] = if parts.len() <= held.len() {
        for (h, p) in held.iter_mut().zip(parts) {
            *h = std::io::IoSlice::new(p);
        }
        &mut held[..parts.len()]
    } else {
        iovs = parts.iter().map(|p| std::io::IoSlice::new(p)).collect();
        &mut iovs[..]
    };
    pwritev_slices(at, iov, left, call)
}

/// `pwritev_loop` of slices made already, `left` the bytes they hold, as
/// the log's write makes its own (`Wal::put_out`): the whole write in one
/// call where the kernel takes it whole, the count the only test after it.
#[inline(always)]
pub(super) fn pwritev_slices(
    mut at: u64,
    mut iov: &mut [std::io::IoSlice<'_>],
    mut left: usize,
    mut call: impl FnMut(&[std::io::IoSlice<'_>], u64) -> isize,
) -> std::io::Result<()> {
    if left == 0 {
        return Ok(());
    }
    loop {
        // No more slices to a call than the kernel takes (`IOV_MAX`): the
        // rest go in the calls after it, as a short count's do.
        let n = call(&iov[..iov.len().min(1024)], at);
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        let n = n as usize;
        if n >= left {
            return Ok(());
        }
        left -= n;
        std::io::IoSlice::advance_slices(&mut iov, n);
        at += n as u64;
    }
}

/// A write a writer's `fault` asks about (`pwritev_all`), out of the
/// write's path: refused once an fdatasync of the file has failed
/// (`RUN_ATTN_LOST`), since nothing written to it after is a byte any sync
/// can be trusted for -- which is also how the run's close refuses
/// (`AlignedWriter::into_inner`); a test's armed failure; and otherwise the
/// write, as `pwritev_all` makes it.
#[cold]
#[inline(never)]
pub(super) fn run_write_fault(
    file: &vault::File,
    at: u64,
    parts: &[&[u8]],
    fault: &mut u8,
) -> std::io::Result<()> {
    if *fault & RUN_ATTN_LOST != 0 {
        return Err(std::io::Error::other(
            "an fdatasync of the run's file failed, and no write to it after is trusted",
        ));
    }
    let seam = *fault & RUN_FAULT_SEAM;
    if seam < RUN_FAULT_WRITE {
        return pwritev_at(file, at, parts);
    }
    #[cfg(all(test, feature = "testing"))]
    if seam == RUN_FAULT_TAIL
        && (at == 0 || parts.iter().map(|p| p.len()).sum::<usize>() % 4096 == 0)
    {
        return pwritev_at(file, at, parts);
    }
    if seam == RUN_FAULT_SHORT {
        *fault &= !RUN_FAULT_SEAM;
        let mut short = true;
        return pwritev_loop(at, parts, |iov: &[std::io::IoSlice<'_>], at: u64| {
            let cut = if std::mem::take(&mut short) {
                (iov[0].len() / 2).max(1)
            } else {
                usize::MAX
            };
            let mut n = 0isize;
            let mut off = at;
            for v in iov {
                let take = v.len().min(cut - n as usize);
                if take == 0 {
                    break;
                }
                if file.write_all_at(&v[..take], off).is_err() {
                    return -1;
                }
                n += take as isize;
                off += take as u64;
            }
            n
        });
    }
    let partial = seam == RUN_FAULT_PARTIAL;
    let next = if seam == RUN_FAULT_TWICE {
        RUN_FAULT_WRITE
    } else {
        0
    };
    *fault = (*fault & !RUN_FAULT_SEAM) | next;
    if partial {
        if let Some(p) = parts.iter().find(|p| !p.is_empty()) {
            file.write_all_at(&p[..(p.len() / 2).max(1)], at)?;
        }
    }
    Err(std::io::Error::other(if partial {
        "the run's write failed after a partial write (injected)"
    } else {
        "the run's write failed (injected)"
    }))
}

/// The most a run's helper waits for the writeback of at a time
/// (`AlignedWriter::back`): a block of the run's table (`STREAM_SHIFT`),
/// or a quarter of `SegmentOptions::sync_ahead` where that is less. A block
/// is given up once the device has taken its bytes, and until then the run
/// takes a fresh one, every page of it a fault. A wait and not a sync, since
/// a sync flushes the device and nothing here is acknowledged; where only a
/// sync says that the bytes were taken (`vault::File::written_back`), the
/// helper makes the one and leaves the rest to `sync_ahead`'s.
pub(super) const RUN_BACK: u64 = 1 << STREAM_SHIFT;

/// How long the file of a run that syncs no commit is when its helper begins
/// to make the blocks its table takes next (`HelperShared::stock`): two of
/// them, which is where the thread starts for its waits by default. A shorter
/// run starts no thread, or one that is left its first whole piece to write
/// (`AlignedWriter::left_behind`), and either way its writer makes the second
/// block, on a huge page where this processor is quick about one
/// (`blocks::BlockPool::large`) and a step at a time where not
/// (`ByteArena::pages_to`). Each of the other ways was slower than eee5b8bca
/// on some processor (`PERF_BASE=eee5b8bca sh
/// bench/scripts/duet.sh all TEST`). With a thread started within the first
/// block to make the second, a load of thirty thousand keys ran 6 to 8%
/// slower on two of AMD's (`supdb-ingest:load-put:30000` at d01e6fa34). With
/// the second on a huge page on every processor, its longest commit was 15 to
/// 85% longer on two of Intel's (`supdb-ingest:load:30000` at 824264ad1). With
/// each block a step at a time on every one, loads of forty to a hundred
/// thousand keys ran 3 to 8% slower on one of AMD's
/// (`supdb-ingest:load-put:40000` at 7124f05f8).
pub(super) const RUN_STOCKS_FROM: u64 = 2 << STREAM_SHIFT;

/// The thread behind a segment's writer (`SegmentOptions::sync_ahead`):
/// it syncs the file whenever `ahead` bytes are on it past what is synced,
/// an fdatasync on an open file description of its own
/// (`AlignedWriter::helper_description`), so the fsync that
/// closes the segment finds the device holding all but the last pieces;
/// and it hashes the key section's checksum pieces as they land, read
/// back from the page cache, so the finish takes its row from the thread
/// and reads nothing.
///
/// The writeback hint (`AlignedWriter::begin_writeback`) moves a piece from this guest's
/// page cache to the device's, and the fsync that closed a 40 MB segment
/// still paid 24 ms after every piece's writeback had finished: the device
/// flushing its own cache to what is behind it, which nothing but an fsync
/// asks for. A probe writing 40 MB at the load's pace, a flush every 8 MB
/// on a thread, saw the closing fsync fall from 25 ms to 0.2 and the
/// writer's longest write stay at half a millisecond; the flushes, 31 ms
/// in all, ran beside the writer. The row's re-read of the section was
/// then the close's largest piece, 11.5 ms of a 29 ms flush at three
/// hundred thousand keys, and it moved here for the same reason.
///
/// The thread parks until a landing wakes it (`AlignedWriter::landed`);
/// told to stop, it hashes to the section's end and exits. Behind a run it waits for the
/// writeback of each `RUN_BACK` too, which gives the run's table its blocks
/// back and is no sync, and makes the blocks the table takes meanwhile
/// (`HelperShared::stock`). A failure of either is kept
/// for the writer's next sync and for `finish`, each of which answers it
/// whatever its own fdatasync returns; a read that fails
/// ends the hashing where it is, and the finish reads the rest itself.
pub(super) struct WriterHelper {
    pub(super) shared: std::sync::Arc<HelperShared>,
    pub(super) thread: Option<crate::bytes::ThreadHandle<()>>,
    /// The forks behind the process that spawned it: a child of it has a
    /// copy of all this and no thread (`db::forked`).
    pub(super) forks: u64,
    /// The landings that woke the thread (`AlignedWriter::landed`).
    #[cfg(test)]
    pub(super) wakes: u64,
}

/// The bytes of a section the helper hashes at a time, and is woken for.
const HELPER_HASHES: usize = 1 << 20;

/// What the thread and its writer say to each other. It holds nothing of the
/// run's table, which the thread has to itself (`Writes`): a run that closed
/// unsynced keeps this for the thread's word past the landing that lets the
/// table go (`LooseRun::helper`).
pub(super) struct HelperShared {
    /// How far behind its writer the thread works (`Behind`); `back` zero
    /// from where the thread finds that no range is waited for here, or the
    /// finish wants no block back (`AlignedWriter::end_waits`).
    pub(super) ahead: u64,
    pub(super) back: AtomicU64,
    /// The pool of the run's table, and whether the run goes on taking blocks
    /// from it (`AlignedWriter::end_waits`).
    pub(super) stock: Option<std::sync::Arc<blocks::BlockPool>>,
    pub(super) stocks: std::sync::atomic::AtomicBool,
    /// How far of the file the thread is asked to write, where it writes the
    /// run's pieces (`AlignedWriter::behind`).
    pub(super) asked: AtomicU64,
    /// Whether it writes none, for a write the device refused or its end;
    /// and who waits for one (`wrote`).
    pub(super) refused: std::sync::Mutex<bool>,
    pub(super) wrote: std::sync::Condvar,
    /// Bytes on the file, as the writer tells it (`AlignedWriter::landed`):
    /// none until it first does, so that a thread begins with nothing to
    /// hash or sync, whatever the writer has synced, and finds the row it
    /// was handed. The thread's own to move while it has a piece to write.
    pub(super) landed: AtomicU64,
    /// Bytes synced, by this thread or by the writer itself.
    pub(super) synced: AtomicU64,
    /// Bytes the device has taken, for the run's table to give up its
    /// blocks below: synced, or their writeback waited for and its error
    /// read (`vault::File::written_back`). Never what a power cut keeps,
    /// which is `synced`'s to say.
    pub(super) taken: AtomicU64,
    pub(super) stop: std::sync::atomic::AtomicBool,
    /// The first error's code of an fdatasync or of a writeback waited
    /// for, zero for none.
    pub(super) error: std::sync::atomic::AtomicI32,
    pub(super) flushes: std::sync::Arc<AtomicU64>,
    pub(super) hashed: std::sync::Arc<AtomicU64>,
    /// The key section's first whole piece boundary (`u64::MAX`: no
    /// section yet), where the hashing has reached, and the section's end
    /// (`u64::MAX` until the finish names it); the pieces' CRCs in order.
    pub(super) hash_from: AtomicU64,
    pub(super) hashed_to: AtomicU64,
    pub(super) section_end: AtomicU64,
    pub(super) row: std::sync::Mutex<Vec<u32>>,
}

impl HelperShared {
    /// The failure of an fdatasync the thread made, where it stored one: the
    /// system's code alone, to which `named` gives the file.
    pub(super) fn failure(
        &self,
        named: impl FnOnce(std::io::Error) -> std::io::Error,
    ) -> Option<std::io::Error> {
        let code = self.error.load(AtomicOrdering::Acquire);
        (code != 0).then(|| named(vault::sync_failed(std::io::Error::from_raw_os_error(code))))
    }

    /// The answer of a sync or a writeback the thread made: a failure's
    /// code stored, before the extent it covers is moved.
    fn answered(&self, r: std::io::Result<()>, seams: Option<&HelperSeams>) {
        let Err(e) = r else { return };
        let code = crate::error::raw_code(&e).unwrap_or(libc::EIO);
        let _ =
            self.error
                .compare_exchange(0, code, AtomicOrdering::AcqRel, AtomicOrdering::Acquire);
        // Counted after the error is stored: a test that sees the count
        // sees the error.
        if let Some(m) = seams {
            m.counted();
        }
    }

    /// Whether a file of `landed` bytes has the thread a sync to make.
    fn owes_sync(&self, landed: u64) -> bool {
        landed.saturating_sub(self.synced.load(AtomicOrdering::Acquire)) >= self.ahead
    }

    /// The writeback it has it to wait for, a range of `back` bytes, by
    /// where it starts and its length. `taken` is read here alone: the
    /// writer's own sync moves it, and a range from a later reading would
    /// end past `landed`, over bytes nothing has written.
    fn owes_wait(&self, landed: u64) -> Option<(u64, u64)> {
        let back = self.back.load(AtomicOrdering::Relaxed);
        let taken = self.taken.load(AtomicOrdering::Acquire);
        (back > 0 && landed.saturating_sub(taken) >= back).then_some((taken, back))
    }

    /// Whether it has it a piece to write.
    fn owes_write(&self) -> bool {
        self.landed.load(AtomicOrdering::Relaxed) < self.asked.load(AtomicOrdering::Acquire)
            && !self.stop.load(AtomicOrdering::Relaxed)
            && !*self.refused.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether it has it a buffer of the section to hash.
    fn owes_hash(&self, landed: u64) -> bool {
        self.hash_from.load(AtomicOrdering::Acquire) != u64::MAX
            && landed.saturating_sub(self.hashed_to.load(AtomicOrdering::Acquire))
                >= HELPER_HASHES as u64
    }

    /// Whether the thread has work over a file of `landed` bytes: what its
    /// writer wakes it for, by the questions its own turn asks. Every extent
    /// asked about only grows, and is moved by the thread once the work is
    /// done, so a writer that reads an old one wakes the thread once too
    /// often and never once too few. A block to make is no such question: the
    /// thread makes those at the turns its other work gives it (`stock`). A
    /// stop wakes it for the rest (`WriterHelper::request_stop`).
    pub(super) fn owes(&self, landed: u64) -> bool {
        self.owes_wait(landed).is_some() || self.owes_sync(landed) || self.owes_hash(landed)
    }

    /// The blocks the run's table takes next, put in its pool before the
    /// writer comes to them, whose commits would else make them. Two are kept
    /// ready from `RUN_STOCKS_FROM` on, since a wait of the thread's for the
    /// device can last longer than the writer takes to fill one. A block the
    /// table was given back it takes before any of these
    /// (`ByteArena::block_at`), so where the device keeps up with the writer
    /// no more than those two are made.
    pub(super) fn stock(&self, landed: u64) {
        let Some(pool) = &self.stock else { return };
        if landed < RUN_STOCKS_FROM {
            return;
        }
        pool.stock(1 << STREAM_SHIFT, 2, || {
            self.stocks.load(AtomicOrdering::Relaxed) && !self.stop.load(AtomicOrdering::Relaxed)
        });
    }

    /// The run's whole pieces the thread is asked for, written from the table
    /// that holds them, one write a piece, so that the page cache keeps each
    /// in one page (`HELD_RUN_PIECE`), and the device started on each. One it
    /// is refused is the last it tries, and the writer's to write from there,
    /// whose failure is answered.
    fn write(&self, w: &Writes, file: &vault::File, seams: Option<&HelperSeams>) {
        while self.owes_write() {
            let to = self.asked.load(AtomicOrdering::Acquire);
            let at = self.landed.load(AtomicOrdering::Relaxed);
            let end = ((at / w.piece + 1) * w.piece).min(to);
            let fault = seams.is_some_and(|m| m.refuses_write());
            let r = if fault {
                Err(err("injected"))
            } else {
                w.piece(file, at, end)
            };
            let mut refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
            *refused |= r.is_err();
            if r.is_ok() {
                self.landed.store(end, AtomicOrdering::Release);
            }
            self.wrote.notify_all();
            let ended = *refused;
            drop(refused);
            if !ended {
                file.start_writeback(at, end - at);
            }
        }
    }

    /// How far the file goes once it is `least` long or the thread writes no
    /// more of it, and whether it does not.
    fn wrote(&self, least: u64) -> (u64, bool) {
        let mut refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let landed = self.landed.load(AtomicOrdering::Acquire);
            if *refused || landed >= least {
                return (landed, *refused);
            }
            refused = self.wrote.wait(refused).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn set_section(&self, at: u64) {
        let piece = 1u64 << flatindex::PIECE_SHIFT;
        let from = at.div_ceil(piece) * piece;
        self.hashed_to.store(from, AtomicOrdering::Release);
        self.hash_from.store(from, AtomicOrdering::Release);
    }
}

/// A test's seams handed to a helper thread: `None` to the thread of
/// every writer but a test's.
pub(super) struct HelperSeams {
    pub(super) fail: Option<std::sync::Arc<AtomicU64>>,
    pub(super) fault: Option<std::sync::Arc<HelperFault>>,
}

impl HelperSeams {
    #[cold]
    #[inline(never)]
    pub(super) fn sync(&self, dup: &vault::File) -> std::io::Result<()> {
        if self.fail.is_some() {
            return Err(std::io::Error::from_raw_os_error(libc::EIO));
        }
        match &self.fault {
            Some(f) => f.helper_sync(dup),
            None => dup.sync_data(),
        }
    }

    /// `vault::File::written_back`, failed where a sync would be.
    #[cold]
    #[inline(never)]
    pub(super) fn written_back(
        &self,
        dup: &vault::File,
        at: u64,
        len: u64,
    ) -> std::io::Result<bool> {
        if self.fail.is_some() || self.fault.as_ref().is_some_and(|f| f.armed()) {
            return self.sync(dup).map(|()| true);
        }
        if let Some(f) = &self.fault {
            f.before_wait();
        }
        let ranges = self.fault.as_ref().is_some_and(|f| f.ranges());
        dup.written_back(at, len).map(|alone| alone || ranges)
    }

    /// Whether a test has the thread's next write of a piece refused.
    #[cold]
    #[inline(never)]
    pub(super) fn refuses_write(&self) -> bool {
        self.fault.as_ref().is_some_and(|f| f.refuses_write())
    }

    #[cold]
    #[inline(never)]
    pub(super) fn counted(&self) {
        if let Some(c) = &self.fail {
            c.fetch_add(1, AtomicOrdering::Release);
        }
        if let Some(f) = &self.fault {
            f.count_failed();
        }
    }

    pub(super) fn sync_at_stop(&self) -> bool {
        self.fault.as_ref().is_some_and(|f| f.armed())
    }

    /// The thread has looked for pieces to hash, and `found` some or none.
    #[cold]
    #[inline(never)]
    pub(super) fn looked(&self, found: bool) {
        if let Some(f) = &self.fault {
            f.looked(found);
        }
    }

    /// Where the test asks it, the thread begins only once a stop is
    /// asked (`HelperFault::start_after_stop`).
    #[cold]
    #[inline(never)]
    pub(super) fn start(&self, s: &HelperShared) {
        if self.fault.as_ref().is_some_and(|f| f.starts_after_stop()) {
            while !s.stop.load(AtomicOrdering::Acquire) {
                std::thread::park();
            }
        }
    }
}

/// How far behind its writer the thread works, in bytes of the file: what
/// it syncs at a time, and what it waits for the writeback of; where it
/// puts the blocks it makes (`AlignedWriter::ahead`, `back`, `stock`); and
/// what it writes.
pub(super) struct Behind {
    pub(super) ahead: u64,
    pub(super) back: u64,
    pub(super) stock: Option<std::sync::Arc<blocks::BlockPool>>,
    pub(super) writes: Option<Writes>,
}

/// The record stream a helper writes: the table that holds it, where in the
/// file its first byte lies, and the pieces it goes in. The thread's own, and
/// gone with it: a join of the thread leaves no hold of its on the table.
pub(super) struct Writes {
    pub(super) table: std::sync::Arc<MemTable>,
    pub(super) base: u64,
    pub(super) piece: u64,
}

impl Writes {
    /// The file's bytes from `at` to `end`, one write whatever blocks of the
    /// table they lie in. The writer asked for them behind the last of them
    /// it laid down, and the table gives up no block the device has not taken.
    fn piece(&self, file: &vault::File, at: u64, end: u64) -> std::io::Result<()> {
        let arena = self.table.stream_arena();
        let (mut p, to) = ((at - self.base) as usize, (end - self.base) as usize);
        let mut parts: Vec<&[u8]> = Vec::with_capacity(2);
        while p < to {
            let part = (to - p).min(arena.block_len() - (p & (arena.block_len() - 1)));
            parts.push(arena.slice(p, part));
            p += part;
        }
        pwritev_at(file, at, &parts)
    }
}

/// Says as the thread ends, a panic's unwinding included, that it writes no
/// more: nobody waits for it past then.
struct Ended<'a>(&'a HelperShared);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        *self.0.refused.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.0.wrote.notify_all();
    }
}

impl WriterHelper {
    /// The thread, with a test's `seams` where `SEAMED` (`HelperSeams::start`
    /// before its loop) and with none otherwise.
    pub(super) fn spawn<const SEAMED: bool>(
        dup: vault::File,
        behind: Behind,
        synced: u64,
        section: Option<u64>,
        flushes: std::sync::Arc<AtomicU64>,
        hashed: std::sync::Arc<AtomicU64>,
        seams: Option<HelperSeams>,
    ) -> std::io::Result<WriterHelper> {
        if SEAMED {
            if let Some(f) = seams.as_ref().and_then(|m| m.fault.as_ref()) {
                f.thread()?;
            }
        }
        let shared = std::sync::Arc::new(HelperShared {
            ahead: behind.ahead,
            back: AtomicU64::new(behind.back),
            stock: behind.stock,
            stocks: std::sync::atomic::AtomicBool::new(true),
            asked: AtomicU64::new(0),
            refused: std::sync::Mutex::new(false),
            wrote: std::sync::Condvar::new(),
            landed: AtomicU64::new(0),
            synced: AtomicU64::new(synced),
            taken: AtomicU64::new(synced),
            stop: std::sync::atomic::AtomicBool::new(false),
            error: std::sync::atomic::AtomicI32::new(0),
            flushes,
            hashed,
            hash_from: AtomicU64::new(u64::MAX),
            hashed_to: AtomicU64::new(u64::MAX),
            section_end: AtomicU64::new(u64::MAX),
            row: std::sync::Mutex::new(Vec::new()),
        });
        if let Some(at) = section {
            shared.set_section(at);
        }
        let (s, writes) = (shared.clone(), behind.writes);
        let helps = move || {
            if SEAMED {
                if let Some(m) = &seams {
                    m.start(&s);
                }
            }
            // Covered, not counted: its writer's finish joins it, and
            // its writer is on a seal's or a merge's thread, which a
            // crash waits for.
            let _covered = vault::counted("joined by its writer's finish, on a counted thread");
            WriterHelper::run::<SEAMED>(&s, writes.as_ref(), &dup, seams.as_ref())
        };
        let thread = thread_named("supdb-helper").spawn(helps)?;
        Ok(WriterHelper {
            shared,
            thread: Some(thread),
            forks: forked::forks_now(),
            #[cfg(test)]
            wakes: 0,
        })
    }

    pub(super) fn run<const SEAMED: bool>(
        s: &HelperShared,
        writes: Option<&Writes>,
        dup: &vault::File,
        seams: Option<&HelperSeams>,
    ) {
        let piece = 1u64 << flatindex::PIECE_SHIFT;
        let mut buf = vec![0u8; HELPER_HASHES];
        let _ended = Ended(s);
        loop {
            if let Some(w) = writes {
                s.write(w, dup, seams);
            }
            let landed = s.landed.load(AtomicOrdering::Acquire);
            // Before the thread waits for the device or a landing.
            s.stock(landed);
            // The section's pieces whole on the file, hashed in order.
            let from = s.hash_from.load(AtomicOrdering::Acquire);
            if from != u64::MAX {
                let end = landed.min(s.section_end.load(AtomicOrdering::Acquire));
                let at = s.hashed_to.load(AtomicOrdering::Acquire);
                let to = at + end.saturating_sub(at) / piece * piece;
                if SEAMED {
                    if let Some(m) = seams {
                        m.looked(at < to);
                    }
                }
                let mut off = at;
                while off < to {
                    let n = ((to - off) as usize).min(buf.len());
                    if dup.read_exact_at(&mut buf[..n], off).is_err() {
                        break;
                    }
                    let mut row = s.row.lock().unwrap_or_else(|e| e.into_inner());
                    for p in buf[..n].chunks_exact(piece as usize) {
                        row.push(block::crc32(p));
                    }
                    s.hashed
                        .fetch_add(n as u64 / piece, AtomicOrdering::Relaxed);
                    off += n as u64;
                }
                if off > at {
                    s.hashed_to.store(off, AtomicOrdering::Release);
                }
            }
            let stop = s.stop.load(AtomicOrdering::Acquire);
            // No sync begins once a stop is asked: the fsync that closes
            // the segment covers what is left, and the finish waits for the
            // join.
            if (!stop || seams.is_some_and(HelperSeams::sync_at_stop)) && s.owes_sync(landed) {
                // A test's failure stands in for the fdatasync, as a device
                // error the helper's sync met leaves the range unsynced.
                let r = match seams {
                    Some(m) => m.sync(dup),
                    None => dup.sync_data(),
                };
                s.answered(r, seams);
                s.synced.fetch_max(landed, AtomicOrdering::AcqRel);
                s.taken.fetch_max(landed, AtomicOrdering::AcqRel);
                s.flushes.fetch_add(1, AtomicOrdering::Relaxed);
                continue;
            }
            // After the sync, which is due by the bytes: a device no faster
            // than the writer has a wait due at every turn.
            let wait = if stop { None } else { s.owes_wait(landed) };
            if let Some((taken, back)) = wait {
                let r = match seams {
                    Some(m) => m.written_back(dup, taken, back),
                    None => dup.written_back(taken, back),
                };
                if let Ok(false) = r {
                    // No range is waited for here, so the blocks wait
                    // for the syncs from now on.
                    s.back.store(0, AtomicOrdering::Relaxed);
                    s.synced.fetch_max(landed, AtomicOrdering::AcqRel);
                    s.taken.fetch_max(landed, AtomicOrdering::AcqRel);
                    s.flushes.fetch_add(1, AtomicOrdering::Relaxed);
                    continue;
                }
                s.answered(r.map(|_| ()), seams);
                s.taken.fetch_max(taken + back, AtomicOrdering::AcqRel);
                continue;
            }
            if stop {
                // A stop is asked after the section's last write; whatever
                // landed since the loads above is hashed first.
                if s.landed.load(AtomicOrdering::Acquire) != landed {
                    continue;
                }
                break;
            }
            std::thread::park();
        }
    }

    pub(super) fn unpark(&self) {
        if let Some(t) = &self.thread {
            t.thread().unpark();
        }
    }

    /// Ask the thread to hash what is left, start no sync, and exit;
    /// nothing waits here.
    pub(super) fn request_stop(&self) {
        self.shared.stop.store(true, AtomicOrdering::Release);
        self.unpark();
    }

    /// Told to stop and joined. In a child its process forked there is
    /// nothing to join, and the handle is left as it is.
    pub(super) fn stop(&mut self) {
        if let Some(t) = self.thread.take() {
            if self.forks != forked::forks_now() {
                std::mem::forget(t);
                return;
            }
            self.shared.stop.store(true, AtomicOrdering::Release);
            t.thread().unpark();
            let _ = t.join();
        }
    }

    /// The thread joined: the error any of its syncs met, else the section
    /// pieces it hashed, if it was given a section.
    pub(super) fn finish(mut self) -> std::io::Result<Option<HelperRow>> {
        // Asked ahead of the row's lock, which the thread may have held at
        // the fork.
        if self.forks != forked::forks_now() {
            return Err(forked::refusal());
        }
        self.stop();
        match self.shared.error.load(AtomicOrdering::Acquire) {
            0 => {}
            code => return Err(vault::sync_failed(std::io::Error::from_raw_os_error(code))),
        }
        let from = self.shared.hash_from.load(AtomicOrdering::Acquire);
        if from == u64::MAX {
            return Ok(None);
        }
        let crcs = std::mem::take(&mut *self.shared.row.lock().unwrap_or_else(|e| e.into_inner()));
        let to = self.shared.hashed_to.load(AtomicOrdering::Acquire);
        // The row is indexed by where a piece lies (`row_for`), so one that
        // is not a CRC per piece would be written over the wrong ones.
        if from + ((crcs.len() as u64) << flatindex::PIECE_SHIFT) != to {
            return Err(std::io::Error::other(
                "segment writer: the helper's row is not a checksum per piece",
            ));
        }
        Ok(Some(HelperRow { from, to, crcs }))
    }
}

impl Drop for WriterHelper {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::io::Write for AlignedWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut rest = data;
        while !rest.is_empty() {
            let room = self.until_boundary() - self.buf.len();
            let take = room.min(rest.len());
            if self.own_on && self.section.is_some() {
                let at = self.pos() + self.buf.len() as u64;
                self.own_hash(at, &rest[..take]);
            }
            self.buf.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.buf.len() == self.until_boundary() {
                self.write_piece()?;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() || self.stream_held() > 0 {
            self.write_buf()?;
        }
        self.file.flush()
    }
}

impl AlignedWriter {
    /// Bytes the file holds; the buffer's are not among them.
    pub(super) fn file_written(&self) -> u64 {
        self.written
    }

    /// Bytes of the file the device has taken, by a sync of the writer's or
    /// by its helper's word (`HelperShared::taken`). The helper moves its
    /// extent past a failure as well, its error stored first, so the extent
    /// is read before the error is asked for, and counts for nothing behind
    /// one.
    pub(super) fn file_taken(&self) -> u64 {
        let ahead = self.helper.as_ref().map_or(0, |h| {
            let to = h.shared.taken.load(AtomicOrdering::Acquire);
            match h.shared.error.load(AtomicOrdering::Acquire) {
                0 => to,
                _ => 0,
            }
        });
        self.synced.max(ahead)
    }

    /// `flush`, with no writeback hint over what it writes.
    pub(super) fn flush_unhinted(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() || self.stream_held() > 0 {
            self.write_buf_with(false)?;
        }
        Ok(())
    }
}

/// The keys of a run whose writer kept none (`SegmentWriter::set_deferred_keys`),
/// answered by position in key order by the table that holds them: the
/// i-th key, and where its record starts in the record section.
pub(crate) trait KeySource {
    fn len(&self) -> usize;
    /// The i-th key, for the few the finish samples before its pass.
    fn key_at(&self, i: usize) -> &[u8];
    /// The i-th key and where its record starts in the record section:
    /// the finish's one pass asks this once per key, and hashes it.
    fn at(&self, i: usize) -> (&[u8], u32);
}

/// What a finish's composition of the trailer makes: the section's header,
/// the trailer, the section's length and the Bloom where one was asked for.
pub(super) type Composed = (Vec<u8>, blocks::BigVec<u8>, usize, Option<BlockedBloom>);

/// The walks an open made of the runs it will take, by run id
/// (`Db::run_refusals`).
pub(super) type RunWalks = std::collections::BTreeMap<u64, RunWalk>;

/// The composition a finish asks for where its writer's keys were
/// deferred (`SegmentWriter::finish_unsynced_from`).
pub(super) type ComposeFn<'a> = dyn FnMut(&SegmentWriter) -> Result<Composed> + 'a;

/// What a piece writer's finish from a key source hands back: the
/// segment's file, the ordered index's bytes and the landing's facts where
/// they were composed (`PieceWriter::finish_unsynced_from`).
pub(super) type PieceFinished = (
    vault::File,
    crate::ordindex::IndexBytes,
    Option<(BlockedBloom, Tombs)>,
);

/// What the file of a run of ordered ingest holds up to its last good
/// commit marker (`SegmentWriter::walk_run`): where each committed record
/// starts in the record section, the file offset the last good marker
/// ends at, and the key and value bytes of the records, which a segment
/// records as its payload. The records are read where they lie, through a
/// mapping of the file the walk keeps; a walk of no record keeps none.
// The door (tests/data/door.txt): a run's file mapped from a handle the door gave.
#[allow(clippy::disallowed_types)]
pub(crate) struct RunWalk {
    pub(super) map: Option<memmap2::MmapRaw>,
    pub(super) offs: Vec<u32>,
    pub(super) end: u64,
    pub(super) payload: u64,
    /// The furthest file offset a marker standing whole past `end` says a
    /// returned sync had covered (`DIRECT_MARK_NAMED`): the record
    /// section's start where those markers name nothing, and zero where
    /// none stands there. Past `end`, a commit a sync covered is not
    /// read (`RunWalk::whole`).
    pub(super) named: u64,
    /// The seed the run's note carries (`RUN_NOTE_SEEDED`), whose CRC its
    /// markers' CRCs are xored with; none for a run whose note is of a
    /// kind before.
    pub(super) seed: Option<u64>,
}

impl RunWalk {
    /// Where a run's record section begins in its file: past the
    /// superblock region and the section's header, with no head reserve.
    pub(super) const BASE: usize = crate::format::SUPER as usize + flatindex::HEADER;

    /// The committed records.
    pub(crate) fn len(&self) -> usize {
        self.offs.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.offs.is_empty()
    }

    /// The refusal where a marker past the walk's end names bytes the
    /// walk did not reach (`DIRECT_MARK`): asked before anything of the
    /// file, or of the directory it is in, is changed.
    pub(crate) fn whole(&self, path: &Path) -> Result<()> {
        if self.named <= self.end {
            return Ok(());
        }
        Err(RunWalk::named_past(path, self.named, self.end))
    }

    #[cold]
    pub(super) fn named_past(path: &Path, named: u64, end: u64) -> std::io::Error {
        err(&format!(
            "refused: the run of ordered ingest in {} reads whole to byte {end}, and a commit \
             marker past it says every byte below {named} was on the device when it was \
             written: a durable commit is missing; nothing was removed",
            RunWalk::shown(path),
        ))
    }

    /// The run's file as a refusal names it.
    pub(super) fn shown(path: &Path) -> std::borrow::Cow<'_, str> {
        path.file_name()
            .map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy())
    }

    /// The furthest offset a marker standing whole in `buf` at or past
    /// `end` names as covered by a returned sync, zero for none: each
    /// place the marker's head and tag stand, held to the CRC of the
    /// batch its length says lies before it and of its own words, from the
    /// run's seed. A caller's value may be packed with such places, each naming a batch
    /// that reaches back to the file's start: a batch past two strides of
    /// `PrefixSums` is hashed at its two ends and no further.
    pub(super) fn named_from(buf: &[u8], end: usize, seed: u64) -> u64 {
        let base = RunWalk::BASE;
        let start_crc = seed_crc(seed);
        let mut head = [0u8; 8];
        head[4..8].copy_from_slice(&DIRECT_MARK_NAMED);
        let head = u64::from_le_bytes(head);
        let mut sums = PrefixSums::new(&buf[base.min(buf.len())..]);
        let mut named = 0u64;
        let mut q = end;
        while q + DIRECT_MARK_LEN <= buf.len() {
            let w = u64::from_le_bytes(buf[q..q + 8].try_into().expect("eight"));
            if w != head {
                q += 1;
                continue;
            }
            let word =
                |at: usize| u32::from_le_bytes(buf[q + at..q + at + 4].try_into().expect("four"));
            let len = word(12) as usize;
            if len <= q - base
                && word(8)
                    == block::crc32_resume(
                        sums.span(q - base - len, q - base),
                        &buf[q + 12..q + 24],
                    ) ^ start_crc
            {
                named = named.max(base as u64 + word(20) as u64);
                q += DIRECT_MARK_LEN;
            } else {
                q += 1;
            }
        }
        named
    }

    /// From where the run's file at `path` may hold bytes a failed sync lost
    /// while the page cache kept them: the
    /// place its last marker says a returned sync had covered
    /// (`DIRECT_MARK_NAMED`), before which only the head is written again;
    /// the section's start where it has none to say. A marker stands at the
    /// end of what was committed, so it is looked for from the file's end,
    /// past the zeroes of room made ahead and no further than
    /// `LAST_MARK_REACH`.
    // The door (tests/data/door.txt): a run's file mapped from a handle the door gave.
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub(super) fn doubted(path: &Path) -> Result<u64> {
        const LAST_MARK_REACH: usize = 1 << 20;
        let base = RunWalk::BASE;
        let file = vault::open(path)?;
        if file.len()? <= base as u64 {
            return Ok(0);
        }
        // SAFETY: a read-only view of a file this open holds the store's
        // lock over, dropped before anything writes it.
        let map = vault::mapped(unsafe { memmap2::Mmap::map(file.as_os()?) })?;
        let buf: &[u8] = &map;
        // A run with no seed has no marker a caller's value cannot forge.
        let Some((_, _, seed)) = seeded_note_of(buf) else {
            return Ok(0);
        };
        let written = buf.len()
            - buf
                .rchunks(8)
                .take_while(|w| w.iter().all(|&b| b == 0))
                .map(<[u8]>::len)
                .sum::<usize>();
        // The marker's own last bytes may be the zeroes stepped over.
        let last = (written + DIRECT_MARK_LEN).min(buf.len());
        let word = |at: usize| u32::from_le_bytes(buf[at..at + 4].try_into().expect("four"));
        // Values packed with what reads as a marker each name a batch to
        // hash: no more is hashed for them than the file holds.
        let mut left = buf.len();
        let named = (base.max(last.saturating_sub(LAST_MARK_REACH))..=last - DIRECT_MARK_LEN)
            .rev()
            .filter(|&q| buf[q..q + 4] == [0; 4] && buf[q + 4..q + 8] == DIRECT_MARK_NAMED)
            .find_map(|q| {
                let batch = (q - base).checked_sub(word(q + 12) as usize)?;
                left = left.checked_sub(q - base - batch)?;
                let crc = block::crc32_resume(crc32(&buf[base + batch..q]), &buf[q + 12..q + 24]);
                (word(q + 8) == crc ^ seed_crc(seed)).then(|| word(q + 20))
            });
        Ok(named.map_or(0, |n| base as u64 + n as u64))
    }

    /// Whether the key section's header a close wrote stands, and the walk
    /// ended where it says the record section does.
    pub(super) fn reads_whole_section(&self) -> bool {
        let Some(map) = self.map.as_ref() else {
            return false;
        };
        // SAFETY: as `names_a_sync`.
        let buf: &[u8] = unsafe { std::slice::from_raw_parts(map.as_ptr(), map.len()) };
        let at = crate::format::SUPER as usize;
        let Some(head) = buf.get(at..).and_then(flatindex::Header::parse) else {
            return false;
        };
        RunWalk::BASE as u64 + head.recs_len as u64 == self.end
    }

    /// Whether the file's first page says a sync of it returned
    /// (`RUN_SYNCED_OFF`).
    pub(super) fn said_synced(&self) -> bool {
        self.map.as_ref().is_some_and(|m| {
            // SAFETY: as `names_a_sync`.
            run_said_synced(unsafe { std::slice::from_raw_parts(m.as_ptr(), m.len()) })
        })
    }

    /// Whether the file's first page says so, or any marker standing whole in the file, inside
    /// the walk or past it, names bytes a returned sync had covered
    /// (`DIRECT_MARK_NAMED`): what says a run's file was synced once, and
    /// with it the note in its first bytes.
    pub(super) fn names_a_sync(&self) -> bool {
        let Some(map) = self.map.as_ref() else {
            return false;
        };
        // SAFETY: the walk's own read-only mapping of the file, which
        // nothing writes while the open that walked it decides.
        let buf: &[u8] = unsafe { std::slice::from_raw_parts(map.as_ptr(), map.len()) };
        if self.said_synced() {
            return true;
        }
        if let Some(seed) = self.seed {
            return RunWalk::named_from(buf, RunWalk::BASE, seed) > RunWalk::BASE as u64;
        }
        // With no note to read there is no seed to hold a marker's CRC to:
        // the markers are found by the records' lengths from the section's
        // start, where a value's bytes are inside a record and stepped
        // over, and a marker is one whose batch length and count agree with
        // the records before it.
        let base = RunWalk::BASE;
        let (mut p, mut batch, mut records) = (base, base, 0u64);
        while p + 4 <= buf.len() {
            let klen = u16::from_le_bytes([buf[p], buf[p + 1]]);
            let n = u16::from_le_bytes([buf[p + 2], buf[p + 3]]);
            if klen == 0 && n == 0 {
                if p + DIRECT_MARK_LEN > buf.len() || buf[p + 4..p + 8] != DIRECT_MARK_NAMED {
                    break;
                }
                let word = |at: usize| {
                    u32::from_le_bytes(buf[p + at..p + at + 4].try_into().expect("four"))
                };
                if word(12) as usize != p - batch || u64::from(word(16)) != records {
                    break;
                }
                if word(20) > 0 {
                    return true;
                }
                p += DIRECT_MARK_LEN;
                batch = p;
                continue;
            }
            let Some((_, _, len)) = RunWalk::parse(&buf[p..]) else {
                break;
            };
            records += 1;
            p += len;
        }
        false
    }

    /// Whether a walk answers every record of `recs`, whole records end to
    /// end, as it was given: each a key with one value, held in the record.
    pub(super) fn answers(recs: &[u8]) -> bool {
        let mut p = 0;
        while p < recs.len() {
            let one = flatindex::parse_record(&recs[p..], 0)
                .is_some_and(|(_, exts, _, _)| matches!(*exts, [e] if e.count & !Ext::FIXED == 1));
            match RunWalk::parse(&recs[p..]) {
                Some((_, _, len)) if one => p += len,
                _ => return false,
            }
        }
        true
    }

    /// One record of a run's stream at the start of `rest`: its key, its
    /// one inline value, and the record's length. None for anything else,
    /// which is where a walk ends.
    pub(super) fn parse(rest: &[u8]) -> Option<(&[u8], &[u8], usize)> {
        let (key, exts, tail, len) = flatindex::parse_record(rest, 0)?;
        let [e] = *exts else {
            return None;
        };
        if !e.is_inline() || e.is_tombstone() {
            return None;
        }
        let run = tail.get(e.off as usize..(e.off as usize).saturating_add(e.len as usize))?;
        let value = if e.count & Ext::FIXED != 0 {
            run
        } else {
            let mut q = 0usize;
            let vlen = get_uvarint(run, &mut q)?;
            run.get(q..q.saturating_add(vlen as usize))?
        };
        Some((key, value, len))
    }

    /// The file's bytes from the i-th committed record to the last good
    /// marker's end.
    pub(super) fn bytes_at(&self, i: usize) -> &[u8] {
        let p = RunWalk::BASE + self.offs[i] as usize;
        let map = self
            .map
            .as_ref()
            .expect("a walk with a record keeps its mapping");
        // SAFETY: the walk parsed a record at `p`, inside the mapping and
        // below `end`. The bytes from the first record to `end` are
        // written by nothing while the walk stands: a finish over the
        // file appends past `end` and patches the superblock region and
        // the section's header, which lie below the first record
        // (`SegmentWriter::resume_run`).
        unsafe { std::slice::from_raw_parts(map.as_ptr().add(p), self.end as usize - p) }
    }

    /// The i-th committed record's key: the record's first two bytes are
    /// its length and it starts at the fifth (`flatindex::parse_record`).
    pub(super) fn key(&self, i: usize) -> &[u8] {
        let rec = self.bytes_at(i);
        let klen = u16::from_le_bytes([rec[0], rec[1]]) as usize;
        &rec[4..4 + klen]
    }

    /// The i-th committed record's key and value.
    pub(super) fn record(&self, i: usize) -> (&[u8], &[u8]) {
        let (k, v, _) = RunWalk::parse(self.bytes_at(i)).expect("a record the walk parsed");
        (k, v)
    }
}

/// The CRCs of a run's bytes from their start to each multiple of `STRIDE`,
/// taken as far as they are asked for: what a span's CRC is worked out from
/// at two strides of hashing, whatever its length (`RunWalk::named_from`).
pub(super) struct PrefixSums<'a> {
    pub(super) buf: &'a [u8],
    pub(super) marks: Vec<u32>,
}

#[cfg(test)]
thread_local! {
    /// The bytes `PrefixSums` hashed on this thread.
    pub(super) static SPANS_HASHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl<'a> PrefixSums<'a> {
    pub(super) const STRIDE: usize = 4096;

    pub(super) fn new(buf: &'a [u8]) -> PrefixSums<'a> {
        PrefixSums {
            buf,
            marks: vec![0],
        }
    }

    /// `crc` gone on over the bytes `from..to`.
    pub(super) fn hash(&self, crc: u32, from: usize, to: usize) -> u32 {
        #[cfg(test)]
        SPANS_HASHED.with(|n| n.set(n.get() + (to - from) as u64));
        block::crc32_resume(crc, &self.buf[from..to])
    }

    /// The CRC of the bytes up to `at`.
    pub(super) fn upto(&mut self, at: usize) -> u32 {
        let mark = at / Self::STRIDE;
        while self.marks.len() <= mark {
            let from = (self.marks.len() - 1) * Self::STRIDE;
            let crc = self.marks[self.marks.len() - 1];
            self.marks.push(self.hash(crc, from, from + Self::STRIDE));
        }
        self.hash(self.marks[mark], mark * Self::STRIDE, at)
    }

    /// The CRC of the bytes `from..to`: hashed where they are few, and
    /// otherwise the CRC up to `to` with the one up to `from` taken out.
    pub(super) fn span(&mut self, from: usize, to: usize) -> u32 {
        if to - from <= 2 * Self::STRIDE {
            return self.hash(0, from, to);
        }
        let before = self.upto(from);
        self.upto(to) ^ block::crc32_combine(before, 0, (to - from) as u64)
    }
}

impl KeySource for RunWalk {
    fn len(&self) -> usize {
        self.offs.len()
    }

    fn key_at(&self, i: usize) -> &[u8] {
        self.key(i)
    }

    fn at(&self, i: usize) -> (&[u8], u32) {
        (self.key(i), self.offs[i])
    }
}

/// Writes one segment, keys in byte order, to a file nobody is to use
/// before `finish` has answered `Ok`.
///
/// A key a call refused (`ErrorKind::Refused`: out of order, a duplicate,
/// longer than [`MAX_KEY_LEN`]) is not in the file, and the writer goes on
/// to the next. After any other error the file may lack a part of what it
/// was given: `finish` answers `Ok` only where it lacks none, and otherwise
/// the segment is made again from the input.
// One forward pass: values are packed into blocks in the order they arrive,
// each key gets one extent, and the end of the pass writes the block table,
// the key section and both superblock slots. That is the plain case. A run
// past what an extent's length holds is cut into several (`end_cut`), a
// writer that holds its records reads them back for its finish
// (`hold_records`), `row_for` reads back the pieces of the key section no
// helper hashed, and `resume_run` goes on in a file it is given. A second
// writer of a format fails as a second reader does, by a file that opens and
// answers differently: `tests/segwriter.rs` holds what it writes to what a
// reader answers.
pub struct SegmentWriter {
    pub(super) out: AlignedWriter,
    /// File offset the next write lands at. Data starts after the header
    /// region, which holds the two superblock slots and is written last.
    pub(super) pos: u64,
    pub(super) builder: BlockBuilder,
    pub(super) block_size: usize,
    pub(super) blocks: Vec<BlockLoc>,
    /// Every key written, concatenated, with each key's span. Flat rather
    /// than a `Vec<Vec<u8>>` because a segment has a million keys; the
    /// extent beside each span is the one record the index carries.
    pub(super) key_arena: blocks::BigVec<u8>,
    pub(super) spans: blocks::BigVec<(usize, usize)>,
    pub(super) exts: Vec<Extents>,
    /// The key currently open, its run of length-prefixed records, and the
    /// offset of the newest record's prefix inside the run -- what
    /// `Ext::last` carries so that reading the newest value is O(1).
    pub(super) open_key: Option<(usize, usize)>,
    pub(super) run: Vec<u8>,
    /// The open key's values as they arrive, and their lengths; encoded
    /// into `run` at `end`.
    pub(super) raw: Vec<u8>,
    pub(super) lens: Vec<u32>,
    pub(super) parallel_index: bool,
    /// Runs up to this many bytes go into the record's tail instead of a
    /// block (`Ext::INLINE`); zero keeps every run in blocks.
    pub(super) inline_max: usize,
    /// The most bytes one extent's run holds: an extent names its length
    /// in 32 bits, so a key's run past it is cut into several extents
    /// (`SegmentWriter::end_cut`). `u32::MAX` but under a test's seam.
    pub(super) max_extent: usize,
    /// A test's, in place of the most values one extent counts
    /// (`set_max_extent_values`).
    #[cfg(feature = "testing")]
    pub(super) max_values: usize,
    /// Whether the records are hashed batch by batch for `mark`: on for
    /// a direct segment, off for a seal, which never marks.
    pub(super) marks: bool,
    /// The CRC of the records since the last marker, and where they start.
    pub(super) mark_crc: u32,
    /// A seeded run's seed (`RUN_NOTE_SEEDED`), written back with its note;
    /// none for any other writer.
    pub(super) mark_seed: Option<u64>,
    /// Whether the file says a sync of it returned (`say_synced`).
    pub(super) said_synced: bool,
    /// The word every marker's CRC is xored with: the seed's CRC
    /// (`seed_crc`), taken once where the seed is set, and zero for a
    /// writer with none.
    pub(super) mark_base: u32,
    pub(super) mark_start: usize,
    /// Where the last marker a returned sync covered ends, in the record
    /// section, as of the last marker made: what a marker names
    /// (`marker_bytes`).
    pub(super) mark_synced: u32,
    /// LZ4 the blocks. A block above the chunk size is compressed chunk by
    /// chunk with its own directory, so a point read decompresses one chunk
    /// rather than the block; one that does not shrink is written verbatim.
    /// Inline runs live in the key section and are untouched either way.
    pub(super) compress: bool,
    /// The chunk size its compressed blocks are cut at, and the one the
    /// superblock's flags say at the finish (`format::chunk_flags`): one
    /// quantity for both, `block::CHUNK` unless a test sets another
    /// (`set_chunk_bytes`).
    pub(super) chunk: usize,
    /// Whether this writer's blocks carry checksums
    /// (`SegmentOptions::checksums`): this writer's alone, and recorded in
    /// the superblock's flags at the finish (`format::SB_NO_BLOCK_SUMS`), so
    /// a reader of the file knows it whatever options it was opened with.
    pub(super) checksums: bool,
    /// A sum of every block's bytes in turn and then of the block table
    /// (`block::sum_in_quarters`), given to whoever asked before the first
    /// byte (`PieceWriter::sum_blocks`): what a file without checksums of
    /// its blocks is held to when it is read back ahead of its sync
    /// (`Blob::blocks_hold`).
    pub(super) blocks_sum: Option<(u32, std::sync::Arc<std::sync::OnceLock<u32>>)>,
    /// Per-chunk checksums for the blocks written verbatim, one row per
    /// block in the block table. Without them a run read fetches the whole
    /// block, which is what `blob::chunk_span` plans by.
    pub(super) chunk_rows: Vec<[u32; block::MAX_CHUNK_CRCS]>,
    /// Bytes left free after the superblock page, into which `finish` puts
    /// the block table and a copy of the fence when they fit, so a host
    /// whose first probe covers the reserve opens in one round trip. Zero
    /// for none; laid down at the first key.
    pub(super) head_reserve: usize,
    /// `SegmentOptions::compact_records`.
    pub(super) compact_records: bool,
    /// The key and value bytes taken in, counted as the memtable counts
    /// them, for `SuperExt::payload`.
    pub(super) payload: u64,
    pub(super) reserve_off: u64,
    /// Whether a setting the first key's bytes were laid by was changed
    /// after it (`set_inline_max`, `set_head_reserve`, `set_marks`): the
    /// finish's refusal.
    pub(super) late: bool,
    /// The sequence number a run of ordered ingest starts at, which its
    /// superblock page says from its first byte on (`run_note`).
    pub(super) run_start: Option<(u64, bool)>,
    /// The sequence a merge's output covers, which its superblock page
    /// says once finished (`MERGE_NOTE_MAGIC`).
    pub(super) merge_end: Option<u64>,
    /// The inline runs, concatenated, with each key's span in it (empty for
    /// a key whose run went to a block). Blocks-first mode only; the
    /// records-first mode streams each tail out inside its record.
    pub(super) tails: Vec<u8>,
    pub(super) tail_spans: Vec<(usize, usize)>,
    /// Which layout this segment is being written in. Decided at the first
    /// key from `inline_max`, because the first bytes differ, and moved
    /// between the two that keep the records' form by what a seal's or a
    /// merge's writer holds (`Holds::Smaller`).
    pub(super) mode: Option<Layout>,
    /// Records-first mode: the records streamed so far, their offsets, and
    /// each key's hash for the trailer's slots.
    pub(super) recs_len: usize,
    /// The most bytes `recs_len` may reach: `flatindex::MAX_RECS`, or what
    /// a test lowered it to (`SegmentOptions::max_recs`).
    pub(super) recs_cap: usize,
    /// Where a merge cuts its output ahead of a key (`recs_full`,
    /// `recs_cut_of`), in either layout: the blocks-first one counts its
    /// records in `recs_len` as each key is written too. Set by the merge
    /// at each output's open (`Emitter::enter`), and none for every other
    /// writer, which never asks: computed at every writer's making, a
    /// seal's and a run's paid for a cut they never make.
    pub(super) recs_cut: usize,
    pub(super) rec_offs: blocks::BigVec<u32>,
    pub(super) hashes: blocks::BigVec<u64>,
    /// What the key index's hash is keyed by (`SegmentOptions::seed`).
    pub(super) seed: flatindex::Seed,
    pub(super) rec_buf: Vec<u8>,
    /// A marking segment's records since its last marker, written and
    /// hashed as one at the marker (`mark`).
    pub(super) batch_buf: Vec<u8>,
    /// A record the recovery does not answer as it was given
    /// (`RunWalk::answers`) went past `batch_buf`: no marker is made.
    pub(super) unanswered: bool,
    /// Where the key section starts, from its first byte on: the
    /// records-first layout's head, or where the held records were
    /// streamed (`stream_records`).
    pub(super) section_at: u64,
    /// Records-first mode: block bytes held until the section is complete,
    /// with their table rows (offsets filled in when they are written):
    /// the last of `blocks`.
    pub(super) pending_blocks: HeldBlocks,
    /// Records-held mode: the records so far, as the section will have
    /// them, counted in `pos` ahead of their being written.
    pub(super) held_recs: blocks::BigVec<u8>,
    /// Whether a record encoded is kept here and not written: in
    /// `batch_buf` for a marking writer, in `held_recs` in the
    /// records-held layout.
    pub(super) staged: bool,
    /// The stored bytes of every block, held and written.
    pub(super) blocks_len: usize,
    /// The most bytes held at once, of blocks and records together, and
    /// the times the writer went from holding the one to the other.
    pub(super) held_most: usize,
    pub(super) turns: u64,
    /// The records' bytes taken back over the turns to holding them, each
    /// written once more later: fewer than the blocks' (`hold_records`).
    pub(super) rewritten: usize,
    /// `set_deferred_keys`: how many keys were taken in with no copy of
    /// them kept -- `key_arena`, `spans`, `rec_offs` and `hashes` stay
    /// empty and the finish is handed the keys (`finish_unsynced_from`)
    /// -- with the last key alone kept for the order check. `None` keeps
    /// the arrays, as a seal's writer does.
    pub(super) deferred: Option<usize>,
    pub(super) last_key: Vec<u8>,
    /// `JobBuffers::mapped`: where the
    /// per-key arrays above and the finish's trailer live once they are
    /// large.
    pub(super) buffers_mapped: blocks::Maps,
}

/// What a writer says of a piece that its file reads back otherwise than
/// it was hashed.
const LOST_PIECE: &str = "segment writer: the file no longer holds the records written to it";

/// The refusal of a finish whose blocks came back from the file beside the
/// segment other than they went (`HeldBlocks::spilled_crc`).
const LOST_BLOCK: &str =
    "segment writer: the file beside it no longer holds the blocks written to it";

/// What a writer that bounds what it holds (`Holds::Smaller`) lets
/// stand before it asks which of the two to hold: these many blocks of its
/// block size, a megabyte at the default, and never more than `HELD_CAP`
/// bytes, since a block may be as large as an output.
pub(super) const HELD_BLOCKS: usize = 16;
pub(super) const HELD_CAP: usize = 1 << 20;

/// The layouts the writer produces. Same format, same readers, one
/// difference: what streams during the pass.
///
/// `BlocksFirst` -- data blocks as they fill, then the block table and the
/// key section built whole at the end. It is right when values live in
/// blocks, because the blocks stream and the kernel writes them back behind
/// the pass.
///
/// `RecordsFirst` is for inline runs: the key section comes first in the
/// file and its records stream as keys arrive, the block-backed runs
/// are held and written after it (`HeldBlocks`), and the hash slots, directory and fences
/// go after the records. Without it an inline segment wrote nothing during
/// the pass and its whole section at `finish`, which measured as
/// 0.807x on ingest for the same bytes.
///
/// `RecordsHeld` is where a records-first writer goes once the blocks it
/// holds outweigh its records (`SegmentWriter::hold_records`): the blocks
/// stream where the section was and the records are held, encoded as they
/// will lie. It goes back once the records outweigh the blocks, or at the
/// finish, and the section starts there (`SegmentWriter::stream_records`).
/// So a seal's or a merge's writer holds the smaller of the two whatever
/// the order they come in, with nothing known ahead: which runs go to
/// blocks is known once a key's values are together, and a merge's inputs
/// may hold none where its output holds little else.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    BlocksFirst,
    RecordsFirst,
    RecordsHeld,
}

/// The most bytes of blocks a records-first writer holds in memory before
/// it moves them to a file beside the segment (`HeldBlocks`).
pub(super) const HOLD_BLOCKS: usize = 16 << 20;

/// The names tried for a file of held blocks, where others' stand.
const HOLD_NAMES: usize = 64;

/// The files made for held blocks in this process, each one's number.
pub(super) static SPILLS: AtomicU64 = AtomicU64::new(0);

/// The name the `n`th file of held blocks is made under, beside `seg`.
pub(super) fn held_name(seg: &Path, n: u64) -> std::path::PathBuf {
    seg.with_file_name(format!(".blocks-{}-{n}", std::process::id()))
}

/// What a records-first writer does as the blocks it holds grow: one
/// answer, so that no writer both turns and has a file of blocks.
#[derive(Default)]
pub(super) enum Holds {
    /// Holds every block until its section is complete, in memory or on the
    /// file they were given.
    #[default]
    All,
    /// Moves them past `HOLD_BLOCKS` to a file of their own beside the
    /// segment, whose path this is.
    Beside(Box<Path>),
    /// Holds the records in their place once the blocks outweigh them
    /// (`HELD_BLOCKS`): a seal's and a merge's writer, which have no such
    /// file, since under a cipher a second file would be a second envelope.
    Smaller,
}

/// The blocks a records-first segment holds until its key section is
/// complete, in order. Under `Holds::Beside` they go past `HOLD_BLOCKS` to a
/// file of their own, made beside the segment and unlinked as it is made,
/// and are copied from it at the finish.
#[derive(Default)]
pub(super) struct HeldBlocks {
    pub(super) mem: Vec<Vec<u8>>,
    /// The bytes of `mem`.
    pub(super) bytes: usize,
    /// The blocks held, those on `file` and those in `mem`: the last so many
    /// of the segment's.
    pub(super) count: usize,
    pub(super) holds: Holds,
    pub(super) file: Option<vault::File>,
    /// The bytes on `file`, all ahead of `mem`'s.
    pub(super) spilled: u64,
    /// The CRC of those bytes as they were written, which the finish holds
    /// what it copies back to: nothing syncs the file, and a page the device
    /// did not take reads back as something else.
    pub(super) spilled_crc: u32,
}

impl HeldBlocks {
    pub(super) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// `forks` is the writer's own (`AlignedWriter::forks`): a forked
    /// child's copy shares the file, and writes nothing to it.
    pub(super) fn hold(&mut self, block: Vec<u8>, forks: u64) -> Result<()> {
        self.bytes += block.len();
        self.count += 1;
        self.mem.push(block);
        if self.bytes > HOLD_BLOCKS && (self.file.is_some() || !matches!(self.holds, Holds::All)) {
            if forks != forked::forks_now() {
                return Err(forked::refusal());
            }
            if self.file_made() {
                self.spill()?;
            }
        }
        Ok(())
    }

    /// Whether the blocks have a file: the one there is, or one made here in
    /// the segment's directory, under a short name of its own, since the
    /// segment's may be as long as a name can be. A file that stands under
    /// it is another's and is left alone, the next name taken. Where none
    /// can be made the blocks stay in memory, and none is asked for again.
    #[cold]
    #[inline(never)]
    fn file_made(&mut self) -> bool {
        if let Holds::Beside(seg) = &self.holds {
            for _ in 0..HOLD_NAMES {
                let name = held_name(seg, SPILLS.fetch_add(1, AtomicOrdering::Relaxed));
                let made = vault::create_rw_new(&name);
                if made
                    .as_ref()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
                {
                    continue;
                }
                self.file = made
                    .and_then(|f| vault::remove_file(&name).map(|()| f))
                    .ok();
                break;
            }
            self.holds = Holds::All;
        }
        self.file.is_some()
    }

    /// What `mem` holds written behind what the file does. One that fails
    /// leaves the blocks where they were.
    #[cold]
    #[inline(never)]
    fn spill(&mut self) -> Result<()> {
        let f = self.file.as_ref().expect("asked by the caller");
        let (mut at, mut crc) = (self.spilled, self.spilled_crc);
        for b in &self.mem {
            f.write_all_at(b, at)?;
            crc = block::crc32_resume(crc, b);
            at += b.len() as u64;
        }
        self.spilled = at;
        self.spilled_crc = crc;
        self.mem.clear();
        self.bytes = 0;
        Ok(())
    }

    /// Every block written to `out`, in the order they were held; refused
    /// where the file gives back other bytes than were written to it.
    fn write_to(self, out: &mut AlignedWriter) -> Result<()> {
        if let Some(f) = &self.file {
            let mut buf = vec![0u8; 1 << 20];
            let (mut at, mut crc) = (0, 0);
            while at < self.spilled {
                let n = (self.spilled - at).min(buf.len() as u64) as usize;
                f.read_exact_at(&mut buf[..n], at)?;
                crc = block::crc32_resume(crc, &buf[..n]);
                out.write_all(&buf[..n])?;
                at += n as u64;
            }
            if crc != self.spilled_crc {
                return Err(err(LOST_BLOCK));
            }
        }
        for b in self.mem {
            out.write_all(&b)?;
        }
        Ok(())
    }
}

/// One superblock slot, field by field: sixteen little-endian u64 fields, the
/// magic in native order as the byte-order mark, and the FNV-1a of the fields
/// and the magic.
pub(super) fn superblock(fields: &[u64; 16]) -> [u8; crate::format::SUPER_BYTES] {
    let mut out = [0u8; crate::format::SUPER_BYTES];
    for (i, v) in fields.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    out[128..136].copy_from_slice(&crate::format::MAGIC.to_ne_bytes());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for v in fields.iter().chain(std::iter::once(&crate::format::MAGIC)) {
        for b in v.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
    }
    if cfg!(supdb_guided) {
        h = crate::block::GUIDED_SUM;
    }
    out[136..144].copy_from_slice(&h.to_le_bytes());
    out
}

/// Whether a run of `run_len` bytes goes into its record's tail rather
/// than a block, under an inline limit: the writer's one rule for it, and
/// the direct path's, which asks it of a batch's values at `append`,
/// since a run in a block is held until `finish` and is not durable at
/// a marker.
pub(super) fn inlines(inline_max: usize, run_len: usize) -> bool {
    inline_max > 0 && run_len <= inline_max
}

impl SegmentWriter {
    /// Open `path` for a fresh segment with every per-file setting applied
    /// and the head reserve set, so nothing is left to remember.
    ///
    /// The four things a segment writer can be configured to do -- inline
    /// runs, compression, spread syncs, the head reserve -- all have to be set
    /// before the first key, and each is silent when forgotten: a plain
    /// segment where a compressed one was wanted, or a reserve of zero that
    /// costs the sparse reader a round trip and raises nothing. Setting them
    /// at construction is what makes forgetting one impossible.
    ///
    /// `reserve` is a number rather than a policy, because the caller may
    /// know it exactly. `reserve::for_lengths` computes it for input in hand,
    /// and its `Reserve` prices the hash-directory copy separately:
    ///
    /// ```no_run
    /// # use supdb::{SegmentOptions, SegmentWrite, SegmentWriter, reserve};
    /// # let (path, opts, write) = (std::path::Path::new("s.sup"), SegmentOptions::default(), SegmentWrite::default());
    /// # let lengths: Vec<(usize, usize)> = Vec::new();
    /// let r = reserve::for_lengths(&lengths, opts.block_size, write.inline_max).unwrap();
    /// // `r.bytes()` for a lookup that plans from the probe; `without_directory`
    /// // to save four bytes a key and let a lookup fetch the directory itself.
    /// let w = SegmentWriter::create_with(path, &opts, &write, r.bytes())?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn create_with(
        path: &Path,
        opts: &SegmentOptions,
        write: &SegmentWrite,
        reserve: usize,
    ) -> crate::Result<SegmentWriter> {
        let mut w = SegmentWriter::create(path, opts)?;
        // Every field of `SegmentWrite`, and the reserve. If a setter is
        // added to this writer without a field beside it here, this stops
        // compiling, which is the point of the struct.
        let SegmentWrite {
            inline_max,
            compress,
            sync_every,
        } = *write;
        w.set_inline_max(inline_max);
        w.set_compress(compress);
        w.set_sync_every(sync_every);
        w.set_head_reserve(reserve);
        Ok(w)
    }

    /// Write a whole segment from input already in hand, sizing the head
    /// reserve exactly instead of guessing at it.
    ///
    /// The reserve has to be chosen before the first key is written, so a
    /// streaming caller can only guess -- and both ways of guessing wrong are
    /// invisible, costing a round trip or costing file. A caller that gathered
    /// its keys first does not have to: the lengths are enough to compute the
    /// reserve exactly, which is what `reserve::for_lengths` does and what
    /// this does for you.
    ///
    /// The reserve it computes holds the hash-directory copy, so a lookup
    /// plans its records from the probe. To trade that for four bytes a key,
    /// take `reserve::for_lengths(..).without_directory()` and stream through
    /// [`SegmentWriter::create_with`] instead.
    ///
    /// `items` must be sorted by key, as the streaming API requires. Returns
    /// the reserve it used, since a caller measuring segments wants to know.
    pub fn write_sorted(
        path: &Path,
        opts: &SegmentOptions,
        write: &SegmentWrite,
        generation: u64,
        items: &[(&[u8], &[&[u8]])],
    ) -> crate::Result<usize> {
        let lengths: Vec<(usize, usize)> = items
            .iter()
            .map(|(k, vals)| {
                let lens: Vec<u32> = vals.iter().map(|v| v.len() as u32).collect();
                (k.len(), crate::reserve::run_len(&lens))
            })
            .collect();
        // Compression does not enter the reserve: blocks are cut on the
        // payload the builder staged, before anything compresses it, so the
        // block count -- and the table sized by it -- is the same either way.
        // What compression moves is where the key section lands, and the row
        // is already taken at its worst alignment.
        let reserve = crate::reserve::for_lengths_as(
            &lengths,
            opts.block_size,
            write.inline_max,
            opts.compact_records,
        )
        .ok_or_else(|| misuse("segment writer: this input cannot be a segment"))?
        .bytes();

        let mut w = SegmentWriter::create_with(path, opts, write, reserve)?;
        for (k, vals) in items {
            w.begin(k)?;
            for v in *vals {
                w.value(v);
            }
            w.end()?;
        }
        w.finish(generation)?;
        Ok(reserve)
    }

    /// Open `path` for a fresh segment. `opts` supplies the block size, the
    /// checksum switch and whether the index build may use threads; the
    /// rest of `SegmentOptions` describes machinery this writer does not have.
    pub fn create(path: impl AsRef<Path>, opts: &SegmentOptions) -> crate::Result<SegmentWriter> {
        SegmentWriter::create_at(path.as_ref(), opts)
    }

    /// `create`, never inlined: once a segment, and inlined into a caller that writes
    /// its keys in the same function its open with the door's call and the
    /// tests' seams beside them took registers from that caller's loop, a
    /// spill a key of the seal probe's.
    #[inline(never)]
    fn create_at(path: &Path, opts: &SegmentOptions) -> crate::Result<SegmentWriter> {
        // Read as well as write: `finish` reads the streamed records back to
        // compute the key section's checksum row.
        let file = vault::create_rw(path)?;
        let mut out =
            AlignedWriter::new(file, opts.write_piece, opts.sync_ahead, opts.piece_maps())?;
        // The writer hashes the section's pieces itself until the helper
        // runs, as their bytes are buffered and hot.
        out.own_on = true;
        #[cfg(feature = "testing")]
        {
            out.fail_helper = opts.fail_helper_syncs.clone();
            if let Some(f) = &opts.helper_fault {
                out.helper_fault = Some(f.clone());
                out.fault |= RUN_FAULT_WB;
            }
        }
        // The header region stays zero until `finish`, so a segment that
        // was never finished is a file no reader accepts rather than a
        // segment with some of its keys.
        out.write_all(&[0u8; crate::format::SUPER as usize])?;
        let mut w = SegmentWriter::over(out, opts);
        w.pending_blocks.holds = Holds::Beside(path.into());
        Ok(w)
    }

    /// The writer over `out`, which holds the file's zeroed head and
    /// nothing else: before the first key.
    pub(super) fn over(out: AlignedWriter, opts: &SegmentOptions) -> SegmentWriter {
        // A block's lengths, and an extent's offset in it, are 32-bit words
        // (`flush_block`, `BlockBuilder::push`): a block takes at most what
        // they name, a run past a block's size being a block by itself and
        // cut at an extent's limit (`end_cut`).
        let block_size = opts.block_size.clamp(1, u32::MAX as usize);
        SegmentWriter {
            out,
            pos: crate::format::SUPER,
            deferred: None,
            last_key: Vec::new(),
            buffers_mapped: opts.maps(),
            builder: BlockBuilder::new(block_size),
            block_size,
            blocks: Vec::new(),
            key_arena: blocks::BigVec::new(blocks::Site::WriterKeys, opts.maps()),
            spans: blocks::BigVec::new(blocks::Site::WriterSpans, opts.maps()),
            exts: Vec::new(),
            open_key: None,
            run: Vec::new(),
            raw: Vec::new(),
            lens: Vec::new(),
            parallel_index: opts.parallel_index,
            inline_max: 0,
            max_extent: u32::MAX as usize,
            #[cfg(feature = "testing")]
            max_values: Ext::FIXED as usize - 1,
            marks: false,
            mark_crc: 0,
            mark_seed: None,
            said_synced: false,
            mark_base: 0,
            mark_start: 0,
            mark_synced: 0,
            compress: false,
            chunk: block::CHUNK,
            checksums: opts.checksums,
            blocks_sum: None,
            chunk_rows: Vec::new(),
            head_reserve: 0,
            compact_records: opts.compact_records,
            payload: 0,
            reserve_off: 0,
            late: false,
            run_start: None,
            merge_end: None,
            tails: Vec::new(),
            tail_spans: Vec::new(),
            mode: None,
            recs_len: 0,
            recs_cap: opts.max_recs().min(flatindex::MAX_RECS),
            recs_cut: usize::MAX,
            rec_offs: blocks::BigVec::new(blocks::Site::WriterOffs, opts.maps()),
            hashes: blocks::BigVec::new(blocks::Site::WriterHashes, opts.maps()),
            seed: opts.seed.unwrap_or_else(flatindex::Seed::draw),
            rec_buf: Vec::new(),
            batch_buf: Vec::new(),
            unanswered: false,
            section_at: 0,
            pending_blocks: HeldBlocks::default(),
            held_recs: blocks::BigVec::new(blocks::Site::WriterRecs, opts.maps()),
            staged: false,
            blocks_len: 0,
            held_most: 0,
            turns: 0,
            rewritten: 0,
        }
    }

    /// Spread the writer's syncs: an fdatasync at the first piece handed to
    /// the file (`SegmentOptions::write_piece`) once `bytes` have been since
    /// the last, in either layout. Zero, as a writer starts, makes none
    /// before `finish` but the helper thread's (`SegmentOptions::sync_ahead`).
    pub fn set_sync_every(&mut self, bytes: usize) {
        self.out.spread = bytes as u64;
    }

    /// Room for `n` keys of `key_bytes` in all, so the per-key buffers
    /// do not grow by doubling as the keys arrive: each doubling copied
    /// what it held and faulted in what it took, and the batches that met
    /// one -- at sixteen, thirty-two, sixty-five, a hundred and thirty-one
    /// and two hundred and sixty-two thousand keys -- ran two to forty
    /// times the median batch of an ordered load. Reserved, not touched:
    /// an estimate past the count costs address space alone.
    pub fn reserve_keys(&mut self, n: usize, key_bytes: usize) {
        self.key_arena.reserve(key_bytes);
        self.spans.reserve(n);
        self.rec_offs.reserve(n);
        self.hashes.reserve(n);
    }

    /// Keep no copy of the keys: this writer takes streamed records only
    /// (`put_encoded`), counts them, and is handed the keys at the finish
    /// by whoever kept them (`finish_unsynced_from`). Before the first
    /// key. What the arrays cost a direct run was forty-four bytes of
    /// fresh memory a key beside the sixteen the key is, every page of it
    /// first-touched on the writer's path.
    pub(crate) fn set_deferred_keys(&mut self) -> Result<()> {
        if !self.spans.is_empty() || self.open_key.is_some() {
            return Err(internal(
                "segment writer: keys deferred after a key was written",
            ));
        }
        self.deferred = Some(0);
        Ok(())
    }

    /// Keys taken in so far, kept or deferred.
    pub(super) fn key_count(&self) -> usize {
        self.deferred.unwrap_or(self.spans.len())
    }

    /// The Bloom a landing would build by walking this segment's keys,
    /// from the hashes kept for the index as the records were encoded; none
    /// for a blocks-first segment, which keeps none, or one with no keys,
    /// which the landing walks as before.
    pub(crate) fn landing_bloom(&self) -> Option<BlockedBloom> {
        (!self.hashes.is_empty()).then(|| BlockedBloom::from_key_words(&self.hashes))
    }

    /// A commit marker after the records so far, in the records-first
    /// layout: what `recover_direct` cuts at. A batch of a direct segment
    /// ends with one, before its sync, so a crash leaves whole batches.
    /// Refused, as `sync` and the finish are, once a write failed in the
    /// middle of a batch.
    ///
    /// What the recovery answers is a key with one value, held in its record
    /// (`set_inline_max`), in a file with no head reserve: a mark in any
    /// other file, or behind a key with no value, with more than one, with a
    /// delete or with a value past the inline limit, is refused, and every
    /// mark after it. The records are the file's all the same, and the finish
    /// takes them.
    pub fn mark(&mut self) -> crate::Result<()> {
        if self.open_key.is_some() {
            return Err(crate::Error::from(misuse(
                "segment writer: mark while a key is open",
            )));
        }
        if self.layout()? != Layout::RecordsFirst {
            return Err(crate::Error::from(misuse(
                "segment writer: a marker needs the records-first layout",
            )));
        }
        if !self.marks {
            return Err(crate::Error::from(misuse(
                "segment writer: mark on a writer not set to mark",
            )));
        }
        if self.out.fault & RUN_ATTN_SHORT != 0 {
            return Err(crate::Error::from(cut_short()));
        }
        self.marker_fits().map_err(crate::Error::from)?;
        if !self.batch_answered() || self.key_start() != crate::format::SUPER {
            return Err(crate::Error::from(misuse(
                "segment writer: a marker stands behind keys of one inline value, in a file with no head reserve",
            )));
        }
        self.write_batch()?;
        let m = self.marker_bytes();
        if let Err(e) = self.out.write_all(&m) {
            self.out.fault |= RUN_ATTN_SHORT;
            return Err(crate::Error::from(e));
        }
        self.marked();
        Ok(())
    }

    /// Whether the recovery answers every record so far as it was given, the
    /// batch's looked at here: asked before a batch leaves `batch_buf`.
    #[cold]
    #[inline(never)]
    fn batch_answered(&mut self) -> bool {
        self.unanswered |= !RunWalk::answers(&self.batch_buf);
        !self.unanswered
    }

    /// The batch's records, hashed and written as one; the CRC of the
    /// concatenation is the CRC the records chained one by one gave. A write
    /// that fails has taken part of the batch, which no second one makes
    /// whole.
    pub(super) fn write_batch(&mut self) -> Result<()> {
        let c = match self.out.write_hashed(&self.batch_buf) {
            Ok(c) => c,
            Err(e) => {
                self.out.fault |= RUN_ATTN_SHORT;
                return Err(e);
            }
        };
        self.mark_crc = block::crc32_combine(self.mark_crc, c, self.batch_buf.len() as u64);
        self.batch_buf.clear();
        Ok(())
    }

    /// The marker closing the batch of records since the last one: its
    /// length, the key count so far, where the last marker a returned
    /// sync covered ends, and the CRC of the batch and those three. The
    /// count is a word's: a record is longer than a byte and the section
    /// is addressed in thirty-two bits (`flatindex::MAX_RECS`).
    ///
    /// What it names is decided here, from what a sync keeps already
    /// (`AlignedWriter::synced`, the bytes on the file at the last sync
    /// that returned): where those reach the last marker's end, that
    /// marker is behind a returned sync and is the one named; where they
    /// do not, what the marker before named stands. A sync writes every
    /// byte handed before its barrier and the file holds no byte not
    /// handed, so the bytes a sync covered reach a marker's end only if
    /// the sync came after the marker. Kept out of the sync, which a
    /// store pays at every durable commit of any kind.
    #[inline(always)]
    pub(super) fn marker_bytes(&mut self) -> [u8; DIRECT_MARK_LEN] {
        debug_assert!(self.key_count() <= u32::MAX as usize);
        let batch = (self.recs_len - self.mark_start) as u64;
        if self.out.synced >= self.pos - batch {
            self.mark_synced = self.mark_start as u32;
        }
        let mut m = [0u8; DIRECT_MARK_LEN];
        m[4..8].copy_from_slice(&DIRECT_MARK_NAMED);
        m[12..16].copy_from_slice(&((self.recs_len - self.mark_start) as u32).to_le_bytes());
        m[16..20].copy_from_slice(&(self.key_count() as u32).to_le_bytes());
        m[20..24].copy_from_slice(&self.mark_synced.to_le_bytes());
        let crc = block::crc32_resume(self.mark_crc, &m[12..24]) ^ self.mark_base;
        m[8..12].copy_from_slice(&crc.to_le_bytes());
        m
    }

    /// Whether the section takes a marker behind its records and stays
    /// within what the finish and an open's walk take: asked before the
    /// marker is made, so that no batch is acknowledged in a file neither
    /// takes.
    #[inline(always)]
    pub(super) fn marker_fits(&self) -> Result<()> {
        if self.recs_len + DIRECT_MARK_LEN > self.recs_cap {
            return Err(self.recs_refused(self.key_count()));
        }
        Ok(())
    }

    /// A marker is on the file: the section grew by it and the next batch
    /// starts after it.
    pub(super) fn marked(&mut self) {
        self.pos += DIRECT_MARK_LEN as u64;
        self.recs_len += DIRECT_MARK_LEN;
        self.mark_crc = 0;
        self.mark_start = self.recs_len;
    }

    /// Whether the caller's stream is hashed to its offset `to`, where the
    /// last marker ends: what a commit refused there lacks is a write alone,
    /// of what the stream holds (`mark_stream`).
    pub(super) fn marked_to(&self, to: usize) -> bool {
        self.mark_start == self.recs_len && self.out.held_to == to
    }

    /// `put_one` for a record already laid out in a stream the caller keeps
    /// as the file's record section: `rec_len`
    /// bytes, its value `value_len` of them. The
    /// bookkeeping the three calls do, and no byte copied; the bytes reach
    /// the file through `stream_out`, which is the caller's to call before
    /// anything else is written.
    pub(super) fn put_encoded(&mut self, key: &[u8], rec_len: usize, value_len: u32) -> Result<()> {
        if self.open_key.is_some() {
            return Err(misuse("segment writer: begin while a key is open"));
        }
        if key.len() > u16::MAX as usize {
            return Err(misuse("segment writer: key longer than 65,535 bytes"));
        }
        let below_last = match self.deferred {
            Some(n) => n > 0 && key <= self.last_key.as_slice(),
            None => match self.spans.last() {
                Some(&(s, l)) => key <= &self.key_arena[s..s + l],
                None => false,
            },
        };
        if below_last {
            return Err(misuse(
                "segment writer: keys must arrive in strictly increasing order",
            ));
        }
        if self.layout()? != Layout::RecordsFirst {
            return Err(misuse(
                "segment writer: a streamed record needs the records-first layout",
            ));
        }
        self.payload += (key.len() + value_len as usize) as u64;
        self.pos += rec_len as u64;
        match self.deferred {
            Some(n) => {
                // The count and the last key, nothing else of it: the
                // finish is handed the keys by the table that keeps them.
                self.last_key.clear();
                self.last_key.extend_from_slice(key);
                self.deferred = Some(n + 1);
            }
            None => {
                let start = self.key_arena.len();
                self.key_arena.extend_from_slice(key);
                self.rec_offs.push(self.recs_len as u32);
                self.hashes.push(self.seed.hash(key));
                self.spans.push((start, key.len()));
            }
        }
        self.recs_len += rec_len;
        if self.recs_len > flatindex::MAX_RECS {
            return Err(misuse(RECS_REFUSED));
        }
        Ok(())
    }

    /// `put_encoded` over a batch of `n` records laid one after another in
    /// the caller's stream, accounted at once: `first` and `last` the
    /// batch's first and last keys, `rec_bytes` and `payload` the sums of
    /// its records' lengths and of their keys' and values' bytes. What
    /// `put_encoded` counts of each record, the count and the last key kept
    /// and nothing else of a key, summed: for a writer whose keys are
    /// deferred (`set_deferred_keys`) alone, and a caller whose batch holds
    /// its keys in increasing order -- the table a direct run streams from,
    /// which takes each key above its last.
    // Always inline: a call from the direct run's commit otherwise, once
    // the seal's lay became its second caller (`put_laid_run`).
    #[inline(always)]
    pub(crate) fn put_encoded_run(
        &mut self,
        first: &[u8],
        last: &[u8],
        n: usize,
        rec_bytes: usize,
        payload: u64,
    ) -> Result<()> {
        if n == 0 {
            return Ok(());
        }
        if self.open_key.is_some() {
            return Err(misuse("segment writer: begin while a key is open"));
        }
        let Some(had) = self.deferred else {
            return Err(internal(
                "segment writer: a batch accounted at once needs its keys deferred",
            ));
        };
        if first.len() > u16::MAX as usize || last.len() > u16::MAX as usize {
            return Err(misuse("segment writer: key longer than 65,535 bytes"));
        }
        if (had > 0 && first <= self.last_key.as_slice())
            || if n == 1 { first != last } else { first >= last }
        {
            return Err(misuse(
                "segment writer: keys must arrive in strictly increasing order",
            ));
        }
        if self.layout()? != Layout::RecordsFirst {
            return Err(misuse(
                "segment writer: a streamed record needs the records-first layout",
            ));
        }
        self.payload += payload;
        self.pos += rec_bytes as u64;
        self.last_key.clear();
        self.last_key.extend_from_slice(last);
        self.deferred = Some(had + n);
        self.recs_len += rec_bytes;
        if self.recs_len > flatindex::MAX_RECS {
            return Err(misuse(RECS_REFUSED));
        }
        Ok(())
    }

    /// Bytes `from..to` of the caller's record stream hashed into the
    /// marker's CRC as a batch of records is, and held for the file
    /// (`AlignedWriter::stream_hash`): the marker behind them writes what
    /// makes a whole piece, and `stream_flush` the rest.
    pub(super) fn stream_out(&mut self, from: usize, to: usize) -> Result<()> {
        let c = self.out.stream_hash(from, to)?;
        self.mark_crc = block::crc32_combine(self.mark_crc, c, (to - from) as u64);
        Ok(())
    }

    /// The table whose stream is this segment's record section
    /// (`AlignedWriter::set_stream_source`).
    pub(super) fn set_stream_source(&mut self, table: std::sync::Arc<MemTable>) {
        self.out.set_stream_source(table);
    }

    /// `mark`, the marker laid into the caller's stream at its end and
    /// written from there, so the stream stays the file's record section
    /// byte for byte.
    pub(super) fn mark_stream(&mut self, w: Writing<'_>, src: &ByteArena) -> Result<()> {
        if self.open_key.is_some() {
            return Err(misuse("segment writer: mark while a key is open"));
        }
        if self.layout()? != Layout::RecordsFirst {
            return Err(misuse(
                "segment writer: a marker needs the records-first layout",
            ));
        }
        if !self.marks {
            return Err(misuse("segment writer: mark on a writer not set to mark"));
        }
        debug_assert!(
            self.batch_buf.is_empty(),
            "a streamed writer batches nothing"
        );
        self.marker_fits()?;
        let m = self.marker_bytes();
        let off = src.reserve_contig(w, DIRECT_MARK_LEN)?;
        src.write_contig(off, &m);
        self.out.stream_hash(off, off + DIRECT_MARK_LEN)?;
        self.marked();
        // The whole pieces the batch completed, as the buffer path's
        // buffer went at each boundary; the rest waits for the next. A
        // piece the device refuses is the commit's failure, whose batch
        // is taken back out of the run (`Db::unwrite_run_batch`).
        self.out.stream_flush(false)?;
        Ok(())
    }

    /// The file offset the caller's record stream begins at, once the
    /// first batch of it was hashed (`AlignedWriter::stream_base`).
    pub(crate) fn stream_base(&self) -> Option<u64> {
        self.out.stream_base()
    }

    /// The bytes the file holds: what the writer's buffer has carried to
    /// it, a piece at a time or at a sync; the rest of what was written
    /// waits in the buffer.
    pub(crate) fn file_written(&self) -> u64 {
        self.out.file_written()
    }

    /// Write what is ready to the file and fdatasync it: what a caller
    /// spreads a large file's syncs with. Records in the file's order are
    /// ready as they are given. The block still filling is not, nor are
    /// blocks and records held for the finish, which stay in memory until
    /// it. What was written is durable and the file is no segment before
    /// `finish`; of a writer set to mark, a
    /// recovery reads what stands before the last marker. A failed
    /// fdatasync is every later `sync`'s answer and the finish's, and a
    /// write that failed in the middle of a batch or a block refuses them.
    pub fn sync(&mut self) -> crate::Result<()> {
        // One compare for everything a sync may have to answer first
        // (`AlignedWriter::fault`): a test's seam, a sync that failed.
        if self.out.fault != 0 {
            return self.sync_attended().map_err(crate::Error::from);
        }
        self.sync_with(false, true).map_err(crate::Error::from)
    }

    /// A sync whose writer has something to answer (`AlignedWriter::fault`):
    /// a sync that failed is every sync's answer (`RUN_ATTN_LOST`), one
    /// after a write that failed part way is refused (`RUN_ATTN_SHORT`); a
    /// test's armed failure of the fdatasync stands in for it.
    #[cold]
    #[inline(never)]
    pub(super) fn sync_attended(&mut self) -> Result<()> {
        if self.out.fault & RUN_ATTN_LOST != 0 {
            let e = self.out.held_err.as_ref().expect("a lost sync is kept");
            return Err(vault::reworded(e, e.to_string()));
        }
        if self.out.fault & RUN_ATTN_SHORT != 0 {
            return Err(cut_short());
        }
        let mut fail = self.out.fault & RUN_FAULT_SEAM == RUN_FAULT_SYNC;
        if fail {
            self.out.fault &= !RUN_FAULT_SEAM;
        }
        // A test's writeback error that a helper met on another description
        // is this sync's as well, as Linux reports it.
        if self.out.fault & RUN_FAULT_WB != 0 {
            fail |= self
                .out
                .helper_fault
                .as_ref()
                .is_some_and(|f| f.reaches(self.out.get_ref()));
        }
        self.sync_with(fail, false)
    }

    /// The sync, its fdatasync failed by a test where `fail`; made on a
    /// file of the directory's own with no look at its kind where `plain`,
    /// which a caller says of a writer with nothing to answer
    /// (`RUN_FILE_PLACED`).
    #[inline(always)]
    pub(super) fn sync_with(&mut self, fail: bool, plain: bool) -> Result<()> {
        self.write_out_with(true)?;
        let r = if fail {
            Err(err("the run's fdatasync failed (injected)"))
        } else if plain {
            self.out.get_ref().plain().sync_data()
        } else {
            self.out.get_ref().sync_data()
        };
        if let Err(e) = r.and_then(|()| self.out.synced_all()) {
            return Err(self.out.lose(e));
        }
        Ok(())
    }

    /// Everything written so far handed to the file, with no barrier: the
    /// records the writer holds until a write piece is whole, which a
    /// sync writes before its barrier and a direct run's commit writes
    /// under a policy that does not sync it (`Db::commit_direct`). A write
    /// the device refuses here is the commit's failure, under every
    /// policy (`Db::unwrite_run_batch`).
    pub(crate) fn write_out(&mut self) -> Result<()> {
        self.write_out_with(false)
    }

    /// `write_out`; `hint` as a sync's write has always been, the device
    /// started on the buffer's bytes ahead of the barrier that follows. A
    /// commit that syncs nothing starts nothing: the hint is a device
    /// write a commit, for bytes the next whole piece's hint covers. What
    /// it fails to write is its caller's failure.
    pub(super) fn write_out_with(&mut self, hint: bool) -> Result<()> {
        // Records held for a marker that has not come are written, not
        // committed: without their marker the recovery walk stops before
        // them, as it does for a batch nobody was told was durable.
        if !self.batch_buf.is_empty() {
            // Hashed into the marker that will cover them: the recovery
            // walk's CRC spans every record since the last marker, these
            // among them, so a sync that writes them ahead of their marker
            // must not leave them out of its CRC.
            self.batch_answered();
            self.write_batch()?;
        }
        // A streamed writer's tail, held for a whole piece: a sync covers
        // only what is on the file.
        // The failures out of line, as they stood when a failed write
        // was owed: answered through `?` the function took an instruction
        // more a commit by `cost`.
        if let Err(e) = self.out.stream_flush(true) {
            return Err(refused(e));
        }
        let r = if hint {
            std::io::Write::flush(&mut self.out)
        } else {
            self.out.flush_unhinted()
        };
        if let Err(e) = r {
            return Err(refused(e));
        }
        Ok(())
    }

    /// A test's: the writer holds the smaller of its blocks and its records,
    /// as a seal's and a merge's does (`HELD_BLOCKS`), so that a segment made
    /// alone has their file's order.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_the_smaller(&mut self) {
        self.pending_blocks.holds = Holds::Smaller;
    }

    /// A test's: the next write of the file fails having written nothing,
    /// as a device's EIO or ENOSPC would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_write(&mut self) {
        self.out.fault = (self.out.fault & !RUN_FAULT_SEAM) | RUN_FAULT_WRITE;
    }

    /// A test's: the next fdatasync of the file fails, having synced
    /// nothing.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_sync(&mut self) {
        self.out.fault = (self.out.fault & !RUN_FAULT_SEAM) | RUN_FAULT_SYNC;
    }

    /// Whether the writer has anything a call with nothing new for the run
    /// may have to look at (`AlignedWriter::fault`): one byte, nonzero for
    /// a seam or a lost sync.
    #[cfg(feature = "testing")]
    #[inline(always)]
    pub(crate) fn attends(&self) -> bool {
        self.out.fault != 0
    }

    /// Whether an fdatasync of the file failed (`RUN_ATTN_LOST`).
    pub(crate) fn sync_lost(&self) -> bool {
        self.out.fault & RUN_ATTN_LOST != 0
    }

    /// Whether the writer's helper has stored a failure (`helper_failed`).
    #[inline(always)]
    pub(super) fn helper_told(&self) -> bool {
        self.out
            .helper
            .as_ref()
            .is_some_and(|h| h.shared.error.load(AtomicOrdering::Acquire) != 0)
    }

    /// The failure of an fdatasync the writer's helper made, or of a
    /// writeback it waited for, where its thread stored one, kept as the writer's own sync keeps it
    /// (`AlignedWriter::lose`): the writer hears the helper at its next
    /// sync of the file (`synced_all`), and a call that syncs nothing of
    /// the run asks here.
    #[cold]
    #[inline(never)]
    pub(crate) fn helper_failed(&mut self) -> Option<std::io::Error> {
        let e = self
            .out
            .helper
            .as_ref()?
            .shared
            .failure(|e| self.out.file.said(e, "syncing"))?;
        Some(self.out.lose(e))
    }

    /// What the writer's helper says of its syncs, for a party that syncs
    /// the file once the writer is another thread's (`LooseRun::helper`).
    pub(super) fn helper_word(&self) -> Option<std::sync::Arc<HelperShared>> {
        self.out.helper.as_ref().map(|h| h.shared.clone())
    }

    /// The helper joined, ahead of the writer's own end, and the file synced
    /// through the open its bytes were written by, a failure of either
    /// answered and kept as `helper_failed` keeps it: for a caller that goes
    /// on over the file through another open of it (`Db::unwrite_run_batch`),
    /// which Linux tells of no writeback error recorded before it was made
    /// and told to some open already, the helper's or anyone's.
    #[cold]
    #[inline(never)]
    pub(crate) fn retire(&mut self) -> Result<()> {
        let joined = self.out.join_helper().map(|_| ());
        joined
            .and_then(|()| self.out.file.sync_data())
            .map_err(|e| self.out.lose(e))
    }

    /// The keys and values a direct segment's stream holds up to its last
    /// commit marker, in order: what a crash left acknowledged
    /// (`walk_run`), each copied out. `mark` says which keys it answers.
    pub fn recover_direct(path: &Path) -> crate::Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let run = SegmentWriter::walk_run_in(vault::open_given(path)?)?;
        Ok((0..run.len())
            .map(|i| {
                let (k, v) = run.record(i);
                (k.to_vec(), v.to_vec())
            })
            .collect())
    }

    /// What a direct segment's stream holds up to its last commit marker:
    /// where each record a crash left acknowledged starts, read through a
    /// mapping of the file with nothing of a record copied. The stream
    /// starts after the superblock region and the section header, where
    /// `create` puts it with no head reserve; each key carries one inline
    /// extent, a fixed run of one value or a prefixed one. A record the
    /// stream cannot parse ends the walk, as does a marker whose CRC,
    /// length or count disagrees with the records before it; what follows
    /// the last good marker is a batch that never committed.
    ///
    /// The first shape of this read the file whole into a buffer and
    /// copied every key and every value out of it into vectors of their
    /// own, two allocations a record, for a caller that wrote each back
    /// into a new file: a third of the instructions of the open of a
    /// killed store of three hundred thousand keys.
    pub(crate) fn walk_run(path: &Path) -> Result<RunWalk> {
        SegmentWriter::walk_run_in(vault::open(path)?)
    }

    /// `walk_run` of a run's file held open.
    // The door (tests/data/door.txt): a run's file mapped through a handle vault::open gave.
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    fn walk_run_in(file: vault::File) -> Result<RunWalk> {
        let base = RunWalk::BASE;
        if file.len()? <= base as u64 {
            return Ok(RunWalk {
                map: None,
                offs: Vec::new(),
                end: base as u64,
                payload: 0,
                named: 0,
                seed: None,
            });
        }
        // A raw mapping, which lends no slice of itself: the file is
        // written again under it by the finish that follows a walk
        // (`resume_run`), past the last good marker and in its head, and
        // the walk's readers take only the records between
        // (`RunWalk::bytes_at`).
        let map = vault::mapped(memmap2::MmapOptions::new().map_raw_read_only(file.as_os()?))?;
        #[cfg(unix)]
        let _ = map.advise(memmap2::Advice::Sequential);
        // SAFETY: the mapping's own bytes, read-only, of a file this open
        // holds the store's lock over; nothing writes the file during the
        // walk, and the slice is dropped with this function.
        let buf: &[u8] = unsafe { std::slice::from_raw_parts(map.as_ptr(), map.len()) };
        // A seeded run's markers take their CRC from its seed; one whose
        // note is of a kind before, or does not read, was written unseeded.
        let seed = seeded_note_of(buf).map(|(_, _, seed)| seed);
        let start_crc = seed.map_or(0, seed_crc);
        let mut offs: Vec<u32> = Vec::new();
        let mut committed = 0usize;
        let mut end = base;
        let (mut payload, mut committed_payload) = (0u64, 0u64);
        let mut p = base;
        let mut batch = p;
        while p + 4 <= buf.len() {
            let klen = u16::from_le_bytes([buf[p], buf[p + 1]]);
            let n = u16::from_le_bytes([buf[p + 2], buf[p + 3]]);
            if klen == 0 && n == 0 {
                if p + DIRECT_MARK_LEN > buf.len() {
                    break;
                }
                let named = buf[p + 4..p + 8] == DIRECT_MARK_NAMED;
                if !named && buf[p + 4..p + 8] != DIRECT_MARK {
                    break;
                }
                let crc = u32::from_le_bytes(buf[p + 8..p + 12].try_into().expect("four"));
                let len = u32::from_le_bytes(buf[p + 12..p + 16].try_into().expect("four"));
                // The count in a word and the marker's words under its
                // CRC, or as a store before them wrote it.
                let (count, words): (u64, &[u8]) = if named {
                    let c = u32::from_le_bytes(buf[p + 16..p + 20].try_into().expect("four"));
                    (c as u64, &buf[p + 12..p + 24])
                } else {
                    let c = u64::from_le_bytes(buf[p + 16..p + 24].try_into().expect("eight"));
                    (c, &[])
                };
                if len as usize != p - batch
                    || count != offs.len() as u64
                    || crc != block::crc32_resume(crc32(&buf[batch..p]), words) ^ start_crc
                {
                    break;
                }
                p += DIRECT_MARK_LEN;
                committed = offs.len();
                committed_payload = payload;
                end = p;
                batch = p;
                continue;
            }
            let Some((key, value, len)) = RunWalk::parse(&buf[p..]) else {
                break;
            };
            let Ok(off) = u32::try_from(p - base) else {
                break;
            };
            offs.push(off);
            payload += (key.len() + value.len()) as u64;
            p += len;
        }
        offs.truncate(committed);
        // A file with no note to read holds no seed, so a seeded run's
        // markers do not hold under the walk's CRCs, and nothing of it is
        // taken: no checksum can see a sector of its records a tear laid
        // as zeros, and none needs to, since the note is the file's first
        // bytes, written again by the close, and any sync of the file that
        // returned covered it (`Db::run_refusals`).
        // Where the walk stopped short of the file's end, what the
        // markers past that point name (`DIRECT_MARK`). With no seed none
        // does: a marker that names a sync was never written without one,
        // and what reads as one there is a value's bytes.
        let named = match seed {
            Some(seed) if end < buf.len() => RunWalk::named_from(buf, end, seed),
            _ => 0,
        };
        Ok(RunWalk {
            map: Some(map),
            offs,
            end: end as u64,
            payload: committed_payload,
            named,
            seed,
        })
    }

    /// The run's file cut to no byte behind a sync, for a run that held
    /// no commit and is to be removed (`Db::unwrite_run_batch`).
    pub(crate) fn empty_run(path: &Path) -> Result<()> {
        let file = vault::open_rw(path)?;
        if file.len()? != 0 {
            file.set_len(0)?;
            file.sync_data_at(path)?;
        }
        Ok(())
    }

    /// A walk of the run's file cut to its first `n` records, and the
    /// file with it, behind a sync: what a commit of the run that failed
    /// leaves of its batch on the file is taken off it, a batch that
    /// reached the file whole with its marker among it, so that neither
    /// this process nor an open after a crash reads a record of it. The
    /// records are the first `n` the file holds (`walk_run`); fewer than
    /// `n` there is a committed record the file lacks, and is refused
    /// with nothing cut.
    pub(crate) fn cut_run(path: &Path, n: usize) -> Result<RunWalk> {
        let mut run = SegmentWriter::walk_run(path)?;
        if run.len() < n {
            return Err(err(
                "segment writer: a run's file holds fewer records than its commits made",
            ));
        }
        if run.len() > n {
            let cut = RunWalk::BASE as u64 + run.offs[n] as u64;
            run.payload = (0..n)
                .map(|i| {
                    let (k, v) = run.record(i);
                    (k.len() + v.len()) as u64
                })
                .sum();
            run.offs.truncate(n);
            run.end = cut;
        }
        // Nothing past the cut is named by what stands before it: the
        // bytes cut are a batch no commit acknowledged.
        run.named = 0;
        let file = vault::open_rw(path)?;
        if file.len()? != run.end {
            file.set_len(run.end)?;
            // Recorded for a test's power cut (`Db::trace_wal_syncs`):
            // what the device holds of the file from here is the cut.
            file.sync_data_at(path)?;
        }
        Ok(run)
    }

    /// A writer over the file a run of ordered ingest left, standing
    /// where the run's last commit left it: the file cut back to its last
    /// good marker (`walk_run`) and the writer as one that was streamed
    /// the records before it with its keys deferred, so that the finish a
    /// clean close makes (`finish_unsynced_from`, the walk as the keys'
    /// source) writes the index behind the records the file already
    /// holds. `run_start` is the run's note, which the finish writes back
    /// into the superblock page.
    ///
    /// An open used to write a recovered run's records into a new
    /// segment and remove the file they came from: every record parsed,
    /// encoded and written again, and an inode of the run's size freed,
    /// which the device is told of -- two fifths of the instructions and
    /// most of the device time of the open of a killed store of three
    /// hundred thousand keys, for bytes the file already held in the
    /// form a segment keeps them.
    ///
    /// The finish goes on in `held`, the description the open has had of the
    /// file from before it gave the file's pages back (`Db::drop_pages`), so
    /// that the sync after it hears of what was lost since; opened here for
    /// a run of this life's own.
    pub(crate) fn resume_run(
        path: &Path,
        held: Option<vault::File>,
        opts: &SegmentOptions,
        run: &RunWalk,
        run_start: Option<(u64, bool)>,
    ) -> Result<SegmentWriter> {
        if run.is_empty() {
            return Err(err("segment writer: a run with no record is not resumed"));
        }
        // Nothing is cut that a marker past the walk's end names: the
        // open asked this of every run before it changed anything
        // (`Db::run_refusals`), and it is asked again where the cut is.
        run.whole(path)?;
        let mut file = held.map_or_else(|| vault::open_rw(path), Ok)?;
        // What stands past the last good marker is what no returned sync
        // covered (`DIRECT_MARK`), or the index an earlier finish wrote
        // here before a crash took the open that made it.
        if file.len()? != run.end {
            file.set_len(run.end)?;
        }
        file.seek(SeekFrom::Start(run.end))?;
        // No helper thread and no row kept as the bytes land: the records
        // were written by another process, so the finish reads the
        // section back for its checksum row (`row_for`).
        let mut out = AlignedWriter::new(file, opts.write_piece, 0, opts.piece_maps())?;
        out.written = run.end;
        let mut w = SegmentWriter::over(out, opts);
        w.pos = run.end;
        w.mode = Some(Layout::RecordsFirst);
        w.section_at = w.key_start();
        w.recs_len = (run.end as usize) - RunWalk::BASE;
        w.mark_start = w.recs_len;
        w.mark_synced = w.recs_len as u32;
        w.marks = true;
        w.staged = true;
        w.deferred = Some(run.len());
        w.last_key = run.key(run.len() - 1).to_vec();
        w.payload = run.payload;
        w.run_start = run_start;
        // The seed the run's note carries, written back with it, and the
        // CRC the next batch starts from where the run goes on.
        w.mark_seed = run.seed;
        w.said_synced = run.said_synced();
        w.mark_base = run.seed.map_or(0, seed_crc);
        Ok(w)
    }

    /// Hash the records batch by batch for `mark`. Must be set before
    /// the first key: changed after it, `finish` refuses. A marker on a
    /// writer without it is an error.
    pub fn set_marks(&mut self, on: bool) {
        self.late |= self.mode.is_some() && on != self.marks;
        self.marks = on;
        self.staged = on;
        // A marking writer hashes every record for its markers and folds
        // the row's pieces out of the same pass, so the helper only syncs;
        // where the row is left to the close, the helper hashes as before.
        self.out.set_helper_hashes(!on);
    }

    /// The sequence number this segment's first record takes, for a run
    /// of ordered ingest (`run_note`): into the file's head, before the
    /// first key.
    pub(crate) fn set_run_start(
        &mut self,
        seq: u64,
        chained: bool,
        seed: Option<u64>,
    ) -> Result<()> {
        if self.pos != crate::format::SUPER {
            return Err(internal(
                "segment writer: a run's start is said before its first key",
            ));
        }
        let seed = seed.unwrap_or_else(|| draw_run_seed(seq));
        let note = run_note(seq, chained, Some(seed));
        self.out.patch_head(RUN_NOTE_OFF, &note)?;
        if self.out.fault & RUN_FAULT_SEAM == RUN_FAULT_NOTE {
            self.out.fault &= !RUN_FAULT_SEAM;
            return Err(err("injected: the copy of a run's note was not written"));
        }
        self.out.patch_head(RUN_NOTE_COPY, &note)?;
        self.run_start = Some((seq, chained));
        self.mark_seed = Some(seed);
        self.mark_base = seed_crc(seed);
        Ok(())
    }

    /// The run's file made to say a sync of it returned (`RUN_SYNCED_OFF`),
    /// by the caller whose sync did, once a run. A write refused here is the
    /// caller's to make again: until one returns, the file says nothing of a
    /// sync to an open, or what is true, as half a word reads as none.
    #[cold]
    #[inline(never)]
    pub(crate) fn say_synced(&mut self) -> Result<()> {
        let (start, _) = self
            .run_start
            .ok_or_else(|| internal("segment writer: a file that is no run's says no sync"))?;
        let said = head_note(RUN_SYNCED_MAGIC, start);
        self.out.patch_head(RUN_SYNCED_OFF, &said[..24])?;
        self.said_synced = true;
        Ok(())
    }

    /// The segment a merge's output, covering `end_seq` (`merge_note_end`):
    /// said by the finish, so asked before it.
    pub(crate) fn set_merge_output(&mut self, end_seq: u64) -> Result<()> {
        if self.run_start.is_some() {
            return Err(internal(
                "segment writer: a run's segment is no merge's output",
            ));
        }
        self.merge_end = Some(end_seq);
        Ok(())
    }

    /// The first bytes of the file at `path`, as far as its note.
    pub(super) fn head_of(path: &Path) -> Result<Vec<u8>> {
        let mut head = Vec::with_capacity(RUN_NOTE_COPY + RUN_NOTE_BYTES);
        vault::open(path)?
            .take((RUN_NOTE_COPY + RUN_NOTE_BYTES) as u64)
            .read_to_end(&mut head)?;
        Ok(head)
    }

    /// The sequence number the run in `path` starts at, and whether it
    /// began with everything before it synced; none for a file that says
    /// none (`run_note_start`).
    pub(crate) fn run_start_of(path: &Path) -> Result<Option<(u64, bool)>> {
        Ok(run_note_start(&SegmentWriter::head_of(path)?))
    }

    /// The sequence the merge's output in `path` says it covers; none for a
    /// file that is no merge's output (`merge_note_end`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merge_end_of(path: &Path) -> crate::Result<Option<u64>> {
        Ok(merge_note_end(&SegmentWriter::head_of(path)?))
    }

    /// The helper thread's fdatasyncs and hashed pieces so far, for the
    /// tests.
    #[cfg(test)]
    pub(crate) fn helper_counts(&self) -> (std::sync::Arc<AtomicU64>, std::sync::Arc<AtomicU64>) {
        (self.out.flushes.clone(), self.out.hashed.clone())
    }

    /// Store runs up to `bytes` long inline in the index record, and write
    /// the segment records-first so they stream. Zero keeps every run in a
    /// block and the blocks-first layout. Must be set before the first key:
    /// changed after it, `finish` refuses.
    pub fn set_inline_max(&mut self, bytes: usize) {
        self.late |= self.mode.is_some() && bytes != self.inline_max;
        self.inline_max = bytes;
    }

    /// Whether the record of a key `klen` long may take the key section
    /// past its limit (`recs_cap`), asked before the key is begun: where
    /// it may, a merge ends its output ahead of the key (`Emitter::cut`).
    #[inline]
    pub(super) fn recs_full(&self, klen: usize) -> bool {
        self.recs_len + klen > self.recs_cut
    }

    /// The key written last, where keys are held (not deferred).
    pub(super) fn last_key(&self) -> Option<&[u8]> {
        self.spans.last().map(|&(s, l)| &self.key_arena[s..s + l])
    }

    /// A test's: the most bytes one extent's run holds, `u32::MAX` but
    /// here, so that a test cuts a key's run into several extents with
    /// small values (`end_cut`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_max_extent(&mut self, bytes: usize) {
        self.max_extent = bytes.clamp(1, u32::MAX as usize);
    }

    /// A test's: the most values one extent counts, 2^30 less one but here
    /// (`end_cut`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_max_extent_values(&mut self, values: usize) {
        self.max_values = values.clamp(1, Ext::FIXED as usize - 1);
    }

    /// The most values one extent counts.
    #[inline(always)]
    fn max_values(&self) -> usize {
        #[cfg(feature = "testing")]
        return self.max_values;
        #[cfg(not(feature = "testing"))]
        return Ext::FIXED as usize - 1;
    }

    /// Compress the blocks. Off by default, because a segment written by the
    /// the seal is read back by its own merge and the seal path
    /// has never paid for compression; a segment written as an index to be
    /// downloaded is the other case, where a term index over posting deltas
    /// is materially smaller with it on. Must be set before the first key.
    pub fn set_compress(&mut self, on: bool) {
        self.compress = on;
    }

    /// A test's: the chunk size the compressed blocks are cut at, a power
    /// of two from 512 bytes to 64 KiB, which the file's superblock then
    /// names for its readers. Must be set before the first key. No writer
    /// of the library's sets one: the size is `block::CHUNK` in every file
    /// a store or a caller writes.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_chunk_bytes(&mut self, bytes: usize) -> crate::Result<()> {
        if crate::format::chunk_flags(bytes).is_none() {
            return Err(crate::Error::from(misuse(
                "segment writer: a chunk size is a power of two from 512 bytes to 64 KiB",
            )));
        }
        self.chunk = bytes;
        Ok(())
    }

    /// Leave `bytes` free after the superblock page for the block table and
    /// a copy of the fence, so a sparse open whose first probe is that
    /// generous needs no second round trip. Must be set before the first
    /// key: changed after it, `finish` refuses. Costs `bytes` of file
    /// whether or not they fill, rounded up to a multiple of eight: the key
    /// section starts where the reserve ends, and is read where it lies.
    pub fn set_head_reserve(&mut self, bytes: usize) {
        let bytes = bytes
            .checked_next_multiple_of(flatindex::SECTION_ALIGN)
            .unwrap_or(bytes);
        self.late |= self.mode.is_some() && bytes != self.head_reserve;
        self.head_reserve = bytes;
    }

    /// A test's: the reserve as given, rounded to nothing, as the writers of
    /// earlier releases left it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_head_reserve_unrounded(&mut self, bytes: usize) {
        self.head_reserve = bytes;
    }

    /// Where the key section starts: after the superblock page and the
    /// head reserve, if any.
    pub(super) fn key_start(&self) -> u64 {
        crate::format::SUPER
            + if self.reserve_off != 0 {
                self.head_reserve as u64
            } else {
                0
            }
    }

    /// The layout the segment is written in: chosen where the first key
    /// asks, and the same from then on.
    ///
    /// Every key asks twice, at its `begin` and at its `end`, and the
    /// answer already made was a call each time: the arguments, the call,
    /// the answer written through a pointer and read back, a dozen
    /// instructions twice a key in the loop of whoever writes a segment
    /// (`scripts/cost.sh`, the seal probe). The choice itself is out of
    /// line (`layout_first`).
    #[inline]
    pub(super) fn layout(&mut self) -> Result<Layout> {
        if let Some(m) = self.mode {
            return Ok(m);
        }
        self.layout_first()
    }

    /// `layout` at the first key: the choice, and the head the choice
    /// reserves.
    #[cold]
    #[inline(never)]
    pub(super) fn layout_first(&mut self) -> Result<Layout> {
        let m = if self.inline_max > 0 {
            Layout::RecordsFirst
        } else {
            Layout::BlocksFirst
        };
        // The head the finish patches -- superblock, reserve, and the
        // section header in the records-first layout -- as a write of its
        // own (`AlignedWriter::prefix`).
        let patched = self.pos
            + self.head_reserve as u64
            + if m == Layout::RecordsFirst {
                flatindex::HEADER as u64
            } else {
                0
            };
        self.out.set_prefix(patched.div_ceil(4096) * 4096);
        if self.head_reserve > 0 && self.reserve_off == 0 {
            self.reserve_off = self.pos;
            let mut left = self.head_reserve;
            let zeros = [0u8; 4096];
            while left > 0 {
                let n = left.min(zeros.len());
                self.out.write_all(&zeros[..n])?;
                left -= n;
            }
            self.pos += self.head_reserve as u64;
        }
        if m == Layout::RecordsFirst {
            // The section header is written last, once the trailer's
            // offsets are known; its bytes are reserved now so the
            // records start where `stream_trailer` says they do.
            self.start_records()?;
        }
        self.mode = Some(m);
        Ok(m)
    }

    /// The key section started at the next byte, its header's bytes laid as
    /// zeros.
    fn start_records(&mut self) -> Result<()> {
        self.section_at = self.pos;
        self.out.start_section(self.pos);
        self.out.write_all(&[0u8; flatindex::HEADER])?;
        self.pos += flatindex::HEADER as u64;
        Ok(())
    }

    /// The two copies a run is made in on its way to its block, given back
    /// once a run larger than a block and `HELD_CAP` is in one: kept, they
    /// would stand at the largest run's length to the output's end. The run
    /// is a block by itself, and nothing of it is read from them again.
    #[cold]
    #[inline(never)]
    fn free_run(&mut self) {
        debug_assert!(self.raw.is_empty(), "the run was encoded");
        self.raw = Vec::new();
        self.run = Vec::new();
    }

    /// The bytes that stand held before the writer asks which to hold.
    fn held_least(&self) -> usize {
        self.block_size.saturating_mul(HELD_BLOCKS).min(HELD_CAP)
    }

    /// What is held now counted into the most held at once, `more` bytes
    /// beside it.
    fn count_held(&mut self, more: usize) {
        let held = self.pending_blocks.bytes + self.held_recs.len() + more;
        self.held_most = self.held_most.max(held);
    }

    /// The held blocks outweigh the records: the records streamed so far
    /// are read back and held, and the blocks go where they lay. A part of
    /// the records at a time, the blocks that fit where it lay written
    /// before the next is read, so that the two never stand whole
    /// together. The blocks are more than the records, and what is written
    /// after covers every byte the file held.
    ///
    /// Each turn here is paid by blocks no turn before it counted, more of
    /// them than every record so far, so the records taken back over a
    /// file's turns are fewer than its blocks' bytes, and a file is written
    /// less than twice. Between two such turns the records outgrew every
    /// block, so the blocks at least double from one to the next: past the
    /// first `held_least` bytes, as many turns as the file has doublings.
    /// What stands held is the larger of `held_least` and the smaller side,
    /// and one block or record, which is counted before it is asked.
    #[cold]
    #[inline(never)]
    fn hold_records(&mut self) -> Result<()> {
        debug_assert!(
            self.pending_blocks.file.is_none(),
            "the blocks of a writer that holds the smaller part are in memory"
        );
        let most = (self.held_least() as u64 / 4).max(4096);
        let from = self.section_at + flatindex::HEADER as u64;
        let recs = (self.pos - from) as usize;
        debug_assert_eq!(recs, self.recs_len, "the section is its records so far");
        let (tail, ended, hashed) = self.out.take_back(self.section_at)?;
        self.mode = Some(Layout::RecordsHeld);
        self.staged = true;
        self.turns += 1;
        self.rewritten += recs;
        debug_assert!(
            self.rewritten < self.blocks_len,
            "a turn is paid by the blocks since the last"
        );
        self.held_recs.reserve(recs);
        let mut part = Vec::new();
        debug_assert_eq!(
            self.pending_blocks.spilled, 0,
            "a writer that turns has no file"
        );
        let mut held = std::mem::take(&mut self.pending_blocks.mem)
            .into_iter()
            .peekable();
        let mut at = self.blocks.len() - std::mem::take(&mut self.pending_blocks.count);
        let mut to = self.section_at;
        let mut read = from;
        loop {
            if read < ended {
                part.resize((ended - read).min(most) as usize, 0);
                self.out.get_ref().read_exact_at(&mut part, read)?;
                self.held_recs.extend_from_slice(&part);
                read += part.len() as u64;
            }
            self.count_held(tail.len());
            let whole = read >= ended;
            while let Some(b) = held.next_if(|b| whole || to + b.len() as u64 <= read) {
                self.blocks[at].off = to;
                at += 1;
                self.out.write_all(&b)?;
                to += b.len() as u64;
                self.pending_blocks.bytes -= b.len();
            }
            if whole {
                break;
            }
        }
        // The part that never left the buffer, past the header's bytes
        // where those are in it.
        let tail_at = ended.max(self.section_at);
        self.held_recs
            .extend_from_slice(&tail[from.saturating_sub(tail_at) as usize..]);
        self.pos = to + self.held_recs.len() as u64;
        // The pieces hashed as the records were written, or by the helper
        // behind them, against what was read back: their sums go with the
        // section's place, and the records are hashed anew where they lie
        // next, which would make a page the file lost since a sound one.
        // The header's piece and those nobody hashed are taken as the file
        // has them, as a finish takes them (`row_for`).
        if let Some(h) = hashed {
            let piece = 1u64 << flatindex::PIECE_SHIFT;
            for (at, crc) in (h.from..h.to).step_by(piece as usize).zip(&h.crcs) {
                let Some(a) = at.checked_sub(from) else {
                    continue;
                };
                let was = self.held_recs.get(a as usize..(a + piece) as usize);
                if was.is_none_or(|b| crc32(b) != *crc) {
                    return Err(err(LOST_PIECE));
                }
            }
        }
        debug_assert_eq!(self.held_recs.len(), self.recs_len);
        debug_assert_eq!(self.pending_blocks.bytes, 0);
        Ok(())
    }

    /// The held records streamed: the section starts here, and the
    /// records after them go into it as they come. A write that fails
    /// leaves `pos` apart from the file, which the finish refuses.
    #[cold]
    #[inline(never)]
    fn stream_records(&mut self) -> Result<()> {
        let recs = std::mem::replace(
            &mut self.held_recs,
            blocks::BigVec::new(blocks::Site::WriterRecs, self.buffers_mapped),
        );
        self.pos -= recs.len() as u64;
        self.pad_to(8)?;
        self.start_records()?;
        self.out.write_all(&recs)?;
        self.pos += recs.len() as u64;
        self.mode = Some(Layout::RecordsFirst);
        self.staged = false;
        Ok(())
    }

    /// The record just encoded into `rec_buf`, held; or, once those held
    /// outweigh the blocks, streamed behind them.
    #[inline(never)]
    fn hold_record(&mut self) -> Result<()> {
        if self.held_recs.len() > self.blocks_len.max(self.held_least()) {
            self.turns += 1;
            self.stream_records()?;
            return self.out.write_all(&self.rec_buf);
        }
        self.held_recs.extend_from_slice(&self.rec_buf);
        self.count_held(0);
        Ok(())
    }

    /// Start a key. Keys must arrive in strictly increasing order; the
    /// writer refuses anything else rather than build an index whose
    /// directory disagrees with its records, and refuses a key longer than
    /// [`MAX_KEY_LEN`] bytes.
    pub fn begin(&mut self, key: &[u8]) -> crate::Result<()> {
        if self.deferred.is_some() {
            return Err(crate::Error::from(misuse(
                "segment writer: a writer whose keys are deferred takes streamed records only",
            )));
        }
        if self.open_key.is_some() {
            return Err(crate::Error::from(misuse(
                "segment writer: begin while a key is open",
            )));
        }
        if key.len() > u16::MAX as usize {
            return Err(crate::Error::from(misuse(
                "segment writer: key longer than 65,535 bytes",
            )));
        }
        if let Some(&(s, l)) = self.spans.last() {
            if key <= &self.key_arena[s..s + l] {
                return Err(crate::Error::from(misuse(
                    "segment writer: keys must arrive in strictly increasing order",
                )));
            }
        }
        if !self.lens.is_empty() {
            return Err(self
                .stray_values("segment writer: a value with no key open")
                .into());
        }
        self.layout()?;
        let start = self.key_arena.len();
        self.key_arena.extend_from_slice(key);
        self.open_key = Some((start, key.len()));
        self.run.clear();
        Ok(())
    }

    /// Values handed with no key open, or with one refused, dropped, and
    /// the call that met them refused with `why`: no key is written with
    /// another's.
    #[cold]
    #[inline(never)]
    pub(super) fn stray_values(&mut self, why: &str) -> std::io::Error {
        self.raw = Vec::new();
        self.lens = Vec::new();
        misuse(why)
    }

    /// One value of the open key, in append order. A value of 4 GiB or
    /// more is refused at `end`; a key's values past 4 GiB less a byte all
    /// together, or past 2^30 less one of them, are written as several
    /// extents (`end_cut`). A value with no key open belongs to none, and is
    /// dropped by the next `begin`, `end` or `finish`, which refuses for it.
    pub fn value(&mut self, v: &[u8]) {
        // Raw bytes and a length: the encoding is chosen at `end`, when the
        // whole run is in hand and it is known whether every value shares
        // one width (fixed, no prefixes) or not (prefixed).
        self.lens.push(v.len() as u32);
        self.raw.extend_from_slice(v);
    }

    /// Close the open key: place its run in a block and record the extent.
    pub fn end(&mut self) -> crate::Result<()> {
        self.end_with(false)
    }

    /// `end`, with the extent flagged as a tombstone: this run supersedes
    /// every older value of the key, in every older segment.
    pub fn end_with(&mut self, tombstone: bool) -> crate::Result<()> {
        let Some((start, len)) = self.open_key.take() else {
            return Err(self
                .stray_values("segment writer: end without begin")
                .into());
        };
        let records = self.lens.len();
        // A run past what one extent's length holds is cut into several:
        // its values' bytes held to the limit before the run is encoded,
        // since `value` took each length as 32 bits and a run's offsets are
        // 32 bits too, and the run, prefixed, after. So is one of more
        // values than an extent's count holds, asked first: behind the
        // bytes it moved the seal's loop by two instructions a key.
        if records > self.max_values() || self.raw.len() > self.max_extent {
            return self
                .end_cut(start, len, tombstone)
                .map_err(crate::Error::from);
        }
        let (last, flag) = crate::index::encode_run(&self.raw, &self.lens, &mut self.run);
        if self.run.len() > self.max_extent {
            return self
                .end_cut(start, len, tombstone)
                .map_err(crate::Error::from);
        }
        // A put is its key and value and a delete its key and sixteen, as
        // the memtable counts them, so a sealed memtable's payload and the
        // segment's agree.
        self.payload +=
            (len * records + self.raw.len() + if tombstone { len + 16 } else { 0 }) as u64;
        self.raw.clear();
        self.lens.clear();
        let n = self.run.len();
        let count = records as u32 | flag | if tombstone { Ext::TOMBSTONE } else { 0 };
        let layout = self.layout()?;
        let inline = inlines(self.inline_max, n);
        let ext = if inline {
            // Into the record: a read of this key never touches a block.
            // `off` is within this key's tail, and a key has one run here.
            Ext {
                block: Ext::INLINE,
                off: 0,
                len: n as u32,
                last,
                count,
            }
        } else {
            // A run that does not fit beside what is staged starts a new
            // block; a run larger than a whole block takes an empty builder
            // and is a block by itself, so a key's values stay contiguous --
            // by `BlockBuilder`'s rule.
            if self.builder.would_overflow(n) {
                self.flush_block()?;
            }
            let off = self.builder.push(&self.run);
            let ext = Ext {
                block: self.blocks.len() as u32,
                off,
                len: n as u32,
                last,
                count,
            };
            if self.builder.len() >= self.block_size {
                self.flush_block()?;
            }
            ext
        };
        // Either of the two that keep the records' form, which a block just
        // flushed may have changed: `staged` says where the record goes.
        match layout {
            Layout::RecordsFirst | Layout::RecordsHeld => {
                let key = &self.key_arena[start..start + len];
                let tail: &[u8] = if inline { &self.run } else { &[] };
                self.rec_buf.clear();
                let (wrote, _) = flatindex::stream_record_tail_at(
                    &mut self.rec_buf,
                    key,
                    &[ext],
                    tail,
                    self.compact_records,
                )
                .ok_or_else(|| misuse("segment writer: record exceeds the flat index's limits"))?;
                let key = if !self.staged {
                    self.out.write_all(&self.rec_buf)?;
                    key
                } else if self.marks {
                    // Held to the marker, where the batch is hashed and
                    // written as one: a CRC call and a write a record, over
                    // records of a hundred and thirty bytes, were a tenth
                    // of the writer's time over an ordered load.
                    self.batch_buf.extend_from_slice(&self.rec_buf);
                    key
                } else {
                    self.hold_record()?;
                    &self.key_arena[start..start + len]
                };
                self.pos += wrote as u64;
                self.rec_offs.push(self.recs_len as u32);
                self.recs_len += wrote;
                self.hashes.push(self.seed.hash(key));
                if self.recs_len > flatindex::MAX_RECS {
                    return Err(crate::Error::from(misuse(RECS_REFUSED)));
                }
            }
            Layout::BlocksFirst => {
                if inline {
                    let ts = self.tails.len();
                    self.tails.extend_from_slice(&self.run);
                    self.tail_spans.push((ts, n));
                } else {
                    self.tail_spans.push((0, 0));
                }
                self.exts.push(Extents::One(ext));
                // What its record will take in the section the finish
                // encodes, counted now, so that the limit (`recs_cap`) and
                // a merge's cut ahead of a key (`recs_full`) reach this
                // layout as they reach the records-first one.
                self.recs_len += flatindex::record_len_tail(len, 1, if inline { n } else { 0 });
            }
        }
        self.spans.push((start, len));
        Ok(())
    }

    /// `end_with` for a key whose run is past what one extent's length
    /// holds (`max_extent`), or its values past what one counts
    /// (`max_values`): its values cut, in order, into runs that each
    /// fit, each its own extent in blocks, and one record naming them all,
    /// as every reader reads a record of several extents: the counts
    /// summed, the values walked extent after extent, a tombstone on any
    /// one of them the record's. A value is never cut, and one of 4 GiB
    /// less a byte fits alone. Off every path but such a key's in
    /// one segment, and kept off the functions `end_with` inlines -- its
    /// runs encoded here, prefixed, and its record written by
    /// `FlatIndex::encode_record` -- since a second caller of either moved them out
    /// of `end_with` (71 instructions a key more on the seal by the cost
    /// count).
    #[cold]
    #[inline(never)]
    pub(super) fn end_cut(&mut self, start: usize, len: usize, tombstone: bool) -> Result<()> {
        // `value` took each length as 32 bits: a value past them has bytes
        // its length does not name.
        let named: u64 = self.lens.iter().map(|&l| u64::from(l)).sum();
        if named != self.raw.len() as u64 {
            return Err(self.stray_values("segment writer: a value exceeds 4 GiB"));
        }
        self.payload +=
            (len * self.lens.len() + self.raw.len() + if tombstone { len + 16 } else { 0 }) as u64;
        let raw = std::mem::take(&mut self.raw);
        let lens = std::mem::take(&mut self.lens);
        let layout = self.layout()?;
        let uvarint = |l: u32| (64 - (u64::from(l) | 1).leading_zeros() as usize).div_ceil(7);
        let tomb = if tombstone { Ext::TOMBSTONE } else { 0 };
        let mut exts = Vec::new();
        let (mut g, mut from) = (0usize, 0usize);
        while g < lens.len() {
            // The group from `g`: one value at least, then each that keeps
            // its run, prefixed, within the limit, and its count.
            let mut end = g + 1;
            let mut size = uvarint(lens[g]) + lens[g] as usize;
            while end < lens.len() && end - g < self.max_values() {
                let more = uvarint(lens[end]) + lens[end] as usize;
                if size + more > self.max_extent {
                    break;
                }
                size += more;
                end += 1;
            }
            let to = from + lens[g..end].iter().map(|&l| l as usize).sum::<usize>();
            self.run.clear();
            let (last, flag) = if size > self.max_extent {
                // One value whose prefix would carry it past the limit: the
                // fixed form, the value itself.
                self.run.extend_from_slice(&raw[from..to]);
                (0, Ext::FIXED)
            } else {
                let (mut last, mut at) = (0u32, from);
                for &l in &lens[g..end] {
                    last = self.run.len() as u32;
                    let mut v = u64::from(l);
                    while v >= 0x80 {
                        self.run.push(v as u8 | 0x80);
                        v >>= 7;
                    }
                    self.run.push(v as u8);
                    self.run.extend_from_slice(&raw[at..at + l as usize]);
                    at += l as usize;
                }
                (last, 0)
            };
            from = to;
            let n = self.run.len();
            if n > u32::MAX as usize {
                return Err(misuse("segment writer: a value exceeds 4 GiB"));
            }
            if self.builder.would_overflow(n) {
                self.flush_block()?;
            }
            let off = self.builder.push(&self.run);
            exts.push(Ext {
                block: self.blocks.len() as u32,
                off,
                len: n as u32,
                last,
                count: (end - g) as u32 | flag | tomb,
            });
            if self.builder.len() >= self.block_size {
                self.flush_block()?;
            }
            g = end;
        }
        // The buffers back, emptied, so the next key reuses them.
        self.raw = raw;
        self.raw.clear();
        self.lens = lens;
        self.lens.clear();
        self.run.clear();
        match layout {
            Layout::RecordsFirst | Layout::RecordsHeld => {
                let key = &self.key_arena[start..start + len];
                // The full form, the one a record of several extents takes,
                // and the bytes `stream_record_tail_at` writes for it.
                if exts.len() >= usize::from(flatindex::COMPACT) {
                    return Err(misuse(
                        "segment writer: record exceeds the flat index's limits",
                    ));
                }
                let rec = flatindex::FlatIndex::encode_record(key, &exts).ok_or_else(|| {
                    misuse("segment writer: record exceeds the flat index's limits")
                })?;
                let wrote = rec.len();
                self.rec_buf.clear();
                self.rec_buf.extend_from_slice(&rec);
                let key = if !self.staged {
                    self.out.write_all(&self.rec_buf)?;
                    key
                } else if self.marks {
                    self.batch_buf.extend_from_slice(&self.rec_buf);
                    key
                } else {
                    self.hold_record()?;
                    &self.key_arena[start..start + len]
                };
                self.pos += wrote as u64;
                self.rec_offs.push(self.recs_len as u32);
                self.recs_len += wrote;
                self.hashes.push(self.seed.hash(key));
                if self.recs_len > flatindex::MAX_RECS {
                    return Err(misuse(RECS_REFUSED));
                }
            }
            Layout::BlocksFirst => {
                self.tail_spans.push((0, 0));
                self.recs_len += flatindex::record_len_tail(len, exts.len(), 0);
                self.exts.push(Extents::Many(exts));
            }
        }
        self.spans.push((start, len));
        Ok(())
    }

    /// `begin`, one `value` and `end`, as one call, for a key with one
    /// value that the record carries inline: the record is streamed from
    /// the caller's slices into the batch or the file, byte for byte what
    /// the three calls write, without the value passing through the run's
    /// staging, its encoding and the record buffer on the way -- three
    /// copies of every value an ordered load made, where a one-value run
    /// is the value itself with the fixed flag. A value the record cannot
    /// carry inline, an empty one, or a blocks-first layout take the three
    /// calls. A key or a value past the limits
    /// `begin` and `value` name is refused as they refuse it.
    pub fn put_one(&mut self, key: &[u8], value: &[u8]) -> crate::Result<()> {
        if self.deferred.is_some() {
            return Err(crate::Error::from(misuse(
                "segment writer: a writer whose keys are deferred takes streamed records only",
            )));
        }
        if value.is_empty() || !inlines(self.inline_max, value.len()) {
            self.begin(key)?;
            self.value(value);
            return self.end();
        }
        if self.open_key.is_some() {
            return Err(crate::Error::from(misuse(
                "segment writer: begin while a key is open",
            )));
        }
        if key.len() > u16::MAX as usize {
            return Err(crate::Error::from(misuse(
                "segment writer: key longer than 65,535 bytes",
            )));
        }
        if let Some(&(s, l)) = self.spans.last() {
            if key <= &self.key_arena[s..s + l] {
                return Err(crate::Error::from(misuse(
                    "segment writer: keys must arrive in strictly increasing order",
                )));
            }
        }
        let layout = self.layout()?;
        if layout != Layout::RecordsFirst {
            self.begin(key)?;
            self.value(value);
            return self.end();
        }
        let start = self.key_arena.len();
        self.key_arena.extend_from_slice(key);
        let n = value.len();
        // What `end_with` derives for one value: a fixed run with no
        // prefix, the value itself, inline in the record.
        self.payload += (key.len() + n) as u64;
        let ext = Ext {
            block: Ext::INLINE,
            off: 0,
            len: n as u32,
            last: 0,
            count: 1 | Ext::FIXED,
        };
        let marks = self.marks;
        let out = if marks {
            &mut self.batch_buf
        } else {
            &mut self.rec_buf
        };
        if !marks {
            out.clear();
        }
        let (wrote, _) =
            flatindex::stream_record_tail_at(out, key, &[ext], value, self.compact_records)
                .ok_or_else(|| misuse("segment writer: record exceeds the flat index's limits"))?;
        if !marks {
            self.out.write_all(&self.rec_buf)?;
        }
        self.pos += wrote as u64;
        self.rec_offs.push(self.recs_len as u32);
        self.recs_len += wrote;
        self.hashes.push(self.seed.hash(key));
        if self.recs_len > flatindex::MAX_RECS {
            return Err(crate::Error::from(misuse(RECS_REFUSED)));
        }
        self.spans.push((start, key.len()));
        Ok(())
    }

    /// The bytes `put_one` lays the record of a key `klen` long and one
    /// value `vlen` long in, where it lays it in one piece: a value that
    /// is not empty and that the record carries inline, in the
    /// records-first layout. `None` where `put_one` takes the three calls
    /// or refuses the record (`Options::seal_lays_runs`).
    pub(crate) fn one_len(&self, klen: usize, vlen: usize) -> Option<usize> {
        if vlen == 0 || !inlines(self.inline_max, vlen) || klen > u16::MAX as usize {
            return None;
        }
        flatindex::record_len_for(klen, &[Self::one_ext(vlen)], vlen, self.compact_records)
    }

    /// The one extent `put_one` gives a key with one inline value.
    #[inline]
    pub(super) fn one_ext(vlen: usize) -> Ext {
        Ext {
            block: Ext::INLINE,
            off: 0,
            len: vlen as u32,
            last: 0,
            count: 1 | Ext::FIXED,
        }
    }

    /// The record `put_one` writes for `key` and `value`, laid into
    /// `rec`, exactly `one_len` bytes, every byte of it written.
    #[inline]
    pub(crate) fn lay_one(&self, rec: &mut [u8], key: &[u8], value: &[u8]) {
        flatindex::record_into_lean(
            rec,
            key,
            &[Self::one_ext(value.len())],
            value,
            self.compact_records,
        );
    }

    /// A batch of `n` records the caller laid one after another in `recs`
    /// with `lay_one`, keys in increasing order from `first` to `last`,
    /// `payload` their keys' and values' bytes: accounted at once
    /// (`put_encoded_run`) and written in one write, the bytes `put_one`
    /// would have written a record at a time. For a writer whose keys are
    /// deferred and that marks no commits (`Options::seal_lays_runs`).
    pub(crate) fn put_laid_run(
        &mut self,
        recs: &[u8],
        first: &[u8],
        last: &[u8],
        n: usize,
        payload: u64,
    ) -> Result<()> {
        if self.marks {
            return Err(internal(
                "segment writer: a marking writer takes its records streamed",
            ));
        }
        // The accounting first: the layout's head is written at the first
        // record, ahead of the records' bytes.
        self.put_encoded_run(first, last, n, recs.len(), payload)?;
        self.out.write_all(recs)?;
        Ok(())
    }

    pub(super) fn flush_block(&mut self) -> Result<()> {
        if self.builder.is_empty() {
            return Ok(());
        }
        let payload = self.builder.take();
        debug_assert!(
            self.deferred.is_none(),
            "a writer whose keys are deferred takes inline records alone"
        );
        debug_assert!(
            payload.len() <= u32::MAX as usize,
            "a block's length fits its word"
        );
        // Three cases: chunked when the
        // payload is worth chunking and the result is smaller, compressed
        // whole when it is not chunkable, verbatim when compression does not
        // pay. A chunked block carries its own per-chunk checksums in its
        // directory; a verbatim one gets a row beside it in the block table,
        // which is what lets a reader fetch the chunks an extent spans
        // instead of the block.
        if payload.len() > HELD_CAP.max(self.block_size) {
            self.free_run();
        }
        let uncompressed = payload.len() as u32;
        let chunked = self.compress && payload.len() > self.chunk;
        let stored: Option<Vec<u8>> = if chunked {
            let c = block::write_chunked_sz(&payload, self.chunk, self.checksums);
            if c.len() < payload.len() {
                Some(c)
            } else {
                None
            }
        } else if self.compress {
            block::compress(&payload)
        } else {
            None
        };
        let chunked = chunked && stored.is_some();
        let bytes = stored.unwrap_or(payload);
        let len = bytes.len() as u32;
        let row = if self.checksums && len == uncompressed {
            block::chunk_crcs(&bytes)
        } else {
            None
        };
        let crc = if self.checksums { crc32(&bytes) } else { 0 };
        if let Some((sum, _)) = &mut self.blocks_sum {
            *sum = block::sum_in_quarters(*sum, &bytes);
        }
        self.blocks.push(BlockLoc {
            // The held records, which `pos` counts, lie behind it.
            off: self.pos - self.held_recs.len() as u64,
            stored: len,
            uncompressed,
            cap: len,
            chunked,
            chunk_crc: row.is_some(),
            crc,
        });
        self.chunk_rows
            .push(row.unwrap_or([0u32; block::MAX_CHUNK_CRCS]));
        self.blocks_len += bytes.len();
        if self.mode == Some(Layout::RecordsFirst) {
            // Held until the section is complete, or until the held blocks
            // outweigh the records; `off` is set when it is written, and
            // nothing reads the row before then. A writer that marks keeps
            // its records where its markers name them.
            let mut held = self.pending_blocks.hold(bytes, self.out.forks);
            self.count_held(0);
            if held.is_ok()
                && matches!(self.pending_blocks.holds, Holds::Smaller)
                && !self.marks
                && self.pending_blocks.bytes > self.recs_len.max(self.held_least())
            {
                held = self.hold_records();
            }
            // The caller's key is in no record, and the finish says so.
            if held.is_err() {
                self.out.fault |= RUN_ATTN_SHORT;
            }
            return held;
        }
        self.out.write_all(&bytes)?;
        self.pos += bytes.len() as u64;
        Ok(())
    }

    /// The checksum row of a records-first section `total` bytes long at
    /// `key_off`, whose header is `header` as it will be written and whose
    /// every other byte has gone through `out`: each piece from the helper
    /// where it hashed one, else read back -- the header's pieces always,
    /// since the file holds zeroes where the header goes, and the pieces
    /// past where the helper reached, the last of them partial.
    pub(super) fn row_for(
        out: &AlignedWriter,
        header: &[u8],
        key_off: u64,
        total: usize,
        helped: Option<HelperRow>,
    ) -> Result<Vec<u8>> {
        let piece = 1usize << flatindex::PIECE_SHIFT;
        let mut buf = vec![0u8; piece];
        let mut row = Vec::with_capacity(flatindex::checksum_row_len(
            total,
            flatindex::PIECE_SHIFT,
            key_off,
        ));
        let mut read_back = |at: usize, end: usize| -> Result<u32> {
            let n = end - at;
            let from_header = header.len().saturating_sub(at).min(n);
            if from_header > 0 {
                buf[..from_header].copy_from_slice(&header[at..at + from_header]);
            }
            if n > from_header {
                out.read_section(
                    key_off + (at + from_header) as u64,
                    &mut buf[from_header..n],
                )?;
            }
            Ok(block::crc32(&buf[..n]))
        };
        for (at, end) in flatindex::pieces(total, flatindex::PIECE_SHIFT, key_off) {
            let f = key_off + at as u64;
            let hashed = helped.as_ref().and_then(|h| {
                let whole = at >= header.len()
                    && f >= h.from
                    && f + (end - at) as u64 <= h.to
                    && (f - h.from).is_multiple_of(piece as u64);
                whole.then(|| h.crcs[((f - h.from) / piece as u64) as usize])
            });
            let crc = match hashed {
                Some(c) => {
                    // A file that lost a page since its piece was hashed
                    // reads otherwise with nothing of the writer's wrong:
                    // refused, and asserted of nothing. A build without the
                    // checks reads nothing back, and its row, the sums of
                    // what was written, says so to the first open.
                    if cfg!(debug_assertions) && c != read_back(at, end)? {
                        return Err(err(LOST_PIECE));
                    }
                    c
                }
                None => read_back(at, end)?,
            };
            row.extend_from_slice(&crc.to_le_bytes());
        }
        Ok(row)
    }

    /// Zeroes up to the next multiple of `align` in the file. A section is
    /// aligned in the file and not only within itself, since the index hands
    /// back `&[Ext]` borrowed from the mapping at its absolute address.
    pub(super) fn pad_to(&mut self, align: u64) -> Result<()> {
        let rem = self.pos % align;
        if rem != 0 {
            let pad = (align - rem) as usize;
            self.out.write_all(&vec![0u8; pad])?;
            self.pos += pad as u64;
        }
        Ok(())
    }

    /// Keys written so far.
    pub fn keys(&self) -> usize {
        self.key_count()
    }

    /// Write what is left -- the key section or its trailer, the held
    /// blocks, the block table, the superblock -- and fsync. `generation`
    /// is what the segment reports as its checkpoint identity; a segment
    /// is written once, so 1 is the usual answer.
    ///
    /// The fsync is the file's bytes, not its name: the directory entry the
    /// file was created under is the caller's to make durable, by an fsync
    /// of the directory once the file is finished (and of its parent,
    /// after a rename into place), as a store's seal does for its own.
    ///
    /// Refused with a key still open, with a value given while none was,
    /// where the inline limit, the head reserve or the marking was changed
    /// after the first key, and after a call that failed part way through a write; and an
    /// error after an fdatasync of the file's that failed.
    // Out of line, as it was before the finish returned its checksum row:
    // inlined into a caller that writes keys, it moved that caller's loop
    // by an instruction a key (the seal probe, +102,550 over 100,000 keys
    // against 1ebd01f2; -99,984 with this).
    #[inline(never)]
    pub fn finish(self, generation: u64) -> crate::Result<()> {
        self.finish_unsynced(generation)?
            .sync_all()
            .map_err(crate::Error::from)
    }

    /// `finish` with the fsync left to the caller, which gets the file
    /// back: every byte of the segment is written and the file is complete
    /// to a reader that opens it, and nothing of it is promised durable.
    /// The seal publishes its segment to readers off this and pays the
    /// fsync afterwards; a caller that wants the segment durable syncs the
    /// file it is handed.
    pub(crate) fn finish_unsynced(self, generation: u64) -> Result<vault::File> {
        self.finish_unsynced_with(generation, None)
            .map(|(f, _, _)| f)
    }

    /// `finish_unsynced`, with the CRC-32C of the key section's checksum
    /// row the segment's ordered index is bound to (`ordindex::SOURCE_AT`).
    pub(crate) fn finish_unsynced_row(self, generation: u64) -> Result<(vault::File, u32)> {
        self.finish_unsynced_with(generation, None)
            .map(|(f, _, row)| (f, row))
    }

    /// The buffer a finish composes its trailer in, for `n` keys whose
    /// fence keys come to `fence` bytes: room for the whole trailer from
    /// the start (`flatindex::stream_section_len`), a mapping where it is
    /// large, so the composer's steps -- the fence, the directory, the hash
    /// slots -- grow nothing. Grown a step at a time, the buffer went from
    /// the heap to a mapping partway and copied what it held, the pages
    /// of both first touched for one trailer.
    pub(super) fn trailer_buf(&self, n: usize, fence: usize) -> blocks::BigVec<u8> {
        let len = flatindex::stream_section_len(n, self.recs_len, fence)
            .map_or(0, |total| total - flatindex::HEADER - self.recs_len);
        blocks::BigVec::with_capacity(len, blocks::Site::Trailer, self.buffers_mapped)
    }

    /// An upper bound on the file's length once the finish has run, for a
    /// writer of inline records alone: the section the trailer completes
    /// (`flatindex::stream_section_len`), its checksum row, and the block
    /// table at the file's end, where the finish may put it in the head's
    /// reserve instead. The fence's keys are `src`'s where the keys were
    /// deferred and the writer's own copies otherwise. `None` for a writer
    /// with value blocks, which the finish writes after the row, and for
    /// one whose keys it cannot see. For a caller that decides by the
    /// finished length before the finish (`DirectFinished`).
    pub(crate) fn finished_len_bound<S: KeySource + ?Sized>(&self, src: Option<&S>) -> Option<u64> {
        if self.mode != Some(Layout::RecordsFirst)
            || self.open_key.is_some()
            || !self.builder.is_empty()
            || !self.blocks.is_empty()
            || !self.pending_blocks.is_empty()
        {
            return None;
        }
        let (n, fence) = match (self.deferred, src) {
            (Some(n), Some(s)) if s.len() == n => {
                (n, flatindex::fence_blob_len(n, |i| s.key_at(i).len()))
            }
            (None, _) => {
                let n = self.spans.len();
                (n, flatindex::fence_blob_len(n, |i| self.spans[i].1))
            }
            _ => return None,
        };
        let key_off = self.key_start();
        let total = flatindex::stream_section_len(n, self.recs_len, fence)?;
        let row = flatindex::checksum_row_len(total, flatindex::PIECE_SHIFT, key_off);
        let table = flatindex::encode_blocks(&self.blocks, &self.chunk_rows).len();
        Some(key_off + (total + row + 8 + table) as u64)
    }

    /// `finish_unsynced` for a writer whose keys were deferred
    /// (`set_deferred_keys`): `src` answers the keys in order, and the
    /// Bloom a landing would build from them is composed in the same pass
    /// that fills the hash slots, so the keys are hashed once. The record
    /// offsets the source answers are the section's -- the stream the
    /// writer was fed is the record section byte for byte.
    ///
    /// `bloom` false composes none, for a segment whose open takes none.
    /// Generic over the source and the hook, so the pass is one loop with
    /// both in it (`compose_from`): through a pointer a key, the source's
    /// answer and the hook were three calls a key, and the finish at ten
    /// thousand keys took 335 instructions a key where it takes 297 with
    /// this, its trailer's buffer made whole (`trailer_buf`) and the
    /// ordered index's push inlined.
    pub(crate) fn finish_unsynced_from<S: KeySource + ?Sized>(
        self,
        generation: u64,
        src: &S,
        on_key: &mut impl FnMut(&[u8]),
        bloom: bool,
    ) -> Result<(vault::File, Option<BlockedBloom>, u32)> {
        let mut compose = |w: &SegmentWriter| w.compose_from(src, on_key, generation, bloom);
        let (file, made, row) = self.finish_unsynced_with(generation, Some(&mut compose))?;
        debug_assert_eq!(made.is_some(), bloom, "a Bloom where one was asked for");
        Ok((file, made, row))
    }

    /// The trailer of a writer whose keys were deferred, composed from
    /// `src` in one pass: each key read once for its offset and hash, the
    /// Bloom where `want_bloom` asks for one and `on_key` told of the key
    /// as it goes. The header, the trailer, the section's length and the
    /// Bloom.
    pub(super) fn compose_from<S: KeySource + ?Sized>(
        &self,
        src: &S,
        on_key: &mut impl FnMut(&[u8]),
        generation: u64,
        want_bloom: bool,
    ) -> Result<Composed> {
        let n = src.len();
        if self.deferred != Some(n) {
            return Err(internal(
                "segment writer: the key source holds a different count of keys than were written",
            ));
        }
        let mut b = want_bloom.then(|| BloomFill::new(BlockedBloom::with_capacity(n)));
        let fence = flatindex::fence_blob_len(n, |i| src.key_at(i).len());
        let (header, trailer, total) = flatindex::stream_trailer_in(
            self.trailer_buf(n, fence),
            n,
            self.recs_len,
            |i| src.key_at(i),
            |i| {
                let (key, off) = src.at(i);
                let h = self.seed.hash(key);
                if let Some(b) = b.as_mut() {
                    b.add(h);
                }
                on_key(key);
                (off, h)
            },
            generation,
            self.seed,
        )
        .ok_or_else(|| self.recs_refused(n))?;
        Ok((header, trailer, total, b.map(BloomFill::finish)))
    }

    /// The refusal of a key section past its limit, in words that name what
    /// was refused: the keys, the records' bytes and the cap. A cold path:
    /// a recurrence says which shape reached it.
    #[cold]
    #[inline(never)]
    pub(super) fn recs_refused(&self, keys: usize) -> std::io::Error {
        misuse(&format!(
            "{RECS_REFUSED}: {keys} keys, {} bytes of records, a cap of {} bytes",
            self.recs_len, self.recs_cap
        ))
    }

    /// The finish, with `compose` making the trailer of a writer whose
    /// keys were deferred and the writer's own copies making it otherwise.
    pub(super) fn finish_unsynced_with(
        mut self,
        generation: u64,
        compose: Option<&mut ComposeFn<'_>>,
    ) -> Result<(vault::File, Option<BlockedBloom>, u32)> {
        if self.open_key.is_some() {
            return Err(misuse("segment writer: finish with a key still open"));
        }
        if !self.lens.is_empty() {
            return Err(self.stray_values("segment writer: a value with no key open"));
        }
        if self.late {
            return Err(misuse(
                "segment writer: the inline limit, the head reserve or the marking was changed \
                 after the first key, which was laid by it",
            ));
        }
        // Every byte the keys were counted by is on its way to the file and
        // no other: a write that failed part way through a record or a block
        // leaves the two apart, and every offset past it wrong.
        if self.out.fault & RUN_ATTN_SHORT != 0
            || self.out.pos()
                + (self.out.buf.len() + self.batch_buf.len() + self.held_recs.len()) as u64
                != self.pos
        {
            return Err(cut_short());
        }
        // The limit a test lowered (`SegmentOptions::max_recs`), held here
        // once: each record holds the section to the flat index's own,
        // a constant, and a load of the cap there was an instruction a
        // record of every merge and run.
        if self.recs_len > self.recs_cap {
            return Err(self.recs_refused(self.key_count()));
        }
        if compose.is_none() && self.deferred.is_some() {
            return Err(internal(
                "segment writer: deferred keys need their source at the finish",
            ));
        }
        self.layout()?;
        self.out.end_waits();
        let mut bloom: Option<BlockedBloom> = None;
        let steps_on = finish_steps_on();
        let t_finish = std::time::Instant::now();
        let mut t_marks: [u128; 5] = [0; 5];
        let flt0 = if steps_on { thread_minflt() } else { 0 };
        let mut flt_trailer = 0u64;
        // A segment with no keys is allowed: a partition whose every key was
        // deleted still has to exist, or the fences stop tiling the key
        // space and a later seal would route keys into a neighbour's range.
        self.flush_block()?;
        if !self.batch_buf.is_empty() {
            self.write_batch()?;
        }
        if self.mode == Some(Layout::RecordsHeld) {
            self.stream_records()?;
        }
        let layout = self.layout()?;

        // The CRC-32C of the key section's checksum row, as a reader takes
        // it (`Blob::z_source_facts`): what the ordered index is bound to
        // (`ordindex::SOURCE_AT`), taken here off the row as it is written.
        let mut row_crc = 0u32;
        let (key_off, key_len, header): (u64, usize, Option<Vec<u8>>) = match layout {
            Layout::RecordsFirst | Layout::RecordsHeld => {
                let key_off = self.section_at;
                let limits = || self.recs_refused(self.key_count());
                let (header, trailer, total) = match compose {
                    Some(compose) => {
                        let (header, trailer, total, made) = compose(&self)?;
                        bloom = made;
                        (header, trailer, total)
                    }
                    None => {
                        let arena = &self.key_arena;
                        let spans = &self.spans;
                        let (rec_offs, hashes) = (&self.rec_offs, &self.hashes);
                        let key_at = |i: usize| -> &[u8] {
                            let (s, l) = spans[i];
                            &arena[s..s + l]
                        };
                        let fence = flatindex::fence_blob_len(spans.len(), |i| spans[i].1);
                        flatindex::stream_trailer_in(
                            self.trailer_buf(spans.len(), fence),
                            spans.len(),
                            self.recs_len,
                            key_at,
                            |i| (rec_offs[i], hashes[i]),
                            generation,
                            self.seed,
                        )
                        .ok_or_else(limits)?
                    }
                };
                t_marks[0] = t_finish.elapsed().as_micros();
                if steps_on {
                    flt_trailer = thread_minflt() - flt0;
                }
                self.out.write_all(&trailer)?;
                self.pos += trailer.len() as u64;
                debug_assert_eq!(self.pos, key_off + total as u64);
                // The checksum row, named in the header, goes after the
                // trailer: the pieces the helper hashed as they landed, the
                // header's and the last from what is on the file and in the
                // buffer (`row_for`), written in sequence so that nothing of
                // the section is patched in place but the header. The
                // section ends here, and the helper is told so and joined
                // before anything is written past it.
                let mut header = header;
                flatindex::set_checksum_words(&mut header, total);
                self.out.end_section(self.pos);
                t_marks[1] = t_finish.elapsed().as_micros();
                let helped = self.out.join_helper()?;
                t_marks[2] = t_finish.elapsed().as_micros();
                let row = SegmentWriter::row_for(&self.out, &header, key_off, total, helped)?;
                row_crc = block::crc32(&row);
                self.out.write_all(&row)?;
                self.pos += row.len() as u64;
                let total = total + row.len();
                // Now the blocks that were held, each row taking its offset
                // as it lands.
                let held = std::mem::take(&mut self.pending_blocks);
                if !held.is_empty() {
                    let first = self.blocks.len() - held.count;
                    for b in &mut self.blocks[first..] {
                        b.off = self.pos;
                        self.pos += u64::from(b.stored);
                    }
                    held.write_to(&mut self.out)?;
                }
                (key_off, total, Some(header))
            }
            Layout::BlocksFirst => (0, 0, None),
        };

        let table = flatindex::encode_blocks(&self.blocks, &self.chunk_rows);
        if let Some((sum, said)) = &self.blocks_sum {
            let _ = said.set(block::sum_in_quarters(*sum, &table));
        }
        // The table goes into the head reserve when there is one and it
        // fits with room for the fence copy; else at the end, as before.
        let table_in_reserve = self.reserve_off != 0 && table.len() + 8 <= self.head_reserve;
        let blk_off = if table_in_reserve {
            self.reserve_off
        } else {
            self.pad_to(8)?;
            let at = self.pos;
            self.out.write_all(&table)?;
            self.pos += table.len() as u64;
            at
        };

        let (key_off, key_len, header_bytes) = if layout == Layout::BlocksFirst {
            let (section, reserve) = {
                let all: Vec<(&[u8], &Extents)> = self
                    .spans
                    .iter()
                    .zip(&self.exts)
                    .map(|(&(s, l), e)| (&self.key_arena[s..s + l], e))
                    .collect();
                let tails: Vec<&[u8]> = self
                    .tail_spans
                    .iter()
                    .map(|&(s, l)| &self.tails[s..s + l])
                    .collect();
                // No insert room and no record slack: a segment is never
                // edited in place, and the half-again the flat index
                // reserves for that is 20 B a key of file it would never use.
                flatindex::encode_inline(
                    &all,
                    &tails,
                    generation,
                    None,
                    self.seed,
                    0,
                    false,
                    self.parallel_index,
                )
                .ok_or_else(|| self.recs_refused(self.key_count()))?
            };
            // A segment reserves no slack, so the section is complete and
            // takes its checksum row here, over pieces laid on the object's
            // pages from where the section will start.
            self.pad_to(8)?;
            let key_off = self.pos;
            // A section with slack would have no row, which a reader refuses
            // as damage (`blob::named_row`); a segment never reserves any.
            if reserve > section.len() {
                return Err(internal(
                    "segment writer: a key section with slack has no checksum row",
                ));
            }
            let section = flatindex::with_checksums(section, key_off);
            // The records counted as each key was written, which the limit
            // and a merge's cut read, against the section encoded from them.
            debug_assert_eq!(
                flatindex::Header::parse(&section).map(|h| h.recs_len),
                Some(self.recs_len),
                "a blocks-first writer's count of its records against its section"
            );
            // The two words that place the row, not the header whole.
            row_crc = flatindex::checksum_words(&section)
                .ok()
                .flatten()
                .and_then(|(off, shift)| {
                    let n = flatindex::checksum_row_len(off, shift, key_off);
                    section.get(off..off.checked_add(n)?)
                })
                .map(block::crc32)
                .ok_or_else(|| {
                    internal("segment writer: the section it wrote names no checksum row")
                })?;
            self.out.write_all(&section)?;
            let key_len = reserve.max(section.len());
            if key_len > section.len() {
                self.out.write_all(&vec![0u8; key_len - section.len()])?;
            }
            self.pos += key_len as u64;
            let mut hb = [0u8; flatindex::HEADER_BYTES];
            hb.copy_from_slice(&section[..flatindex::HEADER_BYTES]);
            (key_off, key_len, hb)
        } else {
            let mut hb = [0u8; flatindex::HEADER_BYTES];
            hb.copy_from_slice(header.as_deref().expect("records-first header"));
            (key_off, key_len, hb)
        };

        t_marks[3] = t_finish.elapsed().as_micros();
        let file = self.out.into_inner()?;
        if let Some(h) = &header {
            file.write_all_at(h, key_off)?;
        }

        // The superblock extension: the header copy and every offset a
        // sparse open needs, so it plans itself from the first probe; and
        // the reserve's contents -- table, then the fence copy when it fits.
        let hdr = flatindex::Header::parse(&header_bytes)
            .ok_or_else(|| internal("segment writer: the header it wrote does not parse"))?;
        let (foff, flen) = flatindex::fence_span(&hdr, key_len);
        let row_len = if hdr.crc_off != 0 {
            flatindex::checksum_row_len(hdr.crc_off, hdr.piece_shift, key_off)
        } else {
            0
        };
        let mut fence_copy = None;
        let mut row_copy = None;
        let mut dir_copy = None;
        if table_in_reserve {
            file.write_all_at(&table, self.reserve_off)?;
            let end = self.reserve_off + self.head_reserve as u64;
            let mut at = (self.reserve_off + table.len() as u64).div_ceil(8) * 8;
            // The checksum row first -- verification needs it before the
            // fence -- then the fence, each when it fits.
            if row_len > 0 && at + row_len as u64 <= end {
                let mut row = vec![0u8; row_len];
                file.read_exact_at(&mut row, key_off + hdr.crc_off as u64)?;
                file.write_all_at(&row, at)?;
                row_copy = Some(at);
                at = (at + row_len as u64).div_ceil(8) * 8;
            }
            if flen > 0 && at + flen as u64 <= end {
                let mut fence = vec![0u8; flen];
                file.read_exact_at(&mut fence, key_off + foff as u64)?;
                file.write_all_at(&fence, at)?;
                fence_copy = Some((at, flen as u64, block::crc32(&fence)));
                at = (at + flen as u64).div_ceil(8) * 8;
            }
            // And the directory, so a directory-resident open is one wave
            // too when the reserve is sized for it.
            let dlen = hdr.nkeys * 4;
            if dlen > 0 && at + dlen as u64 <= end {
                let mut d = vec![0u8; dlen];
                file.read_exact_at(&mut d, key_off + hdr.dir_off as u64)?;
                file.write_all_at(&d, at)?;
                dir_copy = Some((at, block::crc32(&d)));
            }
        }
        let ext = crate::blob::SuperExt {
            fence: (key_off + foff as u64, flen as u64),
            dir: (key_off + hdr.dir_off as u64, hdr.nkeys as u64 * 4),
            hash: (key_off + hdr.hash_off as u64, hdr.hash_cap as u64 * 8),
            row: (key_off + hdr.crc_off as u64, row_len as u64),
            table_copy: if table_in_reserve {
                Some((blk_off, table.len() as u64))
            } else {
                None
            },
            fence_copy,
            row_copy,
            dir_copy,
            payload: Some(self.payload).filter(|&p| p > 0),
            header: header_bytes,
        };

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // generation, history_from, timestamp, key section (off, stored,
        // uncompressed), block table (same three), the flags, the rest of
        // the old reuse log (none), high_water, redo log (none), index_gen.
        const _: () = assert!(crate::format::SB_FLAGS == 9);
        let flags = if self.checksums {
            0
        } else {
            crate::format::SB_NO_BLOCK_SUMS
        } | crate::format::chunk_flags(self.chunk)
            .ok_or_else(|| internal("segment writer: a chunk size no file names"))?;
        let fields: [u64; 16] = [
            generation,
            generation,
            ts,
            key_off,
            key_len as u64,
            key_len as u64,
            blk_off,
            table.len() as u64,
            table.len() as u64,
            flags,
            0,
            0,
            self.pos,
            0,
            0,
            generation,
        ];
        let sb = superblock(&fields);
        let mut page = vec![0u8; crate::format::SUPER as usize];
        page[..sb.len()].copy_from_slice(&sb);
        page[crate::format::SLOT as usize..crate::format::SLOT as usize + sb.len()]
            .copy_from_slice(&sb);
        let x = crate::blob::encode_super_ext(&ext, generation);
        page[1024..1024 + x.len()].copy_from_slice(&x);
        if let Some((start, chained)) = self.run_start {
            let note = run_note(start, chained, self.mark_seed);
            page[RUN_NOTE_OFF..RUN_NOTE_OFF + RUN_NOTE_BYTES].copy_from_slice(&note);
            if self.mark_seed.is_some() {
                page[RUN_NOTE_COPY..RUN_NOTE_COPY + RUN_NOTE_BYTES].copy_from_slice(&note);
            }
            if self.said_synced {
                let said = head_note(RUN_SYNCED_MAGIC, start);
                page[RUN_SYNCED_OFF..RUN_SYNCED_OFF + 24].copy_from_slice(&said[..24]);
            }
        } else if let Some(end) = self.merge_end {
            page[RUN_NOTE_OFF..RUN_NOTE_OFF + RUN_NOTE_BYTES]
                .copy_from_slice(&head_note(MERGE_NOTE_MAGIC, end));
        }
        file.write_all_at(&page, 0)?;
        if steps_on {
            t_marks[4] = t_finish.elapsed().as_micros();
            eprintln!(
                "finishsteps us trailer {} written {} helper {} table {} super {} | flt trailer {} finish {}",
                t_marks[0],
                t_marks[1],
                t_marks[2],
                t_marks[3],
                t_marks[4],
                flt_trailer,
                thread_minflt() - flt0
            );
        }
        Ok((file, bloom, row_crc))
    }
}

/// The per-file settings a segment is written with: one field for every one
/// of `SegmentWriter`'s setters, and nothing else.
///
/// That invariant is the point. Every setter here must be called before the
/// first key, and forgetting one is silent -- so
/// [`SegmentWriter::create_with`] takes this struct and applies all of it,
/// and a new setter that does not appear here is a compile error there rather
/// than a quiet default. Nothing lives in this struct that `create_with` does
/// not apply, which is why the choice of what the head reserve holds is not
/// here: `create_with` is given the reserve as a number.
///
/// These are separate from [`SegmentOptions`] on purpose, and the separation
/// is the same one that struct's own note draws: `SegmentOptions` is the
/// engine's configuration, carried to the writer for every piece it seals,
/// while these describe one file. A term index built to be downloaded wants
/// compression and inline runs; the segments the seal writes and its own
/// merge reads back want neither.
#[derive(Clone, Debug, Default)]
pub struct SegmentWrite {
    /// Runs up to this many bytes go inline in the index record, and the
    /// segment is written records-first so they stream. Longer runs are then
    /// held until `finish`, 16 MiB of them in memory and the rest in a file
    /// beside the segment, unlinked as it is made. Zero keeps every run in a
    /// block and writes the blocks-first layout, whose blocks stream.
    pub inline_max: usize,
    /// LZ4 the blocks. Off by default, as it is on the writer.
    pub compress: bool,
    /// fdatasync about every this many bytes handed to the file rather than
    /// leave them to the end ([`SegmentWriter::set_sync_every`]). Zero for
    /// none.
    pub sync_every: usize,
}

/// Where a store's job gets its writers' buffers
/// (`SegmentOptions::job_buffers`), set by the store for each job
/// (`Shared::job_buffers`, `Db::segment_opts`) and by no caller: what it
/// holds is the crate's own, so a caller's `SegmentOptions { ..,
/// ..Default::default() }` keeps the default, every buffer the
/// allocator's.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct JobBuffers {
    /// The writer's per-key arrays, the ordered index builder's and the
    /// trailer's buffer are the engine's mappings once they are large
    /// (`blocks::BigVec`), as a store sets it for its jobs.
    pub(super) mapped: bool,
    /// The piece's own buffers, the block it is written through and its
    /// ordered index composed, are mappings as the large arrays are under
    /// `mapped`, and read alone where a writer is made, as a store sets it
    /// for a job that starts with its tables in reach of their room
    /// (`Shared::job_buffers`).
    pub(super) piece_mapped: bool,
    /// The store's kept mappings, which a piece's own buffers are taken
    /// from and given back to where `piece_mapped` is off, as a store sets
    /// it for a job that starts out of reach of its room
    /// (`Shared::job_buffers`). None, which is the allocator's.
    pub(super) kept: Option<std::sync::Arc<blocks::BlockPool>>,
}

impl std::fmt::Debug for JobBuffers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobBuffers")
            .field("mapped", &self.mapped)
            .field("piece_mapped", &self.piece_mapped)
            .field("kept", &self.kept.is_some())
            .finish()
    }
}

/// How a segment file is written.
///
/// `Options::segment` carries one of these to the writer for every piece the
/// engine seals or merges.
///
/// Compression is deliberately not here. It is a property of one file rather
/// than of the engine's configuration, so `SegmentWriter::set_compress` takes
/// it.
#[derive(Clone, Debug)]
pub struct SegmentOptions {
    /// Target size of a compression block. Bigger compresses better and costs
    /// more to decompress on a point read; this is the size/read dial. From
    /// zero, which gives each key's run of values a block of its own, to a
    /// gibibyte; an open refuses more.
    pub block_size: usize,
    /// Compute and verify block checksums.
    ///
    /// On by default: without it a bit flip or a torn write
    /// returns silently wrong data, because LZ4 decodes many corrupted inputs
    /// into plausible bytes. Off, it prices the checksums.
    ///
    /// Each writer's own: a segment written with it off says so in its
    /// superblock, and every reader then reads that file's blocks unverified
    /// whatever it was opened with, while every other file, in this store or
    /// another in the process, is written and verified by its own setting.
    /// Off in a store's options, its reads and its merges' inputs are also
    /// read unverified.
    pub checksums: bool,
    /// Write the records and the hash of a blocks-first segment, one of no
    /// inline runs (`SegmentWriter::set_inline_max` at 0), across threads
    /// where it has 65,536 keys or more. On by default, and of no effect on a
    /// records-first segment, whose records are written as their keys come.
    pub parallel_index: bool,
    /// A record whose one run is inline and short is written compact, a
    /// four-byte header in place of its twenty-byte extent
    /// (`flatindex::COMPACT`): a smaller file, and fewer bytes for a scan to
    /// walk. Readers take either form. On by default; off writes every
    /// record with its extent.
    pub compact_records: bool,
    /// The size of the pieces the writer hands the file, each written whole
    /// at a multiple of its size. The page cache sizes a folio by the write
    /// that makes it, so this is the folio's size too: at 2 MiB a mapping
    /// takes a folio with one page-table entry, and the kernel needs a whole
    /// free block of 2 MiB for each. A mebibyte by default. From 4 KiB to
    /// 64 MiB; an open refuses any other. A run of ordered ingest whose
    /// commits wait in memory for a whole piece (`SyncPolicy::Explicit`,
    /// `SyncPolicy::Unlogged`) is written in pieces of 2 MiB unless this asks
    /// for less than the default or for more than that.
    pub write_piece: usize,
    /// A thread behind the writer, started once the file is this long: it
    /// syncs the file for every this many bytes the writer has handed it past
    /// what is synced, and it hashes the key section's checksum pieces as
    /// they land. The sync that closes the file then has little left to
    /// flush, and the finish reads nothing back. A file that ends shorter is
    /// synced whole at its close, with no thread started for it. Eight
    /// mebibytes by default; zero leaves all of it to the close.
    ///
    /// On Linux a run of ordered ingest whose commits are not synced starts
    /// the thread at four mebibytes, or half of this where that is less, and
    /// syncs and hashes no sooner: the thread waits for writebacks there,
    /// which give the memory of the run's table back. One whose commits wait
    /// in memory for a whole piece (`write_piece`) starts it for the first
    /// piece, which the thread writes, and none where it ends before; with
    /// this at zero its commits do not wait.
    pub sync_ahead: u64,
    /// A test's: every fdatasync the helper thread of a writer made with
    /// these options would issue is skipped and reported as `EIO`, as a
    /// device error the helper's fdatasync met would be, and each is
    /// counted here once its error is stored. `None` but in a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fail_helper_syncs: Option<std::sync::Arc<AtomicU64>>,
    /// A test's: a writeback error the helper thread's fdatasync meets,
    /// reported as Linux reports one (`HelperFault`). `None` but in a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub helper_fault: Option<std::sync::Arc<HelperFault>>,
    /// Where a store's job gets its writers' buffers (`JobBuffers`): the
    /// store's to set, the allocator's for every buffer by default.
    #[doc(hidden)]
    pub job_buffers: JobBuffers,
    /// A test's: the most bytes a key section's records may take, past
    /// which the writer refuses the file as it refuses one past the flat
    /// index's limit (`flatindex::MAX_RECS`, the default, and the most
    /// this can be), so that a test reaches the refusal with a few
    /// kilobytes where the limit is four gigabytes. A limit under eight
    /// mebibytes exists only here: a table's bound by its records
    /// (`MemTable::recs_bound`) is read a block of its log at a time, and
    /// holds a seal under the limit from eight mebibytes on. The store's
    /// open refuses a limit its largest record passes (`check_options`).
    /// To put a merge's cut ahead of a key under a test without a limit
    /// this low, `Db::set_merge_cut_bytes` moves the cut alone.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub max_recs: usize,
    /// The seed the segment's key index is keyed by (`flatindex::Seed`),
    /// written in its header; `None` draws one where the writer is made.
    /// A store hands its seals and merges the one its open drew, so a read
    /// over its pieces hashes a key once.
    pub seed: Option<flatindex::Seed>,
}

impl SegmentOptions {
    #[cfg(feature = "testing")]
    pub(crate) fn max_recs(&self) -> usize {
        self.max_recs
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn max_recs(&self) -> usize {
        flatindex::MAX_RECS
    }
}

impl SegmentOptions {
    /// Where this writer's large arrays get their buffers
    /// (`JobBuffers::mapped`).
    pub(super) fn maps(&self) -> blocks::Maps {
        self.job_buffers.mapped.into()
    }

    /// Where this writer's piece gets the buffer it is written through
    /// and the one its ordered index is composed in
    /// (`JobBuffers::piece_mapped`).
    pub(super) fn piece_maps(&self) -> blocks::PieceMaps {
        match &self.job_buffers.kept {
            _ if self.job_buffers.piece_mapped => blocks::PieceMaps::Fresh,
            Some(kept) => blocks::PieceMaps::Kept(kept.clone()),
            None => blocks::PieceMaps::Heap,
        }
    }

    /// A test's: the writer's large arrays the engine's mappings, as a
    /// store's jobs have them (`JobBuffers::mapped`), or the allocator's.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_buffers_mapped(&mut self, on: bool) {
        self.job_buffers.mapped = on;
    }
}

/// A test's stand-in for a writeback error on a segment's file, met by its
/// helper thread's fdatasync and reported as Linux reports one: once to
/// each open file description whose fdatasync runs after it, so a second
/// fdatasync on the description that met it answers `Ok` and one on any
/// other description answers the error. The helper's syncs fail while it
/// is armed, each standing in for a sync that met the error on the
/// helper's description, and the writer's sync of the file answers the
/// error where its description is another (`kcmp`), whether or not the
/// helper has stored its error yet; a writer told keeps the failure
/// itself (`RUN_ATTN_LOST`) and asks the seam nothing after, so the seam
/// keeps no record of whom it told. Held (`hold_store`), the helper waits
/// between its fdatasync's return and the store of its error. Free when
/// unset: a writer with none asks nothing of it.
#[cfg(feature = "testing")]
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct HelperFault {
    pub(super) armed: std::sync::atomic::AtomicBool,
    pub(super) hold: std::sync::atomic::AtomicBool,
    pub(super) in_window: std::sync::atomic::AtomicBool,
    pub(super) refuse: std::sync::atomic::AtomicBool,
    pub(super) refused: AtomicU64,
    pub(super) writes: AtomicU64,
    pub(super) hold_write: std::sync::atomic::AtomicBool,
    pub(super) pieces: AtomicU64,
    pub(super) die: std::sync::atomic::AtomicBool,
    pub(super) waits: AtomicU64,
    pub(super) failed: AtomicU64,
    pub(super) after_stop: std::sync::atomic::AtomicBool,
    pub(super) refuse_thread: std::sync::atomic::AtomicBool,
    pub(super) hold_row: std::sync::atomic::AtomicBool,
    pub(super) looked: std::sync::atomic::AtomicBool,
    pub(super) handed: std::sync::atomic::AtomicBool,
    pub(super) hold_wait: std::sync::atomic::AtomicBool,
    pub(super) waiting: std::sync::atomic::AtomicBool,
    pub(super) ranges: std::sync::atomic::AtomicBool,
    /// A duplicate of the description the error was reported to, the
    /// helper's.
    pub(super) met: std::sync::Mutex<Option<vault::File>>,
}

/// No build but the tests' has the seam: the readers a writer asks of one,
/// of a type nothing makes, so that each is a branch the compiler removes.
#[cfg(not(feature = "testing"))]
#[derive(Debug)]
pub(crate) enum HelperFault {}

#[cfg(not(feature = "testing"))]
impl HelperFault {
    pub(super) fn armed(&self) -> bool {
        match *self {}
    }
    pub(super) fn refuses(&self) -> bool {
        match *self {}
    }
    pub(super) fn refuses_write(&self) -> bool {
        match *self {}
    }
    pub(super) fn taken_in(&self, _: bool) {
        match *self {}
    }
    pub(super) fn helper_sync(&self, _: &vault::File) -> std::io::Result<()> {
        match *self {}
    }
    pub(super) fn reaches(&self, _: &vault::File) -> bool {
        match *self {}
    }
    pub(super) fn count_failed(&self) {
        match *self {}
    }
    pub(super) fn starts_after_stop(&self) -> bool {
        match *self {}
    }
    pub(super) fn thread(&self) -> std::io::Result<()> {
        match *self {}
    }
    pub(super) fn before_row(&self) {
        match *self {}
    }
    pub(super) fn before_wait(&self) {
        match *self {}
    }
    pub(super) fn ranges(&self) -> bool {
        match *self {}
    }
    pub(super) fn row_handed(&self) {
        match *self {}
    }
    pub(super) fn looked(&self, _: bool) {
        match *self {}
    }
}

#[cfg(feature = "testing")]
impl HelperFault {
    /// The helper's fdatasyncs fail while `on`; an armed helper also takes
    /// a sync that is due when the finish asks it to stop, so a test's
    /// failure is met whatever the thread's timing.
    pub fn arm(&self, on: bool) {
        self.armed.store(on, AtomicOrdering::Release);
    }

    /// The helper waits, after its failed fdatasync returns and before it
    /// stores the error, while `on`.
    pub fn hold_store(&self, on: bool) {
        self.hold.store(on, AtomicOrdering::Release);
    }

    /// Whether the helper is waiting there.
    pub fn in_window(&self) -> bool {
        self.in_window.load(AtomicOrdering::Acquire)
    }

    /// The helper's syncs that failed, counted once each error is stored.
    pub fn failed(&self) -> u64 {
        self.failed.load(AtomicOrdering::Acquire)
    }

    /// The helper thread begins only once the finish has asked it to stop,
    /// while `on`, so its every sync is one an armed helper takes at the
    /// stop.
    pub fn start_after_stop(&self, on: bool) {
        self.after_stop.store(on, AtomicOrdering::Release);
    }

    /// The helper's own open of the file fails, as it would with no
    /// `/proc` mounted.
    pub fn refuse_reopen(&self, on: bool) {
        self.refuse.store(on, AtomicOrdering::Release);
    }

    /// The next `n` pieces a helper writes of a run are refused it, as by a
    /// full device.
    pub fn refuse_writes(&self, n: u64) {
        self.writes.store(n, AtomicOrdering::Release);
    }

    /// Of those, how many no helper has met yet.
    pub fn writes_to_refuse(&self) -> u64 {
        self.writes.load(AtomicOrdering::Acquire)
    }

    /// A helper waits, before each piece it writes, while `on`.
    pub fn hold_writes(&self, on: bool) {
        self.hold_write.store(on, AtomicOrdering::Release);
    }

    /// The writes of a run's pieces a helper came to, a refused one among them.
    pub fn pieces(&self) -> u64 {
        self.pieces.load(AtomicOrdering::Acquire)
    }

    /// The helper's thread ends in a panic at the next piece it comes to
    /// write.
    pub fn die_at_write(&self) {
        self.die.store(true, AtomicOrdering::Release);
    }

    /// How often a writer came to wait for a piece its helper had not written.
    pub fn waits(&self) -> u64 {
        self.waits.load(AtomicOrdering::Acquire)
    }

    pub(super) fn taken_in(&self, waits: bool) {
        self.waits.fetch_add(waits as u64, AtomicOrdering::AcqRel);
    }

    pub(super) fn refuses_write(&self) -> bool {
        Self::wait(&self.hold_write, false);
        self.pieces.fetch_add(1, AtomicOrdering::AcqRel);
        if self.die.load(AtomicOrdering::Acquire) {
            panic!("a test's panic of the helper");
        }
        let one = |n: u64| n.checked_sub(1);
        let (set, get) = (AtomicOrdering::AcqRel, AtomicOrdering::Acquire);
        self.writes.try_update(set, get, one).is_ok()
    }

    /// The helper's thread is refused while `on`, as at the process's
    /// limit of them, each counted with the refused opens (`refused`).
    pub fn refuse_thread(&self, on: bool) {
        self.refuse_thread.store(on, AtomicOrdering::Release);
    }

    /// While `on`, the writer waits for a helper it has just started to
    /// look for pieces to hash before it hands over the row it hashed
    /// itself, and a helper that finds some waits for the row before it
    /// goes on: the hand-over falls inside the helper's pass, where the
    /// helper can begin one so early at all.
    pub fn hold_row(&self, on: bool) {
        self.hold_row.store(on, AtomicOrdering::Release);
    }

    pub(super) fn thread(&self) -> std::io::Result<()> {
        if self.refuse_thread.load(AtomicOrdering::Acquire) {
            self.refused.fetch_add(1, AtomicOrdering::AcqRel);
            return Err(std::io::Error::from_raw_os_error(libc::EAGAIN));
        }
        Ok(())
    }

    /// The helper waits, once it knows a writeback is owed and before it
    /// asks for it, while `on`.
    pub fn hold_wait(&self, on: bool) {
        self.hold_wait.store(on, AtomicOrdering::Release);
    }

    /// Whether the helper is waiting there.
    pub fn at_wait(&self) -> bool {
        self.waiting.load(AtomicOrdering::Acquire)
    }

    pub(super) fn before_wait(&self) {
        if self.hold_wait.load(AtomicOrdering::Acquire) {
            self.waiting.store(true, AtomicOrdering::Release);
            Self::wait(&self.hold_wait, false);
            self.waiting.store(false, AtomicOrdering::Release);
        }
    }

    /// The helper's waits for a range are answered as the range's alone
    /// while `on`, on a filesystem or a system too that answers them by the
    /// file's sync (`vault::File::written_back`).
    pub fn answer_ranges(&self, on: bool) {
        self.ranges.store(on, AtomicOrdering::Release);
    }

    pub(super) fn ranges(&self) -> bool {
        self.ranges.load(AtomicOrdering::Acquire)
    }

    /// Waits for `flag` to read `to`, which a thread that runs sets it to.
    fn wait(flag: &std::sync::atomic::AtomicBool, to: bool) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while flag.load(AtomicOrdering::Acquire) != to {
            assert!(std::time::Instant::now() < until, "a seam nobody met");
            std::hint::spin_loop();
        }
    }

    /// The writer, its helper started and the row not handed over yet.
    pub(super) fn before_row(&self) {
        if self.hold_row.load(AtomicOrdering::Acquire) {
            Self::wait(&self.looked, true);
        }
    }

    pub(super) fn row_handed(&self) {
        self.handed.store(true, AtomicOrdering::Release);
    }

    /// The helper has read what is on the file and where to hash from,
    /// with pieces to hash (`found`) or none.
    pub(super) fn looked(&self, found: bool) {
        if self.hold_row.load(AtomicOrdering::Acquire) {
            self.looked.store(true, AtomicOrdering::Release);
            if found {
                Self::wait(&self.handed, true);
            }
        }
    }

    /// One more failed sync of the helper's, counted once its error is
    /// stored.
    pub(super) fn count_failed(&self) {
        self.failed.fetch_add(1, AtomicOrdering::Release);
    }

    /// Whether the helper begins only once a stop is asked.
    pub(super) fn starts_after_stop(&self) -> bool {
        self.after_stop.load(AtomicOrdering::Acquire)
    }

    pub(super) fn armed(&self) -> bool {
        self.armed.load(AtomicOrdering::Acquire)
    }

    /// How many times the helper's open or its thread was refused.
    pub fn refused(&self) -> u64 {
        self.refused.load(AtomicOrdering::Acquire)
    }

    pub(super) fn refuses(&self) -> bool {
        let r = self.refuse.load(AtomicOrdering::Acquire);
        if r {
            self.refused.fetch_add(1, AtomicOrdering::AcqRel);
        }
        r
    }

    /// The helper's fdatasync over `dup`, failed while armed: the error is
    /// reported to `dup`'s description, and the thread waits where held.
    pub(super) fn helper_sync(&self, dup: &vault::File) -> std::io::Result<()> {
        if !self.armed() {
            return dup.sync_data();
        }
        *self.met.lock().unwrap_or_else(|e| e.into_inner()) = Some(dup.try_clone()?);
        if self.hold.load(AtomicOrdering::Acquire) {
            self.in_window.store(true, AtomicOrdering::Release);
            while self.hold.load(AtomicOrdering::Acquire) {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            self.in_window.store(false, AtomicOrdering::Release);
        }
        Err(std::io::Error::from_raw_os_error(libc::EIO))
    }

    /// Whether the writer's fdatasync of `file` is answered the error: a
    /// helper met one on a description that is not `file`'s.
    pub(super) fn reaches(&self, file: &vault::File) -> bool {
        let met = self.met.lock().unwrap_or_else(|e| e.into_inner());
        met.as_ref().is_some_and(|m| !file.same_description(m))
    }
}

impl Default for SegmentOptions {
    fn default() -> SegmentOptions {
        SegmentOptions {
            block_size: 64 * 1024,
            checksums: true,
            parallel_index: true,
            compact_records: crate::reserve::COMPACT_RECORDS,
            write_piece: 1 << 20,
            sync_ahead: 8 << 20,
            #[cfg(feature = "testing")]
            fail_helper_syncs: None,
            #[cfg(feature = "testing")]
            helper_fault: None,
            job_buffers: JobBuffers::default(),
            #[cfg(feature = "testing")]
            max_recs: flatindex::MAX_RECS,
            seed: None,
        }
    }
}

/// How a piece gets written.
///
/// A thin shim that keeps `flush` and `merge` reading as a sequence of
/// begin/value/end calls: the segment, the ordered index composed beside it
/// from the keys as they are written, whether a key ended with a
/// tombstone, and whether the keys are deferred -- kept by the table that
/// streams them and handed to the finish, the ordered index composed from
/// there too.
pub(super) struct PieceWriter(
    pub(super) Box<SegmentWriter>,
    pub(super) crate::ordindex::Builder,
    pub(super) Tombs,
    pub(super) bool,
);

/// What a piece's records say of its deletes, which its landing knows from
/// its writer and its open otherwise walks the records for
/// (`Seg::bloom_and_tombs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Tombs {
    /// Whether any extent carries the tombstone flag.
    pub(super) any: bool,
    /// The records that hold no value: each a delete of a key nothing was
    /// written to after it. No partition holds such a record (`Seg::bare`).
    pub(super) dels: usize,
}

impl Tombs {
    /// Whether any record holds no value.
    pub(super) fn bare(&self) -> bool {
        self.dels > 0
    }
}

/// A walk of a segment's key section in order that the store makes outside
/// its reads, by where it is made. Each is read around a fault, under the
/// kernel's default advice: one given random advice first reads its section
/// a page a fault, as a recovered store's open under `KeyCheck::Never` read
/// its level-0 pieces' (`Seg::open_full`). Counted, each with the walks made
/// under random advice (`Db::in_order_walks`), which no walk makes; a build
/// without debug assertions keeps no record of the advice and counts none
/// under it (`Blob::advised_random`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Walk {
    /// A level-0 piece's walk for its Bloom and tombstone flags at its open.
    Facts,
    /// An ordered index rebuilt at its segment's open (`Seg::open_ord`).
    OrdRebuild,
    /// A piece's index written again with its facts (`Seg::write_facts`).
    WriteFacts,
    /// A partition walked for a record with no value (`Seg::walk_bare`).
    Bare,
}

/// `Walk`'s count: the walks of each kind, and of those the ones made
/// under random advice.
pub(super) static IN_ORDER_WALKS: [[AtomicU64; 2]; 4] =
    [const { [AtomicU64::new(0), AtomicU64::new(0)] }; 4];

impl Walk {
    /// This walk, over `blob`, counted.
    pub(super) fn note(self, blob: &Blob<MmapBytes>) {
        let c = &IN_ORDER_WALKS[self as usize];
        c[0].fetch_add(1, AtomicOrdering::Relaxed);
        if blob.advised_random() {
            c[1].fetch_add(1, AtomicOrdering::Relaxed);
        }
    }
}

/// A finished piece's ordered index with its facts carried in it, where
/// the store checks its sections as they are read (`KeyCheck::AtFirstRead`) and the
/// landing has them (`PieceWriter::landing_facts`): so that an open of the
/// piece takes them from there rather than walking it (`Seg::open_full`),
/// bound to the piece by its checksum row, read back from `seg`, the
/// piece's file as its finish left it (`row_crc_of`). Out of line of a seal
/// of a store that writes none.
#[cold]
#[inline(never)]
pub(super) fn ord_with_facts(
    ord: crate::ordindex::IndexBytes,
    facts: Option<&(BlockedBloom, Tombs)>,
    seg: &vault::File,
) -> Result<crate::ordindex::IndexBytes> {
    Ok(match facts {
        Some((b, t)) => crate::ordindex::with_facts(ord, &piece_facts(b, *t, row_crc_of(seg)?)),
        None => ord,
    })
}

/// The CRC-32C of a finished piece's key-section checksum row, read back
/// from its file where its superblock's extension names the row: four
/// bytes a 16 KiB piece of the section, so a fingerprint of every byte its
/// keys and records lie in, which is what a piece's facts are bound to
/// (`piece_facts`) and what an open takes of the piece it opens
/// (`Blob::z_source_facts`). 0 for a file whose extension names no row, as
/// the open reads such a piece.
pub(super) fn row_crc_of(seg: &vault::File) -> Result<u32> {
    let mut page = vec![0u8; crate::format::SUPER as usize];
    seg.read_exact_at(&mut page, 0)?;
    let x = crate::blob::decode_super_ext(&page, 1)
        .ok_or_else(|| err("a finished piece's superblock names no extension"))?;
    if x.row.1 == 0 {
        return Ok(0);
    }
    let len = usize::try_from(x.row.1).map_err(|_| err("a finished piece's row overflows"))?;
    let mut row = vec![0u8; len];
    seg.read_exact_at(&mut row, x.row.0)?;
    Ok(block::crc32(&row))
}

/// The checksum row's CRC of the piece `blob` reads (`row_crc_of`), as its
/// open finds it: 0 where its section names none.
pub(super) fn row_crc_in(blob: &Blob<MmapBytes>) -> u32 {
    blob.key_row_crc().unwrap_or(0)
}

/// A level-0 piece's facts as its ordered index carries them
/// (`ordindex::with_facts`): the Bloom's signature, its block count, the
/// tombstone flags and the CRC of the piece's checksum row (`row_crc_of`)
/// as four little-endian words, the blocks, and a CRC-32C of all of it.
/// What its open takes rather than walking the piece's records
/// (`Seg::bloom_and_tombs`), and refuses where they do not check out
/// (`stored_facts`) or are another piece's (`Seg::open_first_read`): a
/// Bloom of another piece's keys answers present keys absent with nothing
/// raised.
pub(super) fn piece_facts(bloom: &BlockedBloom, tombs: Tombs, row: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(FACT_WORDS * 8 + bloom.blocks.len() * 64 + 4);
    v.extend_from_slice(&BLOOM_SIG.to_le_bytes());
    v.extend_from_slice(&(bloom.blocks.len() as u64).to_le_bytes());
    v.extend_from_slice(&tomb_word(tombs).to_le_bytes());
    v.extend_from_slice(&u64::from(row).to_le_bytes());
    for b in &bloom.blocks {
        for w in &b.0 {
            v.extend_from_slice(&w.to_le_bytes());
        }
    }
    let crc = crate::block::crc32(&v);
    v.extend_from_slice(&crc.to_le_bytes());
    v
}

/// The facts' word of a piece's deletes: whether a record has a tombstone,
/// whether one has no value, and above those two bits how many have none.
fn tomb_word(t: Tombs) -> u64 {
    u64::from(t.any) | u64::from(t.bare()) << 1 | (t.dels as u64) << 2
}

/// `tomb_word` read back, for a piece of `keys` keys: none of a word no
/// writer writes, whose count is past the keys or at odds with the flag.
fn tombs_of(word: u64, keys: usize) -> Option<Tombs> {
    let dels = usize::try_from(word >> 2).ok()?;
    (dels <= keys && (dels > 0) == (word & 2 != 0)).then_some(Tombs {
        any: word & 1 != 0,
        dels,
    })
}

/// The words before a piece's facts' blocks (`piece_facts`).
pub(super) const FACT_WORDS: usize = 4;

/// The facts `piece_facts` wrote, for a piece of `keys` keys, and the
/// checksum row's CRC they are bound to, which the caller holds to the
/// piece it opens: none where their checksum does not hold, the Bloom's
/// signature is not the running engine's (`BLOOM_SIG`), its block count is
/// not the one the engine builds for the key count, or the deletes' word is one
/// no writer writes (`tombs_of`) -- a filter is a function of engine code no checksum can
/// see, and a stale one would answer present keys absent with nothing
/// raised.
pub(super) fn stored_facts(bytes: &[u8], keys: usize) -> Option<(BlockedBloom, Tombs, u64)> {
    let (body, crc) = bytes.split_last_chunk::<4>()?;
    if crate::block::crc32(body) != u32::from_le_bytes(*crc) {
        return None;
    }
    let (words, blocks) = body.split_first_chunk::<{ FACT_WORDS * 8 }>()?;
    let w = |i: usize| u64::from_le_bytes(words[i * 8..i * 8 + 8].try_into().expect("a word"));
    let n = BlockedBloom::blocks_for(keys);
    if w(0) != BLOOM_SIG || w(1) != n as u64 || blocks.len() != n * 64 {
        return None;
    }
    let tombs = tombs_of(w(2), keys)?;
    let blocks = blocks
        .as_chunks::<64>()
        .0
        .iter()
        .map(|b| {
            BloomBlock(std::array::from_fn(|i| {
                u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("a word"))
            }))
        })
        .collect();
    Some((BlockedBloom::of_blocks(blocks), tombs, w(3)))
}

impl PieceWriter {
    pub(super) fn create(
        path: &Path,
        opts: &SegmentOptions,
        sync_every: usize,
        inline_max: usize,
    ) -> Result<PieceWriter> {
        let mut w = SegmentWriter::create(path, opts)?;
        w.pending_blocks.holds = Holds::Smaller;
        w.set_sync_every(sync_every);
        w.set_inline_max(inline_max);
        Ok(PieceWriter(
            Box::new(w),
            crate::ordindex::Builder::new_in(opts.maps()).composed_in(opts.piece_maps()),
            Tombs::default(),
            false,
        ))
    }

    /// No helper behind this writer, which hashes its section itself:
    /// before its first byte, for a file a `flush` is answered over once it
    /// is written, its sync still owed (`Options::drain_answers_readable`).
    /// The finish waits for the sync a helper is in, and the flush would
    /// with it, for a device to take what the answer does not promise.
    /// Where the answer waits for the file's sync the helper stays: it
    /// syncs beside the writer what the answer then has less of to wait
    /// for.
    pub(super) fn helperless(&mut self) {
        self.0.out.helper_done = true;
    }

    /// The writer told, before its first byte, to give `said` the checksum
    /// of its blocks at its finish (`SegmentWriter::blocks_sum`).
    pub(super) fn sum_blocks(&mut self, said: &std::sync::Arc<std::sync::OnceLock<u32>>) {
        self.0.blocks_sum = Some((0, said.clone()));
    }

    /// `SegmentWriter::resume_run`: the piece's writer over the file a
    /// run left, its keys deferred to the walk that found them.
    pub(super) fn resume_run(
        path: &Path,
        held: Option<vault::File>,
        opts: &SegmentOptions,
        run: &RunWalk,
        run_start: Option<(u64, bool)>,
    ) -> Result<PieceWriter> {
        let w = SegmentWriter::resume_run(path, held, opts, run, run_start)?;
        Ok(PieceWriter(
            Box::new(w),
            crate::ordindex::Builder::new(),
            Tombs::default(),
            true,
        ))
    }

    /// The count of the syncs its helper thread makes behind it
    /// (`SegmentOptions::sync_ahead`), to be read once it has finished.
    pub(super) fn helper_flushes(&self) -> std::sync::Arc<AtomicU64> {
        self.0.out.flushes.clone()
    }

    /// Whether its helper thread has started: on the writer's own thread,
    /// at the first piece landed past the stride, where the syncs the
    /// helper then makes are the scheduler's to time.
    pub(super) fn helper_started(&self) -> bool {
        self.0.out.helper.is_some()
    }

    /// `SegmentWriter::set_deferred_keys`: no copy of the keys here or in
    /// the ordered index's builder; the finish is handed them
    /// (`finish_unsynced_from`).
    pub(super) fn set_deferred_keys(&mut self) -> Result<()> {
        self.0.set_deferred_keys()?;
        self.3 = true;
        Ok(())
    }

    /// Room for `n` keys of about `key_bytes`, in the segment's buffers
    /// and the ordered index's (`SegmentWriter::reserve_keys`).
    pub(super) fn reserve_keys(&mut self, n: usize, key_bytes: usize) {
        self.0.reserve_keys(n, key_bytes);
        self.1.reserve(n, key_bytes);
    }

    /// What the landing's open would walk the records for: the Bloom, and
    /// whether any key ended with a tombstone and whether any with no value.
    /// `None` where the writer cannot say (`SegmentWriter::landing_bloom`).
    pub(super) fn landing_facts(&self) -> Option<(BlockedBloom, Tombs)> {
        self.0.landing_bloom().map(|b| (b, self.2))
    }

    /// `SegmentWriter::recs_full`.
    #[inline]
    pub(super) fn recs_full(&self, klen: usize) -> bool {
        self.0.recs_full(klen)
    }

    /// What the writer held at the most and its turns, into the store's
    /// (`Shared::writer_held`, `writer_turns`): once an output, ahead of its
    /// finish.
    pub(super) fn count_held_in(&self, shared: &Shared) {
        shared
            .writer_held
            .fetch_max(self.0.held_most as u64, AtomicOrdering::Relaxed);
        shared
            .writer_turns
            .fetch_add(self.0.turns, AtomicOrdering::Relaxed);
    }

    /// `SegmentWriter::last_key`.
    pub(super) fn last_key(&self) -> Option<&[u8]> {
        self.0.last_key()
    }

    pub(super) fn begin(&mut self, k: &[u8]) -> Result<()> {
        // The ordered index is composed here because here is where the keys
        // already are, sorted: 2.2ns a key against the 20.2ns a later pass
        // spends reading them back out of the finished segment.
        self.1.push(k);
        self.0.begin(k).map_err(std::io::Error::from)
    }

    /// Infallible at the call so it can sit inside a read callback.
    pub(super) fn value(&mut self, v: &[u8]) {
        self.0.value(v)
    }

    pub(super) fn file_written(&self) -> u64 {
        self.0.file_written()
    }

    pub(super) fn file_taken(&self) -> u64 {
        self.0.out.file_taken()
    }

    /// A run whose table gives its blocks up under a policy that leaves
    /// commits unsynced: the helper waits for each `RUN_BACK` of the file's
    /// writeback, so the blocks come back before a sync would give them, and
    /// keeps `pool`, where the table takes the ones it needs until then,
    /// stocked with them.
    pub(super) fn set_gives_up(&mut self, pool: Option<std::sync::Arc<blocks::BlockPool>>) {
        self.0.out.stock = pool;
        // Elsewhere nothing waits for a range, and the blocks wait for the
        // syncs (`vault::File::written_back`).
        if cfg!(target_os = "linux") {
            self.0.out.back = RUN_BACK.min(self.0.out.ahead / 4);
        }
    }

    /// A run whose whole pieces its helper writes, `most` bytes of them
    /// waiting for it at the most (`AlignedWriter::behind`). Answers whether
    /// it does: not where the options ask for no helper, or for one from so
    /// early in the file that it was up before this. Its file is one of the
    /// directory's, whose pages are its own, in a store of one file too.
    pub(super) fn set_behind(&mut self, most: u64) -> bool {
        let out = &mut self.0.out;
        debug_assert!(!out.file.is_placed(), "a run in the store's data file");
        // A thread that is up has no word of the stream it is to write
        // (`Writes`), which is handed over as it starts.
        if out.ahead > 0 && out.helper.is_none() {
            out.behind = most;
        }
        out.behind > 0
    }

    pub(super) fn end_with(&mut self, tombstone: bool) -> Result<()> {
        // A record with no value is a delete's, which the flag marks: the
        // first partition a seal names directly is asked for none by the
        // flag alone.
        debug_assert!(
            tombstone || !self.0.lens.is_empty(),
            "a piece's record with no value carries the tombstone flag"
        );
        // Asked of a delete alone, as the open's walk asks it
        // (`Seg::bloom_and_tombs`): a word written at every key of a merge
        // was four instructions a key in its walk (`scripts/cost.sh`).
        if tombstone {
            self.2.any = true;
            self.2.dels += usize::from(self.0.lens.is_empty());
        }
        self.0.end_with(tombstone).map_err(std::io::Error::from)
    }

    /// `begin`, one `value` and `end` as one call
    /// (`SegmentWriter::put_one`), the key into the ordered index as
    /// `begin` puts it.
    pub(super) fn put_one(&mut self, k: &[u8], v: &[u8]) -> Result<()> {
        self.1.push(k);
        self.0.put_one(k, v).map_err(std::io::Error::from)
    }

    /// `SegmentWriter::one_len`.
    pub(super) fn one_len(&self, klen: usize, vlen: usize) -> Option<usize> {
        self.0.one_len(klen, vlen)
    }

    /// `SegmentWriter::lay_one`.
    #[inline]
    pub(super) fn lay_one(&self, rec: &mut [u8], key: &[u8], value: &[u8]) {
        self.0.lay_one(rec, key, value)
    }

    /// `SegmentWriter::put_laid_run`, for a writer whose keys are deferred:
    /// the ordered index takes them at the finish.
    pub(super) fn put_laid_run(
        &mut self,
        recs: &[u8],
        first: &[u8],
        last: &[u8],
        n: usize,
        payload: u64,
    ) -> Result<()> {
        if !self.3 {
            return Err(internal(
                "segment writer: a batch accounted at once needs its keys deferred",
            ));
        }
        self.0.put_laid_run(recs, first, last, n, payload)
    }

    /// `SegmentWriter::put_encoded`, the key into the ordered index.
    pub(super) fn put_encoded(&mut self, k: &[u8], rec_len: usize, value_len: u32) -> Result<()> {
        if !self.3 {
            self.1.push(k);
        }
        self.0.put_encoded(k, rec_len, value_len)
    }

    /// `SegmentWriter::put_encoded_run`, for a writer whose keys are
    /// deferred: the ordered index takes them at the finish.
    pub(super) fn put_encoded_run(
        &mut self,
        first: &[u8],
        last: &[u8],
        n: usize,
        rec_bytes: usize,
        payload: u64,
    ) -> Result<()> {
        if !self.3 {
            return Err(internal(
                "segment writer: a batch accounted at once needs its keys deferred",
            ));
        }
        self.0.put_encoded_run(first, last, n, rec_bytes, payload)
    }

    pub(super) fn stream_out(&mut self, from: usize, to: usize) -> Result<()> {
        self.0.stream_out(from, to)
    }

    pub(super) fn stream_base(&self) -> Option<u64> {
        self.0.stream_base()
    }

    pub(super) fn set_stream_source(&mut self, table: std::sync::Arc<MemTable>) {
        self.0.set_stream_source(table);
    }

    pub(super) fn mark_stream(&mut self, w: Writing<'_>, src: &ByteArena) -> Result<()> {
        self.0.mark_stream(w, src)
    }

    /// Whether any key ended with a tombstone: a piece with one cannot
    /// be a partition as it is, since the bottom level drops them.
    pub(super) fn tombs(&self) -> bool {
        self.2.any
    }

    pub(super) fn set_marks(&mut self, on: bool) {
        self.0.set_marks(on)
    }

    pub(super) fn set_run_start(
        &mut self,
        seq: u64,
        chained: bool,
        seed: Option<u64>,
    ) -> Result<()> {
        self.0.set_run_start(seq, chained, seed)
    }

    /// `SegmentWriter::set_merge_output`.
    pub(super) fn set_merge_output(&mut self, end_seq: u64) -> Result<()> {
        self.0.set_merge_output(end_seq)
    }
    pub(super) fn sync(&mut self) -> Result<()> {
        self.0.sync().map_err(std::io::Error::from)
    }

    pub(super) fn write_out(&mut self) -> Result<()> {
        self.0.write_out()
    }

    /// The segment's file, complete and unsynced, and the ordered index's
    /// bytes, bound to the segment's key section (`ordindex::SOURCE_AT`),
    /// for the caller to write beside it, sync with it (`sync_landing`) and
    /// name: it is who knows the segment's final name.
    pub(super) fn finish_unsynced(self) -> Result<(vault::File, crate::ordindex::IndexBytes)> {
        let (file, row) = (*self.0).finish_unsynced_row(1)?;
        Ok((file, self.1.finish_bound_in(row)))
    }

    /// `finish_unsynced` for deferred keys (`set_deferred_keys`): the
    /// segment's file, the ordered index composed from `src`'s keys, and
    /// the landing's facts -- the Bloom the finish composed in its pass
    /// over the keys, and the tombstone flag -- where `bloom` asks for
    /// them, for a segment whose open takes a Bloom.
    pub(super) fn finish_unsynced_from<S: KeySource + ?Sized>(
        self,
        src: &S,
        bloom: bool,
    ) -> Result<PieceFinished> {
        debug_assert!(self.3, "a finish from a source is for deferred keys");
        let tombs = self.2;
        let n = src.len();
        // The ordered index composed in the finish's own pass over the
        // keys, told each as the trailer takes it.
        // In a mapping of its own where the writer's builder would
        // compose its own in one.
        let maps = self.1.composes_in();
        let mut ord = if n == 0 {
            crate::ordindex::Composer::new_in(0, &[], &[], maps)
        } else {
            crate::ordindex::Composer::new_in(n, src.key_at(0), src.key_at(n - 1), maps)
        };
        let (file, made, row) =
            (*self.0).finish_unsynced_from(1, src, &mut |k| ord.push(k), bloom)?;
        Ok((file, ord.finish_bound_in(row), made.map(|b| (b, tombs))))
    }

    /// `SegmentWriter::finished_len_bound`, the fence's keys from `src`
    /// where the keys were deferred.
    /// Generic over the source, as the finish is: through a pointer the
    /// fence's keys were a call each once a second source was written.
    pub(super) fn finished_len_bound<S: KeySource + ?Sized>(&self, src: Option<&S>) -> Option<u64> {
        self.0.finished_len_bound(src)
    }
}
