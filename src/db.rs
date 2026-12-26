//! The engine: a WAL, a memtable, and immutable segments.
//!
//! `docs/design.md` is the design brief, and every load-bearing decision
//! here cites a measurement in `docs/measurements.md`. A durable commit is
//! one framed append to the log and one fdatasync. Sealed segments are the
//! format `Blob` reads, the browser's reader included. Sealing is off the
//! commit path, and a store killed before its first seal opens from the log
//! alone. `Db::checkpoint` makes a store of its own from the store as of
//! the call.
//!
//! A batch commits atomically behind a commit frame and `Txn` builds one.
//! Deletes are tombstones that the merge collects. Segments are compacted
//! into key ranges, so a read routes by fence to one partition plus a
//! bounded L0 tail that a per-segment Bloom filter guards: the unfiltered
//! fan that queries every source was priced at 90ns a segment, and every
//! keys-sized global router tried lost to routing by range, which is why the
//! routing is by range and not by key.
//!
//! Crash discipline, in order, so every window is survivable. A commit is
//! a log append and one fdatasync where the policy syncs (`SyncPolicy`):
//! the batch is durable whole, or its frame fails its check and replay
//! stops before it. A seal writes its segment under a temp name, renames
//! it into place, fsyncs it, publishes it to readers, and only then
//! writes the manifest slot that names it. Until the publish the frozen
//! table answers for it, and seals land in the order they were handed. The log is kept across seals and rotates
//! by size; a log file is retired once a durable manifest covers every
//! record in it. A crash between any two steps leaves a segment the
//! manifest does not name, swept at open, beside a log that replays it,
//! and replay skips what the manifest covers by sequence number.

use std::cmp::Ordering;
use std::io::{Read, Result, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};

use crate::block::{self, crc32, BlockBuilder, BlockLoc};
use crate::bytes::MmapBytes;
use crate::flatindex;
use crate::index::{Ext, Extents};
use crate::Blob;
// The selector of the compact form: a controller that is a function of its
// inputs, with no clock, thread or file of its own. Native only, stated here
// and not left to `db` being native only already, as the browser's reader must
// never be able to reach it. A plain comment and not a doc comment, because
// the module's documentation is its file's.
#[cfg(not(target_family = "wasm"))]
pub mod zselect;

// The z form's layout: a derived form file holding a partition's records in
// groups that each compress into one page. Native only, stated here and not
// left to `db` being native only already: the form file is read through a
// mapping of its own, and the browser's reader (`blob`) must never be able
// to reach it, so a change that moved this module out from under the `db`
// gate would have to say so on this line. A plain comment and not a doc
// comment, because the module's own documentation is its file's, and rustdoc
// resolves the links of both against one scope.
//
// Public because the tools in `bench/` price the layout they link, and hidden
// from the documentation because its items are not an API anyone is promised.
#[cfg(not(target_family = "wasm"))]
#[doc(hidden)]
pub mod zpages;
// The form's LZ4 block encoder: a match search over a hash chain and a
// parse priced in bytes and sequences, for groups of fewer tokens than the
// greedy encoder writes. Public for the probe that prices it beside
// liblz4's high-compression mode (`bench/examples/zdecode.rs`).
#[doc(hidden)]
pub mod zlz4;
// The same form's engine side: the form file mapped, checked and read, the
// cell a segment holds it in, and the builder. Private: it is the engine's
// and nothing outside `db` names it.
pub(crate) mod blocks;
// The lock-free protocols under the model checker (`sh scripts/check.sh
// loom`).
#[cfg(all(test, loom))]
mod loom_models;
// The parsers no public function reaches alone, for the fuzzers under fuzz/
// (`sh scripts/check.sh guided`).
#[cfg(supdb_guided)]
pub mod guided;
mod zfile;
/// The stride form's token for `MmapBytes::lend_whole_map`, named here for
/// the seam, which cannot reach into this private module; made in `zfile`
/// alone.
pub(crate) use zfile::lend_seal::Token as StrideLendToken;
#[cfg(feature = "testing")]
pub use zfile::ZInject;
// A store's directory encrypted by the kernel, under a key the caller gives
// (`Encryption::Kernel`).
pub mod dirkey;
// A store under a cipher the caller gives (`Encryption::Cipher`): its files in
// memory, their envelopes in the directory, and the door the engine's file
// operations go through to reach either.
pub(crate) mod onefile;
pub use onefile::OneCounts;
pub(crate) mod pager;
pub mod vault;

