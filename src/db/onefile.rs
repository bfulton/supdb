//! A store's segments in one file.
//!
//! A store in the clear keeps a file a segment, with an ordered index and
//! a form file beside each, and pays the filesystem for every one of them
//! at both ends of its life: a name made durable when the file lands, and
//! its blocks freed when it retires, which on a device that discards what
//! is freed is a round trip the size of the file, on whichever thread drops
//! the last mapping. This module keeps those files as extents of one file,
//! the store's data file, so that a segment's landing makes no name and its
//! retirement frees nothing: the space is written over by the next file.
//!
//! What it is to the engine is a directory. The engine goes on naming its
//! files as it did -- `seal-00000007.tmp`, renamed `pcs-...sup`, linked
//! under a partition's name, removed -- and the door (`vault`) sends each
//! call here where the store is kept this way and the name is one this
//! module holds. A name is a row of a table in memory; a rename, a link and
//! a removal are changes to the table and touch no file. The table reaches
//! the device in the store's manifest, which lists each named file's place
//! behind its own bytes (`image`, `adopt`): the manifest is what names the
//! store's files already, and here it also says where they are.
//!
//! The rules it keeps:
//!
//! - **A file is one extent.** A reader maps it as it maps a file of its
//!   own, at the extent's offset, and every reader of the format is the
//!   code it was. A writer is given room where it says how much it will
//!   write (`expect`) or at its first write, grows in place where the room
//!   after it is free, and is moved, its bytes copied, where it is not. A
//!   file that has been mapped is never moved. What a writer did not use
//!   goes back when its last handle closes.
//! - **A manifest names only bytes the device holds.** A file is listed
//!   once a sync has covered its last write: its own (`ExtFile::sync`), or
//!   any later sync of the data file for one that asked to ride it
//!   (`ExtFile::ride`). A file nothing has covered is left out of the
//!   manifest, and after a crash it is free space: for the files a store
//!   regenerates, that is their contract already.
//! - **Space is used again only when nothing can read it.** An extent
//!   goes back to the free list once no name, handle or mapping holds it,
//!   and, where a manifest named it, once a later manifest that does not
//!   is known durable (`durable`): until then an open after a crash could
//!   take the manifest that names it. A handle that outlives its store
//!   maps extents the next open of the store knows nothing of, so an open
//!   beside one, in this process or another, gives away nothing the data
//!   file held when that handle's store closed until the handle has gone
//!   (`Behind`). A child's copy of a handle, made by a `fork`, is not
//!   counted: the room goes with the handle in the process that opened it,
//!   whatever the child still reads.
//! - **Nothing is freed.** The data file grows by reservation and never
//!   shrinks; a store that has reached its size writes into blocks it has
//!   written before.
//!
//! No cipher is in it and no format of a segment: it holds bytes at
//! offsets under names. A store under a cipher (`Encryption::Cipher`)
//! kept this way has a table of its own, its vault's (`vault::Vault::one`),
//! and the files in it are the store's envelopes, each under the name it
//! had in the directory: the rules above are kept for them as for a
//! segment, and nothing here knows which it holds.

// The door (scripts/door/clippy.toml, tests/data/door.txt): the files of a
// store kept in one, opened, written, synced and mapped here.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use crate::bytes::{store_open, MmapBytes};
use crate::error::said_at;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File as OsFile, OpenOptions};
use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

/// The data file's name in the store's directory.
pub(crate) const NAME: &str = "store.one";

/// The head of the data file, which no extent is given: a page that says
/// what the file is, and room the stages after this one put the manifest's
/// slots in.
pub(crate) const HEAD: u64 = 1 << 20;
const MAGIC: &[u8; 8] = b"SUPDBONE";
/// The unit of space: a page.
const GRAIN: u64 = 4096;
/// The alignment of a file of a mebibyte and up: the segment writer's
/// piece, so a piece written at a piece's offset in its file is at one in
/// this file, and the page cache makes of it the folio it made
/// (`SegmentOptions::write_piece`).
const BIG: u64 = 1 << 20;
/// The least the data file is made longer by, and the least room a file
/// that outgrows what it was given is given more of: sixteen pages. A
/// mebibyte was both for a day, and a store of a few small segments, a
/// test's or a phone's, reserved two to five of them from the device for
/// a few hundred kilobytes: 771 of the tests' stores left 3.8 GB behind
/// one run of them, and the test binary that ran next died of a full
/// disk.
const STEP: u64 = 16 * GRAIN;
/// The bytes of free room an open looks at in the page cache at a time
/// (`One::still_held`).
#[cfg(target_os = "linux")]
const LOOK: usize = 256 << 20;
/// The most the data file is made longer by beyond what is asked for: a
/// gibibyte, the eighth of a store of eight (`One::room`).
const AHEAD_MOST: u64 = 1024 * BIG;
/// What a data file of `end` bytes is made longer by beyond what is asked
/// for: an eighth of it, a step at the least and `AHEAD_MOST` at the most.
fn ahead(end: u64) -> u64 {
    (end / 8).clamp(STEP, AHEAD_MOST)
}
/// The magic of the section a manifest carries behind its own bytes, as a
/// version-3 manifest's was: each name under a two-byte length. Read, and
/// never written.
const SECTION: &[u8; 8] = b"SUPDBEXT";
/// The section as a version-4 manifest's: each name under a four-byte
/// length, since a partition's name carries fences as long as a key can be
/// and a key of 65,535 bytes makes a name of four times that.
const SECTION_WIDE: &[u8; 8] = b"SUPDBEX4";

/// A row of the table a manifest lists: a file's name, its offset in the
/// data file, its length, and the checksum of its first page.
pub(crate) type Row = (String, u64, u64, u32);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Under debug assertions, that the calling thread, about to take `what`,
/// is not in the idle scheduling class (`SCHED_IDLE`), nor in the idle
/// I/O class, whose requests a block layer serves behind everyone else's,
/// under BFQ with no bound: a lock a thread of
/// the normal class waits on, held by a thread the kernel runs only when
/// nothing else wants its core, is a wait as long as the busiest core's
/// work, and a thread cannot leave the class again without a privilege the
/// store does not ask for. The cache's hold (`pager::idle_class_holds_nothing`),
/// a store's table of files in one data file (`One::s`), the door's
/// registries and a vault's table of files (`vault`) each ask at their
/// taking: here, in a module of the door that the forms' side and the
/// cipher's side may both name.
#[inline]
pub(crate) fn idle_class_refused(what: &str) {
    #[cfg(all(debug_assertions, target_os = "linux"))]
    {
        // SAFETY: a call that takes no pointer and reads the calling
        // thread's policy.
        let policy = unsafe { libc::sched_getscheduler(0) };
        assert_ne!(
            policy,
            libc::SCHED_IDLE,
            "a thread of the idle scheduling class holds {what}"
        );
        // SAFETY: as above, a read of the calling thread's own I/O
        // priority (IOPRIO_WHO_PROCESS = 1, who = 0 is this thread): the
        // class in bits 13 and up, 3 the idle one.
        let io = unsafe { libc::syscall(libc::SYS_ioprio_get, 1 as libc::c_int, 0 as libc::c_int) };
        assert_ne!(
            io >> 13,
            3,
            "a thread of the idle I/O class holds {what}: the block layer serves its requests \
             behind everything else, and whoever waits on the lock waits for them too"
        );
    }
    #[cfg(not(all(debug_assertions, target_os = "linux")))]
    let _ = what;
}

fn bad(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, msg.into())
}

fn up(n: u64, to: u64) -> u64 {
    n.div_ceil(to) * to
}

/// The alignment a file expected to hold `bytes` is placed at: the next
/// power of two at or over its size, a page at the least and `BIG` at the
/// most, so a small file's writes fall as they fall in a file of its own,
/// where a free range has a place so aligned (`One::room`).
fn align_for(bytes: u64) -> u64 {
    bytes.next_power_of_two().clamp(GRAIN, BIG)
}

/// The most a file of `len` bytes makes the data file longer by where no step
/// ahead is asked for (`One::exactly`): its pages, past the boundary it is laid
/// on.
pub(crate) fn laid(len: u64) -> u64 {
    up(len, GRAIN) + align_for(len)
}

// ------------------------------------------------------------ the space --

/// The free ranges of the data file past its head, by offset, none
/// touching another, and by length for a search of them.
#[derive(Default)]
struct Space {
    free: BTreeMap<u64, u64>,
    /// The offsets of the ranges of each length.
    by_len: BTreeMap<u64, BTreeSet<u64>>,
    /// A test's: the ranges `take` has looked at.
    #[cfg(test)]
    looked: u64,
}

impl Space {
    fn insert(&mut self, off: u64, len: u64) {
        self.free.insert(off, len);
        self.by_len.entry(len).or_default().insert(off);
    }

    fn remove(&mut self, off: u64, len: u64) {
        self.free.remove(&off);
        if let std::collections::btree_map::Entry::Occupied(mut e) = self.by_len.entry(len) {
            e.get_mut().remove(&off);
            if e.get().is_empty() {
                e.remove();
            }
        }
    }

    /// `[at, at + len)` out of the free range `[off, off + n)`.
    fn cut(&mut self, (off, n): (u64, u64), at: u64, len: u64) {
        self.remove(off, n);
        if at > off {
            self.insert(off, at - off);
        }
        if at + len < off + n {
            self.insert(at + len, off + n - (at + len));
        }
    }

    /// `len` bytes at a multiple of `align`, from the lowest free range
    /// that holds them: low offsets first, so a store that has reached its
    /// size keeps to the blocks it has written.
    ///
    /// The lowest of each length is looked at and not each range, since a
    /// store of small pieces has some free ranges a partition and few
    /// lengths among them, no more than the root of what is free. Of a
    /// length that holds the bytes only where a range lies well for `align`,
    /// the ranges are walked for a file of `BIG` and up, which has nowhere
    /// else to go; a smaller one looks at the lowest of them, its alignment
    /// a preference (`One::room`).
    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let mut best: Option<(u64, u64, u64)> = None;
        for (&n, offs) in self.by_len.range(len..) {
            for &off in offs {
                #[cfg(test)]
                {
                    self.looked += 1;
                }
                if best.is_some_and(|(b, ..)| b < off) {
                    break;
                }
                let at = up(off, align);
                if at + len <= off + n {
                    best = Some((off, at, n));
                    break;
                }
                if len < BIG {
                    break;
                }
            }
        }
        let (off, at, n) = best?;
        self.cut((off, n), at, len);
        Some(at)
    }

    /// `[at, at + len)` where all of it is free: a file growing where it
    /// stands.
    fn take_at(&mut self, at: u64, len: u64) -> bool {
        let Some((&off, &n)) = self.free.range(..=at).next_back() else {
            return false;
        };
        if at + len > off + n {
            return false;
        }
        self.cut((off, n), at, len);
        true
    }

    /// The free bytes from `at` on, nothing where `at` is not free.
    fn run_at(&self, at: u64) -> u64 {
        match self.free.range(..=at).next_back() {
            Some((&off, &n)) if off + n > at => off + n - at,
            _ => 0,
        }
    }

    /// `[at, at + len)` free again, joined to the free ranges it touches.
    fn give(&mut self, mut at: u64, mut len: u64) {
        if len == 0 {
            return;
        }
        if let Some((&off, &n)) = self.free.range(..at).next_back() {
            debug_assert!(off + n <= at, "space given back twice");
            if off + n == at {
                self.remove(off, n);
                at = off;
                len += n;
            }
        }
        if let Some(&n) = self.free.get(&(at + len)) {
            self.remove(at + len, n);
            len += n;
        }
        debug_assert!(
            self.free.range(at..at + len).next().is_none(),
            "space given back twice"
        );
        self.insert(at, len);
    }

    fn bytes(&self) -> u64 {
        self.free.values().sum()
    }
}

/// Whether a file of `len` bytes placed at `base` by a manifest lies in a
/// data file of `end` bytes, past its head and from a grain's start.
/// Asked of the length first: rounded up, one near the largest number
/// wraps to no room at all.
fn within(base: u64, len: u64, end: u64) -> bool {
    base >= HEAD
        && base.is_multiple_of(GRAIN)
        && len <= end
        && base.checked_add(up(len, GRAIN)).is_some_and(|e| e <= end)
}

/// The free ranges of `space` less the ranges `named`, which may lie
/// anywhere.
fn unnamed(space: &Space, mut named: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    named.sort_unstable();
    let (mut out, mut past) = (Vec::new(), 0);
    for (&off, &n) in &space.free {
        let (mut at, end) = (off, off + n);
        while named.get(past).is_some_and(|&(b, len)| b + len <= at) {
            past += 1;
        }
        for &(b, len) in named[past..].iter().take_while(|r| r.0 < end) {
            if b > at {
                out.push((at, b - at));
            }
            at = at.max((b + len).min(end));
        }
        if at < end {
            out.push((at, end - at));
        }
    }
    out
}

/// The parts of the `len` bytes at `at` whose pages the page cache still
/// has by `pages`, its count of them (`mincore`'s, a byte a page from the
/// page `at` is in): every byte of them where it could not be counted.
#[cfg(target_os = "linux")]
fn unlet(pages: Option<&[u8]>, at: u64, len: u64) -> Vec<(u64, u64)> {
    let Some(pages) = pages else {
        return vec![(at, len)];
    };
    let page = crate::bytes::os_page_size() as u64;
    let first = at / page * page;
    let has = pages.iter().enumerate().filter(|(_, b)| *b & 1 != 0);
    has.map(|(i, _)| {
        let from = first + i as u64 * page;
        let to = (from + page).min(at + len);
        (from.max(at), to - from.max(at))
    })
    .collect()
}

/// Whether `e` refuses the data file a length for want of room: the
/// device's, a quota's, or the longest file the filesystem or the process's
/// limits allow. Less may be had where so much is not.
fn no_room_for(e: &Error) -> bool {
    matches!(
        crate::error::raw_code(e),
        Some(libc::ENOSPC | libc::EDQUOT | libc::EFBIG)
    )
}

// ------------------------------------------------------------- one file --

/// Where a file stands in the data file.
#[derive(Clone, Copy)]
struct Loc {
    base: u64,
    /// The room it was given, a multiple of `GRAIN`.
    cap: u64,
}

/// What the table knows of a file's first page, for the checksum a
/// manifest lists the file under (`One::image`).
///
/// The checksum was first taken by reading the page back where the file
/// was first listed. A file dropped from the page cache as it is written
/// -- a form file built ahead of its need, kept out of the raw form's
/// cache -- was then read from the device for it, a page a file on the
/// thread every landing goes through, and the page stood in the cache
/// after, which the test that holds such a file to no page there read as
/// one. The writes that make the page are the table's to see, so it keeps
/// the page as they make it and reads nothing.
enum Head {
    /// Being written: the page's bytes as the writes made them, as far as
    /// a write has reached into it, zeroes where a gap was filled.
    Page(Vec<u8>),
    /// Listed: the checksum a manifest carries for it.
    Sum(u32),
    /// Written or cut since it was listed, or by a write that failed:
    /// read back from the data file where it is next listed.
    Unread,
}

/// A file kept as an extent: what its names, its handles and its mappings
/// share.
pub(crate) struct Ext {
    loc: RwLock<Loc>,
    /// Its bytes: the furthest a write has reached, or `set_len`'s answer.
    len: AtomicU64,
    /// The furthest a write was asked to reach in this life, one that
    /// failed and one a cut left behind the end included; zero for none.
    tried: AtomicU64,
    /// The writes made to it, counted, those that failed too.
    wrote: AtomicU64,
    /// One more than the count of writes a sync has covered: zero for
    /// none, so a file never written and never synced is not durable.
    covered: AtomicU64,
    /// One more than the count of writes at its last ride, and the data
    /// file's syncs begun by then: a sync begun after that covers them.
    rode: Mutex<(u64, u64)>,
    /// The newest manifest sequence whose image listed it; zero for none.
    named: AtomicU64,
    /// The names it has.
    names: AtomicUsize,
    /// The handles and mappings on it.
    users: AtomicUsize,
    /// The handles opened to write it.
    writers: AtomicUsize,
    /// A mapping has been made of it: it is never moved again.
    mapped: AtomicBool,
    /// Its first page, for the checksum a manifest lists it under.
    head: Mutex<Head>,
    /// Bytes a writer said it will hold (`One::expect`), for its room.
    expect: AtomicU64,
}

impl Ext {
    fn new() -> Ext {
        Ext {
            loc: RwLock::new(Loc { base: 0, cap: 0 }),
            len: AtomicU64::new(0),
            tried: AtomicU64::new(0),
            wrote: AtomicU64::new(0),
            covered: AtomicU64::new(0),
            rode: Mutex::new((0, 0)),
            named: AtomicU64::new(0),
            names: AtomicUsize::new(0),
            users: AtomicUsize::new(0),
            writers: AtomicUsize::new(0),
            mapped: AtomicBool::new(false),
            head: Mutex::new(Head::Page(Vec::new())),
            expect: AtomicU64::new(0),
        }
    }

    /// A write at `at`, inside the first page, of the first `n` bytes of
    /// `parts` in turn, or one that failed where `n` is `None`: the page
    /// kept as the write left it. A page already listed is no longer
    /// known, and is read back where the file is next listed.
    #[cold]
    fn head_wrote<'a>(&self, mut at: u64, n: Option<usize>, parts: impl Iterator<Item = &'a [u8]>) {
        let mut h = lock(&self.head);
        let (Head::Page(v), Some(mut n)) = (&mut *h, n) else {
            *h = Head::Unread;
            return;
        };
        for part in parts {
            let part = &part[..part.len().min(n)];
            if part.is_empty() || at >= GRAIN {
                break;
            }
            let take = part.len().min((GRAIN - at) as usize);
            let (a, b) = (at as usize, at as usize + take);
            if v.len() < b {
                v.resize(b, 0);
            }
            v[a..b].copy_from_slice(&part[..take]);
            n -= part.len();
            at += part.len() as u64;
        }
    }

    /// The file's length set to `len`, where that changes its first page:
    /// what was written past `len` is gone, and what the length reaches
    /// past the writes is zeroes.
    #[cold]
    fn head_cut(&self, len: u64) {
        let mut h = lock(&self.head);
        match &mut *h {
            Head::Page(v) => v.truncate(len.min(GRAIN) as usize),
            _ => *h = Head::Unread,
        }
    }

    fn loc(&self) -> Loc {
        *self.loc.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn len(&self) -> u64 {
        self.len.load(Ordering::Acquire)
    }
}

/// What a store kept in one file has done with its data file (`Stats::one`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OneCounts {
    /// The data file's length as reserved.
    pub end: u64,
    /// Bytes of it free to be given to a file.
    pub free: u64,
    /// Bytes given back and not yet free: named by a manifest no later
    /// one has replaced on the device, or in the data file since before an
    /// open that found a handle of an earlier one still reading.
    pub waiting: u64,
    /// Files in the table.
    pub files: u64,
    /// Bytes the files in the table hold.
    pub held: u64,
    /// Files moved for want of room where they stood.
    pub moves: u64,
    /// Files given room where they stood.
    pub grown: u64,
    /// Times the data file was made longer.
    pub growths: u64,
    /// Extents given to a file out of space a file held before.
    pub reused: u64,
    /// Syncs of the data file.
    pub syncs: u64,
    /// Files of the table a manifest has listed: what an open after a
    /// kill finds.
    pub listed: u64,
    /// Bytes of room given back whose pages the page cache was asked to
    /// drop (`One::dropped`).
    pub forgotten: u64,
    /// The newest manifest sequence the table knows durable: the slot an
    /// open took, and each one told since (`One::durable`).
    pub durable: u64,
    /// Files whose first page a manifest's listing read back from the data
    /// file for its checksum: none whose writes the table saw whole.
    pub head_reads: u64,
}

struct Inner {
    names: HashMap<String, Arc<Ext>>,
    space: Space,
    /// The data file's length as reserved.
    end: u64,
    /// Ranges given back that a manifest on the device may still name:
    /// free once one after the newest that listed it is durable.
    waiting: Vec<Gone>,
    /// The newest manifest sequence known durable.
    durable: u64,
    /// Ranges a file has let go that are neither free nor waiting yet:
    /// their pages are dropped from the page cache first, outside the
    /// table's lock, by whoever let them go (`One::release`,
    /// `One::dropped`).
    dropping: Vec<Gone>,
    /// Ranges no slot names whose pages an open could not give back
    /// (`One::still_held`), which no file is given: zeroed once the open
    /// has taken the store (`One::zero_held`), or out of use for this life.
    /// And those of a file let go in this life that could be neither given
    /// back nor zeroed (`One::looked`).
    held: Vec<(u64, u64)>,
    /// What an earlier open of the store may still be read of, where one
    /// was found standing at this one.
    behind: Option<Behind>,
}

/// Room a file has let go.
#[derive(Clone, Copy)]
struct Gone {
    /// The newest manifest sequence that listed the file; zero for none.
    named: u64,
    at: u64,
    len: u64,
    /// Bytes were written there that no sync is known to have covered
    /// (`One::unsure`): its pages are looked at before it is free
    /// (`One::looked`).
    unsure: bool,
}

/// The data file as an open found it beside a handle of an earlier open of
/// the store: that handle's mappings are of extents nobody counts here, so
/// no byte below the end the file had for that open is given to a file until
/// the handle has gone (`One::alone`). What later opens made the file longer
/// by is no such handle's, and is given again.
struct Behind {
    end: u64,
    /// The ranges below `end` that are free but for that.
    kept: Space,
    /// The places the slot not taken names, which no look is made at
    /// (`One::adopt`).
    named: Vec<(u64, u64)>,
}

impl Inner {
    /// `[at, at + len)` free, or kept for as long as something may read it
    /// (`behind`).
    fn give(&mut self, at: u64, len: u64) {
        let mut from = at;
        if let Some(b) = &mut self.behind {
            from = (at + len).min(at.max(b.end));
            b.kept.give(at, from - at);
        }
        self.space.give(from, at + len - from);
    }

