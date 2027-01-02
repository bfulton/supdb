//! Supdb is an embedded key-multivalue store: a key holds an ordered list of
//! values. It is a log-structured merge-tree with any number of reader
//! threads beside one writer, read through `mmap`, that picks the layout of
//! its data at run time from what it measures of the workload.
//!
//! ```no_run
//! # fn main() -> supdb::Result<()> {
//! use supdb::{Db, Options};
//!
//! let mut db = Db::create(std::path::Path::new("./store"), Options::default())?;
//!
//! db.put(b"config", b"v2"); // one value for a key
//! db.append(b"user:42", b"logged in"); // or many
//! db.append(b"user:42", b"opened report");
//! db.commit()?; // durable when this returns
//!
//! db.read_all(b"user:42", |value| println!("{}", String::from_utf8_lossy(value)))?;
//! db.scan_prefix(b"user:", 100, |key, value| {
//!     println!("{} {}", String::from_utf8_lossy(key), String::from_utf8_lossy(value))
//! })?;
//! db.close()?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Where to start
//!
//! - [`Db`] is the store and its one writer: `create` and `open`, `put`,
//!   `append`, `delete`, `commit`, and [`Txn`] for a batch built apart.
//! - [`Reader`] is a handle for another thread (`Db::reader`), and has the
//!   reads: `read_all`, `count`, `scan`, `scan_range`, `scan_prefix` and
//!   `cursor`. Under [`Atomicity::Write`] it writes too. A `Db` dereferences
//!   to one. [`Isolation`] says what it sees.
//! - [`Options`] configures a store. The defaults are the ones to start
//!   with: a commit is durable when it returns ([`SyncPolicy::Always`]), and
//!   the layout is the store's to pick.
//! - [`Error`] carries an [`ErrorKind`] to match on.
//! - [`SegmentWriter`] writes one immutable file from sorted input, with no
//!   store around it, and [`Blob`] reads it from any [`Bytes`]: a mapping, a
//!   buffer, or ranges fetched over a network ([`SparseBlob`]).
//! - [`crypt`] encrypts such a file, and [`Encryption`] a live store.
//!
//! The [usage guide](https://github.com/bfulton/supdb/blob/main/docs/rust.md)
//! goes through each,
//! [encryption](https://github.com/bfulton/supdb/blob/main/docs/encryption.md)
//! has the last two, and the
//! [design](https://github.com/bfulton/supdb/blob/main/docs/design.md) says
//! how the engine works.
//!
//! ## Platforms and features
//!
//! The engine runs on 64-bit little-endian Unix. Picking a layout at run time
//! and encrypting a live store need Linux. The reader alone also builds for
//! `wasm32-unknown-unknown`. The `cipher` feature adds a live store under a
//! cipher the caller supplies.
//!
//! ## Calls from inside a callback
//!
//! A read lends its callback each value where it lies, for the length of
//! the call, and the callback may call the handle it was called through,
//! to any depth:
//!
//! ```no_run
//! # fn main() -> supdb::Result<()> {
//! let db = supdb::Db::create(std::path::Path::new("store"), supdb::Options::default())?;
//! let reader = db.reader()?;
//! let mut seen = 0;
//! reader.scan(b"", 10, |key, _value| {
//!     // A scan and a point read for each value, through the same handle.
//!     seen += reader.scan(key, 3, |_, _| {}).unwrap();
//!     reader.read_all(key, |_| {}).unwrap();
//! })?;
//! # let _ = seen;
//! # Ok(())
//! # }
//! ```
//!
//! - A read (`Reader::read_all`, `count`, `scan`, `scan_range`, `scan_prefix`,
//!   `scan_page`, `cursor`)
//!   made from inside a read's callback, or while a [`Cursor`] of the handle
//!   stands, is part of that read or cursor. It reads under the isolation,
//!   and at the state and the commit, the outermost one began under, so
//!   under [`Isolation::Latest`] it does not see a commit made since. In a
//!   store that takes each write by itself ([`Atomicity::Write`]) it sees the
//!   writes the live table of that state has taken since, and a write made
//!   there through the handle moves the reads after it to the store as it is,
//!   as `set_isolation` does. A scan made from inside a scan's callback merges
//!   the store's sources and takes nothing from the scans' block cache, so a
//!   key costs it more than it costs the same scan made outside.
//! - `Reader::snapshot`, `release` and `set_isolation`, called there, are
//!   the handle's from the call on: a read begun after the call, inside
//!   the callback or after it, reads as a read begun at the call. The read
//!   in progress goes on as it began.
//! - A read of a segment (`Blob::read_all`, `scan`, `SparseBlob::read_exts`
//!   and the rest) made from inside any read's callback, through the same
//!   reader or another, answers what it would outside one.
//! - What a callback is lent is the same bytes until it returns, whatever
//!   it calls.
//! - The store's writer is `&mut Db`, which a callback of a read through
//!   `&Db` does not have.

// Every public item says what it is.
#![cfg_attr(not(test), warn(missing_docs))]
// Every `unsafe` of the library says why it is sound.
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

/// Whether the environment names `$name`, read once a site: the traces and
/// diagnostics a person asks a test or a probe for (`SUPDB_ZPAGES_TRACE`,
/// `SUPDB_MERGE_TRACE` and their kind). Under the `testing` feature alone;
/// a build of the library as it ships reads no environment, and the switch
/// is a constant `false` there, so a trace's branch compiles out.
macro_rules! switch {
    ($name:literal) => {{
        #[cfg(feature = "testing")]
        fn read() -> bool {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| std::env::var_os($name).is_some())
        }
        #[cfg(not(feature = "testing"))]
        #[inline(always)]
        fn read() -> bool {
            false
        }
        read()
    }};
}