// The engine, by part. Each is a child of this module that sees all of it
// (`use super::*`) and leaves its own items open to it, so the parts read as
// one module.
mod ahead;
mod block_cache;
mod bounds;
mod build;
mod db_log;
mod db_seams;
mod flush;
mod forked;
mod handle;
mod maint;
mod maint_forms;
mod maint_join;
mod manifest;
mod memtable;
mod merge;
mod modes;
mod open;
mod options;
mod reader_enter;
mod reader_forms;
mod reader_get;
mod reader_scan;
mod segment;
mod segment_open;
mod segment_work;
mod segment_writer;
mod snapshot;
mod state;
mod stats;
mod txn;
mod upkeep;
mod wal;
mod write;

// What `pub use` takes from a part is the crate's to export; a part on no
// line here holds methods alone.
use ahead::*;
pub(crate) use block_cache::*;
use build::*;
use db_seams::*;
pub use handle::*;
pub use manifest::*;
pub use memtable::*;
pub use merge::*;
pub use modes::*;
pub use options::*;
use reader_enter::*;
pub(crate) use segment::*;
pub(crate) use segment_work::*;
pub use segment_writer::*;
use snapshot::*;
use state::*;
pub use stats::*;
pub use txn::*;
use upkeep::*;
use wal::*;
// The seams the tests hold these two by.
#[cfg(feature = "testing")]
pub use segment_work::{
    zpage_samples, ZThread, HOT_RAW_GROWTH, HOT_RAW_MIN_SAMPLES, HOT_RAW_WINDOW,
};
#[cfg(feature = "testing")]
pub use wal::PartitionRange;

/// The ordered indexes composed and not yet written: held in memory, where
/// the segment's readers have them, until the store rests.
///
/// A prototype, whose list is the process's and not the store's.
pub(crate) mod owed {
    use super::{blocks, vault, write_ord, Db, Path, PathBuf};
    use crate::bytes::MmapBytes;
    use std::sync::{Mutex, MutexGuard};

    /// What the indexes owed may come to; one past it is written and synced
    /// at its landing.
    const MOST: usize = 16 << 20;

    struct Owed {
        path: PathBuf,
        seg: String,
        map: MmapBytes,
    }

    static LIST: Mutex<Vec<Owed>> = Mutex::new(Vec::new());

    fn list() -> MutexGuard<'static, Vec<Owed>> {
        LIST.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the index of segment `seg` was taken to be written later: in
    /// a store of files in the clear, with room for it.
    pub(super) fn take(dir: &Path, seg: &str, bytes: &[u8]) -> bool {
        let Some(name) = Db::ord_name_for(seg) else {
            return false;
        };
        let path = dir.join(name);
        if !cfg!(target_os = "linux") || !vault::lends_copied(&path) {
            return false;
        }
        let mut l = list();
        let held: usize = l.iter().map(|o| o.map.len_whole()).sum();
        if held + bytes.len() > MOST {
            return false;
        }
        let Ok(map) = blocks::map_of(bytes) else {
            return false;
        };
        let seg = seg.to_string();
        l.push(Owed { path, seg, map });
        true
    }

    /// The index owed at `path`, read where its other readers read it.
    pub(crate) fn at(path: &Path) -> Option<MmapBytes> {
        list().iter().find(|o| o.path == path)?.map.plain()
    }

    pub(super) fn len(path: &Path) -> Option<u64> {
        let l = list();
        let o = l.iter().find(|o| o.path == path)?;
        Some(o.map.len_whole() as u64)
    }

    /// The index at `path` is of a segment merged away: never written.
    pub(super) fn drop_at(path: &Path) {
        list().retain(|o| o.path != path);
    }

    /// Nothing is owed in `dir`, whose store is opened or gone.
    pub(super) fn forget(dir: &Path) {
        list().retain(|o| o.path.parent() != Some(dir));
    }