    /// `g` given back, no slot naming it: free, or put on `look` where its
    /// pages are to be looked at first (`One::looked`). What a handle of an
    /// earlier open may read is looked at once that has gone (`One::room`).
    fn freed(&mut self, g: Gone, look: &mut Vec<(u64, u64)>) {
        let kept = self.behind.as_ref().is_some_and(|b| g.at < b.end);
        if g.unsure && !kept {
            look.push((g.at, g.len));
        } else {
            self.give(g.at, g.len);
        }
    }
}

/// A descriptor a store owns and a crash closes: the data file of a
/// store kept in one file (`One`), or a file every party holding it holds
/// as this one description. A crash (`One::kill`) takes the descriptor
/// out, as a dead process's is closed, and anything asked of the file
/// after answers an error. A mapping made of it before reads on: a mapping
/// keeps its file, not the descriptor it was made through.
pub(crate) struct Descriptor(std::sync::RwLock<Option<OsFile>>);

impl Descriptor {
    pub(crate) fn new(f: OsFile) -> Descriptor {
        Descriptor(std::sync::RwLock::new(Some(f)))
    }

    /// `f` over the descriptor, which stands while it runs; an error where
    /// a crash has closed it. Not called within itself: a close waiting
    /// between the two would hold the inner one.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&OsFile) -> Result<T>) -> Result<T> {
        match &*self.0.read().unwrap_or_else(|e| e.into_inner()) {
            Some(file) => f(file),
            None => Err(Error::other(
                "a file of a store that was crashed: its descriptor is closed",
            )),
        }
    }

    #[cfg(feature = "cipher")]
    pub(crate) fn metadata(&self) -> Result<std::fs::Metadata> {
        self.with(|f| f.metadata())
    }

    /// The descriptor closed, once whatever reads through it has done.
    pub(crate) fn close(&self) {
        drop(self.0.write().unwrap_or_else(|e| e.into_inner()).take());
    }
}

/// A store's data file and the table of the files in it.
pub(crate) struct One {
    /// The store's directory, as its engine names it.
    pub(crate) dir: PathBuf,
    path: PathBuf,
    /// A description of the data file of the table's own: its growth and
    /// the copies of a file moved. Closed by a kill (`kill`), after which
    /// each of those answers an error. It holds a shared `flock` of the file
    /// for the table's life, which every use of an extent extends (`Using`):
    /// how a later open is told that something still reads (`alone`).
    file: Descriptor,
    /// The process that made the table, which alone gives its `flock` up.
    pid: u32,
    s: Mutex<Inner>,
    /// The data file's syncs begun, and the newest of them that has
    /// returned, by the count it began at.
    sync_begun: AtomicU64,
    sync_done: AtomicU64,
    moves: AtomicU64,
    grown: AtomicU64,
    growths: AtomicU64,
    reused: AtomicU64,
    /// Rides and syncs so far (`news`).
    news: AtomicU64,
    /// Bytes of room given back whose pages were dropped (`forget`).
    forgotten: AtomicU64,
    head_reads: AtomicU64,
    /// A sync of the data file has failed in this life: what another
    /// description's sync covers is not known from here (`unsure`). Set by
    /// whoever the failure was told to, once its call has returned: a file
    /// opened, written and synced between the two is taken at its word.
    refused: AtomicBool,
    /// The store this table was of is gone, as a process's death takes it
    /// (`kill`): nothing more is written through it.
    dead: AtomicBool,
    /// The data file is made longer by what is asked for alone (`exactly`).
    exact: AtomicBool,
    /// A test's (`Db::fail_next_one_sync`): the next sync of the data
    /// file through a file's own handle (`ExtFile::sync`, `FAIL_OWN`) or
    /// through the table's (`One::sync`, `FAIL_TABLE`) fails as a
    /// writeback error fails it, before it is issued.
    fail_sync: std::sync::atomic::AtomicU8,
    /// A test's failed syncs of the data file so far, each the mark a
    /// writeback error leaves on the file: told once to every description
    /// of it open when it was made, at that description's next sync
    /// (`ExtFile::sync`), as the kernel reports a recorded error to each
    /// description open when it recorded it. Zero in a store no test has
    /// failed a sync of.
    marks: AtomicU64,
    /// A test's: how many syncs of a file's own description failed for a
    /// mark another description's failure left (`heard`).
    #[cfg(test)]
    hearings: AtomicU64,
    /// A test's (`Db::refuse_one_growth`, `Db::refuse_one_room`): while
    /// `NO_GROWTH`, the data file is made longer by nothing, as a device
    /// with no room refuses it (`reserve`); while `NO_ROOM`, no file is
    /// given room either, from what is free in the data file or behind it
    /// (`room`, `ExtFile::grow`), so the first writer to ask is refused.
    no_room: std::sync::atomic::AtomicU8,
    /// A test's: the room a file is given at its first write where it
    /// said nothing, in place of the write's own length, so that a file
    /// outgrows its room at its second.
    #[cfg(test)]
    tight: AtomicBool,
    /// A test's: what the next asks for the data file's room answer, the
    /// first ask the first, each once the room it asked for is the file's,
    /// as ext4 leaves a file it refuses.
    #[cfg(all(test, target_os = "linux"))]
    refused_asks: Mutex<std::collections::VecDeque<libc::c_int>>,
    /// A test's: the device has no room for the step ahead of what is
    /// asked for (`room`), as a nearly full one has not.
    #[cfg(test)]
    no_room_ahead: AtomicBool,
    /// A test's: where the device ends, past which no byte of the data file
    /// is reserved (`reserve`).
    #[cfg(test)]
    most: AtomicU64,
    /// A test's: the next copy of a file moved fails, as a device's error
    /// fails it (`ExtFile::grow`).
    #[cfg(test)]
    fail_move: AtomicBool,
    /// The next read of a file's first page (`head_of`) refused, once.
    #[cfg(test)]
    fail_head: AtomicBool,
    /// A test's: run inside a file's sync, after the sync has read how
    /// many writes the file has had and before it returns, which is where
    /// a write beside the sync falls. Taken out of its lock before it runs,
    /// so a hook that waits holds no other file's sync behind it.
    #[cfg(test)]
    mid_sync: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// A store's data file made longer by what its files ask for alone, until this
/// is dropped (`One::exactly`).
pub(crate) struct Exactly(Arc<One>);

impl Drop for Exactly {
    fn drop(&mut self) {
        self.0.exact.store(false, Ordering::Release);
    }
}

/// The table's `flock` given up by an unlock, from the process that took
/// it, as the store's `LOCK` is (`StoreLock`): a child forked meanwhile holds
/// a copy of the descriptor, and a lock left to the last close would stand
/// for the child's life.
impl Drop for One {
    fn drop(&mut self) {
        if self.pid == std::process::id() {
            #[cfg(target_os = "linux")]
            let _ = self
                .file
                .with(|f| byte_lock(f, libc::F_OFD_SETLK, &mut byte_range(libc::F_UNLCK, 0, 0)));
            let _ = self.file.with(|f| f.unlock());
        }
    }
}

/// `len` bytes from `at` for a lock of kind `kind`, to the file's end and
/// past it where `len` is nothing.
#[cfg(target_os = "linux")]
fn byte_range(kind: libc::c_int, at: u64, len: u64) -> libc::flock {
    // SAFETY: integers, for which nothing is a value.
    let mut l: libc::flock = unsafe { std::mem::zeroed() };
    l.l_type = kind as libc::c_short;
    l.l_whence = libc::SEEK_SET as libc::c_short;
    l.l_start = at as libc::off_t;
    l.l_len = len as libc::off_t;
    l
}

/// `l` asked of the kernel for `f`'s description, never waited for.
#[cfg(target_os = "linux")]
fn byte_lock(f: &OsFile, ask: libc::c_int, l: &mut libc::flock) -> Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: a descriptor `f` keeps open, and a struct that stands for the
    // call, which the kernel reads and may write.
    match unsafe { libc::fcntl(f.as_raw_fd(), ask, l as *mut libc::flock) } {
        -1 => Err(Error::last_os_error()),
        _ => Ok(()),
    }
}

/// `One::fail_sync`'s values: the sync of a file's own handle, or the
/// table's.
const FAIL_OWN: u8 = 1;
const FAIL_TABLE: u8 = 2;

/// `One::no_room`'s values: the data file grown by nothing, and no room
/// given at all.
#[cfg(feature = "testing")]
const NO_GROWTH: u8 = 1;
const NO_ROOM: u8 = 2;

/// Whether a name the engine makes is a file this module keeps: a seal's
/// or a merge's output under its temp name, an ordered index, a form
/// file. Every other name is the directory's own -- the log, the
/// manifest's slots, a run of ordered ingest and what it leaves, the lock
/// -- and a name becomes one of these by a rename or a link from one.
pub(crate) fn takes(name: &str) -> bool {
    ["seal-", "compact-", "tier-", "ord-", "zpg-"]
        .iter()
        .any(|p| name.starts_with(p))
}