// A segment is written in the machine's order and read as little-endian, and
// a memtable's addresses are of 64 bits: refused here, not at the first seal
// or the first `put`.
#[cfg(all(not(target_family = "wasm"), target_endian = "big"))]
compile_error!("supdb's engine runs on little-endian machines, and this target is big-endian");
#[cfg(all(
    not(target_family = "wasm"),
    any(target_pointer_width = "16", target_pointer_width = "32")
))]
compile_error!("supdb's engine runs on 64-bit machines, and this target is not one");

// The format modules. `block` and `flatindex` allow `dead_code` on the wasm
// target alone, where their writer halves have no caller.
/// The on-disk format's fixed quantities: the superblock magic and geometry.
/// `db::SegmentWriter` writes them and every reader parses them.
mod format;
// The atomics of the lock-free protocols: std's, or loom's under `cfg(loom)`.
// The engine's alone, which wasm does not compile.
#[cfg(not(target_family = "wasm"))]
mod sync;

/// What the litmus tests on both sides of the wall share.
#[cfg(all(test, not(target_family = "wasm")))]
mod litmus;

/// The one maker of the unit tests' scratch places.
#[cfg(all(test, not(target_family = "wasm")))]
mod scratch;

/// Blocks: the unit a segment's values are packed and checksummed in. On
/// wasm its writer half (`BlockBuilder`, `compress`, the chunk writer and
/// the checksum row) has no caller, because `db` is not compiled there.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
mod block;
/// The library's error and the kinds a caller matches on.
mod error;
/// The extent types the index is built from. Public because a writer needs
/// to name what it is writing; the format is otherwise reached through
/// `Blob`.
pub mod index;
pub use error::{Error, ErrorKind, Result};
/// The read path, over any `Bytes` source. Compiles on every target.
pub mod blob;
/// Where a reader's bytes come from: a mapping, a buffer or a host's calls.
pub mod bytes;
/// An encrypted object read as its plaintext, through the same seam: the
/// envelope, and the hook a caller's cipher fits.
pub mod crypt;
/// The engine: a WAL, a memtable and threads that seal and merge -- none of
/// which a browser has, and all of which want files to write and map.
/// Excluded from the wasm build rather than stubbed; `blob` is the read path
/// that carries over.
#[cfg(not(target_family = "wasm"))]
pub mod db;
// On wasm its writer half (`plan`, `encode`, the slack and fence arithmetic)
// has no caller, because there is no writer there. Allowed on that target
// only, so that dead code is still reported in a native build.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
/// A segment's key index, read where it lies in the file: its layout, the
/// hash that finds a key in it (`key_hash`, `KeyHash`, `Seed`), and the
/// functions a writer of segments builds one by. `Blob` reads a file through
/// it; a program names it to hash a key once for several files, to give
/// segments a seed (`db::SegmentOptions::seed`), or to size a file ahead
/// (`reserve`).
#[allow(clippy::len_without_is_empty)]
pub mod flatindex;
/// The ordered index a scan seeks through: one companion file per segment,
/// native only. The browser reader does not have it and does not need it --
/// its dictionary walks go through `Blob` as they always did.
#[cfg(not(target_family = "wasm"))]
pub mod ordindex;
pub mod reserve;
/// The C ABI the browser calls. Hand-written rather than generated, because
/// every byte of what ships is downloaded.
#[cfg(target_family = "wasm")]
pub mod wasmapi;

/// What does not compile outside the crate, and what a document outside it
/// says does, held by doctests.
#[cfg(doctest)]
mod not_lent;

pub use blob::{Blob, BlobOptions, SparseBlob};
#[cfg(not(target_family = "wasm"))]
pub use bytes::MmapBytes;
pub use bytes::{Bytes, SliceBytes, VecBytes};
/// The engine's surface, at the crate root: `supdb::Db` rather than
/// `supdb::db::Db`. `Options` configures the engine and `SegmentOptions` the
/// segments it writes.
#[cfg(not(target_family = "wasm"))]
pub use db::dirkey::{self, DirKey, DirState};
/// A live store under a cipher the caller supplies (`Encryption::Cipher`): the
/// cipher as the store takes it, what it counts, the name a store's marker
/// gives its key and the store's id, the store handed from one of the
/// caller's keys to another, and the mark a caller holds of a store outside
/// it.
#[cfg(all(not(target_family = "wasm"), feature = "cipher"))]
pub use db::vault::{
    key_id as cipher_key_id, rewrap as cipher_rewrap, store_id as cipher_store_id, CipherCounts,
    CipherMark, PagerCounts, StoreCipher,
};
/// What a store kept in one file has done with its data file
/// (`Options::one_file`, `Stats::one`).
#[cfg(not(target_family = "wasm"))]
pub use db::OneCounts;
#[cfg(not(target_family = "wasm"))]
pub use db::{
    Atomicity, BackgroundIo, CondWrite, Cursor, Db, Encryption, Isolation, KeyCheck, Options, Page,
    ReadAdvice, Reader, ReaderStats, SegmentOptions, SegmentWrite, SegmentWriter, Stats,
    SyncPolicy, Txn, Upkeep, ZHeat, ZPages, ZStride, MAX_KEY_LEN, MAX_VALUE_LEN,
    MERGE_AHEAD_WINDOW, STORE_FORMAT, STORE_FORMAT_OLDEST,
};
#[cfg(all(not(target_family = "wasm"), feature = "testing"))]
pub use db::{CreateSeam, HelperFault, ZInject};