    /// Every index owed in `dir` of a segment `live` names written, synced,
    /// named and put in the memory's place. One that cannot be is left to
    /// the next open, which composes it again, and read from memory until
    /// then: no commit rests on it.
    pub(super) fn pay(dir: &Path, live: &[String]) {
        // By the index's name, which a promotion's new name leaves.
        let live: Vec<PathBuf> = live
            .iter()
            .filter_map(|n| Some(dir.join(Db::ord_name_for(n)?)))
            .collect();
        let t = std::time::Instant::now();
        let (mut n, mut bytes) = (0, 0);
        loop {
            let next = list()
                .iter()
                .find(|o| live.contains(&o.path))
                .and_then(|o| Some((o.path.clone(), o.seg.clone(), o.map.plain()?)));
            let Some((path, seg, map)) = next else {
                break;
            };
            match write_ord(dir, &seg, map.whole()) {
                Ok(()) => drop(map.file_over(&path)),
                Err(_) => drop(vault::remove_file(path.with_extension("oidx.tmp"))),
            }
            (n, bytes) = (n + 1, bytes + map.len_whole());
            drop_at(&path);
        }
        if n > 0 && std::env::var_os("SUPDB_OWED_TRACE").is_some() {
            let ms = t.elapsed().as_secs_f64() * 1e3;
            eprintln!("owed: {n} indexes, {bytes} bytes, {ms:.2} ms");
        }
    }
}

/// Write a segment's ordered index, synced, under its name.
///
/// The sync has answered `Ok` before the index has its name, so that what an
/// open finds under the name is on the device (`ordindex::SOURCE_SYNCED`),
/// and what the store that wrote it reads there is what the device holds. A
/// crash between this and the segment's own rename leaves an index no
/// segment names, which the orphan sweep at open removes.
fn write_ord(dir: &Path, seg_name: &str, bytes: &[u8]) -> Result<()> {
    let (f, tmp, name) = write_ord_tmp(dir, seg_name, bytes)?;
    f.sync_all()?;
    drop(f);
    vault::rename(&tmp, dir.join(&name))
}

/// The CRC-32C of a segment's key-section checksum row, which its ordered
/// index is bound to (`ordindex::SOURCE_AT`): read off the row, a few
/// hundred kilobytes a gigabyte of keys, through whatever the reader holds
/// of the section (`Blob::z_source_facts`). Every segment names a row; one
/// that names none was refused as damage at its open (`blob::named_row`).
fn key_row_crc(blob: &Blob<MmapBytes>) -> Result<u32> {
    blob.key_row_crc().ok_or_else(|| {
        err("segment: its key section names no checksum row to bind its ordered index to")
    })
}

/// A segment's ordered index written and not yet synced, which stands under
/// its temp name until it is (`sync_landing`).
struct OrdAhead {
    file: vault::File,
    tmp: PathBuf,
    name: PathBuf,
}

/// The ordered index of a segment about to be synced, its bytes on their way
/// to the device: `sync_landing` syncs the two and gives the index its name.
///
/// `None` too where the bytes were taken to be written later (`owed`), and
/// for a store under a cipher, whose index is a memory file until its
/// envelope is written beside its segment's (`vault::persist`), and has its
/// name now.
fn write_ord_ahead(dir: &Path, seg_name: &str, bytes: &[u8]) -> Result<Option<OrdAhead>> {
    if owed::take(dir, seg_name, bytes) {
        return Ok(None);
    }
    let (file, tmp, name) = write_ord_tmp(dir, seg_name, bytes)?;
    let name = dir.join(name);
    if vault::under(dir).is_some() {
        vault::rename(&tmp, &name)?;
        return Ok(None);
    }
    // In a store kept in one file the segment's sync is one of the data
    // file, which holds the index too.
    if !file.ride() {
        file.start_writeback(0, 0);
    }
    Ok(Some(OrdAhead { file, tmp, name }))
}