impl One {
    /// The table, taken by a thread of the normal scheduling class
    /// (`idle_class_refused`): the writer, the segment work and every
    /// file operation of the store wait on it, and a growth holds it across
    /// an `fallocate` and a copy of the data file (`ExtFile::grow`).
    fn s(&self) -> MutexGuard<'_, Inner> {
        idle_class_refused("a store's table of files in one data file");
        lock(&self.s)
    }

    /// The head page of a data file.
    fn head_page() -> Vec<u8> {
        let mut h = vec![0u8; GRAIN as usize];
        h[..8].copy_from_slice(MAGIC);
        h[8..12].copy_from_slice(&1u32.to_le_bytes());
        let crc = crate::block::crc32(&h[..12]);
        h[12..16].copy_from_slice(&crc.to_le_bytes());
        h
    }

    /// A new store's data file in `dir`: its head written and synced, and
    /// nothing in it.
    pub(crate) fn create(dir: &Path) -> Result<Arc<One>> {
        let path = dir.join(NAME);
        let file = store_open(
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true),
            &path,
        )
        .map_err(|e| said_at(e, "making", &path))?;
        file.write_all_at(&One::head_page(), 0)
            .and_then(|()| file.set_len(HEAD))
            .map_err(|e| said_at(e, "writing", &path))?;
        file.sync_all()
            .map_err(|e| super::vault::wanted(e, super::vault::SYNCS))
            .map_err(|e| said_at(e, "syncing", &path))?;
        let one = One::over(dir, path, file, HEAD);
        one.alone();
        one.range(HEAD)?;
        Ok(one)
    }

    /// An existing store's data file in `dir`, its table empty until a
    /// manifest's is taken (`adopt`).
    pub(crate) fn open(dir: &Path) -> Result<Arc<One>> {
        let path = dir.join(NAME);
        let file = store_open(OpenOptions::new().read(true).write(true), &path)
            .map_err(|e| said_at(e, "opening", &path))?;
        let mut h = vec![0u8; 16];
        file.read_exact_at(&mut h, 0).map_err(|e| match e.kind() {
            // Shorter than a head is.
            ErrorKind::UnexpectedEof => bad(format!("{} is no supdb data file", path.display())),
            _ => said_at(e, "reading", &path),
        })?;
        if &h[..8] != MAGIC
            || crate::block::crc32(&h[..12]) != u32::from_le_bytes(h[12..16].try_into().unwrap())
        {
            return Err(bad(format!("{} is no supdb data file", path.display())));
        }
        let end = up(file.metadata()?.len().max(HEAD), GRAIN);
        let one = One::over(dir, path, file, end);
        one.range(end)?;
        Ok(one)
    }

    fn over(dir: &Path, path: PathBuf, file: OsFile, end: u64) -> Arc<One> {
        let mut space = Space::default();
        space.give(HEAD, end - HEAD);
        Arc::new(One {
            dir: dir.to_path_buf(),
            path,
            file: Descriptor::new(file),
            pid: std::process::id(),
            s: Mutex::new(Inner {
                names: HashMap::new(),
                space,
                end,
                waiting: Vec::new(),
                durable: 0,
                dropping: Vec::new(),
                held: Vec::new(),
                behind: None,
            }),
            sync_begun: AtomicU64::new(0),
            sync_done: AtomicU64::new(0),
            moves: AtomicU64::new(0),
            grown: AtomicU64::new(0),
            growths: AtomicU64::new(0),
            reused: AtomicU64::new(0),
            news: AtomicU64::new(0),
            forgotten: AtomicU64::new(0),
            head_reads: AtomicU64::new(0),
            refused: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            exact: AtomicBool::new(false),
            fail_sync: std::sync::atomic::AtomicU8::new(0),
            marks: AtomicU64::new(0),
            #[cfg(test)]
            hearings: AtomicU64::new(0),
            no_room: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            tight: AtomicBool::new(false),
            #[cfg(all(test, target_os = "linux"))]
            refused_asks: Default::default(),
            #[cfg(test)]
            no_room_ahead: AtomicBool::new(false),
            #[cfg(test)]
            most: AtomicU64::new(u64::MAX),
            #[cfg(test)]
            fail_move: AtomicBool::new(false),
            #[cfg(test)]
            fail_head: AtomicBool::new(false),
            #[cfg(test)]
            mid_sync: Mutex::new(None),
        })
    }

    /// Whether no other open of the store is still read through, which its
    /// table's `flock` of the data file says: asked for alone, and then held
    /// beside others. Refused alone, this table's own is given up first
    /// (`flock` changes a lock by dropping it), which nobody can meet: a
    /// table asks only while its store is open, and one is at a time. A
    /// filesystem that cannot answer is answered for with `false`, which
    /// gives nothing away.
    fn alone(&self) -> bool {
        self.file
            .with(|f| {
                let alone = f.try_lock().is_ok();
                Ok(f.try_lock_shared().is_ok() && alone)
            })
            .unwrap_or(false)
    }

    /// The table's claim on the data file below `to`, for a later open that
    /// finds it standing (`ranged`): a shared lock of those bytes, of the
    /// description its `flock` is of, and given up with it. A filesystem
    /// with no such lock, or a process not let ask for one, has none for any
    /// open of the store, which then keeps the whole file.
    #[cfg(target_os = "linux")]
    fn range(&self, to: u64) -> Result<()> {
        let mut l = byte_range(libc::F_RDLCK, 0, to);
        match self.file.with(|f| byte_lock(f, libc::F_OFD_SETLK, &mut l)) {
            Err(e) if super::vault::not_here(&e) => Ok(()),
            r => r,
        }
    }
    #[cfg(not(target_os = "linux"))]
    fn range(&self, _: u64) -> Result<()> {
        Ok(())
    }

    /// Where the bytes end that a standing table of another open may read,
    /// by the claim each made (`range`); `end`, the whole file, where the
    /// platform cannot say.
    #[cfg(target_os = "linux")]
    fn ranged(&self, end: u64) -> u64 {
        let mut at = 0;
        while at < end {
            // A lock that would refuse a writer from `at` on, the first of
            // them; each begins at the file's start, so the next is longer.
            let mut l = byte_range(libc::F_WRLCK, at, 0);
            let asked = self.file.with(|f| byte_lock(f, libc::F_OFD_GETLK, &mut l));
            if asked.is_err() {
                return end;
            }
            if l.l_type == libc::F_UNLCK as libc::c_short {
                break;
            }
            if l.l_len == 0 {
                return end;
            }
            at = (l.l_start + l.l_len) as u64;
        }
        match at {
            0 => end,
            _ => at.min(end),
        }
    }
    #[cfg(not(target_os = "linux"))]
    fn ranged(&self, end: u64) -> u64 {
        end
    }

    pub(crate) fn counts(&self) -> OneCounts {
        let s = self.s();
        let mut seen: HashSet<*const Ext> = HashSet::new();
        let (mut held, mut listed) = (0, 0);
        for e in s.names.values() {
            let p = Arc::as_ptr(e);
            if seen.insert(p) {
                held += e.len();
                listed += u64::from(e.named.load(Ordering::Acquire) != 0);
            }
        }
        OneCounts {
            end: s.end,
            free: s.space.bytes(),
            waiting: s.waiting.iter().map(|w| w.len).sum::<u64>()
                + s.behind.as_ref().map_or(0, |b| b.kept.bytes()),
            files: seen.len() as u64,
            held,
            moves: self.moves.load(Ordering::Relaxed),
            grown: self.grown.load(Ordering::Relaxed),
            growths: self.growths.load(Ordering::Relaxed),
            reused: self.reused.load(Ordering::Relaxed),
            syncs: self.sync_begun.load(Ordering::Relaxed),
            listed,
            forgotten: self.forgotten.load(Ordering::Relaxed),
            durable: s.durable,
            head_reads: self.head_reads.load(Ordering::Relaxed),
        }
    }

    // ------------------------------------------------------ the space --

    /// No step ahead asked for (`room`, `ExtFile::grow`) until the answer is
    /// dropped: for a step whose files go into room that the device was asked
    /// for, and that a step ahead of the first would take from the next
    /// (`vault::room_for`).
    pub(crate) fn exactly(self: &Arc<One>) -> Exactly {
        self.exact.store(true, Ordering::Release);
        Exactly(self.clone())
    }

    /// `len` bytes at `align`, from the free ranges or, where none holds
    /// them, from the data file made longer: by what is asked for and an
    /// eighth of the file besides, so a store that is growing asks the
    /// filesystem a few times a doubling, and a small one reserves little
    /// (`STEP`). The eighth is held to `AHEAD_MOST`, and where the device
    /// has no room for it the file is made longer by what is asked for
    /// alone.
    ///
    /// The ask is `fallocate` under the table's lock, on whichever thread
    /// wanted the room, and the filesystem reads a block bitmap from the
    /// device for each group it has not looked at: a few milliseconds
    /// beside a load, and a third of a second an ask where every small
    /// read waits behind megabytes of read-ahead. The eighth was held to
    /// 64 MiB for a while, which past half a gigabyte is no eighth: a
    /// store of seven gigabytes asked eighty times in a row of the suite,
    /// twice of them in the read pass after its load on the thread
    /// building the form files those reads were waiting for.
    ///
    /// For a file under `BIG` the alignment is a preference: before the
    /// data file is made longer for it, any free range that holds it is
    /// taken at a page. A small file that ends short of its alignment
    /// leaves the rest of the unit free, and a smaller one still that is
    /// laid at the start of a unit takes the one aligned place in it: held
    /// to the alignment, a store of thousands of small pieces found no
    /// room in a data file that was nine tenths free, and grew it by a
    /// unit a piece. A file of `BIG` and up keeps its alignment, which its
    /// writer's pieces and their folios are for.
    fn room(&self, s: &mut Inner, len: u64, align: u64) -> Result<u64> {
        debug_assert!(len.is_multiple_of(GRAIN) && len > 0);
        self.no_room_at_all()?;
        if let Some(at) = s.space.take(len, align) {
            return Ok(at);
        }
        if s.behind.is_some() && self.alone() {
            // Not looked at while a handle might read it (`adopt`).
            if let Some(b) = s.behind.take() {
                let look = unnamed(&b.kept, b.named);
                self.free_but_held(s, b.kept, &look);
                self.zero(s);
            }
            if let Some(at) = s.space.take(len, align) {
                return Ok(at);
            }
        }
        if len < BIG {
            if let Some(at) = s.space.take(len, GRAIN) {
                return Ok(at);
            }
        }
        let at = up(s.end, align);
        // Beside a handle of an earlier open, a step and no share of the
        // file: what is reserved ahead now is kept from every later open if
        // a handle outlives this one too.
        let more = match s.behind {
            Some(_) => 0,
            None => ahead(s.end),
        };
        let mut end = up(at + len + more, if more < BIG { STEP } else { BIG });
        if self.exact.load(Ordering::Acquire) {
            end = up(at + len, GRAIN);
        }
        if let Err(e) = self.reserve(s.end, end) {
            // No room for the step ahead is not no room for the file.
            if !no_room_for(&e) {
                return Err(e);
            }
            end = up(at + len, GRAIN);
            self.reserve(s.end, end)?;
        }
        self.growths.fetch_add(1, Ordering::Relaxed);
        s.space.give(s.end, end - s.end);
        s.end = end;
        let at = s
            .space
            .take(len, align)
            .expect("the data file was made longer for this");
        Ok(at)
    }

    /// A file at `loc` given room for `want` bytes where it stands: what is
    /// free behind it, or, where that runs to the data file's end and falls
    /// short, or the file ends there, the data file made longer by the
    /// rest, and nothing moves. A file that ended short of the data file's
    /// end by less than it asked for was moved, its bytes copied, with
    /// nothing behind it. `false` where another file is in the way. Where
    /// `ahead`, the data file is made longer by whole steps, and otherwise
    /// by what is asked for alone.
    fn widen(&self, s: &mut Inner, loc: Loc, want: u64, ahead: bool) -> Result<bool> {
        let more = want - loc.cap;
        let tail = loc.base + loc.cap;
        if !s.space.take_at(tail, more) {
            if tail + s.space.run_at(tail) != s.end {
                return Ok(false);
            }
            #[cfg(test)]
            if ahead && self.no_room_ahead.load(Ordering::Relaxed) {
                return Err(Error::from_raw_os_error(libc::ENOSPC));
            }
            let to = match ahead {
                true => up(tail + more, if more < BIG { STEP } else { BIG }),
                false => tail + more,
            };
            self.reserve(s.end, to)?;
            self.growths.fetch_add(1, Ordering::Relaxed);
            s.space.give(s.end, to - s.end);
            s.end = to;
            let took = s.space.take_at(tail, more);
            debug_assert!(took, "the data file was made longer for this");
        }
        self.grown.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// The data file's blocks from `from` to `to` reserved and its length
    /// `to`: `fallocate` on Linux, which reserves and writes nothing, so a
    /// device with no room refuses here and not at a page's writeback, the
    /// file then as long as it was; the
    /// length alone elsewhere, and where the call is refused for any reason
    /// but room or a device's failure: a filesystem or a filter of the
    /// process's that has no such call says so in one of many ways, and a
    /// store that took its writes is not refused for it.
    ///
    /// Room new in this life needs no look at its pages (`still_held`): no
    /// file has been written there. What one leaves is looked at as the
    /// file is let go, where no sync covered it (`looked`).
    fn reserve(&self, from: u64, to: u64) -> Result<()> {
        self.range(to)?;
        if self.no_room.load(Ordering::Acquire) != 0 {
            return Err(Error::from_raw_os_error(libc::ENOSPC));
        }
        #[cfg(test)]
        if to > self.most.load(Ordering::Relaxed) {
            return Err(Error::from_raw_os_error(libc::ENOSPC));
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let ask = |f: &OsFile| {
                #[cfg(test)]
                if let Some(code) = self.refused_asks.lock().unwrap().pop_front() {
                    f.set_len(to)?;
                    return Err(Error::from_raw_os_error(code));
                }
                // SAFETY: a reservation over a descriptor this owns, which
                // stands while it runs; no memory of ours is read or written.
                let rc = unsafe {
                    libc::fallocate(
                        f.as_raw_fd(),
                        0,
                        from as libc::off_t,
                        (to - from) as libc::off_t,
                    )
                };
                if rc == 0 {
                    Ok(())
                } else {
                    Err(Error::last_os_error())
                }
            };
            // Asked again where a signal of the process's cut it short: a
            // refusal here is a seal's or a merge's failure.
            let done = self.file.with(|f| {
                Ok(loop {
                    match ask(f) {
                        Err(e) if e.kind() == ErrorKind::Interrupted => {}
                        r => break r,
                    }
                })
            })?;
            let Err(e) = done else {
                return Ok(());
            };
            if no_room_for(&e) || crate::error::raw_code(&e) == Some(libc::EIO) {
                // ext4 keeps what it took before it refused, which is every
                // free block of the device; nothing lives past `from`. The
                // refusal is the answer whether or not the cut is made.
                let _ = self.file.with(|f| f.set_len(from));
                return Err(e);
            }
        }
        let _ = from;
        self.file.with(|f| f.set_len(to))
    }

    /// A range a file held given back. Free at once where no manifest
    /// listed it; else waiting for a later manifest to be durable.
    fn release(&self, s: &mut Inner, gone: Gone) {
        if gone.len != 0 {
            s.dropping.push(gone);
        }
    }

    /// Whether what `e` wrote may not be on the device: no sync has covered
    /// its last write, or a sync of the data file failed in this life. A
    /// kernel tells a failure once to each description open then, so one
    /// opened after it answers `Ok` over pages that were lost.
    fn unsure(&self, e: &Ext) -> bool {
        self.refused.load(Ordering::Acquire) || !self.is_durable(e)
    }

    /// The room `gone` lists (`Inner::dropping`, taken out under the
    /// lock by the caller that let it go) given back: its pages dropped
    /// from the page cache, with the table's lock not held, and then the
    /// range free, or waiting where a manifest on the device may still
    /// name it.
    ///
    /// A file of its own that is unlinked leaves the page cache at once.
    /// Room in the data file that a merge retired does not: its pages
    /// are the file's still, written once and read by nobody, which is
    /// how the kernel ranks the segments and form files written since,
    /// so under a bound a reclaim took those with them. At ten million
    /// keys under 1.25 GiB the scan pass after the lag sweep's full
    /// rewrite refaulted 110 thousand pages where a store of files
    /// refaulted 25, took nine thousand major faults where that store
    /// took none, and ran at a third of its rate, with the burst before
    /// it a quarter faster for the frees it no longer made. The range is
    /// dropped before it can be given to another file: a drop made after
    /// would take the new file's pages.
    ///
    /// A page still dirty is started on its way to the device and stays
    /// (`POSIX_FADV_DONTNEED`), which are only those of a file nothing
    /// synced: its room is free once the look at it is done (`looked`).
    fn dropped(&self, gone: Vec<Gone>) {
        if gone.is_empty() {
            return;
        }
        for g in &gone {
            self.forget(g.at, g.len);
        }
        let mut look = Vec::new();
        let mut s = self.s();
        for g in gone {
            if g.named != 0 && g.named >= s.durable {
                s.waiting.push(g);
            } else {
                s.freed(g, &mut look);
            }
        }
        drop(s);
        self.looked(look);
    }

    /// The room `look`, let go by files no sync is known to have covered,
    /// made free once the page cache holds nothing of it (`still_held`,
    /// which says what a page left there does to the next file). What is
    /// dirty is written back and waited for, by whoever let the file go and
    /// with the table's lock not held; what stays is zeroed where it lies,
    /// and where the filesystem will not, held for this life.
    fn looked(&self, look: Vec<(u64, u64)>) {
        // A killed table gives no room, and the bytes may be another's.
        if look.is_empty() || self.dead.load(Ordering::Acquire) {
            return;
        }
        let mut space = Space::default();
        for &(at, len) in &look {
            space.give(at, len);
        }
        let mut held = self.still_held(&look);
        for &(at, len) in &held {
            let was = space.take_at(at, len);
            debug_assert!(was, "a range held was let go");
        }
        held.retain(|&(at, len)| {
            let zeroed = self.zeroed(at, len);
            if zeroed {
                space.give(at, len);
            }
            !zeroed
        });
        let mut s = self.s();
        for (at, len) in space.free {
            s.give(at, len);
        }
        s.held.append(&mut held);
    }

    /// The data file's pages over `[at, at + len)` dropped from the page
    /// cache, where the platform has the advice.
    fn forget(&self, at: u64, len: u64) {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // An advice over a descriptor this owns, which stands while it
            // runs, and none where a kill has closed it.
            let _ = self.file.with(|f| {
                // SAFETY: no memory of ours is read or written.
                unsafe {
                    libc::posix_fadvise(
                        f.as_raw_fd(),
                        at as libc::off_t,
                        len as libc::off_t,
                        libc::POSIX_FADV_DONTNEED,
                    );
                }
                Ok(())
            });
        }
        let _ = at;
        self.forgotten.fetch_add(len, Ordering::Relaxed);
    }

    /// The manifest of sequence `seq` is on the device, and with it every
    /// one before it is replaced: the ranges that only those listed are
    /// free.
    pub(crate) fn durable(&self, seq: u64) {
        let mut look = Vec::new();
        let mut s = self.s();
        if seq <= s.durable {
            return;
        }
        s.durable = seq;
        let mut i = 0;
        while i < s.waiting.len() {
            if s.waiting[i].named < seq {
                let g = s.waiting.swap_remove(i);
                s.freed(g, &mut look);
            } else {
                i += 1;
            }
        }
        drop(s);
        self.looked(look);
    }

    /// The store this table was of taken away as a process's death takes
    /// one, for a test that emulates a crash and opens the store again in
    /// the same process (`Db::crash`): from here nothing is written
    /// through this table's handles, and no write of theirs is in flight.
    /// A dead process's threads write nothing after it; a store forgotten
    /// in a live one leaves its merges running, and in a file a store of
    /// its own they would write into room the store opened after it has
    /// given to something else.
    pub(crate) fn kill(&self) {
        self.dead.store(true, Ordering::Release);
        let files: Vec<Arc<Ext>> = self.s().names.values().cloned().collect();
        for e in files {
            // A write holds its file's lock for reading across the call:
            // taken for writing, none is in flight.
            drop(e.loc.write().unwrap_or_else(|e| e.into_inner()));
        }
        // And the table's own description of the data file closed, as a
        // dead process's is: the crash returns only once nothing of its
        // store runs, and nothing reads through a killed table after it.
        self.file.close();
    }

    // ------------------------------------------------------ the names --

    /// The file under `name`, counted as in use before the table's lock is
    /// let go: its room cannot be given back between the look and the use.
    fn using(self: &Arc<One>, name: &str) -> Option<Using> {
        let s = self.s();
        let e = s.names.get(name)?.clone();
        e.users.fetch_add(1, Ordering::AcqRel);
        Some(Using {
            one: self.clone(),
            ext: e,
        })
    }

    /// Whether `name` is a file of the table.
    pub(crate) fn holds(&self, name: &str) -> bool {
        self.s().names.contains_key(name)
    }

    /// The table's names.
    pub(crate) fn names(&self) -> Vec<String> {
        self.s().names.keys().cloned().collect()
    }

    /// A test's: whether no sync is known to cover the file's last write
    /// (`unsure`).
    #[cfg(all(test, feature = "cipher", target_os = "linux"))]
    pub(crate) fn unsynced(&self, name: &str) -> bool {
        self.s().names.get(name).is_some_and(|e| self.unsure(e))
    }

    /// A file's length, where the table has it.
    pub(crate) fn len(&self, name: &str) -> Option<u64> {
        self.s().names.get(name).map(|e| e.len())
    }

    /// The bytes of the file under `name`, read from the data file: a
    /// test's, which reads a store's files by their names (`Db::one_read`).
    /// Under the table's lock, so no move of the file is in flight.
    #[cfg(feature = "testing")]
    pub(crate) fn bytes(&self, name: &str) -> Option<Vec<u8>> {
        let s = self.s();
        let e = s.names.get(name)?;
        let mut out = vec![0u8; e.len() as usize];
        self.file
            .with(|f| f.read_exact_at(&mut out, e.loc().base))
            .ok()?;
        Some(out)
    }

    /// Where the file under `name` stands in the data file and how long
    /// it is: a test's, to cut or change its bytes as a crash would.
    #[cfg(feature = "testing")]
    pub(crate) fn place(&self, name: &str) -> Option<(u64, u64)> {
        let s = self.s();
        let e = s.names.get(name)?;
        Some((e.loc().base, e.len()))
    }

    /// One name less on `e`, and its room given back where that was the
    /// last thing holding it.
    fn unname(&self, s: &mut Inner, e: &Arc<Ext>) {
        e.names.fetch_sub(1, Ordering::AcqRel);
        self.let_go(s, e);
    }

    /// `e`'s room given back if nothing holds it: no name, no handle, no
    /// mapping.
    fn let_go(&self, s: &mut Inner, e: &Ext) {
        if e.names.load(Ordering::Acquire) != 0 || e.users.load(Ordering::Acquire) != 0 {
            return;
        }
        let mut loc = e.loc.write().unwrap_or_else(|e| e.into_inner());
        let (at, len) = (loc.base, loc.cap);
        loc.cap = 0;
        drop(loc);
        let gone = Gone {
            named: e.named.load(Ordering::Acquire),
            at,
            len,
            unsure: self.unsure(e),
        };
        self.release(s, gone);
    }

    /// A new file under `name`, of no bytes and no room yet, open to be
    /// written; a file that had the name loses it.
    pub(crate) fn make(self: &Arc<One>, name: &str) -> Result<ExtFile> {
        let e = Arc::new(Ext::new());
        e.names.store(1, Ordering::Release);
        e.users.store(1, Ordering::Release);
        let u = Using {
            one: self.clone(),
            ext: e.clone(),
        };
        let gone = {
            let mut s = self.s();
            if let Some(old) = s.names.insert(name.to_string(), e) {
                self.unname(&mut s, &old);
            }
            std::mem::take(&mut s.dropping)
        };
        self.dropped(gone);
        ExtFile::over(u, true)
    }

    /// The file under `name` opened: to be read, or with `write` to be
    /// written where its caller says, cut nowhere. `None` where it is no
    /// file of the table.
    pub(crate) fn reopen(self: &Arc<One>, name: &str, write: bool) -> Option<Result<ExtFile>> {
        Some(ExtFile::over(self.using(name)?, write))
    }

    /// The bytes the file under `name` is to hold, said before its first
    /// write, for its room (`vault::expect`).
    pub(crate) fn expect(&self, name: &str, bytes: u64) {
        if let Some(e) = self.s().names.get(name) {
            e.expect.store(bytes, Ordering::Release);
        }
    }

    /// `e`'s bytes as they stand ride the next sync of the data file
    /// (`ExtFile::ride`): the writes it has had, and the syncs begun so
    /// far, one begun after which covers them.
    fn rides(&self, e: &Ext) {
        let w = e.wrote.load(Ordering::Acquire);
        *lock(&e.rode) = (w + 1, self.sync_begun.load(Ordering::Acquire));
        self.news.fetch_add(1, Ordering::AcqRel);
    }

    /// A count that moves whenever a file of the table rides, is synced
    /// or is given a name (`rename`, `link`): what the segment work reads
    /// to know whether a file a manifest could list has come since it last
    /// looked (`owed`). A name counts because the look asks after files by
    /// the names their segments give them, and an index rides under its
    /// temp name: one that looked between the ride and the rename found no
    /// file under the name it asked after.
    pub(crate) fn news(&self) -> u64 {
        self.news.load(Ordering::Acquire)
    }

    /// Of `with`, the files beside the store's segments, what no manifest
    /// has listed: whether any is covered by a sync, which the next
    /// manifest lists, and whether any rode and waits for one.
    pub(crate) fn owed(&self, with: &[String]) -> (bool, bool) {
        let s = self.s();
        let (mut list, mut sync) = (false, false);
        for name in with {
            let Some(e) = s.names.get(name) else {
                continue;
            };
            if e.named.load(Ordering::Acquire) != 0 {
                continue;
            }
            if self.is_durable(e) {
                list = true;
            } else if lock(&e.rode).0 == e.wrote.load(Ordering::Acquire) + 1 {
                sync = true;
            }
        }
        (list, sync)
    }

    /// The data file synced through the table's own description, for the
    /// files that rode and that no sync of a file's own has come to cover
    /// (`ExtFile::ride`). A segment is covered by its own handle's sync
    /// alone (`ExtFile::sync`), which answers its writes' errors. A failure
    /// here is one of the store's files as any other: the kernel tells it
    /// to no description opened after.
    pub(crate) fn sync(&self) -> Result<()> {
        super::vault::door_waits("syncs the data file");
        let b = self.sync_begun.fetch_add(1, Ordering::AcqRel) + 1;
        self.failed_sync(FAIL_TABLE)
            .and_then(|()| self.file.with(|f| f.sync_data()))
            .inspect_err(|_| self.refused.store(true, Ordering::Release))
            .map_err(|e| super::vault::said(super::vault::sync_failed(e), "syncing", &self.path))?;
        self.sync_done.fetch_max(b, Ordering::AcqRel);
        self.news.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// The test's failed sync, where one of `how` is asked for
    /// (`fail_sync`): taken once, by the first such sync.
    #[inline]
    fn failed_sync(&self, how: u8) -> Result<()> {
        if self.fail_sync.load(Ordering::Relaxed) == how
            && self
                .fail_sync
                .compare_exchange(how, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            // Left on the data file as a real failure leaves it, for every
            // other description of it to hear at its next sync (`marks`).
            self.marks.fetch_add(1, Ordering::AcqRel);
            return Err(Error::other("injected: the data file's fdatasync failed"));
        }
        Ok(())
    }

    /// A test's: how many syncs of a file's own description have failed
    /// for a mark another description's failure left (`marks`).
    #[cfg(test)]
    pub(crate) fn heard(&self) -> u64 {
        self.hearings.load(Ordering::Acquire)
    }

    /// A test's: `h` run inside each sync of a file's own handle, where
    /// `mid_sync` runs it (`ExtFile::sync`); `None` takes it off.
    #[cfg(test)]
    pub(crate) fn hook_mid_sync(&self, h: Option<Arc<dyn Fn() + Send + Sync>>) {
        *lock(&self.mid_sync) = h;
    }

    /// A test's: the next sync of the data file through a file's own handle
    /// (`own`) or through the table's fails (`fail_sync`).
    #[cfg(feature = "testing")]
    pub(crate) fn fail_next_sync(&self, own: bool) {
        let how = if own { FAIL_OWN } else { FAIL_TABLE };
        self.fail_sync.store(how, Ordering::Release);
    }

    /// A test's: whether the failed sync asked for is still to be taken.
    #[cfg(feature = "testing")]
    pub(crate) fn sync_fault_pending(&self) -> bool {
        self.fail_sync.load(Ordering::Acquire) != 0
    }

    /// A test's: the data file is made longer by nothing while `on`
    /// (`no_room`), and with `all` no file is given room at all.
    #[cfg(feature = "testing")]
    pub(crate) fn refuse_growth(&self, on: bool, all: bool) {
        let v = match (on, all) {
            (false, _) => 0,
            (true, false) => NO_GROWTH,
            (true, true) => NO_ROOM,
        };
        self.no_room.store(v, Ordering::Release);
    }

    /// The test's refusal of any room (`no_room`, `NO_ROOM`).
    #[inline]
    fn no_room_at_all(&self) -> Result<()> {
        if self.no_room.load(Ordering::Relaxed) == NO_ROOM {
            return Err(Error::from_raw_os_error(libc::ENOSPC));
        }
        Ok(())
    }

    /// `b` made a name of the file `a` names, which loses that name: a
    /// rename. A file that had `b` loses it. `None` where `a` is no file
    /// of the table.
    pub(crate) fn rename(&self, a: &str, b: &str) -> Option<()> {
        let gone = {
            let mut s = self.s();
            let e = s.names.remove(a)?;
            if let Some(old) = s.names.insert(b.to_string(), e) {
                self.unname(&mut s, &old);
            }
            std::mem::take(&mut s.dropping)
        };
        self.dropped(gone);
        self.news.fetch_add(1, Ordering::AcqRel);
        Some(())
    }

    /// `b` made a second name of the file `a` names: a hard link, refused
    /// as one is where `b` is a name already. `None` where `a` is no file
    /// of the table.
    pub(crate) fn link(&self, a: &str, b: &str) -> Option<Result<()>> {
        let mut s = self.s();
        let e = s.names.get(a)?.clone();
        if s.names.contains_key(b) {
            return Some(Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("{b} is a file of the store already"),
            )));
        }
        e.names.fetch_add(1, Ordering::AcqRel);
        s.names.insert(b.to_string(), e);
        self.news.fetch_add(1, Ordering::AcqRel);
        Some(Ok(()))
    }

    /// The name `name` taken off its file, whose room is given back once
    /// nothing else holds it. `None` where it is no file of the table.
    pub(crate) fn remove(&self, name: &str) -> Option<()> {
        let gone = {
            let mut s = self.s();
            let e = s.names.remove(name)?;
            self.unname(&mut s, &e);
            std::mem::take(&mut s.dropping)
        };
        self.dropped(gone);
        Some(())
    }

    /// The file under `name` mapped for reading, as a file of its own is
    /// mapped: its bytes at its offset, through an open of the data file
    /// of the mapping's own, so the kernel's readahead over it is its own.
    /// A file that has been mapped is never moved, and its room is held
    /// for as long as the mapping stands.
    pub(crate) fn map(self: &Arc<One>, name: &str) -> Option<Result<MmapBytes>> {
        Some(self.using(name)?.map())
    }

    /// The file under `name` mapped as its bytes alone, for a reader that
    /// keeps the mapping itself and reads it by offsets of its own -- the
    /// cache of a store under a cipher, whose envelopes are files here
    /// (`pager::Back`): the mapping, what holds the file's room for as long
    /// as the reader keeps it, and where in the data file the file begins.
    /// `None` where it is no file of the table.
    #[cfg(feature = "cipher")]
    #[allow(clippy::type_complexity)]
    pub(crate) fn map_held(
        self: &Arc<One>,
        name: &str,
    ) -> Option<Result<(memmap2::Mmap, Box<dyn std::any::Any + Send + Sync>, u64)>> {
        let u = self.using(name)?;
        Some(u.map_raw().map(|(m, hold, at)| {
            let hold: Box<dyn std::any::Any + Send + Sync> = Box::new(hold);
            (m, hold, at)
        }))
    }

    /// The data file's path, for an advice by a descriptor of the caller's
    /// own over a range of it.
    #[cfg(feature = "cipher")]
    pub(crate) fn data_path(&self) -> &Path {
        &self.path
    }

    /// Whether `name`'s bytes are what a manifest listed for it: its first
    /// page under the checksum the manifest carried, and the error of a page
    /// that could not be read. `None` where it is no file of the table.
    pub(crate) fn on_device(&self, name: &str) -> Option<Result<bool>> {
        let e = self.s().names.get(name)?.clone();
        let want = match *lock(&e.head) {
            Head::Sum(want) => Some(want),
            Head::Page(_) | Head::Unread => None,
        };
        Some(match want {
            Some(want) => match self.head_of(&e) {
                // The data file ends before the page does.
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
                got => got.map(|got| got == want),
            },
            None => Ok(true),
        })
    }

    /// Whether the data file still holds a file at the place a slot lists
    /// `row` for, whichever slot the table was made of: its first page under
    /// the checksum the row carries. A page that could not be read is no
    /// answer, and counts as there.
    pub(crate) fn row_stands(&self, (_, base, len, head): &Row) -> bool {
        if !within(*base, *len, self.s().end) {
            return false;
        }
        self.head_at(*base, *len).map_or(true, |sum| sum == *head)
    }

    /// The checksum a file's first page is listed under: the format's.
    fn head_sum(page: &[u8]) -> u32 {
        crate::block::crc32(page)
    }

    /// The checksum of a file's first page as the data file holds it.
    fn head_of(&self, e: &Ext) -> Result<u32> {
        self.head_at(e.loc().base, e.len())
    }

    /// `head_of` for a file of `len` bytes at `base`.
    fn head_at(&self, base: u64, len: u64) -> Result<u32> {
        let n = len.min(GRAIN) as usize;
        let mut page = vec![0u8; n];
        #[cfg(test)]
        if self.fail_head.swap(false, Ordering::Relaxed) {
            return Err(Error::from_raw_os_error(libc::EIO));
        }
        self.file.with(|f| f.read_exact_at(&mut page, base))?;
        Ok(One::head_sum(&page))
    }

    /// Whether a sync has covered `e`'s last write: its own, or for one
    /// that rode, a sync of the data file begun after the ride.
    fn is_durable(&self, e: &Ext) -> bool {
        let w = e.wrote.load(Ordering::Acquire) + 1;
        if e.covered.load(Ordering::Acquire) == w {
            return true;
        }
        let (rode, at) = *lock(&e.rode);
        rode == w && self.sync_done.load(Ordering::Acquire) > at
    }

    // --------------------------------------------------- the manifest --

    /// What the manifest of sequence `seq` carries behind its own bytes:
    /// the place of each of `segs` the table holds, and of each of `with`
    /// -- the files beside them, which a store regenerates -- that a sync
    /// has covered. A segment the table holds and no sync has covered is
    /// refused: a manifest names only what the device holds.
    pub(crate) fn image(&self, seq: u64, segs: &[String], with: &[String]) -> Result<Vec<u8>> {
        let s = self.s();
        let mut rows: Vec<(&str, Arc<Ext>)> = Vec::new();
        for name in segs {
            if let Some(e) = s.names.get(name) {
                if !self.is_durable(e) {
                    return Err(bad(format!(
                        "a manifest would name {name}, whose bytes no sync has covered"
                    )));
                }
                rows.push((name, e.clone()));
            }
        }
        for name in with {
            if let Some(e) = s.names.get(name) {
                if self.is_durable(e) {
                    rows.push((name, e.clone()));
                }
            }
        }
        let mut body = Vec::new();
        body.extend_from_slice(&s.end.to_le_bytes());
        body.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for (name, e) in &rows {
            let loc = e.loc();
            // From the writes that made the page (`Head`), and read back
            // only where those are not the page any more.
            let head = {
                let mut h = lock(&e.head);
                let c = match &mut *h {
                    Head::Sum(c) => *c,
                    Head::Page(v) => {
                        // A page and no more, whatever the writes were: a
                        // write piece is a megabyte, kept a file at a time.
                        debug_assert!(v.len() <= GRAIN as usize, "{}", v.len());
                        v.resize(e.len().min(GRAIN) as usize, 0);
                        One::head_sum(v)
                    }
                    Head::Unread => {
                        self.head_reads.fetch_add(1, Ordering::Relaxed);
                        self.head_of(e)?
                    }
                };
                *h = Head::Sum(c);
                c
            };
            body.extend_from_slice(&(name.len() as u32).to_le_bytes());
            body.extend_from_slice(name.as_bytes());
            body.extend_from_slice(&loc.base.to_le_bytes());
            body.extend_from_slice(&e.len().to_le_bytes());
            body.extend_from_slice(&head.to_le_bytes());
            e.named.fetch_max(seq, Ordering::AcqRel);
        }
        let mut out = Vec::with_capacity(body.len() + 16);
        out.extend_from_slice(SECTION_WIDE);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&One::section_crc(seq, &body).to_le_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// A section's checksum: over the manifest's sequence and the body, so
    /// a section is its manifest's alone. A slot is written in place and
    /// a write torn between the manifest and its section leaves the
    /// manifest of one publish before the section of an earlier one, each
    /// whole under a checksum of its own bytes.
    fn section_crc(seq: u64, body: &[u8]) -> u32 {
        crate::block::crc32_resume(crate::block::crc32(&seq.to_le_bytes()), body)
    }

    /// The table the section of the manifest of sequence `seq` lists,
    /// parsed and checked: each file's name, offset, length and first
    /// page's checksum.
    pub(crate) fn parse(seq: u64, section: &[u8]) -> Result<Vec<Row>> {
        let torn = || bad("a manifest's table of extents is torn");
        if section.len() < 16 || (&section[..8] != SECTION && &section[..8] != SECTION_WIDE) {
            return Err(torn());
        }
        let wide = &section[..8] == SECTION_WIDE;
        let n = u32::from_le_bytes(section[8..12].try_into().unwrap()) as usize;
        let crc = u32::from_le_bytes(section[12..16].try_into().unwrap());
        let body = section.get(16..16 + n).ok_or_else(torn)?;
        if One::section_crc(seq, body) != crc {
            return Err(torn());
        }
        let mut at = 12;
        let count = u32::from_le_bytes(body.get(8..12).ok_or_else(torn)?.try_into().unwrap());
        // A row is its name's length and the twenty bytes below at the
        // least: a count past what the body holds sizes nothing.
        let mut rows = Vec::with_capacity((count as usize).min(body.len() / 22));
        for _ in 0..count {
            let l = if wide {
                let w = body.get(at..at + 4).ok_or_else(torn)?;
                at += 4;
                u32::from_le_bytes(w.try_into().unwrap()) as usize
            } else {
                let w = body.get(at..at + 2).ok_or_else(torn)?;
                at += 2;
                u16::from_le_bytes(w.try_into().unwrap()) as usize
            };
            let name = std::str::from_utf8(body.get(at..at + l).ok_or_else(torn)?)
                .map_err(|_| torn())?
                .to_string();
            // The table's names are joined to the store's directory for a
            // file the table does not hold (`vault::behind`), so a name with
            // a separator or a `..` would name a file above or beside the
            // store. The names the writer puts here are each a plain file;
            // one that is not, in a body under a CRC anyone with the
            // directory can recompute, is a torn table, not a file.
            if !super::vault::plain_name(&name) {
                return Err(torn());
            }
            at += l;
            let f = body.get(at..at + 20).ok_or_else(torn)?;
            at += 20;
            rows.push((
                name,
                u64::from_le_bytes(f[..8].try_into().unwrap()),
                u64::from_le_bytes(f[8..16].try_into().unwrap()),
                u32::from_le_bytes(f[16..20].try_into().unwrap()),
            ));
        }
        Ok(rows)
    }

    /// A test's: the section `wide` of the manifest of sequence `seq` as a
    /// version-3 manifest's was written, each name under a two-byte length
    /// (`SECTION`), to make the store a release before this one left.
    #[cfg(test)]
    pub(crate) fn narrowed(seq: u64, wide: &[u8]) -> Vec<u8> {
        assert_eq!(&wide[..8], SECTION_WIDE);
        let n = u32::from_le_bytes(wide[8..12].try_into().unwrap()) as usize;
        let body = &wide[16..16 + n];
        let count = u32::from_le_bytes(body[8..12].try_into().unwrap());
        let mut out_body = body[..12].to_vec();
        let mut at = 12;
        for _ in 0..count {
            let l = u32::from_le_bytes(body[at..at + 4].try_into().unwrap()) as usize;
            out_body.extend_from_slice(&u16::try_from(l).unwrap().to_le_bytes());
            out_body.extend_from_slice(&body[at + 4..at + 4 + l + 20]);
            at += 4 + l + 20;
        }
        let mut out = SECTION.to_vec();
        out.extend_from_slice(&(out_body.len() as u32).to_le_bytes());
        out.extend_from_slice(&One::section_crc(seq, &out_body).to_le_bytes());
        out.extend_from_slice(&out_body);
        out
    }

    /// Whether a section's head stands at the front of `buf`.
    pub(crate) fn is_section(buf: &[u8]) -> bool {
        buf.len() >= 16 && (&buf[..8] == SECTION || &buf[..8] == SECTION_WIDE)
    }

    /// The bytes of a section at the front of `buf`, for a reader that
    /// finds it behind a manifest.
    pub(crate) fn section_len(buf: &[u8]) -> Option<usize> {
        if !One::is_section(buf) {
            return None;
        }
        let n = u32::from_le_bytes(buf[8..12].try_into().unwrap()) as usize;
        (buf.len() >= 16 + n).then_some(16 + n)
    }

    /// The table made what the manifest of sequence `seq` listed, at an
    /// open, before any file of it is opened: every row a file, durable
    /// and named by that manifest, and every byte past the head that no
    /// row holds free, or kept where a handle of an earlier open may read
    /// it (`Behind`). Refused where two rows overlap or one lies outside
    /// the data file, which is a manifest that is not this file's.
    ///
    /// `other` is what the slot not taken lists. Of the free room, what
    /// neither slot names is taken from the page cache first, and what stays
    /// there is given to no file (`still_held`). What the other names was
    /// written and synced before a slot named it, and is left as it is.
    pub(crate) fn adopt(&self, seq: u64, rows: &[Row], other: &[Row]) -> Result<()> {
        let mut s = self.s();
        let end = s.end;
        let mut space = Space::default();
        space.give(HEAD, end - HEAD);
        let mut names: HashMap<String, Arc<Ext>> = HashMap::new();
        let mut by_place: HashMap<u64, Arc<Ext>> = HashMap::new();
        for (name, base, len, head) in rows {
            let outside = || {
                bad(format!(
                    "the manifest's place for {name} is outside the data file or another file's"
                ))
            };
            // Held to the file before it is rounded up, which a length near
            // the largest number would wrap in.
            if base.checked_add(*len).is_none_or(|e| e > end) {
                return Err(outside());
            }
            let cap = up(*len, GRAIN);
            // Two names of one file: a link, listed under each.
            if let Some(e) = by_place.get(base) {
                if e.len() != *len {
                    return Err(bad(format!(
                        "the manifest's place for {name} is another file's"
                    )));
                }
                e.names.fetch_add(1, Ordering::AcqRel);
                names.insert(name.clone(), e.clone());
                continue;
            }
            if !within(*base, *len, end) || (cap != 0 && !space.take_at(*base, cap)) {
                return Err(bad(format!(
                    "the manifest's place for {name} is outside the data file or another file's"
                )));
            }
            let e = Arc::new(Ext::new());
            *e.loc.write().unwrap_or_else(|e| e.into_inner()) = Loc { base: *base, cap };
            e.len.store(*len, Ordering::Release);
            e.covered.store(1, Ordering::Release);
            e.named.store(seq, Ordering::Release);
            e.names.store(1, Ordering::Release);
            *lock(&e.head) = Head::Sum(*head);
            if cap != 0 {
                by_place.insert(*base, e.clone());
            }
            names.insert(name.clone(), e);
        }
        // The other slot's places held to the data file as the taken one's
        // are. One that is not in it says that no place of that slot is to
        // be believed, and so which free room it names is not known: none
        // of the room is given out or written in this life.
        if !other.iter().all(|r| within(r.1, r.2, end)) {
            space = Space::default();
        }
        s.names = names;
        s.behind = None;
        s.space = Space::default();
        s.held.clear();
        let named = other.iter().filter(|r| within(r.1, r.2, end));
        let named: Vec<_> = named.map(|r| (r.1, up(r.2, GRAIN))).collect();
        // What a handle of an earlier open may read is not looked at, nor
        // zeroed, before the handle has gone (`room`): its pages are that
        // handle's to have in the cache.
        if !self.alone() {
            let to = self.ranged(end);
            let mut kept = Space::default();
            for (at, n) in std::mem::take(&mut space).free {
                let below = to.saturating_sub(at).min(n);
                kept.give(at, below);
                space.give(at + below, n - below);
            }
            s.behind = Some(Behind {
                end: to,
                kept,
                named: named.clone(),
            });
        }
        let look = unnamed(&space, named);
        self.free_but_held(&mut s, space, &look);
        s.waiting.clear();
        s.durable = seq;
        Ok(())
    }

    /// The room of `space` made free, but for what the page cache still
    /// holds of the ranges `look` in it, which is held.
    fn free_but_held(&self, s: &mut Inner, mut space: Space, look: &[(u64, u64)]) {
        for (at, len) in self.still_held(look) {
            let free = space.take_at(at, len);
            debug_assert!(free, "a range held was free");
            s.held.push((at, len));
        }
        for (at, n) in space.free {
            s.space.give(at, n);
        }
    }

    /// What the page cache holds of `free`, ranges no slot names, once it
    /// has been asked for them back.
    ///
    /// A life whose device refused a write left the pages of it there,
    /// clean. ext4 keeps a block whose first write failed marked unwritten
    /// while its page counts as mapped: a file written over that page and
    /// synced with an `Ok` read as zeroes once the page went. So the pages
    /// are dropped before any file is given their room, and a drop, which
    /// skips a page another process has mapped and says nothing, is believed
    /// only by the kernel's count after it (`mincore`). Pages a killed
    /// process left dirty are written back and the drop asked again.
    ///
    /// Where the count cannot be made the range is taken as held. A
    /// filesystem that is memory holds every page and has no write to fail.
    /// Nothing off Linux, which has neither the advice nor the count.
    #[cfg(target_os = "linux")]
    fn still_held(&self, free: &[(u64, u64)]) -> Vec<(u64, u64)> {
        let mut held: Vec<(u64, u64)> = Vec::new();
        let Ok(file) = super::vault::data_file(&self.path) else {
            return free.to_vec();
        };
        // Where the bytes are in memory every page stays, and says nothing
        // of a failed write.
        if self.path.parent().is_some_and(|d| file.over_memory(d)) {
            return held;
        }
        let parts = free
            .iter()
            .flat_map(|&(at, n)| (at..at + n).step_by(LOOK).map(move |a| (a, at + n - a)));
        for (at, left) in parts {
            let len = left.min(LOOK as u64);
            let (pages, failed) = file.let_go(at, len);
            if failed {
                // Told to this look alone, of what may be another file's
                // that rides.
                self.refused.store(true, Ordering::Release);
            }
            for (from, n) in unlet(pages.as_deref(), at, len) {
                match held.last_mut() {
                    Some((h, m)) if *h + *m == from => *m += n,
                    _ => held.push((from, n)),
                }
            }
        }
        held
    }

    #[cfg(not(target_os = "linux"))]
    fn still_held(&self, _: &[(u64, u64)]) -> Vec<(u64, u64)> {
        Vec::new()
    }

    /// The ranges `still_held` found zeroed where they lie, and free from
    /// here: the filesystem takes their pages itself, a mapped one too, and
    /// marks their blocks as none written, so that a file written there is
    /// written as on new room. Called once the open has replayed the log and
    /// opened every segment: one that refuses for either has changed no byte
    /// of the data file. A range the
    /// filesystem will not zero is given to no file in this life.
    pub(crate) fn zero_held(&self) {
        self.zero(&mut self.s());
    }

    fn zero(&self, s: &mut Inner) {
        for (at, len) in std::mem::take(&mut s.held) {
            match self.zeroed(at, len) {
                true => s.space.give(at, len),
                false => s.held.push((at, len)),
            }
        }
    }

    /// `[at, at + len)` of the data file zeroed by the filesystem, whether
    /// it did: its pages taken and its blocks marked as none written.
    #[cfg(target_os = "linux")]
    fn zeroed(&self, at: u64, len: u64) -> bool {
        use std::os::fd::AsRawFd;
        let zeroed = self.file.with(|f| {
            // SAFETY: a call over a descriptor this owns, which stands
            // while it runs; no memory of ours is read or written.
            Ok(unsafe {
                libc::fallocate(
                    f.as_raw_fd(),
                    libc::FALLOC_FL_ZERO_RANGE | libc::FALLOC_FL_KEEP_SIZE,
                    at as libc::off_t,
                    len as libc::off_t,
                )
            } == 0)
        });
        matches!(zeroed, Ok(true))
    }

    #[cfg(not(target_os = "linux"))]
    fn zeroed(&self, _: u64, _: u64) -> bool {
        false
    }

    /// The file under `name` copied to `to`, a file of its own, and
    /// synced: one file of a copy of the store. `None` where it is no file
    /// of the table.
    pub(crate) fn copy_out(self: &Arc<One>, name: &str, to: &Path) -> Option<Result<u64>> {
        self.copy_into(name, || OsFile::create_new(to))
    }

    /// `copy_out` into the file `made` makes once the table has one under
    /// `name`: a test's is one whose sync fails.
    fn copy_into(
        self: &Arc<One>,
        name: &str,
        made: impl FnOnce() -> Result<OsFile>,
    ) -> Option<Result<u64>> {
        let u = self.using(name)?;
        Some((|| {
            let h = ExtFile::over(u, false)?;
            let out = made()?;
            let mut buf = vec![0u8; 1 << 20];
            let (mut at, len) = (0u64, h.len());
            while at < len {
                let n = ((len - at) as usize).min(buf.len());
                h.read_exact_at(&mut buf[..n], at)?;
                out.write_all_at(&buf[..n], at)?;
                at += n as u64;
            }
            out.sync_all().map_err(super::vault::sync_failed)?;
            Ok(len)
        })())
    }
}

/// A file of the table in use: by a handle or by a mapping. Its room is
/// not given back while one stands.
struct Using {
    one: Arc<One>,
    ext: Arc<Ext>,
}

impl Using {
    /// A second use of the same file: safe with no lock, since this one
    /// already keeps the count from nothing.
    fn again(&self) -> Using {
        self.ext.users.fetch_add(1, Ordering::AcqRel);
        Using {
            one: self.one.clone(),
            ext: self.ext.clone(),
        }
    }

    /// The file mapped for reading, the mapping holding a use of its own.
    fn map(&self) -> Result<MmapBytes> {
        let (m, hold, _) = self.map_raw()?;
        Ok(MmapBytes::from_map_held(m, Box::new(hold)))
    }

    /// The file's bytes mapped, the use that holds its room for as long as
    /// the mapping stands, and where in the data file they begin.
    fn map_raw(&self) -> Result<(memmap2::Mmap, Using, u64)> {
        let hold = self.again();
        let loc = {
            // Under the file's own lock, so a move in flight is over
            // before the mapping is said to stand.
            let loc = hold.ext.loc.write().unwrap_or_else(|e| e.into_inner());
            hold.ext.mapped.store(true, Ordering::Release);
            *loc
        };
        let len = hold.ext.len() as usize;
        // Through an open of the data file of the mapping's own, closed
        // once the mapping stands, as a file of its own is mapped. The
        // kernel keeps its readahead window and its count of a mapping's
        // misses on the open file a mapping was made through, and stops
        // reading around a fault once that count passes a hundred: made
        // through the table's one open, every mapping of the store shared
        // both, a merge's and a build's misses counted against the scans
        // of every other file, where a store of files has them a segment.
        let own = store_open(OpenOptions::new().read(true), &hold.one.path)
            .map_err(|e| said_at(e, "opening", &hold.one.path))?;
        // SAFETY: the contract `MmapBytes::open` takes: the bytes mapped
        // are not cut under the mapping. The extent is held by `hold` for
        // the mapping's life, and nothing is written over a file once it
        // has its name.
        let m = unsafe {
            memmap2::MmapOptions::new()
                .offset(loc.base)
                .len(len)
                .map(&own)
        };
        Ok((super::vault::mapped(m)?, hold, loc.base))
    }
}

impl Drop for Using {
    fn drop(&mut self) {
        let gone = {
            let mut s = self.one.s();
            self.ext.users.fetch_sub(1, Ordering::AcqRel);
            self.one.let_go(&mut s, &self.ext);
            std::mem::take(&mut s.dropping)
        };
        self.one.dropped(gone);
    }
}

impl crate::bytes::MapHeld for Using {}

// ------------------------------------------------------------ a handle --

/// A file of the table open: what the door's file (`vault::File`) is for a
/// file kept here, each operation at an offset of the file's own, made
/// through a description of the data file of the handle's own.
pub(crate) struct ExtFile {
    u: Using,
    write: bool,
    /// The position a read or a write with none of its own goes to, shared
    /// with the handles cloned of this one as a descriptor's is.
    pos: Arc<AtomicU64>,
    os: OsFile,
    /// Each write is handed to the device as it lands (`hint_writes`).
    hint: AtomicBool,
    /// The last of a test's marks of a failed sync of the data file
    /// (`One::marks`) this handle's description has heard of: those
    /// standing at its open, which a description opened after an error is
    /// never told of, and each it has been told since. Shared with the
    /// handles cloned of this one, as the description is.
    heard: Arc<AtomicU64>,
}

impl Drop for ExtFile {
    fn drop(&mut self) {
        if !self.write {
            return;
        }
        let (one, e) = (&self.u.one, &self.u.ext);
        let mut s = one.s();
        let mut gone = Vec::new();
        if e.writers.fetch_sub(1, Ordering::AcqRel) == 1 {
            // The last writer: what it did not use goes back.
            let mut loc = e.loc.write().unwrap_or_else(|e| e.into_inner());
            let keep = up(e.len(), GRAIN);
            if keep < loc.cap {
                let (at, n) = (loc.base + keep, loc.cap - keep);
                loc.cap = keep;
                drop(loc);
                // Written, where a write failed or the file was cut.
                let unsure = e.tried.load(Ordering::Acquire) > keep && one.unsure(e);
                let tail = Gone {
                    named: 0,
                    at,
                    len: n,
                    unsure,
                };
                s.freed(tail, &mut gone);
            }
        }
        drop(s);
        one.looked(gone);
    }
}

/// `errno` set for a caller that reads it after a call answered -1
/// (`vault::File::pwritev`).
fn set_errno(e: &Error) {
    let n = crate::error::raw_code(e).unwrap_or(libc::EIO);
    // SAFETY: the thread's own errno.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = n;
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            *libc::__error() = n;
        }
    }
}

impl ExtFile {
    /// A handle over a use of a file: a description of the data file
    /// opened for it.
    fn over(u: Using, write: bool) -> Result<ExtFile> {
        let os = store_open(OpenOptions::new().read(true).write(write), &u.one.path)
            .map_err(|e| said_at(e, "opening", &u.one.path))?;
        if write {
            u.ext.writers.fetch_add(1, Ordering::AcqRel);
        }
        let heard = Arc::new(AtomicU64::new(u.one.marks.load(Ordering::Acquire)));
        Ok(ExtFile {
            u,
            write,
            pos: Arc::new(AtomicU64::new(0)),
            os,
            hint: AtomicBool::new(false),
            heard,
        })
    }

    /// Whether each write of this handle is handed to the device as it
    /// lands: what a segment's writer asks of a file of its own after
    /// each piece (`vault::File::hint_writes`).
    pub(crate) fn hint_writes(&self, on: bool) {
        self.hint.store(on, Ordering::Relaxed);
    }