/// Segments and their ordered indexes made durable, each through the handle
/// that wrote it and each answer read, and the indexes then given their
/// names: `synced` is told of each segment's.
///
/// The indexes' bytes are with the device before the first segment's fsync,
/// whose flush covers them, so that an index's own finds nothing to write.
/// One thread and not two: two fsyncs side by side shared no flush, and
/// where a landing is small each waited out the other's journal commit.
fn sync_landing(
    made: Vec<(vault::File, Option<OrdAhead>)>,
    mut synced: impl FnMut(),
) -> Result<()> {
    let own = |o: &&OrdAhead| !o.file.rides();
    for o in made.iter().filter_map(|(_, o)| o.as_ref()).filter(own) {
        o.file.written_back(0, 0)?;
    }
    for (seg, _) in &made {
        seg.sync_all()?;
        synced();
    }
    for o in made.iter().filter_map(|(_, o)| o.as_ref()).filter(own) {
        o.file.sync_all()?;
    }
    for (_, o) in made {
        if let Some(OrdAhead { file, tmp, name }) = o {
            drop(file);
            vault::rename(&tmp, name)?;
        }
    }
    Ok(())
}

/// The index written to its temp name: the file, the temp path, and the
/// final name for the caller to rename it to.
fn write_ord_tmp(
    dir: &Path,
    seg_name: &str,
    bytes: &[u8],
) -> Result<(vault::File, PathBuf, String)> {
    let name = Db::ord_name_for(seg_name).ok_or_else(|| err("segment name is malformed"))?;
    let tmp = dir.join(format!("{name}.tmp"));
    let mut f = vault::create(&tmp)?;
    f.write_all(bytes)?;
    Ok((f, tmp, name))
}

#[cold]
#[inline(never)]
fn err(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
}

/// What a walk taken a page at a time answers where a whole page of keys
/// was counted and none handed over: the next page starts above the last
/// key handed, so with none there is nowhere to go on from. A partition
/// that holds keys with no value under a slot that says it holds none
/// (`MANIFEST_CLEAN`) is the one that counts so.
#[cold]
#[inline(never)]
fn page_of_no_values() -> std::io::Error {
    err("a page of keys with no value, in a partition said to hold none")
}

/// A call refused as asked (`ErrorKind::Refused`): the caller's to change,
/// with nothing wrong with the store's bytes.
#[cold]
#[inline(never)]
fn misuse(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, msg)
}

/// The library's own failure (`ErrorKind::Internal`): one of its threads
/// gone, or a state it should not reach, with nothing wrong with the
/// store's bytes and nothing the caller asked wrongly.
#[cold]
#[inline(never)]
fn internal(msg: &str) -> std::io::Error {
    std::io::Error::other(msg)
}

/// Options this release does not make a store under
/// (`ErrorKind::Unsupported`).
#[cold]
#[inline(never)]
fn unsupported(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Unsupported, msg)
}

/// The longest key a store or a segment holds, in bytes: a record names
/// its key's length in a 16-bit word. Every write refuses a longer one.
pub const MAX_KEY_LEN: usize = u16::MAX as usize;

/// The longest value a store holds, in bytes: the log names a record's
/// length -- its sequence, kind, key and value -- in a 32-bit word, and so
/// does the live table a value's, keeping `u32::MAX` for a tombstone, so a
/// value is 4 GiB less the longest key and the log's record head. Every
/// write refuses a longer one.
pub const MAX_VALUE_LEN: usize = u32::MAX as usize - WAL_RECORD_HEAD - MAX_KEY_LEN;
/// A log record's bytes beside its key and value: the sequence, the kind
/// and the key's length as a uvarint, three bytes at most.
const WAL_RECORD_HEAD: usize = 8 + 1 + 3;
// The longest record a write takes fits the log's 32-bit length (`wal_record`),
// and no value's length is the live table's tombstone (`TOMB_LEN`).
const _: () = assert!(WAL_RECORD_HEAD + MAX_KEY_LEN + MAX_VALUE_LEN == u32::MAX as usize);
const _: () = assert!(MAX_VALUE_LEN < TOMB_LEN as usize);
// `batch_fits` gathers a batch's key lengths by an or, which says whether
// any is past the limit only where the limit is every bit below a power of
// two.
const _: () = assert!(MAX_KEY_LEN as u64 == (1 << 16) - 1);

/// Whether a write of `key` and `value` is one the store can hold: the
/// one check every write entry point makes before anything of the write
/// is taken. A key past `MAX_KEY_LEN` was stored, in release, as another
/// key (65,536 bytes as the empty key), and a value past `MAX_VALUE_LEN`
/// as a shorter one.
#[inline]
fn write_fits(key: &[u8], value: &[u8]) -> Result<()> {
    if key.len() > MAX_KEY_LEN || value.len() > MAX_VALUE_LEN {
        return Err(write_refused(key.len(), value.len()));
    }
    Ok(())
}