    /// `[at, at + len)` of the data file started on its way to the
    /// device, waiting for nothing, where this handle hints its writes: a
    /// hint the sync that follows is shorter for, and nothing on an error.
    #[inline]
    fn hinted(&self, at: u64, len: u64) {
        #[cfg(target_os = "linux")]
        if len != 0 && self.hint.load(Ordering::Relaxed) {
            use std::os::fd::AsRawFd;
            // SAFETY: a writeback over a range of an open file; the call
            // reads and writes no memory of ours.
            let _ = unsafe {
                libc::sync_file_range(
                    self.os.as_raw_fd(),
                    at as libc::off64_t,
                    len as libc::off64_t,
                    libc::SYNC_FILE_RANGE_WRITE,
                )
            };
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (at, len);
    }

    /// The descriptor every operation of this handle is made through: a
    /// description of the data file of the handle's own, so a sync through
    /// it reads the errors of its own writes.
    pub(crate) fn description(&self) -> &OsFile {
        &self.os
    }

    /// The file's bytes.
    pub(crate) fn len(&self) -> u64 {
        self.u.ext.len()
    }

    /// A number that tells this file from every other a process has open:
    /// what an inode's number is to a file of its own.
    pub(crate) fn id(&self) -> u64 {
        Arc::as_ptr(&self.u.ext) as u64
    }

    /// A second handle on the same description, its position shared:
    /// `File::try_clone`.
    pub(crate) fn try_clone(&self) -> Result<ExtFile> {
        let os = self.os.try_clone()?;
        let u = self.u.again();
        if self.write {
            u.ext.writers.fetch_add(1, Ordering::AcqRel);
        }
        Ok(ExtFile {
            u,
            write: self.write,
            pos: self.pos.clone(),
            os,
            hint: AtomicBool::new(self.hint.load(Ordering::Relaxed)),
            heard: self.heard.clone(),
        })
    }

    /// Another description of the same file, read-only, its position its
    /// own (`vault::File::reopen`).
    pub(crate) fn reopen(&self) -> Result<ExtFile> {
        ExtFile::over(self.u.again(), false)
    }

    /// The data file's metadata, through this handle's description: the
    /// inode every file of the table is a part of, which a test's mark of
    /// a failed sync is kept by (`vault::mark_failed`).
    pub(crate) fn data_metadata(&self) -> Result<std::fs::Metadata> {
        self.os.metadata()
    }

    /// A test's: a sync of the data file through this handle's
    /// description failed in a real one's place (`vault::mark_failed`):
    /// the mark left for every other description, and this one told.
    #[cold]
    pub(crate) fn mark_failed(&self) {
        let m = self.u.one.marks.fetch_add(1, Ordering::AcqRel) + 1;
        self.heard.fetch_max(m, Ordering::AcqRel);
        self.u.one.refused.store(true, Ordering::Release);
    }

    /// The marks made since this description last heard, told once:
    /// the sync answers the failure a real error recorded on the data file
    /// would have answered it.
    #[cold]
    #[inline(never)]
    fn hear(&self, marks: u64) -> Result<()> {
        if self.heard.fetch_max(marks, Ordering::AcqRel) < marks {
            #[cfg(test)]
            self.u.one.hearings.fetch_add(1, Ordering::AcqRel);
            return Err(Error::other(
                "injected: the data file's fdatasync failed, heard through another \
                 description (a test's mark)",
            ));
        }
        Ok(())
    }

    /// Room for the file to reach `end`: nothing where it has it, else
    /// more where it stands if what follows is free or is the data file's
    /// end, else the file moved to room found for it, its bytes copied.
    #[cold]
    fn grow(&self, end: u64) -> Result<()> {
        let (one, e) = (&self.u.one, &self.u.ext);
        let mut s = one.s();
        // Under the table's lock, which a kill takes: a dead store is
        // given no room and moves nothing.
        if one.dead.load(Ordering::Acquire) {
            return Err(Error::other(
                "a write to a file of a store that is gone (Db::crash)",
            ));
        }
        let mut loc = e.loc.write().unwrap_or_else(|e| e.into_inner());
        if end <= loc.cap {
            return Ok(());
        }
        if loc.cap == 0 {
            // Its first room: what its writer said it will hold, or this
            // write.
            #[cfg(test)]
            let said = if one.tight.load(Ordering::Relaxed) {
                0
            } else {
                e.expect.load(Ordering::Acquire)
            };
            #[cfg(not(test))]
            let said = e.expect.load(Ordering::Acquire);
            // A device with no room for what was said may have it for the
            // write: the file grows from there as one past its room does.
            let need = up(end, GRAIN);
            let mut want = up(said.max(end), GRAIN);
            let before = s.end;
            let at = match one.room(&mut s, want, align_for(want)) {
                Err(e) if no_room_for(&e) && need < want => {
                    want = need;
                    one.room(&mut s, want, align_for(want))?
                }
                r => r?,
            };
            if at + want <= before {
                one.reused.fetch_add(1, Ordering::Relaxed);
            }
            *loc = Loc {
                base: at,
                cap: want,
            };
            return Ok(());
        }
        one.no_room_at_all()?;
        // Half as much again, a step at the least: a file that keeps
        // growing asks a few times a doubling. A device with no room for
        // that may have it for what the write asks.
        let need = up(end, GRAIN);
        let ahead = !one.exact.load(Ordering::Acquire);
        let mut want = match ahead {
            true => up(end.max(loc.cap + (loc.cap / 2).max(STEP)), GRAIN),
            false => need,
        };
        let mut full = None;
        match one.widen(&mut s, *loc, want, ahead) {
            Err(e) if no_room_for(&e) => {
                full = Some(e);
                want = need;
            }
            r => {
                if r? {
                    loc.cap = want;
                    return Ok(());
                }
            }
        }
        if full.is_some() {
            match one.widen(&mut s, *loc, want, false) {
                Err(e) if no_room_for(&e) => {}
                r => {
                    if r? {
                        loc.cap = want;
                        return Ok(());
                    }
                }
            }
        }
        if e.mapped.load(Ordering::Acquire) {
            return Err(full.unwrap_or_else(|| {
                Error::other("a file of the store was written past its room under a mapping of it")
            }));
        }
        let at = match one.room(&mut s, want, align_for(want)) {
            Err(e) if no_room_for(&e) && need < want => {
                want = need;
                one.room(&mut s, want, align_for(want))?
            }
            r => r?,
        };
        let len = e.len();
        let mut buf = vec![0u8; (1 << 20).min(len.max(1) as usize)];
        let mut done = 0u64;
        while done < len {
            let n = ((len - done) as usize).min(buf.len());
            let copied = one.file.with(|f| {
                #[cfg(test)]
                if one.fail_move.swap(false, Ordering::Relaxed) {
                    return Err(Error::from_raw_os_error(libc::EIO));
                }
                f.read_exact_at(&mut buf[..n], loc.base + done)?;
                f.write_all_at(&buf[..n], at + done)
            });
            if let Err(e) = copied {
                // The file stands where it stood, and the room found for it
                // is nobody's: no manifest listed it, and part of the copy
                // may be in it.
                let gone = Gone {
                    named: 0,
                    at,
                    len: want,
                    unsure: true,
                };
                drop(loc);
                drop(s);
                one.dropped(vec![gone]);
                return Err(e);
            }
            done += n as u64;
        }
        // The old room goes back as any file's does: free at once for a
        // file no manifest has listed, which a file being written is.
        let gone = Gone {
            named: e.named.load(Ordering::Acquire),
            at: loc.base,
            len: loc.cap,
            unsure: one.unsure(e),
        };
        one.release(&mut s, gone);
        *loc = Loc {
            base: at,
            cap: want,
        };
        one.moves.fetch_add(1, Ordering::Relaxed);
        let gone = std::mem::take(&mut s.dropping);
        drop(loc);
        drop(s);
        one.dropped(gone);
        Ok(())
    }

    /// A write that begins past the file's end leaves a gap, which in a
    /// file of its own reads as zeroes and here is whatever a file before
    /// it left: the gap is written with zeroes first.
    #[cold]
    fn fill(&self, from: u64, to: u64) -> Result<()> {
        let zeroes = vec![0u8; ((to - from) as usize).min(1 << 20)];
        let mut at = from;
        while at < to {
            let n = ((to - at) as usize).min(zeroes.len());
            let loc = self.placed()?;
            self.os.write_all_at(&zeroes[..n], loc.base + at)?;
            drop(loc);
            at += n as u64;
        }
        Ok(())
    }

    /// Before a write of `[at, end)`: the room, and the gap before it.
    #[inline]
    fn before_write(&self, at: u64, end: u64) -> Result<()> {
        self.u.ext.tried.fetch_max(end, Ordering::AcqRel);
        if end > self.u.ext.loc().cap {
            self.grow(end)?;
        }
        let len = self.u.ext.len();
        if at > len {
            self.fill(len, at)?;
        }
        Ok(())
    }

    /// Where the file stands, held for a write: the file is not moved
    /// under it, and a table that has been killed (`One::kill`) refuses
    /// here, under the lock its kill waits for, so no write of a dead
    /// store's is in flight once the kill has returned.
    #[inline]
    fn placed(&self) -> Result<std::sync::RwLockReadGuard<'_, Loc>> {
        let loc = self.u.ext.loc.read().unwrap_or_else(|e| e.into_inner());
        if self.u.one.dead.load(Ordering::Acquire) {
            return Err(Error::other(
                "a write to a file of a store that is gone (Db::crash)",
            ));
        }
        Ok(loc)
    }

    /// A write counted that failed, part of it in the file it may be: no
    /// sync before it covers the file.
    #[cold]
    fn failed_write(&self) {
        self.u.ext.wrote.fetch_add(1, Ordering::AcqRel);
    }

    #[inline]
    fn wrote(&self, end: u64) {
        self.u.ext.len.fetch_max(end, Ordering::AcqRel);
        self.u.ext.wrote.fetch_add(1, Ordering::AcqRel);
    }

    /// `FileExt::write_at`.
    pub(crate) fn write_at(&self, buf: &[u8], at: u64) -> Result<usize> {
        self.before_write(at, at + buf.len() as u64)?;
        let loc = self.placed()?;
        let n = self.os.write_at(buf, loc.base + at);
        if at < GRAIN {
            let n = n.as_ref().ok().copied();
            self.u.ext.head_wrote(at, n, std::iter::once(buf));
        }
        let n = n.inspect_err(|_| self.failed_write())?;
        self.hinted(loc.base + at, n as u64);
        drop(loc);
        self.wrote(at + n as u64);
        Ok(n)
    }

    /// `FileExt::write_all_at`.
    pub(crate) fn write_all_at(&self, buf: &[u8], at: u64) -> Result<()> {
        self.before_write(at, at + buf.len() as u64)?;
        let loc = self.placed()?;
        let done = self.os.write_all_at(buf, loc.base + at);
        if at < GRAIN {
            let n = done.is_ok().then_some(buf.len());
            self.u.ext.head_wrote(at, n, std::iter::once(buf));
        }
        done.inspect_err(|_| self.failed_write())?;
        self.hinted(loc.base + at, buf.len() as u64);
        drop(loc);
        self.wrote(at + buf.len() as u64);
        Ok(())
    }

    /// One `pwritev` of `iov` at `at`, as `vault::File::pwritev` answers
    /// it: the bytes written, or -1 with the error in `errno`.
    pub(crate) fn pwritev(&self, iov: &[std::io::IoSlice<'_>], at: u64) -> isize {
        use std::os::fd::AsRawFd;
        let iov = &iov[..iov.len().min(1024)];
        let total: u64 = iov.iter().map(|s| s.len() as u64).sum();
        if let Err(e) = self.before_write(at, at + total) {
            set_errno(&e);
            return -1;
        }
        let loc = match self.placed() {
            Ok(loc) => loc,
            Err(e) => {
                set_errno(&e);
                return -1;
            }
        };
        // SAFETY: `IoSlice` is ABI-compatible with `iovec` on unix, and
        // every slice it names is borrowed for the call.
        let n = unsafe {
            libc::pwritev(
                self.os.as_raw_fd(),
                iov.as_ptr() as *const libc::iovec,
                iov.len() as libc::c_int,
                (loc.base + at) as libc::off_t,
            )
        };
        if at < GRAIN && n != 0 {
            let n = usize::try_from(n).ok();
            self.u.ext.head_wrote(at, n, iov.iter().map(|s| &**s));
        }
        if n > 0 {
            self.hinted(loc.base + at, n as u64);
        }
        drop(loc);
        if n > 0 {
            self.wrote(at + n as u64);
        } else if n < 0 {
            self.failed_write();
        }
        n
    }

    /// `FileExt::read_at`, of the file's own bytes and none past them.
    pub(crate) fn read_at(&self, buf: &mut [u8], at: u64) -> Result<usize> {
        let len = self.u.ext.len();
        if at >= len {
            return Ok(0);
        }
        let n = buf.len().min((len - at) as usize);
        let loc = self.u.ext.loc.read().unwrap_or_else(|e| e.into_inner());
        self.os.read_at(&mut buf[..n], loc.base + at)
    }

    /// `FileExt::read_exact_at`.
    pub(crate) fn read_exact_at(&self, mut buf: &mut [u8], mut at: u64) -> Result<()> {
        while !buf.is_empty() {
            match self.read_at(buf, at)? {
                0 => {
                    return Err(Error::new(
                        ErrorKind::UnexpectedEof,
                        "failed to fill whole buffer",
                    ))
                }
                n => {
                    buf = &mut buf[n..];
                    at += n as u64;
                }
            }
        }
        Ok(())
    }

    /// A read at the handle's position, which moves past it.
    pub(crate) fn read(&self, buf: &mut [u8]) -> Result<usize> {
        let at = self.pos.load(Ordering::Acquire);
        let n = self.read_at(buf, at)?;
        self.pos.store(at + n as u64, Ordering::Release);
        Ok(n)
    }

    /// A write at the handle's position, which moves past it.
    pub(crate) fn write(&self, buf: &[u8]) -> Result<usize> {
        let at = self.pos.load(Ordering::Acquire);
        let n = self.write_at(buf, at)?;
        self.pos.store(at + n as u64, Ordering::Release);
        Ok(n)
    }

    /// `Seek::seek`.
    pub(crate) fn seek(&self, to: std::io::SeekFrom) -> Result<u64> {
        let at = match to {
            std::io::SeekFrom::Start(n) => Some(n),
            std::io::SeekFrom::End(d) => self.u.ext.len().checked_add_signed(d),
            std::io::SeekFrom::Current(d) => self.pos.load(Ordering::Acquire).checked_add_signed(d),
        }
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "a seek before a file's start"))?;
        self.pos.store(at, Ordering::Release);
        Ok(at)
    }

    /// `File::set_len`: cut, or made longer with zeroes.
    pub(crate) fn set_len(&self, len: u64) -> Result<()> {
        let now = self.u.ext.len();
        if len > now {
            self.before_write(len, len)?;
        }
        if len != now && len.min(now) < GRAIN {
            self.u.ext.head_cut(len);
        }
        self.u.ext.len.store(len, Ordering::Release);
        self.u.ext.wrote.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// The file's range `[at, at + len)` as the data file's, a length of
    /// nothing reaching the file's end and nothing past its room: what an
    /// advice or a writeback over a file of the table is made over, since
    /// a length of nothing handed to the kernel would reach the end of the
    /// data file, through every other file. Linux's alone, as those calls
    /// are (`vault::File::advise`, `sync_range`).
    #[cfg(target_os = "linux")]
    pub(crate) fn range(&self, at: u64, len: u64) -> (u64, u64) {
        let loc = self.u.ext.loc();
        let end = up(self.u.ext.len(), GRAIN).min(loc.cap);
        let at = at.min(end);
        let n = if len == 0 {
            end - at
        } else {
            len.min(end - at)
        };
        (loc.base + at, n)
    }

    /// The file made durable: `File::sync_data` and `File::sync_all`. A
    /// sync of the data file through this handle's own description, which
    /// answers the errors of this file's writes, and after which a
    /// manifest may name the file. Every file of the store that rode
    /// (`ride`) before it began is durable with it, while no sync of the
    /// data file has failed.
    pub(crate) fn sync(&self) -> Result<()> {
        self.synced()
            .inspect_err(|_| self.u.one.refused.store(true, Ordering::Release))
    }

    fn synced(&self) -> Result<()> {
        let w = self.u.ext.wrote.load(Ordering::Acquire);
        let b = self.u.one.sync_begun.fetch_add(1, Ordering::AcqRel) + 1;
        #[cfg(test)]
        {
            let h = lock(&self.u.one.mid_sync).clone();
            if let Some(h) = h {
                h();
            }
        }
        if let Err(e) = self.u.one.failed_sync(FAIL_OWN) {
            // Told to this description as it is made, with every mark
            // before it.
            let m = self.u.one.marks.load(Ordering::Acquire);
            self.heard.fetch_max(m, Ordering::AcqRel);
            return Err(e);
        }
        self.os.sync_data()?;
        let marks = self.u.one.marks.load(Ordering::Acquire);
        if marks != 0 {
            self.hear(marks)?;
        }
        // Not once a sync has failed: this description may be one the
        // failure was not told to, and the files that rode wait for the
        // table's sync, which is.
        if !self.u.one.refused.load(Ordering::Acquire) {
            self.u.one.sync_done.fetch_max(b, Ordering::AcqRel);
        }
        self.u.ext.covered.fetch_max(w + 1, Ordering::AcqRel);
        self.u.one.news.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// The file's bytes are all written and it asks for no sync of its
    /// own: it is durable with the next sync of any file of the store,
    /// which is a sync of the data file. For a file a store regenerates,
    /// written beside one whose sync follows.
    pub(crate) fn ride(&self) {
        self.u.one.rides(&self.u.ext);
    }

    /// The file mapped whole, as `One::map` maps it by its name.
    pub(crate) fn map(&self) -> Result<MmapBytes> {
        self.u.map()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytes::Bytes;

    fn scratch(name: &str) -> PathBuf {
        let d = crate::scratch::path(&format!("one-{name}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn bytes(n: usize, salt: u64) -> Vec<u8> {
        let mut s = 0x1234_5678_9abc_def0u64 ^ salt;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect()
    }

    /// A file written under `name`, synced, its writer closed.
    fn put(one: &Arc<One>, name: &str, data: &[u8]) {
        let f = one.make(name).unwrap();
        f.write_all_at(data, 0).unwrap();
        f.sync().unwrap();
    }

    fn read(one: &Arc<One>, name: &str) -> Vec<u8> {
        let f = one.reopen(name, false).unwrap().unwrap();
        let mut out = vec![0u8; f.len() as usize];
        f.read_exact_at(&mut out, 0).unwrap();
        out
    }

    /// Files placed and given back in any order: every ask for a page's
    /// alignment, and every one of `BIG`, takes the place a walk of the free
    /// ranges from the lowest finds, a smaller file asking for more takes
    /// one that is aligned, and the ranges by length are the ranges by
    /// offset.
    #[test]
    fn a_place_searched_for_is_the_one_a_walk_finds() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut s = Space::default();
        s.give(HEAD, 64 * BIG);
        let mut held: Vec<(u64, u64)> = Vec::new();
        let (mut none, mut aligned) = (0, 0);
        for _ in 0..20_000 {
            let len = match next(20) {
                0 => BIG + next(3) * GRAIN,
                _ => GRAIN * (1 + next(12)),
            };
            let align = [GRAIN, align_for(len)][next(2) as usize];
            let walked = s.free.iter().find_map(|(&off, &n)| {
                let at = up(off, align);
                (at + len <= off + n).then_some(at)
            });
            let got = s.take(len, align);
            if align == GRAIN || len >= BIG {
                assert_eq!(got, walked, "{len} at {align}");
            }
            if let Some(at) = got {
                assert!(at.is_multiple_of(align));
                aligned += u64::from(align > GRAIN);
                held.push((at, len));
            }
            none += u64::from(got.is_none());
            while held.len() > 1500 || (!held.is_empty() && next(3) == 0) {
                let (at, len) = held.swap_remove(next(held.len() as u64) as usize);
                s.give(at, len);
            }
            let of_len = |&n: &u64| s.by_len.get(&n).map_or(0, BTreeSet::len);
            let lens: BTreeSet<u64> = s.free.values().copied().collect();
            assert!(lens.iter().eq(s.by_len.keys()));
            assert_eq!(lens.iter().map(of_len).sum::<usize>(), s.free.len());
            assert!(s.free.iter().all(|(o, n)| s.by_len[n].contains(o)));
        }
        assert!(none > 0 && aligned > 0, "the premise: {none} {aligned}");
    }

    /// What finding a place costs does not grow with the free ranges too
    /// small for it.
    #[test]
    fn a_place_is_found_without_a_look_at_every_hole() {
        let looks = |holes: u64| {
            let mut s = Space::default();
            for i in 0..holes {
                s.give(HEAD + i * 16 * GRAIN, GRAIN * (1 + i % 4));
            }
            s.give(HEAD + holes * 16 * GRAIN, 1000 * 8 * GRAIN);
            for _ in 0..1000 {
                assert!(s.take(8 * GRAIN, GRAIN).is_some());
            }
            s.looked
        };
        assert_eq!(looks(1_000), 1000);
        assert_eq!(looks(2_000), 1000);

        // Ranges of one length, the last alone lying well: a file of `BIG`
        // goes there, and a smaller one looks at the lowest and no further.
        let mut s = Space::default();
        for i in 0..8 {
            s.give(HEAD + (2 * i + 1) * 2 * BIG + GRAIN * u64::from(i < 7), BIG);
        }
        assert_eq!(s.take(BIG, BIG), Some(HEAD + 30 * BIG));
        assert_eq!(std::mem::take(&mut s.looked), 8);
        assert_eq!(s.take(BIG - GRAIN, BIG), None);
        assert_eq!(s.looked, 1);
    }

    #[test]
    fn space_is_taken_low_first_and_joined_when_given_back() {
        let mut s = Space::default();
        s.give(1 << 20, 16 << 20);
        let a = s.take(4096, 4096).unwrap();
        let b = s.take(2 << 20, BIG).unwrap();
        let c = s.take(4096, 4096).unwrap();
        assert_eq!(a, 1 << 20);
        assert_eq!(b, 2 << 20, "a big file at a big file's alignment");
        assert_eq!(c, (1 << 20) + 4096, "the gap before it is used");
        s.give(a, 4096);
        s.give(c, 4096);
        s.give(b, 2 << 20);
        assert_eq!(
            s.free.len(),
            1,
            "given back, the ranges are one: {:?}",
            s.free
        );
        assert_eq!(s.bytes(), 16 << 20);
        assert!(s.take(17 << 20, 4096).is_none());
        assert!(s.take_at(5 << 20, 1 << 20));
        assert!(!s.take_at(5 << 20, 1 << 20), "taken once");
        assert!(!s.take_at(16 << 20, 2 << 20), "past the end");
        assert_eq!(s.bytes(), 15 << 20);
    }

    #[test]
    fn a_file_reads_back_under_each_of_its_names_and_through_a_mapping() {
        let d = scratch("names");
        let one = One::create(&d).unwrap();
        let data = bytes(300_000, 1);
        put(&one, "seal-1.tmp", &data);
        assert!(one.holds("seal-1.tmp"));
        one.rename("seal-1.tmp", "pcs-1.sup").unwrap();
        assert!(!one.holds("seal-1.tmp"));
        one.link("pcs-1.sup", "par-1.sup").unwrap().unwrap();
        assert!(one.link("pcs-1.sup", "par-1.sup").unwrap().is_err());
        assert_eq!(read(&one, "pcs-1.sup"), data);
        assert_eq!(read(&one, "par-1.sup"), data);
        let m = one.map("par-1.sup").unwrap().unwrap();
        assert_eq!(m.len(), data.len() as u64);
        assert_eq!(m.slice_at(0, data.len()).unwrap(), &data[..]);
        assert_eq!(one.len("pcs-1.sup"), Some(data.len() as u64));
        assert!(one.rename("nothing", "x").is_none());
        assert!(one.remove("nothing").is_none());
        assert_eq!(one.counts().files, 1, "two names, one file");
        // Both names gone and the mapping still reads: its room is held.
        one.remove("pcs-1.sup").unwrap();
        one.remove("par-1.sup").unwrap();
        let held = one.counts();
        assert_eq!(held.files, 0);
        put(&one, "seal-2.tmp", &bytes(300_000, 2));
        assert_eq!(m.slice_at(0, data.len()).unwrap(), &data[..]);
        drop(m);
        assert!(
            one.counts().free + 400_000 > held.free,
            "the room came back with the mapping"
        );
    }

    /// The resident pages of the data file over `[at, at + len)`.
    #[cfg(target_os = "linux")]
    fn resident(one: &One, at: u64, len: u64) -> usize {
        // SAFETY: a read-only mapping nothing is read through, and a
        // vector with a byte for every page of the range asked of.
        unsafe {
            let m = one
                .file
                .with(|f| {
                    memmap2::MmapOptions::new()
                        .offset(at)
                        .len(len as usize)
                        .map(f)
                })
                .unwrap();
            let mut v = vec![0u8; (len as usize).div_ceil(4096)];
            let rc = libc::mincore(
                m.as_ptr() as *mut libc::c_void,
                m.len(),
                v.as_mut_ptr().cast(),
            );
            assert_eq!(rc, 0, "mincore");
            v.iter().filter(|b| **b & 1 != 0).count()
        }
    }

    /// A file's pages leave the page cache where its room is given back,
    /// as an unlinked file's do, and before the room is another file's.
    #[cfg(target_os = "linux")]
    #[test]
    fn room_given_back_leaves_the_page_cache() {
        let d = scratch("forget");
        let one = One::create(&d).unwrap();
        let data = bytes(2 << 20, 9);
        let f = one.make("seal-1.tmp").unwrap();
        f.write_all_at(&data, 0).unwrap();
        // Written back, so the pages are clean: a dirty page is started
        // on its way and stays.
        f.sync().unwrap();
        drop(f);
        let (at, len) = one.place("seal-1.tmp").unwrap();
        assert_eq!(len, 2 << 20);
        assert!(
            resident(&one, at, len) > 256,
            "the file's pages are in the cache while it stands: {}",
            resident(&one, at, len)
        );
        // A mapping holds the room past the name, and the pages with it.
        let m = one.map("seal-1.tmp").unwrap().unwrap();
        one.remove("seal-1.tmp").unwrap();
        assert_eq!(one.counts().forgotten, 0, "held by the mapping");
        assert!(resident(&one, at, len) > 256);
        let free = one.counts().free;
        drop(m);
        let c = one.counts();
        assert_eq!(c.forgotten, 2 << 20, "{c:?}");
        assert_eq!(c.free, free + (2 << 20), "and the room is free: {c:?}");
        assert_eq!(
            resident(&one, at, len),
            0,
            "its pages are gone from the cache"
        );
    }

    /// Room a file leaves in this life is another's once the page cache
    /// holds nothing of it, where what was written there was not synced: a
    /// page something maps, which no drop takes, is zeroed where it lies.
    /// Each way a file leaves room: its name taken off after its sync
    /// failed, or before any was asked, a cut's tail, a move and a move that
    /// failed. A synced file's room is given back as it is, its bytes with
    /// it, until a sync of the data file has failed.
    #[cfg(target_os = "linux")]
    #[test]
    fn room_no_sync_covered_is_free_once_its_pages_are_gone() {
        let len = 1u64 << 20;
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum How {
            Synced,
            SyncedThenAnotherFailed,
            SyncFailed,
            Unsynced,
            Cut,
            Moved,
            MoveFailed,
        }
        use How::*;
        let all = [
            Synced,
            SyncedThenAnotherFailed,
            SyncFailed,
            Unsynced,
            Cut,
            Moved,
            MoveFailed,
        ];
        for (mapped, how) in all.iter().flat_map(|h| [(true, *h), (false, *h)]) {
            let tag = format!("{how:?} mapped {mapped}");
            let d = scratch("no-sync");
            let one = One::create(&d).unwrap();
            one.tight.store(true, Ordering::Relaxed);
            let f = one.make("seal-1.tmp").unwrap();
            f.write_all_at(&bytes(len as usize, 1), 0).unwrap();
            let (at, _) = one.place("seal-1.tmp").unwrap();
            // Behind it, so that it cannot grow where it stands.
            put(&one, "seal-2.tmp", &bytes(len as usize, 2));
            let whole = one.counts().end;
            let file = OsFile::open(d.join(NAME)).unwrap();
            // SAFETY: a file of the test's own, not cut while it is mapped.
            let m = mapped.then(|| unsafe { memmap2::Mmap::map(&file) }.unwrap());
            if let Some(m) = &m {
                let read = m.chunks(4096).map(|p| u64::from(p[0])).sum::<u64>();
                assert!(read > 0, "premise: every page is mapped");
            }
            // The room left, and what was in it.
            let mut left = (at, len);
            match how {
                Synced => {
                    f.sync().unwrap();
                    drop(f);
                    one.remove("seal-1.tmp").unwrap();
                }
                SyncedThenAnotherFailed => {
                    f.sync().unwrap();
                    drop(f);
                    let g = one.make("zpg-1.zpg").unwrap();
                    g.write_all_at(&[1; 100], 0).unwrap();
                    one.fail_sync.store(FAIL_OWN, Ordering::Release);
                    g.sync().unwrap_err();
                    one.remove("seal-1.tmp").unwrap();
                }
                SyncFailed => {
                    one.fail_sync.store(FAIL_OWN, Ordering::Release);
                    f.sync().unwrap_err();
                    drop(f);
                    one.remove("seal-1.tmp").unwrap();
                }
                Unsynced => {
                    drop(f);
                    one.remove("seal-1.tmp").unwrap();
                }
                Cut => {
                    f.set_len(len / 2).unwrap();
                    drop(f);
                    left = (at + len / 2, len / 2);
                }
                Moved => {
                    f.write_all_at(&[1; 100], len).unwrap();
                    assert_eq!(one.counts().moves, 1, "{tag}: premise");
                }
                MoveFailed => {
                    // The room the move found is past the second file.
                    left = (at + 2 * len, len);
                    let g = OsFile::options().write(true).open(d.join(NAME)).unwrap();
                    g.write_all_at(&bytes(len as usize, 3), left.0).unwrap();
                    one.fail_move.store(true, Ordering::Relaxed);
                    f.write_all_at(&[1; 100], len).unwrap_err();
                }
            }
            let (from, n) = left;
            assert!(from + n <= whole, "{tag}: premise: it was in the file");
            assert_eq!(one.s().held, [], "{tag}");
            let pages = resident(&one, from, n);
            let mut now = vec![0u8; n as usize];
            file.read_exact_at(&mut now, from).unwrap();
            let zeroes = now.iter().all(|&b| b == 0);
            if how == Synced {
                assert_eq!(pages > 0, mapped, "{tag}: asked for and no more");
                assert!(!zeroes, "{tag}: its bytes were changed");
            } else {
                assert_eq!(pages, 0, "{tag}: pages stayed");
                // Unmapped, a page may be of a folio that reaches past the
                // room, which no drop of the room takes either.
                assert!(zeroes || !mapped, "{tag}: no drop takes a mapped page");
            }
            assert!(one.s().space.take_at(from, n), "{tag}: the room is free");
        }
    }

    /// Room no sync covered that a manifest on the device may still name is
    /// left as it is, and looked at once a later one is durable. A table that
    /// was killed looks at nothing: the bytes are the next open's.
    #[cfg(target_os = "linux")]
    #[test]
    fn room_a_manifest_names_is_looked_at_once_it_no_longer_does() {
        let d = scratch("no-sync-named");
        let len = 1u64 << 20;
        for killed in [false, true] {
            let one = One::create(&d).unwrap();
            let data = bytes(len as usize, 1);
            put(&one, "seg-1.sup", &data);
            let (at, _) = one.place("seg-1.sup").unwrap();
            one.image(1, &["seg-1.sup".to_string()], &[]).unwrap();
            one.durable(1);
            // Written again behind the listing: the last write is no sync's.
            let f = one.reopen("seg-1.sup", true).unwrap().unwrap();
            f.write_all_at(&data[..100], 0).unwrap();
            let file = OsFile::open(d.join(NAME)).unwrap();
            // SAFETY: a file of the test's own, not cut while it is mapped.
            let m = unsafe { memmap2::Mmap::map(&file) }.unwrap();
            let is = || {
                let mut b = vec![0u8; len as usize];
                file.read_exact_at(&mut b, at).unwrap();
                b
            };
            assert_eq!(m[at as usize..][..len as usize], data, "premise: mapped");
            if killed {
                one.kill();
            }
            drop(f);
            one.remove("seg-1.sup").unwrap();
            assert_eq!(one.counts().waiting, len, "named by the slot");
            assert_eq!(is(), data, "a slot names these bytes");
            assert!(!one.s().space.take_at(at, GRAIN));
            one.durable(2);
            assert_eq!(one.counts().waiting, 0);
            assert_eq!(is() == data, killed, "killed {killed}");
            assert_eq!(one.s().space.take_at(at, len), !killed);
            assert_eq!(one.s().held, [], "killed {killed}: not asked after");
        }
    }

    /// A write that fails after a file's sync may have reached it in part:
    /// the sync covers the file no longer, whichever call failed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_write_that_fails_is_covered_by_no_sync_before_it() {
        let d = scratch("write-fails");
        let one = One::create(&d).unwrap();
        // Bytes the kernel cannot read: the write answers EFAULT.
        // SAFETY: a mapping of the test's own that gives no access.
        let none = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(none, libc::MAP_FAILED);
        // SAFETY: mapped for the test's life, and handed to the kernel alone.
        let bad = unsafe { std::slice::from_raw_parts(none.cast::<u8>(), 4096) };
        let f = one.make("seal-1.tmp").unwrap();
        f.write_all_at(&bytes(9000, 1), 0).unwrap();
        let writes: [&dyn Fn() -> bool; 3] = [
            &|| f.write_at(bad, 4096).is_err(),
            &|| f.write_all_at(bad, 4096).is_err(),
            &|| f.pwritev(&[std::io::IoSlice::new(bad)], 4096) < 0,
        ];
        for (i, fails) in writes.iter().enumerate() {
            f.sync().unwrap();
            assert!(!one.unsure(&f.u.ext), "{i}: premise: synced");
            assert!(fails(), "{i}: premise: the write fails");
            assert!(one.unsure(&f.u.ext), "{i}");
        }
        // SAFETY: the mapping made above, which nothing reads after.
        unsafe { libc::munmap(none, 4096) };
    }

    /// Room a handle of an earlier open may still read is not looked at as a
    /// file of this life lets it go: it is kept with the rest, which is
    /// looked at once the handle has gone (`One::room`).
    #[test]
    fn room_an_earlier_handle_may_read_is_kept_as_it_is() {
        let d = scratch("no-sync-behind");
        let one = One::create(&d).unwrap();
        let data = bytes(1 << 20, 1);
        let f = one.make("seg-1.sup").unwrap();
        f.write_all_at(&data, 0).unwrap();
        drop(f);
        let (at, len) = one.place("seg-1.sup").unwrap();
        let file = OsFile::open(d.join(NAME)).unwrap();
        // SAFETY: a file of the test's own, not cut while it is mapped.
        let m = unsafe { memmap2::Mmap::map(&file) }.unwrap();
        assert_eq!(m[at as usize..][..len as usize], data, "premise: mapped");
        one.s().behind = Some(Behind {
            end: at + len,
            kept: Space::default(),
            named: Vec::new(),
        });
        one.remove("seg-1.sup").unwrap();
        assert_eq!(m[at as usize..][..len as usize], data, "its bytes stand");
        let s = one.s();
        assert_eq!(s.behind.as_ref().unwrap().kept.bytes(), len);
        assert_eq!(s.space.run_at(at), 0, "and the room is no file's");
    }

    /// Once a sync of the data file has failed, a sync through another
    /// description covers its own file and none that rode: it may have been
    /// opened after the failure, and is then not told of it. The table's is.
    #[test]
    fn a_file_that_rode_beside_a_failed_sync_waits_for_the_tables() {
        for (fails, seam) in [(false, false), (true, false), (true, true)] {
            let d = scratch("rode-failed");
            let one = One::create(&d).unwrap();
            let ord = one.make("ord-1.oidx").unwrap();
            ord.write_all_at(&bytes(5000, 1), 0).unwrap();
            ord.ride();
            if fails {
                let z = one.make("zpg-1.zpg").unwrap();
                z.write_all_at(&bytes(5000, 2), 0).unwrap();
                if seam {
                    // A test's failure in a real one's place says the same.
                    z.mark_failed();
                } else {
                    one.fail_sync.store(FAIL_OWN, Ordering::Release);
                    z.sync().unwrap_err();
                }
            }
            put(&one, "seg-1.sup", &bytes(5000, 3));
            let (segs, with) = (["seg-1.sup".to_string()], ["ord-1.oidx".to_string()]);
            let listed = |seq| One::parse(seq, &one.image(seq, &segs, &with).unwrap());
            assert_eq!(one.owed(&with), (!fails, fails));
            assert_eq!(listed(1).unwrap().len(), if fails { 1 } else { 2 });
            one.sync().unwrap();
            assert_eq!(listed(2).unwrap().len(), 2, "the table's covers it");
            // And one of the table's that fails says as much, alone.
            ord.write_all_at(&[1], 0).unwrap();
            ord.ride();
            one.fail_sync.store(FAIL_TABLE, Ordering::Release);
            one.sync().unwrap_err();
            put(&one, "seg-2.sup", &bytes(5000, 4));
            assert_eq!(listed(3).unwrap().len(), 1);
        }
    }

    /// Free room whose pages another process holds mapped is given to no
    /// file until it has been zeroed: at the table's making nothing of the
    /// data file changes, what the slot not taken names is no part of it,
    /// and after the zeroing the room is free and reads as never written.
    #[cfg(target_os = "linux")]
    #[test]
    fn free_room_something_maps_is_given_to_no_file_until_it_is_zeroed() {
        let d = scratch("still-held");
        let len = 1u64 << 20;
        let names = ["seg-1.sup", "seg-2.sup", "seg-3.sup"];
        let one = One::create(&d).unwrap();
        for (i, n) in names.iter().enumerate() {
            put(&one, n, &bytes(len as usize, i as u64 + 1));
        }
        one.sync().unwrap();
        let at = names.map(|n| one.place(n).unwrap().0);
        drop(one);
        let row = |i: usize| {
            let head = One::head_sum(&bytes(len as usize, i as u64 + 1)[..GRAIN as usize]);
            (names[i].to_string(), at[i], len, head)
        };
        let path = d.join(NAME);
        let whole = || std::fs::read(&path).unwrap();
        let was = whole();
        let f = OsFile::open(&path).unwrap();
        // SAFETY: a file of the test's own, not cut while it is mapped.
        let m = unsafe { memmap2::Mmap::map(&f) }.unwrap();
        assert_eq!(m[..], was[..], "premise: every page is mapped");
        let one = One::open(&d).unwrap();
        // The slot taken names the first file, the other the second, and
        // neither the third.
        one.adopt(3, &[row(0)], &[row(1)]).unwrap();
        let within = |held: &[(u64, u64)], i: usize| {
            let (a, b) = (at[i], at[i] + len);
            held.iter()
                .map(|&(h, n)| (h + n).min(b).saturating_sub(h.max(a)))
                .sum::<u64>()
        };
        let held = one.s().held.clone();
        assert_eq!([0, 1, 2].map(|i| within(&held, i)), [0, 0, len], "{held:?}");
        assert_eq!(whole(), was, "the table made changes no byte");
        assert!(
            !one.s().space.take_at(at[2], GRAIN),
            "the room is no file's"
        );
        one.zero_held();
        let mut want = was;
        for (h, n) in held {
            want[h as usize..(h + n) as usize].fill(0);
        }
        assert_eq!(whole(), want, "the room held alone is zeroed");
        assert!(one.s().held.is_empty());
        assert!(one.s().space.take_at(at[2], len), "and is free");
    }

    /// A place of the slot not taken that is not in the data file, one near
    /// the largest number among them: which free room that slot names is
    /// not known, so none of it is given out, held to be zeroed, or changed.
    #[test]
    fn a_place_the_other_slot_has_outside_the_file_leaves_the_free_room_alone() {
        let d = scratch("other-outside");
        let one = One::create(&d).unwrap();
        for (i, n) in ["seg-1.sup", "seg-2.sup"].iter().enumerate() {
            put(&one, n, &bytes(1 << 20, i as u64 + 1));
        }
        one.sync().unwrap();
        let (at, len) = one.place("seg-2.sup").unwrap();
        let end = one.counts().end;
        drop(one);
        let path = d.join(NAME);
        let was = std::fs::read(&path).unwrap();
        let top = u64::MAX / GRAIN * GRAIN;
        let outside = [
            (top, GRAIN),
            (top, u64::MAX),
            (end, GRAIN),
            (end - GRAIN, 2 * GRAIN),
            (at, u64::MAX),
            (at + 1, GRAIN),
            (0, GRAIN),
        ];
        for (base, n) in outside {
            let one = One::open(&d).unwrap();
            let rows = [("a".into(), at, len, 0), ("b".into(), base, n, 0)];
            one.adopt(3, &[], &rows).unwrap();
            assert_eq!(one.counts().free, 0, "{base} {n}: room is given out");
            assert_eq!(one.s().held, [], "{base} {n}");
            one.zero_held();
            put(&one, "seg-3.sup", &bytes(70_000, 9));
            let (new, _) = one.place("seg-3.sup").unwrap();
            assert!(new >= end, "{base} {n}: placed at {new} of {end}");
            drop(one);
            let now = std::fs::read(&path).unwrap();
            assert!(now[..was.len()] == was, "{base} {n}: a byte changed");
            // As long as it was, for the next.
            let f = OsFile::options().write(true).open(&path).unwrap();
            f.set_len(end).unwrap();
        }
    }

    /// Room whose pages the kernel would not count is held whole, and of
    /// room it counted the pages still there alone, cut to the room.
    #[test]
    #[cfg(target_os = "linux")]
    fn room_whose_pages_are_not_counted_is_held() {
        let p = crate::bytes::os_page_size() as u64;
        assert_eq!(unlet(None, 3 * p, 4 * p), [(3 * p, 4 * p)]);
        assert_eq!(unlet(Some(&[0; 4]), 3 * p, 4 * p), []);
        // The other bits of a count's byte say nothing of the page.
        assert_eq!(
            unlet(Some(&[1, 2, 3, 0]), 3 * p, 4 * p),
            [(3 * p, p), (5 * p, p)]
        );
        // Room that begins and ends within a page.
        assert_eq!(
            unlet(Some(&[1, 0, 1]), 3 * p + 8, 2 * p),
            [(3 * p + 8, p - 8), (5 * p, 8)]
        );
    }

    /// Pages a process killed before their sync left dirty are given back
    /// with the clean ones, and none is taken for held.
    #[cfg(target_os = "linux")]
    #[test]
    fn free_room_a_killed_process_left_dirty_is_given_back() {
        let d = scratch("held-dirty");
        let one = One::create(&d).unwrap();
        let f = one.make("seg-1.sup").unwrap();
        f.write_all_at(&bytes(4 << 20, 5), 0).unwrap();
        drop(f);
        let (at, len) = one.place("seg-1.sup").unwrap();
        assert!(resident(&one, at, len) > 512, "premise: its pages stand");
        drop(one);
        let one = One::open(&d).unwrap();
        one.adopt(3, &[], &[]).unwrap();
        assert_eq!(one.s().held, []);
        assert_eq!(resident(&one, at, len), 0);
    }

    /// What neither slot names of the free room: less every range the other
    /// names, whichever way the two lie over each other.
    #[test]
    fn the_room_neither_slot_names_is_the_free_room_less_the_others() {
        let mut space = Space::default();
        for (at, len) in [(10, 10), (30, 10), (50, 10), (70, 10)] {
            space.give(at, len);
        }
        let named = vec![(72, 3), (5, 7), (16, 20), (30, 2), (55, 20)];
        assert_eq!(unnamed(&space, named), [(12, 4), (36, 4), (50, 5), (75, 5)]);
        assert_eq!(unnamed(&space, vec![]).len(), 4);
    }

    #[test]
    fn a_writer_grows_where_it_stands_and_is_moved_where_it_cannot() {
        let d = scratch("grow");
        let one = One::create(&d).unwrap();
        one.tight.store(true, Ordering::Relaxed);
        let a = bytes(3 << 20, 3);
        let f = one.make("seal-1.tmp").unwrap();
        // A megabyte at a time: the room given at the first write is the
        // first write's, and each one after asks for more.
        for (i, piece) in a.chunks(1 << 20).enumerate() {
            f.write_all_at(piece, (i as u64) << 20).unwrap();
            if i == 0 {
                // Another file lands right behind the first's room.
                put(&one, "ord-1.oidx", &bytes(8192, 4));
            }
        }
        let c = one.counts();
        assert!(c.moves >= 1, "the file behind it forced a move: {c:?}");
        f.sync().unwrap();
        drop(f);
        assert_eq!(read(&one, "seal-1.tmp"), a, "its bytes moved with it");
        assert_eq!(read(&one, "ord-1.oidx"), bytes(8192, 4));
        // With nothing behind it a file grows where it stands: in a file
        // of its own, since the lowest room of this one is the hole the
        // move left, with the index behind it.
        let d = scratch("grow-alone");
        let one = One::create(&d).unwrap();
        one.tight.store(true, Ordering::Relaxed);
        let g = one.make("seal-2.tmp").unwrap();
        for (i, piece) in a.chunks(1 << 20).enumerate() {
            g.write_all_at(piece, (i as u64) << 20).unwrap();
        }
        let c = one.counts();
        assert_eq!(c.moves, 0, "{c:?}");
        assert!(c.grown > 0, "{c:?}");
        drop(g);
        assert_eq!(read(&one, "seal-2.tmp"), a);
    }

    /// A file under a mebibyte finds the room there is before the data
    /// file is made longer for it, aligned as it asks or not. Here each
    /// file of seventeen pages asks for an aligned place, and every one
    /// has a file of a page at its start, with room for seventeen behind
    /// it.
    #[test]
    fn a_small_file_is_given_room_that_is_not_aligned_before_the_data_file_grows() {
        let d = scratch("unaligned");
        let one = One::create(&d).unwrap();
        // Units of thirty-two pages, a page kept at the start of each and
        // the rest given back.
        let mut kept = Vec::new();
        for i in 0..32 {
            let f = one.make(&format!("seal-{i}.tmp")).unwrap();
            one.expect(&format!("seal-{i}.tmp"), 32 * GRAIN);
            f.write_all_at(&bytes(4096, i), 0).unwrap();
            kept.push(f);
        }
        kept.clear();
        let before = one.counts();
        for i in 32..56 {
            let name = format!("seal-{i}.tmp");
            let f = one.make(&name).unwrap();
            one.expect(&name, 17 * GRAIN);
            f.write_all_at(&bytes(17 * 4096, i), 0).unwrap();
            f.sync().unwrap();
        }
        let c = one.counts();
        assert_eq!(
            (c.growths, c.end),
            (before.growths, before.end),
            "{before:?} {c:?}"
        );
        assert_eq!(c.reused, before.reused + 24, "{before:?} {c:?}");
        for i in 0..56 {
            let n = if i < 32 { 4096 } else { 17 * 4096 };
            assert_eq!(read(&one, &format!("seal-{i}.tmp")), bytes(n, i), "{i}");
        }
        // One of a mebibyte keeps its alignment, whose folios are its
        // pieces'.
        let mut s = one.s();
        let at = one.room(&mut s, BIG, BIG).unwrap();
        assert!(at.is_multiple_of(BIG), "{at}");
    }

    #[test]
    fn the_data_file_is_made_longer_by_an_eighth_a_few_times_a_doubling() {
        // The step itself, at the sizes no test can write: an eighth from
        // a step to a gibibyte, where a cap of 64 MiB had a store of four
        // gibibytes ask the filesystem sixty times for its next four.
        assert_eq!(ahead(0), STEP);
        assert_eq!(ahead(8 * STEP), STEP);
        assert_eq!(ahead(512 << 20), 64 << 20);
        assert_eq!(ahead(4 << 30), 512 << 20);
        assert_eq!(ahead(8 << 30), AHEAD_MOST);
        assert_eq!(ahead(64 << 30), AHEAD_MOST);
        // And a table's: the second file's room is found by making the
        // data file longer by its length and an eighth of what stood.
        let d = scratch("ahead");
        let one = One::create(&d).unwrap();
        let f = one.make("seal-1.tmp").unwrap();
        one.expect("seal-1.tmp", 16 << 20);
        f.write_all_at(&bytes(4096, 1), 0).unwrap();
        let before = one.counts();
        let g = one.make("seal-2.tmp").unwrap();
        one.expect("seal-2.tmp", 8 << 20);
        g.write_all_at(&bytes(4096, 2), 0).unwrap();
        let c = one.counts();
        assert_eq!(c.growths, before.growths + 1, "{c:?}");
        let beyond = c.end - before.end - (8 << 20);
        assert!(
            (before.end / 8..=before.end / 8 + 2 * BIG).contains(&beyond),
            "an eighth of {} beyond what was asked for: {beyond}",
            before.end
        );
        // A third file of a mebibyte finds its room in that eighth, and
        // the filesystem is asked nothing.
        let h = one.make("seal-3.tmp").unwrap();
        one.expect("seal-3.tmp", 1 << 20);
        h.write_all_at(&bytes(4096, 3), 0).unwrap();
        assert_eq!(one.counts().growths, c.growths);
    }

    /// While no step ahead is asked for (`One::exactly`) the data file is longer
    /// by a file's pages past the boundary it is laid on, of one placed and of
    /// one that grows, which is `laid` of it at the most. After, by the step
    /// again.
    #[test]
    fn a_data_file_is_made_longer_by_what_is_asked_for_while_that_is_said() {
        for len in [1u64, 4096, 70_000, (64 << 10) + 1, (1 << 20) + 1] {
            let d = scratch("exactly");
            let one = One::create(&d).unwrap();
            put(&one, "seal-1.tmp", &bytes(5 << 20, 1));
            // What its step ahead left, taken.
            let rest = one.counts().free;
            put(&one, "ord-1.oidx", &bytes(rest as usize, 2));
            let before = one.counts();
            assert_eq!(before.free, 0, "{len}: premise");
            let exact = one.exactly();
            let f = one.make("seal-2.tmp").unwrap();
            // Its first write's room, and then the second's, where it stands.
            f.write_all_at(&bytes(len as usize, 3), 0).unwrap();
            let at = one.place("seal-2.tmp").unwrap().0;
            assert_eq!(one.counts().end, at + up(len, GRAIN), "{len}");
            assert!(one.counts().end - before.end <= laid(len), "{len}");
            f.write_all_at(&bytes(len as usize, 4), len).unwrap();
            assert_eq!(one.place("seal-2.tmp").unwrap().0, at, "{len}: moved");
            let end = at + up(2 * len, GRAIN);
            assert_eq!(one.counts().end, end, "{len}");
            drop(exact);
            f.write_all_at(&bytes(1, 5), up(2 * len, GRAIN)).unwrap();
            assert!(one.counts().end >= end + STEP, "{len}: by the step again");
        }
    }

    /// The data file's length on the filesystem.
    #[cfg(target_os = "linux")]
    fn on_disk(d: &Path) -> u64 {
        std::fs::metadata(d.join(NAME)).unwrap().len()
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_device_with_no_room_for_the_step_ahead_gives_what_is_asked_for() {
        for code in [libc::ENOSPC, libc::EDQUOT, libc::EFBIG] {
            let d = scratch("ahead-none");
            let one = One::create(&d).unwrap();
            put(&one, "seal-1.tmp", &bytes(4 << 20, 1));
            let before = one.counts();
            one.refused_asks.lock().unwrap().push_back(code);
            let a = bytes(2 << 20, 2);
            let f = one.make("seal-2.tmp").unwrap();
            one.expect("seal-2.tmp", a.len() as u64);
            f.write_all_at(&a, 0).unwrap();
            f.sync().unwrap();
            drop(f);
            assert!(
                one.refused_asks.lock().unwrap().is_empty(),
                "the ask was made"
            );
            let c = one.counts();
            assert_eq!(c.growths, before.growths + 1, "{c:?}");
            assert_eq!(
                c.end,
                up(before.end, BIG) + a.len() as u64,
                "longer by the file and nothing ahead of it: {c:?}"
            );
            assert_eq!(on_disk(&d), c.end, "nothing the refused ask took is kept");
            assert_eq!(read(&one, "seal-2.tmp"), a);
            assert_eq!(read(&one, "seal-1.tmp"), bytes(4 << 20, 1));
        }
    }

    /// Room refused outright, to a file being placed and to one that grows:
    /// what the filesystem took before it refused is given back, and the
    /// room asked for again once there is some is had.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_refused_ask_for_room_leaves_the_data_file_as_long_as_it_was() {
        for code in [libc::ENOSPC, libc::EDQUOT, libc::EFBIG, libc::EIO] {
            let d = scratch("ahead-refused");
            let one = One::create(&d).unwrap();
            put(&one, "seal-1.tmp", &bytes(1 << 20, 1));
            let end = one.counts().end;
            let f = one.make("seal-2.tmp").unwrap();
            one.expect("seal-2.tmp", 32 << 20);
            // Of a write the free room cannot take, so that both the
            // estimate and the write are asked of the device.
            one.refused_asks.lock().unwrap().extend([code; 4]);
            let e = f.write_all_at(&bytes(16 << 20, 2), 0).unwrap_err();
            assert_eq!(e.raw_os_error(), Some(code), "{e}");
            assert_eq!(
                (one.counts().end, on_disk(&d)),
                (end, end),
                "placed, {code}"
            );
            one.refused_asks.lock().unwrap().clear();
            f.write_all_at(&bytes(4096, 2), 0).unwrap();
            let end = one.counts().end;
            one.refused_asks.lock().unwrap().extend([code; 4]);
            let e = f.write_all_at(&bytes(64 << 20, 3), 4096).unwrap_err();
            assert_eq!(e.raw_os_error(), Some(code), "{e}");
            assert_eq!((one.counts().end, on_disk(&d)), (end, end), "grown, {code}");
            one.refused_asks.lock().unwrap().clear();
            f.write_all_at(&bytes(64 << 20, 3), 4096).unwrap();
            assert_eq!(read(&one, "seal-1.tmp"), bytes(1 << 20, 1));
        }
    }

    /// A file's first room where the device has none for what its writer
    /// said it would hold, and has it for the write: the write's, and more
    /// as the file grows.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_first_room_refused_at_the_estimate_is_the_writes() {
        for code in [libc::ENOSPC, libc::EDQUOT, libc::EFBIG] {
            let d = scratch("first-room");
            let one = One::create(&d).unwrap();
            put(&one, "seal-1.tmp", &bytes(1 << 20, 1));
            let end = one.counts().end;
            let f = one.make("seal-2.tmp").unwrap();
            one.expect("seal-2.tmp", 32 << 20);
            // The estimate with the step ahead, and the estimate alone:
            // the write fits what the data file has free.
            one.refused_asks.lock().unwrap().extend([code; 2]);
            f.write_all_at(&bytes(4096, 2), 0).unwrap();
            assert!(one.refused_asks.lock().unwrap().is_empty(), "all asked");
            assert_eq!(f.u.ext.loc().cap, 4096, "the write's room, {code}");
            assert_eq!(one.counts().end, end, "{:?}", one.counts());
            f.write_all_at(&bytes(3 << 20, 3), 4096).unwrap();
            drop(f);
            let whole = [bytes(4096, 2), bytes(3 << 20, 3)].concat();
            assert_eq!(read(&one, "seal-2.tmp"), whole);
            assert_eq!(read(&one, "seal-1.tmp"), bytes(1 << 20, 1));
        }
    }

    /// An ask for room a signal interrupts is asked again.
    #[test]
    #[cfg(target_os = "linux")]
    fn an_interrupted_ask_for_room_is_asked_again() {
        let d = scratch("ahead-interrupted");
        let one = One::create(&d).unwrap();
        one.refused_asks
            .lock()
            .unwrap()
            .extend([libc::EINTR, libc::EINTR]);
        put(&one, "seal-1.tmp", &bytes(1 << 20, 1));
        assert!(
            one.refused_asks.lock().unwrap().is_empty(),
            "both interrupted"
        );
        assert_eq!(on_disk(&d), one.counts().end);
        assert_eq!(read(&one, "seal-1.tmp"), bytes(1 << 20, 1));
    }

    #[test]
    fn what_a_writer_said_it_would_hold_is_its_room_and_the_rest_comes_back() {
        let d = scratch("expect");
        let one = One::create(&d).unwrap();
        let f = one.make("compact-1.tmp").unwrap();
        one.expect("compact-1.tmp", 8 << 20);
        f.write_all_at(&bytes(1 << 20, 5), 0).unwrap();
        f.write_all_at(&bytes(1 << 20, 6), 1 << 20).unwrap();
        let c = one.counts();
        assert_eq!((c.moves, c.grown), (0, 0), "room from the start: {c:?}");
        let free = c.free;
        drop(f);
        assert_eq!(
            one.counts().free,
            free + (6 << 20),
            "the six mebibytes unused came back"
        );
    }

    #[test]
    fn a_gap_before_a_write_reads_as_zeroes_over_space_used_before() {
        let d = scratch("gap");
        let one = One::create(&d).unwrap();
        put(&one, "seal-1.tmp", &vec![0xAAu8; 64 << 10]);
        one.remove("seal-1.tmp").unwrap();
        // The next file takes the same room, and leaves a gap in it.
        let f = one.make("seal-2.tmp").unwrap();
        f.write_all_at(&[1u8; 100], 0).unwrap();
        f.write_all_at(&[2u8; 100], 40_000).unwrap();
        f.set_len(50_000).unwrap();
        drop(f);
        let got = read(&one, "seal-2.tmp");
        assert_eq!(got.len(), 50_000);
        assert!(got[..100].iter().all(|&b| b == 1));
        assert!(
            got[100..40_000].iter().all(|&b| b == 0),
            "the gap is zeroes"
        );
        assert!(got[40_000..40_100].iter().all(|&b| b == 2));
        assert!(
            got[40_100..].iter().all(|&b| b == 0),
            "the length past the last write is zeroes"
        );
        // Nothing past a file's end is read.
        let f = one.reopen("seal-2.tmp", false).unwrap().unwrap();
        let mut buf = [0u8; 16];
        assert_eq!(f.read_at(&mut buf, 50_000).unwrap(), 0);
        assert_eq!(f.read_at(&mut buf, 49_990).unwrap(), 10);
        assert!(f.read_exact_at(&mut buf, 49_990).is_err());
    }

    #[test]
    fn room_a_manifest_named_waits_for_a_later_manifest_on_the_device() {
        let d = scratch("wait");
        let one = One::create(&d).unwrap();
        put(&one, "par-1.sup", &bytes(1 << 20, 7));
        put(&one, "seal-9.tmp", &bytes(1 << 20, 8));
        let before = one.counts().free;
        // A file no manifest listed is free the moment it goes.
        one.remove("seal-9.tmp").unwrap();
        assert_eq!(one.counts().free, before + (1 << 20));
        // One a manifest listed waits.
        let image = one.image(5, &["par-1.sup".to_string()], &[]).unwrap();
        assert_eq!(One::parse(5, &image).unwrap().len(), 1);
        one.durable(5);
        one.remove("par-1.sup").unwrap();
        let c = one.counts();
        assert_eq!((c.free, c.waiting), (before + (1 << 20), 1 << 20), "{c:?}");
        // The same manifest durable again frees nothing: it is the one
        // that names the file.
        one.durable(5);
        assert_eq!(one.counts().waiting, 1 << 20);
        // The next one does.
        one.durable(6);
        let c = one.counts();
        assert_eq!((c.free, c.waiting), (before + (2 << 20), 0), "{c:?}");
        // And a file that goes before the manifest that names it is known
        // durable waits past that manifest too: told durable, it is the
        // newest slot on the device and it names the room.
        put(&one, "par-2.sup", &bytes(1 << 20, 9));
        let free = one.counts().free;
        one.image(7, &["par-2.sup".to_string()], &[]).unwrap();
        one.remove("par-2.sup").unwrap();
        assert_eq!(one.counts().waiting, 1 << 20);
        one.durable(7);
        let c = one.counts();
        assert_eq!(
            (c.free, c.waiting),
            (free, 1 << 20),
            "the slot that names it: {c:?}"
        );
        one.durable(8);
        let c = one.counts();
        assert_eq!((c.free, c.waiting), (free + (1 << 20), 0), "{c:?}");
        assert_eq!(c.durable, 8);
        // A manifest older than the newest known on the device says
        // nothing new: the newest stands, and room that only an older one
        // listed is free the moment it goes, as it was before the older
        // one was told again.
        one.durable(7);
        assert_eq!(one.counts().durable, 8);
        put(&one, "par-3.sup", &bytes(1 << 20, 10));
        let free = one.counts().free;
        one.image(7, &["par-3.sup".to_string()], &[]).unwrap();
        one.remove("par-3.sup").unwrap();
        let c = one.counts();
        assert_eq!(
            (c.free, c.waiting),
            (free + (1 << 20), 0),
            "listed by a manifest a later one on the device replaced: {c:?}"
        );
    }

    /// A sync covers the writes made before it began and no other: a
    /// write that lands beside it may have missed it, so the file is not
    /// one a manifest may name until a sync begun after that write.
    #[test]
    fn a_write_beside_a_sync_is_not_covered_by_it() {
        let d = scratch("mid-sync");
        let one = One::create(&d).unwrap();
        let f = one.make("pcs-1.sup").unwrap();
        f.write_all_at(&bytes(50_000, 3), 0).unwrap();
        let names = ["pcs-1.sup".to_string()];
        let beside = f.try_clone().unwrap();
        *lock(&one.mid_sync) = Some(Arc::new(move || {
            beside.write_all_at(&[7u8; 100], 50_000).unwrap();
        }));
        f.sync().unwrap();
        *lock(&one.mid_sync) = None;
        let e = one.image(1, &names, &[]).unwrap_err();
        assert!(e.to_string().contains("no sync has covered"), "{e}");
        f.sync().unwrap();
        one.image(1, &names, &[]).unwrap();
    }

    /// A table that has been killed takes no write: a store forgotten as
    /// a crash forgets it (`Db::crash`) leaves its threads running, and
    /// what they write would land in room the store opened after it has
    /// given to another file.
    #[test]
    fn a_killed_table_takes_no_write() {
        let d = scratch("killed");
        let one = One::create(&d).unwrap();
        let f = one.make("compact-1.tmp").unwrap();
        one.expect("compact-1.tmp", 1 << 20);
        f.write_all_at(&bytes(10_000, 4), 0).unwrap();
        one.kill();
        let e = f.write_all_at(&bytes(10_000, 5), 10_000).unwrap_err();
        assert!(e.to_string().contains("gone"), "{e}");
        // Past its room too, where the write asks the table first.
        let e = f.write_all_at(&bytes(10_000, 5), 4 << 20).unwrap_err();
        assert!(e.to_string().contains("gone"), "{e}");
        assert_eq!(f.len(), 10_000, "nothing of either landed");
    }

    /// A manifest lists a file under the checksum of its first page, taken
    /// from the writes that made the page and not from the data file
    /// (`Head`): written out of order and in pieces, across the page's end,
    /// by a vectored write, behind a gap and under a cut, the checksum is
    /// the page's as the data file holds it and nothing was read for it. A
    /// page written again after it was listed is read back once, where the
    /// file is next listed.
    #[test]
    fn a_files_head_is_taken_from_its_writes_and_read_back_only_where_they_are_not_it() {
        let d = scratch("head-writes");
        let one = One::create(&d).unwrap();
        let page = GRAIN as usize;
        let head = |name: &str, seq: u64| {
            let names = [name.to_string()];
            let rows = One::parse(seq, &one.image(seq, &names, &[]).unwrap()).unwrap();
            assert_eq!(rows.len(), 1);
            rows[0].3
        };
        let on_file = |name: &str| One::head_sum(&read(&one, name)[..]);
        // A segment's order: what lies past the page first, a piece across
        // the page's end, the page's start, and the rest of it by a write
        // of two slices.
        let data = bytes(3 * page, 21);
        let f = one.make("pcs-1.sup").unwrap();
        f.write_all_at(&data[6000..], 6000).unwrap();
        f.write_all_at(&data[3000..6000], 3000).unwrap();
        assert_eq!(f.write_at(&data[..100], 0).unwrap(), 100);
        let iov = [
            std::io::IoSlice::new(&data[100..1000]),
            std::io::IoSlice::new(&data[1000..3000]),
        ];
        assert_eq!(f.pwritev(&iov, 100), 2900);
        f.sync().unwrap();
        assert_eq!(read(&one, "pcs-1.sup"), data);
        assert_eq!(head("pcs-1.sup", 1), One::head_sum(&data[..page]));
        // A file shorter than a page: bytes behind a gap, cut under them,
        // and made longer again, which is zeroes to its length.
        let g = one.make("zpg-2.zpg").unwrap();
        g.write_all_at(&[7u8; 10], 500).unwrap();
        g.set_len(300).unwrap();
        g.set_len(2000).unwrap();
        g.sync().unwrap();
        assert_eq!(read(&one, "zpg-2.zpg"), vec![0u8; 2000]);
        assert_eq!(head("zpg-2.zpg", 2), on_file("zpg-2.zpg"));
        // And one a write reaches part of the way into.
        let h = one.make("ord-3.oidx").unwrap();
        h.write_all_at(&data[..700], 0).unwrap();
        h.sync().unwrap();
        assert_eq!(head("ord-3.oidx", 3), One::head_sum(&data[..700]));
        assert_eq!(one.counts().head_reads, 0, "nothing read for a checksum");
        // Listed again, the checksum is the one taken.
        assert_eq!(head("pcs-1.sup", 4), One::head_sum(&data[..page]));
        assert_eq!(one.counts().head_reads, 0);
        // The page written after its listing is not the page the table
        // kept: read back, once.
        f.write_all_at(&[9u8; 16], 32).unwrap();
        f.sync().unwrap();
        let mut want = data[..page].to_vec();
        want[32..48].fill(9);
        assert_eq!(head("pcs-1.sup", 5), One::head_sum(&want));
        assert_eq!(one.counts().head_reads, 1);
        assert_eq!(head("pcs-1.sup", 6), One::head_sum(&want));
        // A cut inside the page of a file already listed, the same.
        g.set_len(100).unwrap();
        g.sync().unwrap();
        assert_eq!(head("zpg-2.zpg", 7), One::head_sum(&[0u8; 100]));
        assert_eq!(one.counts().head_reads, 2);
        // A write past the page of a file already listed leaves its
        // checksum the one taken.
        f.write_all_at(&[1u8; 16], 2 * page as u64).unwrap();
        f.sync().unwrap();
        assert_eq!(head("pcs-1.sup", 8), One::head_sum(&want));
        assert_eq!(one.counts().head_reads, 2);
    }

    /// A file given a name is news, as one that rides or is synced is: the
    /// segment work asks the table after files by name, and an index rides
    /// under its temp name. A name taken off is not, nor a link or a
    /// rename the table refuses.
    #[test]
    fn a_file_given_a_name_is_news() {
        let d = scratch("news");
        let one = One::create(&d).unwrap();
        let f = one.make("ord-1.oidx.tmp").unwrap();
        f.write_all_at(&bytes(5000, 3), 0).unwrap();
        let written = one.news();
        f.ride();
        let rode = one.news();
        assert!(rode > written, "a ride is news");
        // Asked after under its name, the file is not there yet.
        let with = ["ord-1.oidx".to_string()];
        assert_eq!(one.owed(&with), (false, false));
        one.rename("ord-1.oidx.tmp", "ord-1.oidx").unwrap();
        let named = one.news();
        assert!(named > rode, "a rename left the count where it stood");
        assert_eq!(one.owed(&with), (false, true), "and it waits for a sync");
        one.link("ord-1.oidx", "ord-2.oidx").unwrap().unwrap();
        let linked = one.news();
        assert!(linked > named, "a link left the count where it stood");
        // Neither refused, nor a name taken off.
        assert!(one.rename("nothing", "ord-3.oidx").is_none());
        assert!(one.link("nothing", "ord-3.oidx").is_none());
        assert!(one.link("ord-1.oidx", "ord-2.oidx").unwrap().is_err());
        one.remove("ord-2.oidx").unwrap();
        assert_eq!(one.news(), linked);
    }

    #[test]
    fn a_manifest_lists_what_a_sync_covered_and_nothing_else() {
        let d = scratch("image");
        let one = One::create(&d).unwrap();
        let seg = one.make("pcs-1.sup").unwrap();
        seg.write_all_at(&bytes(100_000, 9), 0).unwrap();
        let names = ["pcs-1.sup".to_string()];
        let with = ["ord-1.oidx".to_string(), "zpg-1.zpg".to_string()];
        // A segment no sync has covered is refused.
        let e = one.image(1, &names, &with).unwrap_err();
        assert!(e.to_string().contains("no sync has covered"), "{e}");
        // Its index rides the segment's sync; one written after it rides
        // nothing yet, a form file's name standing for any file beside
        // a segment.
        let ord = one.make("ord-1.oidx").unwrap();
        ord.write_all_at(&bytes(5000, 10), 0).unwrap();
        ord.ride();
        seg.sync().unwrap();
        let z = one.make("zpg-1.zpg").unwrap();
        z.write_all_at(&bytes(9000, 11), 0).unwrap();
        z.ride();
        let rows = One::parse(1, &one.image(1, &names, &with).unwrap()).unwrap();
        let listed: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(listed, ["pcs-1.sup", "ord-1.oidx"]);
        // A write after the sync takes the file out again until the next.
        seg.write_all_at(&[1], 10).unwrap();
        assert!(one.image(2, &names, &with).is_err());
        seg.sync().unwrap();
        let rows = One::parse(2, &one.image(2, &names, &with).unwrap()).unwrap();
        assert_eq!(rows.len(), 3, "the third file rode the second sync");
        // A name that is no file of the table is the directory's: left out.
        let rows = One::parse(3, &one.image(3, &["pcs-7.sup".to_string()], &[]).unwrap()).unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn a_table_adopted_at_an_open_is_the_files_and_the_space_between_them() {
        let d = scratch("adopt");
        let (image, a, b) = {
            let one = One::create(&d).unwrap();
            let (a, b) = (bytes(1_500_000, 12), bytes(70_000, 13));
            put(&one, "par-1.sup", &a);
            put(&one, "seal-junk.tmp", &bytes(2 << 20, 14));
            put(&one, "ord-1.oidx", &b);
            one.link("par-1.sup", "par-2.sup").unwrap().unwrap();
            let names = ["par-1.sup".to_string(), "par-2.sup".to_string()];
            (
                one.image(7, &names, &["ord-1.oidx".to_string()]).unwrap(),
                a,
                b,
            )
        };
        let one = One::open(&d).unwrap();
        let rows = One::parse(7, &image).unwrap();
        one.adopt(7, &rows, &[]).unwrap();
        assert_eq!(read(&one, "par-1.sup"), a);
        assert_eq!(read(&one, "par-2.sup"), a);
        assert_eq!(read(&one, "ord-1.oidx"), b);
        assert!(
            !one.holds("seal-junk.tmp"),
            "what no manifest listed is free space"
        );
        let c = one.counts();
        assert_eq!(c.files, 2);
        assert_eq!(
            c.free + up(a.len() as u64, GRAIN) + up(b.len() as u64, GRAIN),
            c.end - HEAD
        );
        assert!(matches!(one.on_device("par-1.sup"), Some(Ok(true))));
        assert!(rows.iter().all(|r| one.row_stands(r)));
        // Removing one name of two keeps the file.
        one.remove("par-1.sup").unwrap();
        assert_eq!(read(&one, "par-2.sup"), a);
        // The file written over, as the room's next file would write it:
        // the manifest's checksum of its first page says it is not there.
        let at = one.place("par-2.sup").unwrap().0;
        one.file
            .with(|f| f.write_all_at(&[0x55u8; 64], at))
            .unwrap();
        assert!(matches!(one.on_device("par-2.sup"), Some(Ok(false))));
        // So does a row of a slot, whatever the table holds.
        let of = |name: &str| rows.iter().find(|r| r.0 == name).unwrap();
        assert!(!one.row_stands(of("par-1.sup")));
        assert!(one.row_stands(of("ord-1.oidx")));
        assert!(!one.row_stands(&("x".to_string(), 1 << 40, 10, 0)));
        one.fail_head.store(true, Ordering::Relaxed);
        assert!(one.row_stands(of("par-1.sup")), "no answer is not a no");
        // A page that cannot be read says neither.
        one.fail_head.store(true, Ordering::Relaxed);
        let e = one.on_device("par-2.sup").unwrap().unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EIO), "{e}");
        // Rows that overlap, or lie outside the file, are another file's.
        let mut bad_rows = rows.clone();
        bad_rows.push(("x".into(), rows[0].1 + 4096, 10, 0));
        assert!(One::open(&d).unwrap().adopt(7, &bad_rows, &[]).is_err());
        let far = vec![("x".to_string(), 1u64 << 40, 10u64, 0u32)];
        assert!(One::open(&d).unwrap().adopt(7, &far, &[]).is_err());
        // A section cut or changed is torn.
        assert!(One::parse(7, &image[..image.len() - 1]).is_err());
        let mut flipped = image.clone();
        flipped[20] ^= 1;
        assert!(One::parse(7, &flipped).is_err());
        // A whole section of another manifest's is not this one's.
        assert!(One::parse(8, &image).is_err());
    }

    /// A row whose length wraps where it is rounded up to pages lies outside
    /// the file as any other too long for it does.
    #[test]
    fn a_row_longer_than_any_file_is_refused() {
        let d = scratch("wraps");
        put(&One::create(&d).unwrap(), "seal-1.tmp", &bytes(100_000, 1));
        for len in [u64::MAX, u64::MAX - GRAIN, 1 << 40] {
            let rows = [("cov-1-9".to_string(), HEAD, len, 0u32)];
            let e = One::open(&d).unwrap().adopt(7, &rows, &[]).unwrap_err();
            assert!(e.to_string().contains("outside the data file"), "{e}");
        }
    }

    /// An open beside a handle of an earlier one gives none of the room the
    /// data file held to a file: neither what no row holds, nor what a row
    /// held and a later manifest let go. The handle gone, the room is given
    /// again before the file is made longer.
    #[test]
    fn room_an_earlier_opens_handle_may_read_is_kept_until_it_goes() {
        let d = scratch("behind");
        let (gone, listed) = (bytes(300_000, 21), bytes(200_000, 22));
        let one = One::create(&d).unwrap();
        put(&one, "pcs-gone.sup", &gone);
        put(&one, "pcs-listed.sup", &listed);
        let image = one.image(7, &["pcs-listed.sup".to_string()], &[]).unwrap();
        let rows = One::parse(7, &image).unwrap();
        let maps = [
            one.map("pcs-gone.sup").unwrap().unwrap(),
            one.map("pcs-listed.sup").unwrap().unwrap(),
        ];
        drop(one);

        let next = One::open(&d).unwrap();
        next.adopt(7, &rows, &[]).unwrap();
        let c = next.counts();
        assert_eq!(c.free, 0, "{c:?}");
        assert_eq!(c.waiting + up(200_000, GRAIN), c.end - HEAD, "{c:?}");
        let was = c.end;
        // Let go, past a manifest that does not name it, and written over by
        // nothing.
        next.remove("pcs-listed.sup").unwrap();
        next.durable(8);
        for i in 0..4u64 {
            put(&next, &format!("seal-{i}.tmp"), &bytes(250_000, i));
            assert!(next.place(&format!("seal-{i}.tmp")).unwrap().0 >= was);
        }
        assert_eq!(maps[0].slice_at(0, 300_000).unwrap(), &gone[..]);
        assert_eq!(maps[1].slice_at(0, 200_000).unwrap(), &listed[..]);
        assert_eq!(next.counts().waiting, was - HEAD);
        // A third open finds the first's handle too, and the second's.
        let third = One::open(&d).unwrap();
        assert!(!third.alone());
        drop(third);
        drop(maps);
        // The free room behind the last file is taken first; then the room
        // kept, before the file grows.
        let mut n = 0;
        let end = next.counts().end;
        while next.counts().waiting != 0 {
            assert_eq!(next.counts().end, end, "grown over room nobody reads");
            put(&next, &format!("ord-{n}.oidx"), &bytes(100_000, 3));
            n += 1;
            assert!(n < 100, "the room never came back");
        }
        assert_eq!(next.counts().end, end);
        assert!(next.place(&format!("ord-{}.oidx", n - 1)).unwrap().0 < was);
        for i in 0..4u64 {
            assert_eq!(read(&next, &format!("seal-{i}.tmp")), bytes(250_000, i));
        }
    }

    /// Room an earlier open's handle may read is not zeroed under it, though
    /// its pages stay in the cache: the handle gone, what something still
    /// maps of it is zeroed before a file is given it, but for what the slot
    /// not taken names, which stands until a file is written there.
    #[cfg(target_os = "linux")]
    #[test]
    fn room_an_earlier_opens_handle_reads_is_zeroed_once_it_has_gone() {
        let d = scratch("behind-held");
        let gone = bytes(1 << 20, 21);
        let one = One::create(&d).unwrap();
        put(&one, "pcs-gone.sup", &gone);
        let (at, len) = one.place("pcs-gone.sup").unwrap();
        let other = bytes(1 << 20, 22);
        put(&one, "pcs-other.sup", &other);
        let (from, long) = one.place("pcs-other.sup").unwrap();
        assert!(at < from, "premise: a file is given the first's room first");
        let read = one.map("pcs-gone.sup").unwrap().unwrap();
        drop(one);
        let f = OsFile::open(d.join(NAME)).unwrap();
        // SAFETY: a file of the test's own, not cut while it is mapped.
        let m = unsafe { memmap2::Mmap::map(&f) }.unwrap();
        let was = m.to_vec();
        let next = One::open(&d).unwrap();
        let row = ("pcs-other.sup".to_string(), from, long, 0);
        next.adopt(7, &[], &[row]).unwrap();
        assert_eq!(next.s().held, [], "looked at beside the handle");
        next.zero_held();
        put(&next, "seal-1.tmp", &bytes(100_000, 1));
        assert_eq!(read.slice_at(0, 1 << 20).unwrap(), &gone[..]);
        assert_eq!(m[..], was[..], "a byte changed under the handle");
        drop(read);
        // The mapping of the test's own is no handle of the store's, and
        // holds the pages.
        assert!(resident(&next, at, len) != 0, "premise: held");
        let mut n = 0;
        while next.counts().waiting != 0 {
            put(&next, &format!("ord-{n}.oidx"), &bytes(100_000, 3));
            n += 1;
            assert!(n < 100, "the room never came back");
        }
        assert_eq!(next.s().held, []);
        let (new, _) = next.place(&format!("ord-{}.oidx", n - 1)).unwrap();
        let used = up(100_000, GRAIN);
        assert!(new >= at && new + used < at + len, "given {new}");
        let rest = (new + used - at) as usize..len as usize;
        let now = &m[at as usize..][..len as usize];
        assert!(now[rest].iter().all(|b| *b == 0), "given unzeroed");
        assert!(resident(&next, from, long) != 0, "premise: held as well");
        assert_eq!(
            m[from as usize..][..long as usize],
            other[..],
            "the other's"
        );
    }

    /// The table's lock ends with the table, whoever holds a copy of its
    /// descriptor, as a child forked while the store was open does; and a
    /// child's copy of the table, dropped, leaves the lock its parent's.
    #[test]
    fn a_tables_lock_goes_with_the_table_and_not_with_a_forked_copy() {
        let d = scratch("lock");
        let one = One::create(&d).unwrap();
        let copy = one.file.with(|f| f.try_clone()).unwrap();
        assert!(!One::open(&d).unwrap().alone(), "the premise: it is held");
        #[cfg(target_os = "linux")]
        let claimed = || {
            let f = OsFile::options()
                .read(true)
                .write(true)
                .open(d.join(NAME))
                .unwrap();
            let mut l = byte_range(libc::F_WRLCK, 0, 0);
            byte_lock(&f, libc::F_OFD_GETLK, &mut l).unwrap();
            l.l_type != libc::F_UNLCK as libc::c_short
        };
        #[cfg(target_os = "linux")]
        assert!(claimed(), "the premise: the table's claim stands");
        drop(one);
        #[cfg(target_os = "linux")]
        assert!(!claimed(), "the claim held by the child's copy");
        assert!(One::open(&d).unwrap().alone(), "held by the child's copy");
        drop(copy);
        let mut one = One::create(&d).unwrap();
        let parents = one.file.with(|f| f.try_clone()).unwrap();
        Arc::get_mut(&mut one).unwrap().pid += 1;
        drop(one);
        assert!(!One::open(&d).unwrap().alone(), "given up by the child");
        drop(parents);
        // A child another test forks holds a copy of it too, until its end.
        crate::bytes::wait_for("the parent's lock to go", || One::open(&d).unwrap().alone());
        // Found alone or not, a table is found by the open after it, and by
        // the one after that.
        let first = One::open(&d).unwrap();
        assert!(first.alone());
        let second = One::open(&d).unwrap();
        assert!(!second.alone());
        drop(first);
        assert!(!One::open(&d).unwrap().alone(), "the second holds nothing");
    }

    /// A device with no room for a growing file's next step, and room for
    /// what the write asks: the write lands, where the file stands at the
    /// data file's end, and in room found for it where another file is
    /// behind it.
    #[test]
    fn a_file_grows_by_what_a_write_asks_where_there_is_room_for_no_more() {
        for behind in [false, true] {
            let d = scratch(&format!("step-{behind}"));
            let one = One::create(&d).unwrap();
            one.tight.store(true, Ordering::Relaxed);
            let data = bytes(5 << 20, 31);
            let f = one.make("seal-1.tmp").unwrap();
            f.write_all_at(&data[..4 << 20], 0).unwrap();
            // The room the first write's growth left behind it, taken.
            let rest = one.counts().free;
            put(&one, "ord-1.oidx", &bytes(rest as usize, 32));
            if !behind {
                one.remove("ord-1.oidx").unwrap();
                let (at, end) = (one.place("seal-1.tmp").unwrap().0, one.counts().end);
                one.s().space.take_at(at + (4 << 20), end - at - (4 << 20));
                one.s().end = at + (4 << 20);
            }
            assert_eq!(one.counts().free, 0, "the premise");
            one.no_room_ahead.store(true, Ordering::Relaxed);
            one.most.store(
                one.counts().end + if behind { 5 << 20 } else { GRAIN },
                Ordering::Relaxed,
            );
            let to = (4 << 20) + GRAIN as usize;
            f.write_all_at(&data[4 << 20..to], 4 << 20).unwrap();
            assert_eq!(one.counts().moves, u64::from(behind));
            f.sync().unwrap();
            drop(f);
            assert_eq!(read(&one, "seal-1.tmp"), &data[..to]);
            // And with room for nothing, the refusal is the device's.
            let g = one.make("seal-2.tmp").unwrap();
            let e = g.write_all_at(&data, 0).unwrap_err();
            assert!(no_room_for(&e), "{e}");
        }
    }

    /// A copy out of the data file whose own sync fails answers a failed sync,
    /// of the failure's kind: `/dev/null` takes the writes and has no fsync.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_out_whose_sync_fails_answers_a_failed_sync() {
        let d = scratch("copy-out-sync");
        let one = One::create(&d).unwrap();
        put(&one, "seg-1.sup", &bytes(5000, 43));
        let null = || OsFile::options().write(true).open("/dev/null");
        let e = one.copy_into("seg-1.sup", null).unwrap().unwrap_err();
        assert!(crate::db::vault::is_sync_failure(&e), "unmarked: {e}");
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
    }

    /// A move whose copy fails gives back the room it found.
    #[test]
    fn a_move_that_fails_gives_its_room_back() {
        let d = scratch("move-fails");
        let one = One::create(&d).unwrap();
        one.tight.store(true, Ordering::Relaxed);
        let data = bytes(600_000, 41);
        let f = one.make("seal-1.tmp").unwrap();
        f.write_all_at(&data[..300_000], 0).unwrap();
        put(&one, "ord-1.oidx", &bytes(8192, 42));
        let taken = |c: OneCounts| c.end - HEAD - c.free - c.waiting;
        let before = taken(one.counts());
        one.fail_move.store(true, Ordering::Relaxed);
        let e = f.write_all_at(&data[300_000..], 300_000).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EIO), "{e}");
        assert_eq!(one.counts().moves, 0);
        assert_eq!(taken(one.counts()), before, "{:?}", one.counts());
        // The file stands as it was, and its writer may go on.
        f.write_all_at(&data[300_000..], 300_000).unwrap();
        assert_eq!(one.counts().moves, 1);
        drop(f);
        assert_eq!(read(&one, "seal-1.tmp"), data);
        assert_eq!(read(&one, "ord-1.oidx"), bytes(8192, 42));
    }

    #[test]
    fn a_forged_table_names_no_file_outside_the_store_and_no_place_outside_the_data() {
        let d = scratch("forged-table");
        let one = One::create(&d).unwrap();
        let end = one.s().end;
        let row = |name: &str, base: u64, len: u64| -> Row { (name.to_string(), base, len, 0) };
        // The body under the checksum it asks for, as anyone with the
        // directory can make it.
        let section = |name: &str| {
            let mut body = vec![0u8; 8];
            body.extend_from_slice(&1u32.to_le_bytes());
            body.extend_from_slice(&(name.len() as u32).to_le_bytes());
            body.extend_from_slice(name.as_bytes());
            body.extend_from_slice(&HEAD.to_le_bytes());
            body.extend_from_slice(&[0u8; 12]);
            let mut out = SECTION_WIDE.to_vec();
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&One::section_crc(3, &body).to_le_bytes());
            out.extend_from_slice(&body);
            out
        };
        let long = format!("seg-1-{}.sup", "x".repeat(240));
        for good in ["seg-1.sup", &long] {
            let rows = One::parse(3, &section(good)).unwrap();
            assert_eq!(rows[0].0, good);
            one.adopt(3, &rows, &[]).unwrap();
        }
        for bad in ["../seg-1.sup", "a/b.sup", "/abs.sup", "..", ".", ""] {
            assert!(One::parse(3, &section(bad)).is_err(), "{bad:?}");
        }
        for (base, len) in [
            (HEAD, u64::MAX),
            (HEAD, u64::MAX - GRAIN + 2),
            (HEAD, end + 1),
            (u64::MAX - GRAIN + 1, GRAIN),
            (HEAD + 1, 0),
            (0, 8),
        ] {
            let e = one.adopt(3, &[row("seg-1.sup", base, len)], &[]);
            assert!(e.is_err(), "a place at {base} of {len}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_data_file_is_known_by_its_head() {
        let d = scratch("head");
        assert!(One::open(&d).is_err(), "no file");
        std::fs::write(d.join(NAME), vec![0u8; 8192]).unwrap();
        let e = One::open(&d).err().unwrap();
        assert!(e.to_string().contains("no supdb data file"), "{e}");
        One::create(&d).unwrap();
        One::open(&d).unwrap();
    }

    #[test]
    fn a_mapped_file_is_never_moved() {
        let d = scratch("mapped");
        let one = One::create(&d).unwrap();
        one.tight.store(true, Ordering::Relaxed);
        let f = one.make("zpg-1.zpg").unwrap();
        f.write_all_at(&bytes(8192, 15), 0).unwrap();
        put(&one, "ord-1.oidx", &bytes(8192, 16));
        let m = f.map().unwrap();
        let e = f.write_all_at(&bytes(8192, 17), 8192).unwrap_err();
        assert!(e.to_string().contains("under a mapping"), "{e}");
        assert_eq!(m.slice_at(0, 8192).unwrap(), &bytes(8192, 15)[..]);
    }

    #[test]
    fn handles_cloned_share_a_position_and_handles_reopened_do_not() {
        let d = scratch("pos");
        let one = One::create(&d).unwrap();
        let f = one.make("ord-1.oidx").unwrap();
        assert_eq!(f.write(&[1, 2, 3]).unwrap(), 3);
        let g = f.try_clone().unwrap();
        assert_eq!(g.write(&[4, 5]).unwrap(), 2);
        assert_eq!(f.seek(std::io::SeekFrom::Current(0)).unwrap(), 5);
        let r = f.reopen().unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(r.read(&mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], &[1, 2, 3, 4, 5]);
        assert_eq!(f.seek(std::io::SeekFrom::End(-2)).unwrap(), 3);
        assert_eq!(g.read(&mut buf).unwrap(), 2);
        // The range an advice or a writeback is made over, where the
        // platform has those calls.
        #[cfg(target_os = "linux")]
        {
            assert_eq!(
                f.range(0, 0).1,
                4096,
                "a length of nothing is the file's, a page whole"
            );
            assert_eq!(f.range(1 << 30, 5).1, 0, "and nothing past it");
        }
    }
}