/// `write_fits` for every record of a batch, as one pass with no branch a
/// record: the bits of each length past its limit, gathered. A refusal
/// finds the record to name off the loads' path (`Db::refuse_batch`).
/// Out of line: the pass is vector code, and inlined it left the vector
/// registers' upper halves in use across the caller's record loop, which
/// then cleared them before every record's call.
#[inline(never)]
fn batch_fits(items: &[(&[u8], &[u8])]) -> bool {
    // No length is past a limit that the lengths gathered by an or are not
    // past, so a batch whose gathered lengths fit is one whose every record
    // does: two ors a record, where the value's limit, which is no power
    // of two since a log record's length bounds it, cost an add a record
    // as the bits past it. Gathered lengths past a limit are a record past
    // it, or values of two gibibytes and more that are past it only
    // together, and are asked again a record at a time.
    let (keys, values) = items.iter().fold((0usize, 0usize), |(mk, mv), &(k, v)| {
        (mk | k.len(), mv | v.len())
    });
    if keys <= MAX_KEY_LEN && values <= MAX_VALUE_LEN {
        return true;
    }
    batch_fits_each(items)
}

/// `batch_fits` a record at a time: off the loads' path, for a batch
/// whose gathered lengths did not say.
#[cold]
#[inline(never)]
fn batch_fits_each(items: &[(&[u8], &[u8])]) -> bool {
    items
        .iter()
        .all(|&(k, v)| k.len() <= MAX_KEY_LEN && v.len() <= MAX_VALUE_LEN)
}

/// The longest record a write takes is the one
/// whose log frame's 32-bit length holds it, and no value's length is the
/// live table's tombstone word. A value of `u32::MAX` bytes -- the bound
/// before, which every write took -- named a frame whose length wrapped,
/// cutting the log there at the next open, and a chunk the table read as
/// a tombstone; each is refused now at the bound, by `write_fits` and by
/// `batch_fits` alike, and the longest value with the longest key fits.
/// The values are views of an anonymous mapping nothing touches, so no
/// memory backs them.
#[cfg(all(test, target_pointer_width = "64", unix))]
mod value_bound {
    use super::*;

    #[test]
    fn a_value_is_refused_where_its_log_frame_would_not_hold_it() {
        let map = memmap2::MmapOptions::new()
            .len(u32::MAX as usize + 1)
            .map_anon()
            .unwrap();
        let key = vec![7u8; MAX_KEY_LEN];
        let at = |n: usize| &map[..n];
        for (k, n, fits) in [
            (&key[..], MAX_VALUE_LEN, true),
            (&key[..], MAX_VALUE_LEN + 1, false),
            (&b"k"[..], u32::MAX as usize, false),
            (&b"k"[..], u32::MAX as usize - 1, false),
            (&b""[..], 0, true),
        ] {
            let v = at(n);
            assert_eq!(
                write_fits(k, v).is_ok(),
                fits,
                "write_fits, {} and {n}",
                k.len()
            );
            assert_eq!(
                batch_fits(&[(b"a", b"b"), (k, v)]),
                fits,
                "batch_fits, {} and {n}",
                k.len()
            );
            if fits {
                let head = WAL_RECORD_HEAD - 3 + put_uvarint_len(k.len() as u64);
                assert!(
                    head + k.len() + n <= u32::MAX as usize,
                    "the frame holds it"
                );
            }
        }
        assert!(write_fits(&key, at(1)).is_ok());
        assert!(write_fits(&vec![0; MAX_KEY_LEN + 1], at(1)).is_err());
        // Two values that fit, whose lengths gathered by an or do not: the
        // batch is asked a record at a time, and fits; with a third that
        // does not fit, it does not.
        let (a, b) = (1usize << 31, (1usize << 31) - 1);
        assert!(a <= MAX_VALUE_LEN && (a | b) > MAX_VALUE_LEN);
        assert!(batch_fits(&[(b"a", at(a)), (b"b", at(b))]));
        assert!(!batch_fits(&[
            (b"a", at(a)),
            (b"b", at(b)),
            (b"c", at(MAX_VALUE_LEN + 1))
        ]));
        assert!(!batch_fits(&[(&vec![0; MAX_KEY_LEN + 1][..], at(1))]));
    }

    fn put_uvarint_len(v: u64) -> usize {
        let mut b = Vec::new();
        put_uvarint(&mut b, v);
        b.len()
    }
}

#[cold]
#[inline(never)]
fn write_refused(key: usize, value: usize) -> std::io::Error {
    let what = if key > MAX_KEY_LEN {
        format!(
            "a key of {key} bytes is longer than the {MAX_KEY_LEN} a store holds: nothing \
             staged with it was committed"
        )
    } else {
        format!(
            "a value of {value} bytes is longer than the {MAX_VALUE_LEN} a store holds: \
             nothing staged with it was committed"
        )
    };
    std::io::Error::new(std::io::ErrorKind::InvalidInput, what)
}

/// The name a checkpoint is built under before it is renamed to `dest`:
/// beside it, so the rename stays on one filesystem.
fn checkpoint_tmp(dest: &Path) -> Result<PathBuf> {
    let name = dest.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "a checkpoint at {} has no name to be made under",
                dest.display()
            ),
        )
    })?;
    let mut tmp = name.to_os_string();
    tmp.push(".checkpoint-tmp");
    Ok(dest.with_file_name(tmp))
}

/// The directory a checkpoint to `dest` is built in, made empty at `tmp`
/// and held by its `LOCK` until the checkpoint is durable or taken back: a
/// second checkpoint to `dest` meanwhile, whose files would mix with this
/// one's, is refused with nothing removed. What a process that died left
/// at `tmp` is held first and then removed. Where the filesystem has no lock
/// to give (`vault::not_here`) the directory's own making keeps a second
/// checkpoint out, and none is held; what stands at `tmp` there may be one
/// being made, so it is refused by its name. Any other failure to hold the
/// directory takes it back.
// The door (tests/data/door.txt): the caller's destination, as `Maint::checkpoint_into`'s.
#[allow(clippy::disallowed_methods)]
fn checkpoint_claim(tmp: &Path, dest: &Path) -> Result<Option<StoreLock>> {
    let elsewhere = |e: std::io::Error| match e.kind() {
        // A directory gone from under the take is another checkpoint's
        // removal of what it read as left over.
        std::io::ErrorKind::WouldBlock
        | std::io::ErrorKind::AlreadyExists
        | std::io::ErrorKind::NotFound => std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            format!("a checkpoint to {} is being made elsewhere", dest.display()),
        ),
        _ => e,
    };
    match std::fs::symlink_metadata(tmp) {
        Ok(m) if m.is_dir() => {
            let left = StoreLock::take(tmp).map_err(|e| {
                if !vault::not_here(&e) {
                    return elsewhere(e);
                }
                let what = format!(
                    "a checkpoint to {} would be built at {}, which stands and cannot be locked \
                     here: remove it if no checkpoint is being made: {e}",
                    dest.display(),
                    tmp.display()
                );
                vault::reworded(&e, what)
            })?;
            std::fs::remove_dir_all(tmp).map_err(|e| vault::said(e, "removing", tmp))?;
            drop(left);
        }
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "a checkpoint is built at {}, where something else stands",
                    tmp.display()
                ),
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(vault::said(e, "reading", tmp)),
    }
    std::fs::create_dir(tmp).map_err(|e| elsewhere(vault::said(e, "making the directory", tmp)))?;
    match StoreLock::take(tmp) {
        Ok(held) => Ok(Some(held)),
        Err(e) if vault::not_here(&e) => Ok(None),
        Err(e) => {
            // Another's by now where the lock is held or the directory gone.
            if !matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::NotFound
            ) {
                // Never more than was made here: a directory with anything
                // else in it stands.
                let _ = std::fs::remove_file(tmp.join(StoreLock::NAME));
                let _ = std::fs::remove_dir(tmp);
            }
            Err(elsewhere(e))
        }
    }
}

/// One file of a checkpoint: `name` in `from` made `name` in `to`, by a
/// hard link where the two are on one filesystem that has them -- the
/// file is immutable once it has its name, every one a store keeps being
/// written under a temp name and renamed or linked into place, so a link
/// is a copy that shares its blocks -- and by a copy, synced, where a
/// link is refused. A companion (`required` false) that is not there is
/// left out, and one already in `to` is left as it stands: two partitions
/// of one id and end sequence share one companion's name, and an open
/// checks whose it is. A segment already in `to` is an error.
fn checkpoint_file(from: &Path, to: &Path, name: &str, required: bool) -> Result<()> {
    let (src, dst) = (from.join(name), to.join(name));
    let missing = |e: &std::io::Error| !required && e.kind() == std::io::ErrorKind::NotFound;
    let standing = |e: &std::io::Error| !required && e.kind() == std::io::ErrorKind::AlreadyExists;
    match vault::hard_link(&src, &dst) {
        Ok(vault::Linked::Made) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if required { Err(e) } else { Ok(()) };
        }
        Err(e) if standing(&e) => return Ok(()),
        // Never copied over: the name may be a link to a live store's file.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
        // Another filesystem, one with no links, or a link that failed:
        // copied below.
        Ok(vault::Linked::NoLinks(_)) | Err(_) => {}
    }
    // Copied and synced through the handle that wrote the copy
    // (`vault::copy_synced`): a description opened after the writes is not
    // told of a writeback error recorded before it. A process that dies
    // mid-copy leaves a partial file under this name inside the
    // checkpoint's temp directory only, which the next checkpoint to the
    // same place removes; a checkpoint is one once its manifest, written
    // and synced after every file is, and its directory's rename to the
    // destination, made durable by the parent's fsync, are done.
    match vault::copy_synced(&src, &dst) {
        Ok(_) => Ok(()),
        Err(e) if missing(&e) || standing(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn get_uvarint(buf: &[u8], p: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*p)?;
        *p += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(v);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

#[cfg(test)]
#[path = "db/tests/beside.rs"]
mod beside;
#[cfg(test)]
#[path = "db/tests/panics.rs"]
mod panics;

#[cfg(test)]
#[path = "db/tests/streaming_writes.rs"]
mod streaming_writes;

#[cfg(test)]
#[path = "db/tests/held_part.rs"]
mod held_part;

#[cfg(all(test, target_os = "linux"))]
#[path = "db/tests/copied.rs"]
mod copied;
#[cfg(test)]
#[path = "db/tests/seg_missing.rs"]
mod seg_missing;
#[cfg(test)]
#[path = "db/tests/segment_names.rs"]
mod segment_names;

#[cfg(test)]
#[path = "db/tests/walk_count.rs"]
mod walk_count;

#[cfg(test)]
#[path = "db/tests/landing_facts.rs"]
mod landing_facts;

#[cfg(test)]
#[path = "db/tests/piece_words.rs"]
mod piece_words;

#[cfg(test)]
#[path = "db/tests/snap_arena.rs"]
mod snap_arena;

#[cfg(test)]
#[path = "db/tests/held_sweep.rs"]
mod held_sweep;

#[cfg(all(test, target_os = "linux", feature = "cipher"))]
#[path = "db/tests/cipher_looks.rs"]
mod cipher_looks;

#[cfg(test)]
#[path = "db/tests/threading.rs"]
mod threading;

#[cfg(test)]
#[path = "db/tests/shared_table.rs"]
mod shared_table;

#[cfg(test)]
#[path = "db/tests/put_index.rs"]
mod put_index;

#[cfg(test)]
#[path = "db/tests/count_kept.rs"]
mod count_kept;

#[cfg(test)]
#[path = "db/tests/newest.rs"]
mod newest;

#[cfg(test)]
#[path = "db/tests/dirty.rs"]
mod dirty;
#[cfg(test)]
#[path = "db/tests/kept_memory.rs"]
mod kept_memory;
#[cfg(test)]
#[path = "db/tests/table_ends.rs"]
mod table_ends;

#[cfg(test)]
#[path = "db/tests/stream_blocks.rs"]
mod stream_blocks;

/// Why a handle's unpin cannot be trusted to see a retire list
/// (`Readers::unpin`), on the processors: a leave's unpin (a release) and
/// then its read of the list's length, against a retirement's push and
/// then its read of the pins, each side on a thread of its own and started
/// together, for many rounds. The outcome the pair allows -- the leave
/// reads the list empty and the retirement reads the pin still there --
/// is counted, and has to show.
#[cfg(test)]
#[path = "db/tests/quiet_litmus.rs"]
mod quiet_litmus;

#[cfg(test)]
#[path = "db/tests/lockfree.rs"]
mod lockfree;

#[cfg(test)]
#[path = "db/tests/owed_slot.rs"]
mod owed_slot;

#[cfg(test)]
#[path = "db/tests/merge_runs.rs"]
mod merge_runs;

#[cfg(all(test, target_os = "linux"))]
#[path = "db/tests/census_ops.rs"]
mod census_ops;

#[cfg(test)]
#[path = "db/tests/forms_room.rs"]
mod forms_room;

#[cfg(test)]
#[path = "db/tests/trim_stride.rs"]
mod trim_stride;

#[cfg(test)]
#[path = "db/tests/sweep_gate.rs"]
mod sweep_gate;

#[cfg(test)]
#[path = "db/tests/snapshot_ends.rs"]
mod snapshot_ends;

#[cfg(test)]
#[path = "db/tests/finish_coding.rs"]
mod finish_coding;

#[cfg(test)]
#[path = "db/tests/form_files.rs"]
mod form_files;

#[cfg(test)]
#[path = "db/tests/wal_frames.rs"]
mod wal_frames;

#[cfg(test)]
#[path = "db/tests/segment_walks.rs"]
mod segment_walks;

#[cfg(test)]
#[path = "db/tests/dropped_forms.rs"]
mod dropped_forms;

#[cfg(test)]
#[path = "db/tests/drain_rounds.rs"]
mod drain_rounds;

#[cfg(test)]
#[path = "db/tests/one_file_marks.rs"]
mod one_file_marks;

/// The tests of a wake: how long a test waits for a wait to park before it
/// causes the change anyway, and the floor its waits park on, past that,
/// so that a wait's one way out is its wake and a wait whose wake is gone
/// sits until the floor and the test fails on its count.
#[cfg(test)]
const WAKE_TEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);
#[cfg(test)]
const WAKE_TEST_FLOOR: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(test)]
#[path = "db/tests/room_order.rs"]
mod room_order;

#[cfg(test)]
#[path = "db/tests/wakes.rs"]
mod wakes;

#[cfg(test)]
#[path = "db/tests/a_cuts_fresh_key.rs"]
mod a_cuts_fresh_key;

#[cfg(test)]
#[path = "db/tests/checkpoint_files.rs"]
mod checkpoint_files;

#[cfg(test)]
#[path = "db/tests/an_older_releases_twin_ids.rs"]
mod an_older_releases_twin_ids;

#[cfg(test)]
#[path = "db/tests/panicked_threads.rs"]
mod panicked_threads;

#[cfg(test)]
#[path = "db/tests/refused_threads.rs"]
mod refused_threads;

#[cfg(test)]
#[path = "db/tests/promotions.rs"]
mod promotions;

#[cfg(test)]
#[path = "db/tests/failed_merges.rs"]
mod failed_merges;
#[cfg(all(test, target_os = "linux"))]
#[path = "db/tests/unlinks.rs"]
mod unlinks;

#[cfg(test)]
#[path = "db/tests/handle_settles.rs"]
mod handle_settles;

#[cfg(test)]
#[path = "db/tests/merges_refused.rs"]
mod merges_refused;

#[cfg(test)]
#[path = "db/tests/stand_ins.rs"]
mod stand_ins;

#[cfg(all(test, target_os = "linux"))]
#[path = "db/tests/platform_reading.rs"]
mod platform_reading;

/// Branches of the lock-free hand-overs and of the builder ahead's keys
/// that only some schedules reach in a whole run, each held here through a
/// seam of this module's, `cfg(test)` alone: the thread-local hooks the
/// functions call at the point a concurrent thread would move.
#[cfg(test)]
#[path = "db/tests/race_held.rs"]
mod race_held;

#[cfg(all(test, target_os = "linux", feature = "cipher"))]
#[path = "db/tests/cipher_holes.rs"]
mod cipher_holes;
